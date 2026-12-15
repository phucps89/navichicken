//! Statement classifier: what a statement does to the database.
//!
//! [`classify`] feeds the production safety gate ([`crate::safety`]), so every
//! rule leans towards "write": anything it does not recognise is
//! [`StatementKind::Unknown`], which [`StatementKind::is_write`] treats as a
//! write. Keywords are read from the [`lexer`](super::lexer) tokens, so text in
//! strings and comments never counts, and keywords are never quoted. Where the
//! server reads a *name* rather than a keyword, quoting does not hide it: `SET`
//! variable names, `EXPLAIN` option names and the deny-listed functions
//! also match as quoted identifiers (`"x"`, `` `x` ``, and MySQL `"x"`, which
//! is an identifier under `ANSI_QUOTES`), case-insensitively. Postgres
//! Unicode-escape identifiers (`U&"\0061nalyze"`, optionally `UESCAPE '!'`)
//! are not decoded; instead a statement holding one is never a read (see
//! below), and as an object name one is reported as written.
//!
//! Rules, by leading keyword (leading `(` skipped, case-insensitive):
//!
//! - `SELECT`, `VALUES`, `TABLE`: [`StatementKind::Read`] unless a write marker
//!   appears anywhere in the statement (then [`StatementKind::Write`]): `INTO`
//!   (`SELECT .. INTO @x`, `INTO OUTFILE`, Postgres `SELECT INTO newtab`),
//!   `UPDATE`, `DELETE`, `MERGE`, `INSERT`/`REPLACE` not followed by `(` (with
//!   `(` they are MySQL string functions), and the locking clauses `FOR ..
//!   UPDATE`, `FOR SHARE`, `FOR KEY SHARE`, `LOCK IN SHARE MODE`, and the
//!   names of Postgres functions that get around the server-side read-only
//!   backstop: `set_config` (can switch off `default_transaction_read_only`)
//!   and the functions that run SQL text given as a string (`query_to_xml`,
//!   `query_to_xml_and_xmlschema`, `query_to_xmlschema`, `cursor_to_xml`,
//!   `dblink`, `dblink_exec`).
//! - `WITH`: the main statement is the first `SELECT`/`VALUES`/`TABLE`/
//!   `INSERT`/`REPLACE`/`UPDATE`/`DELETE`/`MERGE` outside parentheses. A main
//!   query is judged as above over the whole statement, so a data-modifying
//!   CTE makes it a write; a main `UPDATE`/`DELETE` is judged like a plain one.
//! - `SHOW`, `USE`: read.
//! - `SET`: read (`SET NAMES`, `SET @x = 1`, `SET search_path ..`), except a
//!   write when it reaches beyond the session (`GLOBAL`, `PERSIST`,
//!   `PERSIST_ONLY`, `@@global.x`, `@@persist.x`), touches the read-only
//!   access mode (`.. READ WRITE`, `transaction_read_only`, `tx_read_only`,
//!   `default_transaction_read_only`, `read_only`, `super_read_only`), changes
//!   an account (MySQL `SET PASSWORD`, `SET DEFAULT ROLE`) or holds a query
//!   write marker. Such words are matched anywhere in the statement.
//! - Transaction control (`BEGIN`, `START TRANSACTION`, `COMMIT`, `ROLLBACK
//!   [TO]`, `SAVEPOINT`, `RELEASE [SAVEPOINT]`, Postgres `END`, `ABORT`): read
//!   when made only of transaction keywords and a savepoint name; `.. READ
//!   WRITE` is a write (it would lift the read-only session); anything else
//!   (MariaDB `BEGIN NOT ATOMIC ..`, `COMMIT PREPARED 'x'`) is unknown.
//! - `EXPLAIN`, `DESCRIBE`, `DESC`: read, unless `ANALYZE`/`ANALYSE` appears
//!   before the explained statement: then the statement really runs and is
//!   classified on its own (`EXPLAIN ANALYZE DELETE FROM t` is dangerous).
//! - `INSERT`, `REPLACE`, `MERGE`, `CALL`, `DO`, `COPY`, `LOAD`, `RESET`,
//!   `LOCK`, `HANDLER`: write.
//! - `UPDATE` / `DELETE`: write, or dangerous when the statement has no `WHERE`
//!   keyword token. Any `WHERE` counts, even one inside a subquery, so `UPDATE
//!   t SET a = (SELECT b FROM u WHERE ..)` is only a write. A `WHERE` inside a
//!   MySQL executable comment does not count (it may be version-gated off).
//! - `TRUNCATE`, `DROP`: always dangerous. MySQL `DROP SCHEMA` is `DROP
//!   DATABASE`; `DROP TEMPORARY TABLE` is a table drop; other objects are
//!   [`DangerReason::DropOther`] with the object kind in lower case
//!   (`"view"`, `"materialized view"`, Postgres `"schema"`).
//! - `CREATE`, `ALTER`, `RENAME`, `COMMENT`, `GRANT`, `REVOKE`: DDL.
//! - Anything else (`VACUUM`, `PREPARE`, a lone literal, ..): unknown.
//!
//! Names in [`DangerReason`] are identifier text without quotes or escapes,
//! qualifiers kept: `` `order` `` gives `order`, `"Shop"."Order"` gives
//! `Shop.Order`; a list gives every name joined with `, ` (`DROP TABLE a, b`
//! gives `a, b`). A name is never empty: when no identifier can be read (MySQL
//! `DROP USER 'bob'@'%'`) it is the trimmed rest of the statement after the
//! object kind (and `IF EXISTS`), and when nothing is left, the kind keyword in
//! upper case (`TABLE`, or `DROP` when even the kind is missing).
//!
//! A script holding several statements gets the most severe kind among them
//! (typed-name drops rank database over Postgres schema over table). When
//! several statements drop something whose name must be typed on Prod, the
//! reported name lists all of them (`DROP TABLE tmp_x; DROP DATABASE shop`
//! gives `DropDatabase { name: "tmp_x, shop" }`), so confirming one drop cannot
//! silently confirm another.
//! A statement with nothing but comments and whitespace is a read (the server
//! runs nothing). MySQL `/*! .. */` and `/*M! .. */` comments are executed by
//! the server, so their content (version number stripped) is classified as
//! part of the statement, and a statement holding one is never a read: it is
//! at least unknown. The same floor applies to a Postgres statement holding a
//! Unicode-escape identifier `U&"..."` (a `U`/`u` word, `&` and a quoted
//! identifier with nothing between them), whose decoded name could be any
//! option, variable or function. The cost: `SELECT U&"d\0061ta" FROM t` is
//! unknown too.
//!
//! Known limit, by design: side effects of functions called from a query
//! (`SELECT nextval('s')`, a stored function that writes) are not seen, so
//! such a query is a read. Server-side read-only enforcement (MySQL `SET
//! SESSION TRANSACTION READ ONLY`, Postgres `default_transaction_read_only =
//! on`, spec §10) is the backstop on read-only connections.

use super::SqlFlavor;
use super::lexer::{LexerMode, TokenKind, tokenize_with};
use serde::Serialize;

/// What running a statement does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum StatementKind {
    Read,
    Write,
    Ddl,
    Dangerous(DangerReason),
    Unknown,
}

impl StatementKind {
    /// Whether the statement may change anything. Only [`StatementKind::Read`]
    /// is not a write; [`StatementKind::Unknown`] is.
    pub fn is_write(&self) -> bool {
        !matches!(self, Self::Read)
    }
}

/// Why a statement is dangerous.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum DangerReason {
    DropDatabase {
        name: String,
    },
    DropTable {
        name: String,
    },
    DropOther {
        kind: String,
        name: String,
    },
    Truncate {
        name: String,
    },
    DeleteWithoutWhere {
        table: String,
    },
    UpdateWithoutWhere {
        table: String,
    },
    /// Redis `FLUSHDB` on database `db`.
    FlushDb {
        db: u32,
    },
    /// Redis `FLUSHALL`. `name` is the connection's name, filled in by the
    /// classifier's caller: the whole server is the object, so on Prod the
    /// user types the connection name back.
    FlushAll {
        name: String,
    },
    /// Deleting keys from the Redis key browser.
    DeleteKeys {
        count: u64,
    },
    /// Deleting documents from a Mongo collection.
    DeleteDocuments {
        collection: String,
        count: u64,
    },
    /// A DDL statement that may lose data in `object` (dropping a column,
    /// narrowing its type, ..). Confirmed in every environment, never typed.
    DataLoss {
        object: String,
    },
}

impl DangerReason {
    /// The name the user must type back to confirm this on Prod (spec §10:
    /// dropping a database, a table, or a Postgres schema; Redis `FLUSHALL`,
    /// whose name is the connection's), or `None` when a plain confirmation is
    /// enough.
    pub fn confirm_name(&self) -> Option<&str> {
        match self {
            Self::DropDatabase { name } | Self::DropTable { name } | Self::FlushAll { name } => {
                Some(name)
            }
            Self::DropOther { kind, name } if kind == "schema" => Some(name),
            _ => None,
        }
    }

    /// Mutable access to the name [`Self::confirm_name`] returns.
    fn confirm_name_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::DropDatabase { name } | Self::DropTable { name } | Self::FlushAll { name } => {
                Some(name)
            }
            Self::DropOther { kind, name } if kind == "schema" => Some(name),
            _ => None,
        }
    }
}

/// Classifies `stmt` (normally one statement; see the module docs for
/// scripts). Never fails: what it cannot recognise is
/// [`StatementKind::Unknown`].
///
/// Function calls are not looked into: `SELECT nextval('s')` or a query
/// calling a stored function that writes is [`StatementKind::Read`].
/// Server-side read-only enforcement (`SET SESSION TRANSACTION READ ONLY` /
/// `default_transaction_read_only = on` on read-only connections) is the
/// backstop for those.
pub fn classify(stmt: &str, flavor: SqlFlavor) -> StatementKind {
    classify_with(stmt, flavor, LexerMode::for_flavor(flavor))
}

/// Like [`classify`], lexing strings as the server does under `mode`.
pub fn classify_with(stmt: &str, flavor: SqlFlavor, mode: LexerMode) -> StatementKind {
    let mut toks = Vec::new();
    let executable_comment = collect(stmt, 0, flavor, mode, false, &mut toks);
    let cx = Cx { src: stmt, flavor };
    let kinds: Vec<_> = toks
        .split(|t| t.kind == TokenKind::Terminator)
        .filter(|s| !s.is_empty())
        .map(|s| cx.classify_one(s))
        .collect();
    let mut kind = StatementKind::Read;
    for k in &kinds {
        if severity(k) > severity(&kind) {
            kind = k.clone();
        }
    }
    if let StatementKind::Dangerous(reason) = &mut kind
        && let Some(slot) = reason.confirm_name_mut()
    {
        *slot = all_confirm_names(&kinds);
    }
    // Content the classifier cannot read as the server will: never a read.
    let opaque = executable_comment || (0..toks.len()).any(|i| is_unicode_ident(&toks, i, flavor));
    if opaque && kind == StatementKind::Read {
        StatementKind::Unknown
    } else {
        kind
    }
}

/// Whether running `stmt` may change the server settings that decide how a
/// script is lexed: MySQL `sql_mode` and Postgres
/// `standard_conforming_strings` ([`LexerMode`]), and the client character
/// set (see [`changes_client_charset`]). Statements after such a statement
/// would be read by the server under settings the splitter did not use, so
/// a script holding one must end with it.
///
/// Deliberately broad (a false positive only makes the user run the
/// statement on its own):
/// - any statement naming `sql_mode` or `standard_conforming_strings` (as a
///   word or quoted identifier, `@@` and `SESSION.` forms included) other
///   than a plain `SELECT` / `SHOW` of it;
/// - every statement [`changes_client_charset`] reports (`SET NAMES`, ..);
/// - Postgres `RESET ALL` and `DISCARD`, and any call of `set_config`;
/// - statements that run code the classifier cannot see: `EXECUTE` (a MySQL
///   prepared `SET sql_mode`), `DO` (a Postgres block calling
///   `set_config`), and any statement holding a Postgres Unicode-escape
///   identifier `U&"..."` (which can spell any setting name).
///
/// MySQL executable comments count (mysqldump's `/*!40101 SET SQL_MODE=..
/// */`). A function that changes a setting from inside a query (`SELECT
/// f()`) is not seen here; the app re-reads the settings after every
/// statement for that.
pub fn changes_lexer_mode(stmt: &str, flavor: SqlFlavor, mode: LexerMode) -> bool {
    let mut toks = Vec::new();
    collect(stmt, 0, flavor, mode, false, &mut toks);
    toks.split(|t| t.kind == TokenKind::Terminator)
        .any(|p| changes_lexer_mode_one(p, flavor))
}

/// Whether `stmt` itself holds a statement that changes the [`LexerMode`]
/// (see [`changes_lexer_mode`]) followed by another statement. One span can
/// carry several server statements (a MySQL `DELIMITER` block, an executable
/// comment holding `;`), and the server lexes the ones after the change
/// with the new settings, so such a span must be refused even when it is the
/// last one run.
pub fn changes_lexer_mode_midway(stmt: &str, flavor: SqlFlavor, mode: LexerMode) -> bool {
    let mut toks = Vec::new();
    collect(stmt, 0, flavor, mode, false, &mut toks);
    let parts: Vec<_> = toks
        .split(|t| t.kind == TokenKind::Terminator)
        .filter(|p| !p.is_empty())
        .collect();
    parts
        .iter()
        .take(parts.len().saturating_sub(1))
        .any(|p| changes_lexer_mode_one(p, flavor))
}

/// Whether running `stmt` may change the client character set, the encoding
/// the server reads the statement bytes in: MySQL `SET NAMES`, `SET
/// CHARACTER SET`, `SET CHARSET` (also inside a longer `SET` list), anything
/// naming `character_set_client`, `character_set_connection` or
/// `character_set_results`; Postgres `SET NAMES`, anything naming
/// `client_encoding`, and `set_config`. In a charset such as GBK or SJIS a
/// multibyte character can end in the byte of `\` or `'`, which moves string
/// boundaries; the app refuses to run anything but a pure-ASCII charset
/// change while such a charset is active.
pub fn changes_client_charset(stmt: &str, flavor: SqlFlavor, mode: LexerMode) -> bool {
    let mut toks = Vec::new();
    collect(stmt, 0, flavor, mode, false, &mut toks);
    toks.split(|t| t.kind == TokenKind::Terminator)
        .any(changes_client_charset_one)
}

/// Whether running `stmt` may switch the session's current database: a MySQL
/// `USE db` (also inside an executable comment). Postgres cannot switch from
/// SQL. The app re-reads the current database after such a statement.
pub fn may_change_database(stmt: &str, flavor: SqlFlavor, mode: LexerMode) -> bool {
    if flavor != SqlFlavor::MySql {
        return false;
    }
    let mut toks = Vec::new();
    collect(stmt, 0, flavor, mode, false, &mut toks);
    toks.split(|t| t.kind == TokenKind::Terminator)
        .any(|s| skip_parens(s).first().is_some_and(|t| t.is("USE")))
}

/// Settings that decide where strings end.
const LEXER_SETTINGS: &[&str] = &["SQL_MODE", "STANDARD_CONFORMING_STRINGS"];

/// Settings that decide how the server decodes the statement bytes.
const CHARSET_SETTINGS: &[&str] = &[
    "CHARACTER_SET_CLIENT",
    "CHARACTER_SET_CONNECTION",
    "CHARACTER_SET_RESULTS",
    "CLIENT_ENCODING",
];

/// The statement without leading `(`.
fn skip_parens<'t, 'a>(toks: &'t [Tok<'a>]) -> &'t [Tok<'a>] {
    &toks[toks
        .iter()
        .position(|t| !t.is_punct("("))
        .unwrap_or(toks.len())..]
}

fn changes_client_charset_one(toks: &[Tok<'_>]) -> bool {
    let rest = skip_parens(toks);
    let Some(first) = rest.first() else {
        return false;
    };
    if toks.iter().any(|t| t.names("SET_CONFIG")) {
        return true;
    }
    let set_names = first.is("SET")
        && rest.iter().enumerate().any(|(i, t)| {
            t.is_any(&["NAMES", "CHARSET"])
                || (t.is("CHARACTER") && rest.get(i + 1).is_some_and(|n| n.is("SET")))
        });
    set_names
        || (!first.is_any(&["SELECT", "SHOW"])
            && toks.iter().any(|t| t.names_any(CHARSET_SETTINGS)))
}

fn changes_lexer_mode_one(toks: &[Tok<'_>], flavor: SqlFlavor) -> bool {
    let rest = skip_parens(toks);
    let Some(first) = rest.first() else {
        return false;
    };
    if changes_client_charset_one(toks)
        || first.is_any(&["EXECUTE", "DO", "DISCARD"])
        || (0..toks.len()).any(|i| is_unicode_ident(toks, i, flavor))
    {
        return true;
    }
    if first.is("RESET") && rest.get(1).is_some_and(|t| t.is("ALL")) {
        return true;
    }
    !first.is_any(&["SELECT", "SHOW"]) && toks.iter().any(|t| t.names_any(LEXER_SETTINGS))
}

/// The table a [`single_table_select`] reads, as its `FROM` names it: one to
/// three parts (`table`, `db.table` / `schema.table`, Postgres
/// `db.schema.table`), the last being the table name. Quotes are removed;
/// Postgres folds unquoted parts to lower case as the server does, MySQL
/// parts are kept as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FromTable {
    pub parts: Vec<String>,
    /// Postgres `FROM ONLY t`: the rows of `t` itself, without those of its
    /// inheritance children.
    pub only: bool,
}

/// The table `stmt` reads when it is one plain query over exactly one
/// table, else `None`: a single
/// `SELECT` whose top-level `FROM` names one table (optionally aliased),
/// followed only by `WHERE` / `GROUP BY` / `HAVING` / `ORDER BY` / `LIMIT`
/// / `OFFSET` / `FETCH` / `FOR` / `WINDOW` / `LOCK` clauses: no join (`JOIN`
/// or a comma), no subquery or function in `FROM`, no `UNION` /
/// `INTERSECT` / `EXCEPT` / `MINUS`, no `INTO`, no MySQL executable comment.
/// Subqueries elsewhere (in `WHERE`) are fine.
///
/// The grid only edits such results: with two references to one table (a
/// self-join) every column still reports that table, but the key columns may
/// come from the other reference, and an edit would hit the wrong row. The
/// app also checks that the result's source table is the one returned here
/// (a view over a self-join reports its base table).
pub fn single_table_select(stmt: &str, flavor: SqlFlavor, mode: LexerMode) -> Option<FromTable> {
    let mut toks = Vec::new();
    if collect(stmt, 0, flavor, mode, false, &mut toks) {
        return None;
    }
    let mut parts = toks
        .split(|t| t.kind == TokenKind::Terminator)
        .filter(|p| !p.is_empty());
    let (Some(toks), None) = (parts.next(), parts.next()) else {
        return None;
    };
    if !toks.first().is_some_and(|t| t.is("SELECT")) {
        return None;
    }
    let mut depth = 0usize;
    let mut from = None;
    for (i, t) in toks.iter().enumerate() {
        if t.is_punct("(") {
            depth += 1;
        } else if t.is_punct(")") {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            if t.is_any(&["UNION", "INTERSECT", "EXCEPT", "MINUS", "INTO"]) {
                return None;
            }
            if t.is("FROM") {
                if from.is_some() {
                    return None;
                }
                from = Some(i);
            }
        }
    }
    let from = from?;
    const CLAUSES: &[&str] = &[
        "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "OFFSET", "FETCH", "FOR", "WINDOW", "LOCK",
    ];
    // Postgres `ONLY t` (ONLY is reserved there: a table named so is quoted).
    let only = flavor == SqlFlavor::Postgres
        && toks.get(from + 1).is_some_and(|t| t.is("ONLY"))
        && toks
            .get(from + 2)
            .is_some_and(|t| matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent));
    let (mut table, mut i) = from_table(toks, from + 1 + usize::from(only), flavor)?;
    table.only = only;
    let alias = |t: &Tok<'_>| matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent);
    match toks.get(i) {
        Some(t) if t.is_any(CLAUSES) => {}
        Some(t) if t.is("AS") => {
            if !toks.get(i + 1).is_some_and(alias) {
                return None;
            }
            i += 2;
        }
        Some(t) if alias(t) => i += 1,
        Some(_) => return None,
        None => {}
    }
    toks.get(i)
        .is_none_or(|t| t.is_any(CLAUSES))
        .then_some(table)
}

/// The possibly qualified table name at `toks[i]`, as [`FromTable`] parts,
/// and the index after it. `None` for anything else (a Unicode-escape
/// identifier the classifier does not decode, more than three parts).
fn from_table(toks: &[Tok<'_>], mut i: usize, flavor: SqlFlavor) -> Option<(FromTable, usize)> {
    let mut parts = Vec::new();
    loop {
        if is_unicode_ident(toks, i, flavor) {
            return None;
        }
        let t = toks.get(i)?;
        parts.push(match t.kind {
            TokenKind::QuotedIdent => unquote(t.text),
            TokenKind::Word | TokenKind::Number if flavor == SqlFlavor::Postgres => {
                t.text.to_lowercase()
            }
            TokenKind::Word | TokenKind::Number => t.text.to_owned(),
            _ => return None,
        });
        i += 1;
        if !toks.get(i).is_some_and(|t| t.is_punct(".")) {
            break;
        }
        i += 1;
    }
    (parts.len() <= 3).then_some((FromTable { parts, only: false }, i))
}

/// A token that carries meaning: not whitespace, a comment or a directive.
#[derive(Debug, Clone, Copy)]
struct Tok<'a> {
    kind: TokenKind,
    text: &'a str,
    /// Byte span in the classified input.
    start: usize,
    end: usize,
    /// Comes from inside a MySQL executable comment.
    hidden: bool,
}

impl Tok<'_> {
    fn is(&self, keyword: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(keyword)
    }

    fn is_any(&self, keywords: &[&str]) -> bool {
        keywords.iter().any(|k| self.is(k))
    }

    fn is_punct(&self, p: &str) -> bool {
        self.kind == TokenKind::Punct && self.text == p
    }

    /// Whether this token names `name` (case-insensitive) as the server reads
    /// an identifier: a word, a quoted identifier, or a MySQL `"x"` (an
    /// identifier under `ANSI_QUOTES`; the lexer calls it a string).
    fn names(&self, name: &str) -> bool {
        match self.kind {
            TokenKind::Word => self.text.eq_ignore_ascii_case(name),
            TokenKind::QuotedIdent => unquote(self.text).eq_ignore_ascii_case(name),
            TokenKind::StringLit if self.text.starts_with('"') => {
                unquote(self.text).eq_ignore_ascii_case(name)
            }
            _ => false,
        }
    }

    fn names_any(&self, names: &[&str]) -> bool {
        names.iter().any(|n| self.names(n))
    }
}

/// Pushes the meaningful tokens of `src` (which starts at byte `base` of the
/// classified input) onto `out`, splicing in the content of MySQL executable
/// comments. Returns whether there was such a comment.
fn collect<'a>(
    src: &'a str,
    base: usize,
    flavor: SqlFlavor,
    mode: LexerMode,
    hidden: bool,
    out: &mut Vec<Tok<'a>>,
) -> bool {
    let mut executable_comment = false;
    for t in tokenize_with(src, flavor, mode) {
        match t.kind {
            TokenKind::Whitespace | TokenKind::Comment | TokenKind::DelimiterDirective => {}
            TokenKind::ExecutableComment => {
                executable_comment = true;
                let (offset, body) = executable_body(t.text(src));
                collect(body, base + t.start + offset, flavor, mode, true, out);
            }
            kind => out.push(Tok {
                kind,
                text: t.text(src),
                start: base + t.start,
                end: base + t.end,
                hidden,
            }),
        }
    }
    executable_comment
}

/// `/*!50003 body */` or `/*M!100100 body */` gives ` body ` and its byte
/// offset in the comment. The closing `*/` is missing when the comment runs to
/// the end of the input.
fn executable_body(comment: &str) -> (usize, &str) {
    let body = comment.strip_prefix("/*").unwrap_or(comment);
    let body = body.strip_prefix('M').unwrap_or(body);
    let body = body.strip_prefix('!').unwrap_or(body);
    let body = body.trim_start_matches(|c: char| c.is_ascii_digit());
    let offset = comment.len() - body.len();
    (offset, body.strip_suffix("*/").unwrap_or(body))
}

/// Orders kinds for scripts: the most severe statement decides. Drops that
/// need the name typed on Prod outrank the other dangers, database over
/// schema over table.
fn severity(kind: &StatementKind) -> u8 {
    match kind {
        StatementKind::Read => 0,
        StatementKind::Write => 1,
        StatementKind::Unknown => 2,
        StatementKind::Ddl => 3,
        StatementKind::Dangerous(DangerReason::DropDatabase { .. }) => 7,
        StatementKind::Dangerous(DangerReason::DropTable { .. }) => 5,
        StatementKind::Dangerous(reason) if reason.confirm_name().is_some() => 6,
        StatementKind::Dangerous(_) => 4,
    }
}

/// Every name to type back across a script's statements, in script order and
/// without repeats, joined with `, `: confirming the most severe drop must
/// cover every other drop that needs a typed name too.
fn all_confirm_names(kinds: &[StatementKind]) -> String {
    let mut names: Vec<&str> = Vec::new();
    let lists = kinds.iter().filter_map(|k| match k {
        StatementKind::Dangerous(reason) => reason.confirm_name(),
        _ => None,
    });
    for name in lists.flat_map(|list| list.split(", ")) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ")
}

/// Keywords that start the statement a `WITH` belongs to.
const WITH_MAIN: &[&str] = &[
    "SELECT", "VALUES", "TABLE", "INSERT", "REPLACE", "UPDATE", "DELETE", "MERGE",
];

/// Keywords that start the statement an `EXPLAIN` explains.
const EXPLAINED: &[&str] = &[
    "SELECT", "WITH", "VALUES", "TABLE", "INSERT", "REPLACE", "UPDATE", "DELETE", "MERGE",
    "CREATE", "EXECUTE", "DECLARE",
];

/// Words allowed in a transaction-control statement for it to be a read.
const TRANSACTION_WORDS: &[&str] = &[
    "WORK",
    "TRANSACTION",
    "READ",
    "ONLY",
    "WITH",
    "CONSISTENT",
    "SNAPSHOT",
    "ISOLATION",
    "LEVEL",
    "SERIALIZABLE",
    "REPEATABLE",
    "COMMITTED",
    "UNCOMMITTED",
    "DEFERRABLE",
    "NOT",
    "AND",
    "NO",
    "CHAIN",
    "RELEASE",
    "TO",
    "SAVEPOINT",
];

/// `SET` targets that act beyond the session (MySQL `SET GLOBAL ..`,
/// `@@global.x`, `SET PERSIST ..`) or lift the read-only access mode.
const SET_WRITE_WORDS: &[&str] = &[
    "GLOBAL",
    "PERSIST",
    "PERSIST_ONLY",
    "WRITE",
    "TRANSACTION_READ_ONLY",
    "TX_READ_ONLY",
    "DEFAULT_TRANSACTION_READ_ONLY",
    "READ_ONLY",
    "SUPER_READ_ONLY",
];

/// Everything a statement's classification needs besides its tokens.
#[derive(Clone, Copy)]
struct Cx<'s> {
    src: &'s str,
    flavor: SqlFlavor,
}

impl Cx<'_> {
    /// One statement's tokens: non-empty, no terminator.
    fn classify_one(self, toks: &[Tok<'_>]) -> StatementKind {
        let start = toks
            .iter()
            .position(|t| !t.is_punct("("))
            .unwrap_or(toks.len());
        let rest = &toks[start..];
        let Some(first) = rest.first().filter(|t| t.kind == TokenKind::Word) else {
            return StatementKind::Unknown;
        };
        let second = rest.get(1);
        match first.text.to_ascii_uppercase().as_str() {
            "SELECT" | "VALUES" | "TABLE" => query(rest),
            "WITH" => self.with(rest),
            "SHOW" | "USE" => StatementKind::Read,
            "EXPLAIN" | "DESCRIBE" | "DESC" => self.explain(&rest[1..]),
            "SET" => set(rest),
            "BEGIN" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "END" | "ABORT" => {
                transaction(rest)
            }
            "START" if second.is_some_and(|t| t.is("TRANSACTION")) => transaction(rest),
            "INSERT" | "REPLACE" | "MERGE" | "CALL" | "DO" | "COPY" | "LOAD" | "RESET" | "LOCK"
            | "HANDLER" => StatementKind::Write,
            "UPDATE" => self.update(rest),
            "DELETE" => self.delete(rest),
            "TRUNCATE" => self.truncate(rest),
            "DROP" => self.drop(rest),
            "CREATE" | "ALTER" | "RENAME" | "COMMENT" | "GRANT" | "REVOKE" => StatementKind::Ddl,
            _ => StatementKind::Unknown,
        }
    }

    fn with(self, toks: &[Tok<'_>]) -> StatementKind {
        let Some(main) = find_top_level(&toks[1..], WITH_MAIN).map(|i| i + 1) else {
            return StatementKind::Unknown;
        };
        let mut kind = if toks[main].is_any(&["SELECT", "VALUES", "TABLE"]) {
            query(toks)
        } else {
            self.classify_one(&toks[main..])
        };
        // A data-modifying CTE (`WITH x AS (DELETE FROM t RETURNING *) ..`) runs in
        // full whatever the main statement is: its own danger counts.
        for body in cte_bodies(&toks[..main]) {
            let inner = self.classify_one(body);
            if matches!(inner, StatementKind::Dangerous(_)) && severity(&inner) > severity(&kind) {
                kind = inner;
            }
        }
        kind
    }

    fn explain(self, after: &[Tok<'_>]) -> StatementKind {
        let explained = find_top_level(after, EXPLAINED);
        let options = &after[..explained.unwrap_or(after.len())];
        if !options.iter().any(|t| t.names_any(&["ANALYZE", "ANALYSE"])) {
            // Plain EXPLAIN / DESCRIBE only plans or describes.
            return StatementKind::Read;
        }
        match explained {
            Some(i) => self.classify_one(&after[i..]),
            None => StatementKind::Unknown,
        }
    }

    fn update(self, toks: &[Tok<'_>]) -> StatementKind {
        if has_where(toks) {
            return StatementKind::Write;
        }
        let i = skip(toks, 1, &["LOW_PRIORITY", "IGNORE", "ONLY"]);
        StatementKind::Dangerous(DangerReason::UpdateWithoutWhere {
            table: self.names_at(toks, i, "TABLE"),
        })
    }

    fn delete(self, toks: &[Tok<'_>]) -> StatementKind {
        if has_where(toks) {
            return StatementKind::Write;
        }
        let i = skip(
            toks,
            1,
            &["LOW_PRIORITY", "QUICK", "IGNORE", "FROM", "ONLY"],
        );
        StatementKind::Dangerous(DangerReason::DeleteWithoutWhere {
            table: self.names_at(toks, i, "TABLE"),
        })
    }

    fn truncate(self, toks: &[Tok<'_>]) -> StatementKind {
        let i = skip(toks, 1, &["TABLE", "ONLY"]);
        StatementKind::Dangerous(DangerReason::Truncate {
            name: self.names_at(toks, i, "TABLE"),
        })
    }

    fn drop(self, toks: &[Tok<'_>]) -> StatementKind {
        let after = &toks[1..];
        let single_word = usize::from(after.first().is_some_and(|t| t.kind == TokenKind::Word));
        let kind_len = MULTI_WORD_KINDS
            .iter()
            .find(|words| {
                words.len() <= after.len() && words.iter().zip(after).all(|(w, t)| t.is(w))
            })
            .map_or(single_word, |words| words.len());
        let kind = after[..kind_len]
            .iter()
            .map(|t| t.text.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        let fallback = if kind.is_empty() {
            "DROP".to_owned()
        } else {
            kind.to_ascii_uppercase()
        };
        let i = skip(toks, 1 + kind_len, &["IF", "EXISTS", "CONCURRENTLY"]);
        let name = self.names_at(toks, i, &fallback);
        let reason = match kind.as_str() {
            "database" => DangerReason::DropDatabase { name },
            "schema" if self.flavor == SqlFlavor::MySql => DangerReason::DropDatabase { name },
            "table" | "temporary table" => DangerReason::DropTable { name },
            _ => DangerReason::DropOther { kind, name },
        };
        StatementKind::Dangerous(reason)
    }

    /// The comma-separated list of possibly qualified object names starting at
    /// `toks[i]`, each unquoted and joined with `, `. Never empty: without a
    /// readable name it is the trimmed source text from `toks[i]` to the end of
    /// the statement, and without any text left, `fallback`.
    fn names_at(self, toks: &[Tok<'_>], i: usize, fallback: &str) -> String {
        let mut names = Vec::new();
        let mut at = i;
        while let Some((name, next)) = qualified_name(toks, at, self.flavor) {
            names.push(name);
            if !toks.get(next).is_some_and(|t| t.is_punct(",")) {
                break;
            }
            at = next + 1;
        }
        if !names.is_empty() {
            return names.join(", ");
        }
        let raw = match (toks.get(i), toks.last()) {
            (Some(first), Some(last)) => self.src[first.start..last.end]
                .trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b'),
            _ => "",
        };
        if raw.is_empty() { fallback } else { raw }.to_owned()
    }
}

fn query(toks: &[Tok<'_>]) -> StatementKind {
    if has_write_marker(toks) {
        StatementKind::Write
    } else {
        StatementKind::Read
    }
}

fn has_write_marker(toks: &[Tok<'_>]) -> bool {
    toks.iter().enumerate().any(|(i, t)| {
        let next = toks.get(i + 1);
        t.is_any(&["INTO", "UPDATE", "DELETE", "MERGE"])
            || (t.is_any(&["INSERT", "REPLACE"]) && !next.is_some_and(|n| n.is_punct("(")))
            || (t.is("FOR") && next.is_some_and(|n| n.is_any(&["SHARE", "KEY"])))
            || (t.is("LOCK") && next.is_some_and(|n| n.is("IN")))
            || t.names_any(BACKSTOP_FUNCTIONS)
    })
}

/// Postgres functions a query can call to get around the server-side
/// read-only backstop: `set_config` can switch off
/// `default_transaction_read_only`, the others run SQL text passed as a
/// string (`dblink` over another connection, which the read-only session does
/// not cover).
const BACKSTOP_FUNCTIONS: &[&str] = &[
    "SET_CONFIG",
    "QUERY_TO_XML",
    "QUERY_TO_XML_AND_XMLSCHEMA",
    "QUERY_TO_XMLSCHEMA",
    "CURSOR_TO_XML",
    "DBLINK",
    "DBLINK_EXEC",
    "DBLINK_SEND_QUERY",
    "DBLINK_OPEN",
    "TS_STAT",
    "TS_REWRITE",
];

/// Whether `toks[i..]` starts a Postgres Unicode-escape identifier
/// `U&"..."`: a `U`/`u` word, then `&`, then a quoted identifier, with no gap
/// between them. The server decodes its escapes; the classifier does not.
fn is_unicode_ident(toks: &[Tok<'_>], i: usize, flavor: SqlFlavor) -> bool {
    let (Some(u), Some(amp), Some(quoted)) = (toks.get(i), toks.get(i + 1), toks.get(i + 2)) else {
        return false;
    };
    flavor == SqlFlavor::Postgres
        && u.is("U")
        && amp.is_punct("&")
        && quoted.kind == TokenKind::QuotedIdent
        && u.end == amp.start
        && amp.end == quoted.start
}

/// `SET`: a session setting is a read. It is a write when it reaches beyond
/// the session or the read-only guard ([`SET_WRITE_WORDS`]), changes an
/// account (MySQL `SET PASSWORD`, `SET DEFAULT ROLE`), or its value holds a
/// write marker (`SET @x = (SELECT .. FOR UPDATE)`).
fn set(toks: &[Tok<'_>]) -> StatementKind {
    let account = toks.get(1).is_some_and(|t| t.is("PASSWORD"))
        || (toks.get(1).is_some_and(|t| t.is("DEFAULT"))
            && toks.get(2).is_some_and(|t| t.is("ROLE")));
    if account || toks.iter().any(|t| t.names_any(SET_WRITE_WORDS)) || has_write_marker(toks) {
        StatementKind::Write
    } else {
        StatementKind::Read
    }
}

/// `BEGIN`, `START TRANSACTION`, `COMMIT`, `ROLLBACK [TO]`, `SAVEPOINT`,
/// `RELEASE [SAVEPOINT]`, Postgres `END` / `ABORT`. A read when built only from
/// [`TRANSACTION_WORDS`] plus a savepoint name; opening a `READ WRITE`
/// transaction is a write (it lifts the read-only session); anything else
/// (MariaDB `BEGIN NOT ATOMIC ..`, `COMMIT PREPARED 'x'`) is unknown.
fn transaction(toks: &[Tok<'_>]) -> StatementKind {
    if toks.iter().any(|t| t.is("WRITE")) {
        return StatementKind::Write;
    }
    let last = toks.len() - 1;
    let plain = toks.iter().enumerate().skip(1).all(|(i, t)| {
        let savepoint_name = i == last
            && matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent)
            && toks[i - 1].is_any(&["SAVEPOINT", "RELEASE", "TO"]);
        t.is_any(TRANSACTION_WORDS) || t.is_punct(",") || savepoint_name
    });
    if plain {
        StatementKind::Read
    } else {
        StatementKind::Unknown
    }
}

/// Index of the first token outside parentheses that is one of `keywords`.
fn find_top_level(toks: &[Tok<'_>], keywords: &[&str]) -> Option<usize> {
    let mut depth = 0usize;
    toks.iter().position(|t| {
        if t.is_punct("(") {
            depth += 1;
        } else if t.is_punct(")") {
            depth = depth.saturating_sub(1);
        }
        depth == 0 && t.is_any(keywords)
    })
}

/// Index of the first token at or after `i` that is none of `keywords`.
fn skip(toks: &[Tok<'_>], mut i: usize, keywords: &[&str]) -> usize {
    while toks.get(i).is_some_and(|t| t.is_any(keywords)) {
        i += 1;
    }
    i
}

/// Whether the statement has its own `WHERE`: outside parentheses (a subquery's
/// `WHERE` filters the subquery, not the rows changed) and not inside a MySQL
/// executable comment.
fn has_where(toks: &[Tok<'_>]) -> bool {
    let mut depth = 0usize;
    toks.iter().any(|t| {
        if t.is_punct("(") {
            depth += 1;
        } else if t.is_punct(")") {
            depth = depth.saturating_sub(1);
        }
        depth == 0 && !t.hidden && t.is("WHERE")
    })
}

/// The bodies of the common table expressions in `toks` (a `WITH` clause up to
/// its main statement): the tokens inside each top-level `AS (..)` /
/// `AS [NOT] MATERIALIZED (..)`. Column lists `x(a, b)` are not bodies.
fn cte_bodies<'t, 'a>(toks: &'t [Tok<'a>]) -> Vec<&'t [Tok<'a>]> {
    let mut bodies = Vec::new();
    let mut depth = 0usize;
    let mut open = None;
    for (i, t) in toks.iter().enumerate() {
        if t.is_punct("(") {
            if depth == 0 && i > 0 && toks[i - 1].is_any(&["AS", "MATERIALIZED"]) {
                open = Some(i);
            }
            depth += 1;
        } else if t.is_punct(")") {
            depth = depth.saturating_sub(1);
            if depth == 0
                && let Some(start) = open.take()
                && i > start + 1
            {
                bodies.push(&toks[start + 1..i]);
            }
        }
    }
    bodies
}

/// Object kinds of more than one word after `DROP`.
const MULTI_WORD_KINDS: &[&[&str]] = &[
    &["MATERIALIZED", "VIEW"],
    &["TEMPORARY", "TABLE"],
    &["FOREIGN", "TABLE"],
    &["FOREIGN", "DATA", "WRAPPER"],
    &["EVENT", "TRIGGER"],
    &["USER", "MAPPING"],
    &["ACCESS", "METHOD"],
    &["OPERATOR", "CLASS"],
    &["OPERATOR", "FAMILY"],
    &["OWNED", "BY"],
    &["TEXT", "SEARCH", "CONFIGURATION"],
    &["TEXT", "SEARCH", "DICTIONARY"],
    &["TEXT", "SEARCH", "PARSER"],
    &["TEXT", "SEARCH", "TEMPLATE"],
];

/// The possibly qualified object name starting at `toks[i]`, parts unquoted
/// and joined with `.`, and the index of the token after it.
fn qualified_name(toks: &[Tok<'_>], mut i: usize, flavor: SqlFlavor) -> Option<(String, usize)> {
    let mut parts = Vec::new();
    while let Some(t) = toks.get(i) {
        if is_unicode_ident(toks, i, flavor) {
            // Kept as written (`U&"t\0061"`): the classifier does not decode.
            parts.push(format!("{}&{}", t.text, toks[i + 2].text));
            i += 3;
            if toks.get(i).is_some_and(|t| t.is("UESCAPE"))
                && toks
                    .get(i + 1)
                    .is_some_and(|t| t.kind == TokenKind::StringLit)
            {
                i += 2;
            }
        } else {
            match t.kind {
                // MySQL identifiers may start with a digit (`1abc` lexes as a number).
                TokenKind::Word | TokenKind::Number => parts.push(t.text.to_owned()),
                TokenKind::QuotedIdent => parts.push(unquote(t.text)),
                _ => break,
            }
            i += 1;
        }
        if !toks.get(i).is_some_and(|t| t.is_punct(".")) {
            break;
        }
        i += 1;
    }
    (!parts.is_empty()).then(|| (parts.join("."), i))
}

/// Strips the quotes of a quoted identifier and collapses doubled quotes:
/// `` `a``b` `` gives ``a`b``, `"a""b"` gives `a"b`.
fn unquote(quoted: &str) -> String {
    let Some(q) = quoted.chars().next() else {
        return String::new();
    };
    let inner = &quoted[q.len_utf8()..];
    let inner = inner.strip_suffix(q).unwrap_or(inner);
    inner.replace(&format!("{q}{q}"), &q.to_string())
}

#[cfg(test)]
mod tests {
    use super::DangerReason::*;
    use super::StatementKind::*;
    use super::*;
    use SqlFlavor::{MySql, Postgres};

    fn drop_table(name: &str) -> StatementKind {
        Dangerous(DropTable { name: name.into() })
    }

    fn check(cases: &[(&str, SqlFlavor, StatementKind)]) {
        let mut failures = Vec::new();
        for (sql, flavor, expected) in cases {
            let got = classify(sql, *flavor);
            if &got != expected {
                failures.push(format!(
                    "{flavor:?} {sql:?}: expected {expected:?}, got {got:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    /// Runs every case under both flavors.
    fn check_both(cases: &[(&str, StatementKind)]) {
        let both: Vec<_> = cases
            .iter()
            .flat_map(|(sql, k)| [(*sql, MySql, k.clone()), (*sql, Postgres, k.clone())])
            .collect();
        check(&both);
    }

    /// Scripts whose extra statements a Unicode-minded lexer would hide in
    /// an identifier, a dollar quote or a comment are never reads.
    #[test]
    fn hidden_statements_are_not_reads() {
        check(&[
            ("SELECT 1 -- x\r; DROP TABLE t", Postgres, drop_table("t")),
            // MySQL's comment really runs to the end of the line.
            ("SELECT 1 -- x\r; DROP TABLE t", MySql, Read),
            (
                "SELECT 1 --\u{A0}; DELETE FROM t",
                MySql,
                Dangerous(DeleteWithoutWhere { table: "t".into() }),
            ),
            ("SELECT 1 --\u{A0}; DELETE FROM t", Postgres, Read),
        ]);
        check_both(&[
            (
                "SELECT 1 AS €$a$; DROP TABLE t; SELECT 1 AS €$a$",
                drop_table("t"),
            ),
            (
                "SELECT 1 AS \u{A0}$a$; DROP TABLE t; SELECT 1 AS \u{A0}$a$",
                drop_table("t"),
            ),
            ("\u{FEFF}SELECT 1", Read),
        ]);
        // PG 12–14 read `1a$b$` as `1` + identifier `a$b$`: no dollar quote.
        check(&[
            (
                "SELECT 1a$b$; DROP TABLE t; SELECT 1a$b$",
                Postgres,
                drop_table("t"),
            ),
            (
                "SELECT 1€$a$; DROP TABLE t; SELECT 1€$a$",
                Postgres,
                drop_table("t"),
            ),
            (
                "SELECT 1.x$a$; DROP TABLE t; SELECT 1.x$a$",
                Postgres,
                drop_table("t"),
            ),
            (
                "SELECT 1_000$a$; DROP TABLE t; SELECT 1_000$a$",
                Postgres,
                drop_table("t"),
            ),
            (
                "SELECT 1_$a$; DROP TABLE t; SELECT 1_$a$",
                Postgres,
                drop_table("t"),
            ),
            (
                "SELECT 1.5_0$a$; DROP TABLE t; SELECT 1.5_0$a$",
                Postgres,
                drop_table("t"),
            ),
            (
                "SELECT 1e5_$a$; DROP TABLE t; SELECT 1e5_$a$",
                Postgres,
                drop_table("t"),
            ),
        ]);
    }

    #[test]
    fn reads() {
        check_both(&[
            ("SELECT 1", Read),
            ("select * from t where a = 'x'", Read),
            ("WITH x AS (SELECT 1) SELECT * FROM x", Read),
            (
                "with recursive r(n) as (select 1 union all select n+1 from r where n < 3) select * from r",
                Read,
            ),
            ("SHOW TABLES", Read),
            ("EXPLAIN SELECT 1", Read),
            ("EXPLAIN DELETE FROM t", Read),
            ("DESCRIBE t", Read),
            ("(SELECT 1) UNION (SELECT 2)", Read),
            ("VALUES (1), (2)", Read),
            ("TABLE t", Read),
            ("SELECT 'DELETE FROM t', \"delete\" FROM t", Read),
            ("SELECT 1 -- ; DROP TABLE t", Read),
            ("/* DROP TABLE t */ SELECT 1", Read),
        ]);
        check(&[
            ("USE shop", MySql, Read),
            ("DESC t", MySql, Read),
            ("SELECT `update` FROM t", MySql, Read),
            (
                "SELECT INSERT('abc', 1, 1, 'x'), REPLACE(a, 'x', 'y') FROM t",
                MySql,
                Read,
            ),
            ("SELECT $$DELETE FROM t$$", Postgres, Read),
            ("EXPLAIN (FORMAT JSON) SELECT 1", Postgres, Read),
        ]);
    }

    #[test]
    fn writes() {
        check_both(&[
            ("INSERT INTO t VALUES (1)", Write),
            ("UPDATE t SET a=1 WHERE id=1", Write),
            ("DELETE FROM t WHERE id=1", Write),
            ("SELECT * FROM t WHERE id = 1 FOR UPDATE", Write),
            ("SELECT * FROM t FOR SHARE", Write),
            ("CALL p()", Write),
            ("SET SESSION TRANSACTION READ WRITE", Write),
            ("WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x", Write),
            (
                "WITH x AS (SELECT 1) UPDATE t SET a = 1 WHERE id IN (SELECT * FROM x)",
                Write,
            ),
        ]);
        check(&[
            ("SELECT a INTO @x FROM t", MySql, Write),
            ("SELECT * FROM t INTO OUTFILE '/tmp/x'", MySql, Write),
            ("SELECT * FROM t LOCK IN SHARE MODE", MySql, Write),
            ("REPLACE INTO t VALUES (1)", MySql, Write),
            ("LOAD DATA INFILE 'x' INTO TABLE t", MySql, Write),
            ("DO SLEEP(1)", MySql, Write),
            ("SELECT * INTO newtab FROM t", Postgres, Write),
            (
                "WITH d AS (DELETE FROM t WHERE x RETURNING *) SELECT * FROM d",
                Postgres,
                Write,
            ),
            ("SET default_transaction_read_only = off", Postgres, Write),
            ("COPY t FROM STDIN", Postgres, Write),
            (
                "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN DELETE",
                Postgres,
                Write,
            ),
            ("DO $$ BEGIN DELETE FROM t; END $$", Postgres, Write),
            ("EXPLAIN ANALYZE INSERT INTO t VALUES (1)", Postgres, Write),
            (
                "EXPLAIN (ANALYZE, BUFFERS) UPDATE t SET a = 1 WHERE id = 1",
                Postgres,
                Write,
            ),
        ]);
    }

    #[test]
    fn ddl() {
        check_both(&[
            ("CREATE TABLE t (id int)", Ddl),
            ("ALTER TABLE t ADD COLUMN b int", Ddl),
            ("CREATE INDEX i ON t (a)", Ddl),
            ("create or replace view v as select 1", Ddl),
            ("GRANT SELECT ON t TO bob", Ddl),
        ]);
        check(&[
            ("RENAME TABLE a TO b", MySql, Ddl),
            ("COMMENT ON TABLE t IS 'x'", Postgres, Ddl),
        ]);
    }

    #[test]
    fn dangerous() {
        let delete_all = |t: &str| Dangerous(DeleteWithoutWhere { table: t.into() });
        let update_all = |t: &str| Dangerous(UpdateWithoutWhere { table: t.into() });
        let truncate = |t: &str| Dangerous(Truncate { name: t.into() });
        check_both(&[
            (
                "DROP DATABASE shop",
                Dangerous(DropDatabase {
                    name: "shop".into(),
                }),
            ),
            (
                "drop database if exists shop",
                Dangerous(DropDatabase {
                    name: "shop".into(),
                }),
            ),
            ("DROP TABLE orders", drop_table("orders")),
            ("DROP TABLE shop.orders", drop_table("shop.orders")),
            ("TRUNCATE t", truncate("t")),
            ("TRUNCATE TABLE t", truncate("t")),
            ("DELETE FROM t", delete_all("t")),
            ("UPDATE t SET a=1", update_all("t")),
            ("/* x */ DELETE FROM t -- where id=1", delete_all("t")),
            ("DELETE FROM t /* WHERE id = 1 */", delete_all("t")),
            ("UPDATE t SET a = 'where'", update_all("t")),
            (
                "DROP VIEW v",
                Dangerous(DropOther {
                    kind: "view".into(),
                    name: "v".into(),
                }),
            ),
            (
                "drop index if exists idx",
                Dangerous(DropOther {
                    kind: "index".into(),
                    name: "idx".into(),
                }),
            ),
            ("SELECT 1; DROP TABLE t", drop_table("t")),
            ("WITH x AS (SELECT 1) DELETE FROM t", delete_all("t")),
            (
                "UPDATE users SET role_id = (SELECT id FROM roles WHERE name='admin')",
                update_all("users"),
            ),
            (
                "DELETE FROM t WHERE id IN (SELECT id FROM u WHERE x = 1)",
                Write,
            ),
            (
                "UPDATE t SET a = (SELECT max(b) FROM u WHERE u.k = t.k) WHERE t.id = 1",
                Write,
            ),
            (
                "WITH x AS (SELECT * FROM a WHERE id = 1) DELETE FROM t",
                delete_all("t"),
            ),
        ]);
        check(&[
            ("drop table if exists `order`", MySql, drop_table("order")),
            ("DROP TABLE `we``ird`", MySql, drop_table("we`ird")),
            ("DROP TEMPORARY TABLE tmp", MySql, drop_table("tmp")),
            ("DROP TABLE 1abc", MySql, drop_table("1abc")),
            (
                "DROP SCHEMA shop",
                MySql,
                Dangerous(DropDatabase {
                    name: "shop".into(),
                }),
            ),
            (
                "DELETE LOW_PRIORITY QUICK IGNORE FROM t",
                MySql,
                delete_all("t"),
            ),
            (
                "UPDATE LOW_PRIORITY IGNORE t SET a = 1",
                MySql,
                update_all("t"),
            ),
            (
                "DROP TABLE \"Shop\".\"Order\"",
                Postgres,
                drop_table("Shop.Order"),
            ),
            ("DROP TABLE \"a\"\"b\"", Postgres, drop_table("a\"b")),
            ("DELETE FROM ONLY t", Postgres, delete_all("t")),
            ("TRUNCATE ONLY t", Postgres, truncate("t")),
            (
                "DROP MATERIALIZED VIEW mv",
                Postgres,
                Dangerous(DropOther {
                    kind: "materialized view".into(),
                    name: "mv".into(),
                }),
            ),
            (
                "DROP SCHEMA s CASCADE",
                Postgres,
                Dangerous(DropOther {
                    kind: "schema".into(),
                    name: "s".into(),
                }),
            ),
            ("EXPLAIN ANALYZE DELETE FROM t", Postgres, delete_all("t")),
            (
                "WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x",
                Postgres,
                delete_all("t"),
            ),
            (
                "WITH x (a) AS MATERIALIZED (UPDATE t SET a = 1 RETURNING a) SELECT a FROM x",
                Postgres,
                update_all("t"),
            ),
            (
                "WITH x AS (DELETE FROM t WHERE id = 1 RETURNING *) SELECT * FROM x",
                Postgres,
                Write,
            ),
            (
                "WITH y AS (SELECT 1), x AS NOT MATERIALIZED (DELETE FROM t RETURNING *) INSERT INTO z SELECT * FROM x",
                Postgres,
                delete_all("t"),
            ),
            (
                "WITH x (a, b) AS (SELECT 1, 2) SELECT * FROM x",
                Postgres,
                Read,
            ),
        ]);
    }

    #[test]
    fn set_names_is_read() {
        check(&[
            ("SET NAMES utf8mb4", MySql, Read),
            ("SET CHARACTER SET utf8", MySql, Read),
            ("SET @x = 1", MySql, Read),
            ("SET SESSION sql_mode = ''", MySql, Read),
            ("SET @@session.sql_mode = ''", MySql, Read),
            (
                "SET TRANSACTION ISOLATION LEVEL READ COMMITTED",
                MySql,
                Read,
            ),
            ("SET SESSION TRANSACTION READ ONLY", MySql, Read),
            // A locking subquery in the value still counts.
            ("SET @x = (SELECT a FROM t FOR UPDATE)", MySql, Write),
        ]);
    }

    #[test]
    fn set_search_path_is_read() {
        check(&[
            ("SET search_path TO shop, public", Postgres, Read),
            ("SET statement_timeout = 0", Postgres, Read),
            ("SET LOCAL work_mem = '64MB'", Postgres, Read),
            ("SET ROLE app", Postgres, Read),
            (
                "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
                Postgres,
                Read,
            ),
        ]);
    }

    #[test]
    fn set_global_is_write() {
        check(&[
            ("SET GLOBAL max_connections = 10", MySql, Write),
            ("set global read_only = 0", MySql, Write),
            ("SET PERSIST max_connections = 10", MySql, Write),
            ("SET PERSIST_ONLY max_connections = 10", MySql, Write),
            ("SET @@global.max_connections = 10", MySql, Write),
            ("SET @@GLOBAL.max_connections = 10", MySql, Write),
            ("SET @@persist.max_connections = 10", MySql, Write),
            ("SET SESSION sql_mode = '', GLOBAL x = 1", MySql, Write),
            // Lifting the read-only access mode.
            ("SET SESSION TRANSACTION READ WRITE", MySql, Write),
            ("SET GLOBAL TRANSACTION READ WRITE", MySql, Write),
            ("SET TRANSACTION READ WRITE", MySql, Write),
            ("SET transaction_read_only = 0", MySql, Write),
            ("SET SESSION tx_read_only = OFF", MySql, Write),
            ("SET @@session.transaction_read_only = 0", MySql, Write),
            ("SET default_transaction_read_only = off", Postgres, Write),
            (
                "SET default_transaction_read_only TO DEFAULT",
                Postgres,
                Write,
            ),
            (
                "SET SESSION default_transaction_read_only = off",
                Postgres,
                Write,
            ),
            ("SET transaction_read_only = off", Postgres, Write),
            (
                "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
                Postgres,
                Write,
            ),
            // Account changes are stored server-side.
            ("SET PASSWORD = 'x'", MySql, Write),
            ("SET PASSWORD FOR bob = 'x'", MySql, Write),
            ("SET DEFAULT ROLE r TO bob", MySql, Write),
        ]);
    }

    #[test]
    fn begin_commit_rollback_are_read() {
        check_both(&[
            ("BEGIN", Read),
            ("begin work", Read),
            ("START TRANSACTION", Read),
            ("START TRANSACTION READ ONLY", Read),
            ("COMMIT", Read),
            ("COMMIT WORK", Read),
            ("ROLLBACK", Read),
            ("ROLLBACK TO SAVEPOINT sp", Read),
            ("ROLLBACK WORK TO sp", Read),
            ("SAVEPOINT sp", Read),
            ("RELEASE SAVEPOINT sp", Read),
            // Opening a read-write transaction lifts the read-only session.
            ("START TRANSACTION READ WRITE", Write),
            ("BEGIN READ WRITE", Write),
        ]);
        check(&[
            ("START TRANSACTION WITH CONSISTENT SNAPSHOT", MySql, Read),
            ("COMMIT AND NO CHAIN NO RELEASE", MySql, Read),
            ("ROLLBACK AND CHAIN", MySql, Read),
            (
                "BEGIN ISOLATION LEVEL SERIALIZABLE, READ ONLY, DEFERRABLE",
                Postgres,
                Read,
            ),
            ("RELEASE sp", Postgres, Read),
            ("END", Postgres, Read),
            ("ABORT", Postgres, Read),
            // Not plain transaction control.
            ("COMMIT PREPARED 'gid'", Postgres, Unknown),
            ("START REPLICA", MySql, Unknown),
            (
                "DELIMITER $$\nBEGIN NOT ATOMIC DELETE FROM t; END$$",
                MySql,
                Unknown,
            ),
        ]);
    }

    #[test]
    fn lists_report_every_name() {
        check_both(&[
            ("DROP TABLE a, b", drop_table("a, b")),
            (
                "DROP TABLE IF EXISTS shop.a, b CASCADE",
                drop_table("shop.a, b"),
            ),
            (
                "TRUNCATE a, b",
                Dangerous(Truncate {
                    name: "a, b".into(),
                }),
            ),
            (
                "TRUNCATE TABLE a, b",
                Dangerous(Truncate {
                    name: "a, b".into(),
                }),
            ),
        ]);
        check(&[("DROP TABLE `a`, `b`", MySql, drop_table("a, b"))]);
    }

    #[test]
    fn pg_drop_schema_is_drop_other_schema() {
        check(&[(
            "DROP SCHEMA IF EXISTS shop CASCADE",
            Postgres,
            Dangerous(DropOther {
                kind: "schema".into(),
                name: "shop".into(),
            }),
        )]);
    }

    #[test]
    fn names_are_never_empty() {
        check(&[
            // Raw remainder when no identifier can be read.
            (
                "DROP USER 'bob'@'%'",
                MySql,
                Dangerous(DropOther {
                    kind: "user".into(),
                    name: "'bob'@'%'".into(),
                }),
            ),
            ("DROP TABLE \"x\"", MySql, drop_table("\"x\"")),
            // Offsets hold inside executable comments and later statements.
            (
                "/*!DROP USER 'b'@'%' */",
                MySql,
                Dangerous(DropOther {
                    kind: "user".into(),
                    name: "'b'@'%'".into(),
                }),
            ),
            (
                "SELECT 1; DROP USER 'b'@'%' ;",
                MySql,
                Dangerous(DropOther {
                    kind: "user".into(),
                    name: "'b'@'%'".into(),
                }),
            ),
            // Nothing left at all: the kind keyword.
            ("DROP TABLE", MySql, drop_table("TABLE")),
            ("DROP TABLE IF EXISTS", Postgres, drop_table("TABLE")),
            (
                "DROP DATABASE",
                MySql,
                Dangerous(DropDatabase {
                    name: "DATABASE".into(),
                }),
            ),
            (
                "TRUNCATE",
                Postgres,
                Dangerous(Truncate {
                    name: "TABLE".into(),
                }),
            ),
            (
                "DELETE FROM",
                Postgres,
                Dangerous(DeleteWithoutWhere {
                    table: "TABLE".into(),
                }),
            ),
            (
                "DROP",
                Postgres,
                Dangerous(DropOther {
                    kind: String::new(),
                    name: "DROP".into(),
                }),
            ),
        ]);
    }

    #[test]
    fn quoted_explain_analyze_option_runs_the_statement() {
        check(&[
            (
                "EXPLAIN (\"analyze\") DELETE FROM t",
                Postgres,
                Dangerous(DeleteWithoutWhere { table: "t".into() }),
            ),
            (
                "EXPLAIN (\"analyze\" true) UPDATE t SET a = 1",
                Postgres,
                Dangerous(UpdateWithoutWhere { table: "t".into() }),
            ),
            (
                "EXPLAIN (\"analyse\", BUFFERS) INSERT INTO t VALUES (1)",
                Postgres,
                Write,
            ),
            ("EXPLAIN (\"verbose\") DELETE FROM t", Postgres, Read),
        ]);
    }

    #[test]
    fn quoted_read_only_variables_in_set_are_write() {
        check(&[
            (
                "SET \"default_transaction_read_only\" = off",
                Postgres,
                Write,
            ),
            (
                "SET LOCAL \"transaction_read_only\" TO off",
                Postgres,
                Write,
            ),
            ("SET SESSION `transaction_read_only` = 0", MySql, Write),
            ("SET @@session.`transaction_read_only` = 0", MySql, Write),
            ("SET `GLOBAL` max_connections = 1", MySql, Write),
            // ANSI_QUOTES makes "x" an identifier.
            ("SET SESSION \"transaction_read_only\" = 0", MySql, Write),
            // A quoted ordinary name stays a session setting.
            ("SET \"search_path\" TO public", Postgres, Read),
            ("SET @x = 'global'", MySql, Read),
        ]);
    }

    #[test]
    fn every_typed_name_drop_in_a_script_is_named() {
        check(&[
            (
                "DROP TABLE tmp_x; DROP DATABASE shop",
                MySql,
                Dangerous(DropDatabase {
                    name: "tmp_x, shop".into(),
                }),
            ),
            (
                "DROP DATABASE shop; DROP TABLE tmp_x",
                Postgres,
                Dangerous(DropDatabase {
                    name: "shop, tmp_x".into(),
                }),
            ),
            (
                "DROP TABLE tmp_x; DROP SCHEMA s",
                Postgres,
                Dangerous(DropOther {
                    kind: "schema".into(),
                    name: "tmp_x, s".into(),
                }),
            ),
            (
                "DROP SCHEMA s; DROP DATABASE d; DROP TABLE t",
                Postgres,
                Dangerous(DropDatabase {
                    name: "s, d, t".into(),
                }),
            ),
            ("DROP TABLE a; DROP TABLE a, b", MySql, drop_table("a, b")),
            // Dangers without a typed name do not join the list.
            (
                "DELETE FROM u; DROP TABLE t; DROP VIEW v",
                MySql,
                drop_table("t"),
            ),
        ]);
    }

    #[test]
    fn set_config_disables_the_backstop_and_is_write() {
        check(&[
            (
                "SELECT set_config('default_transaction_read_only', 'off', false)",
                Postgres,
                Write,
            ),
            (
                "SELECT pg_catalog.set_config('x', 'y', true)",
                Postgres,
                Write,
            ),
            ("SELECT \"set_config\"('x', 'y', true)", Postgres, Write),
            ("SELECT current_setting('search_path')", Postgres, Read),
        ]);
    }

    #[test]
    fn functions_running_sql_text_are_write() {
        check(&[
            (
                "SELECT query_to_xml('SELECT 1', true, false, '')",
                Postgres,
                Write,
            ),
            (
                "SELECT query_to_xml_and_xmlschema('SELECT 1', true, false, '')",
                Postgres,
                Write,
            ),
            (
                "SELECT query_to_xmlschema('SELECT 1', true, false, '')",
                Postgres,
                Write,
            ),
            (
                "SELECT cursor_to_xml('c', 1, true, false, '')",
                Postgres,
                Write,
            ),
            (
                "SELECT * FROM dblink('db', 'SELECT 1') AS t(a int)",
                Postgres,
                Write,
            ),
            (
                "SELECT dblink_exec('db', 'UPDATE t SET a = 1')",
                Postgres,
                Write,
            ),
            ("SELECT \"dblink_exec\"('db', 'x')", Postgres, Write),
            (
                "SELECT dblink_send_query('db', 'DELETE FROM t')",
                Postgres,
                Write,
            ),
            ("SELECT dblink_open('db', 'c', 'SELECT 1')", Postgres, Write),
            (
                "SELECT * FROM ts_stat('SELECT v FROM docs')",
                Postgres,
                Write,
            ),
            (
                "SELECT ts_rewrite('a & b'::tsquery, 'SELECT t, s FROM aliases')",
                Postgres,
                Write,
            ),
        ]);
    }

    /// Postgres decodes `U&"..."` identifiers server-side; the classifier does
    /// not, so a statement holding one is never a read.
    #[test]
    fn pg_unicode_escape_identifiers_are_never_read() {
        check(&[
            (
                "EXPLAIN (U&\"\\0061nalyze\") DELETE FROM t",
                Postgres,
                Unknown,
            ),
            (
                "EXPLAIN (U&\"!0061nalyze\" UESCAPE '!') DELETE FROM t",
                Postgres,
                Unknown,
            ),
            (
                "SET U&\"default\\005Ftransaction_read_only\" = off",
                Postgres,
                Unknown,
            ),
            (
                "SELECT U&\"\\0073et_config\"('default_transaction_read_only','off',false)",
                Postgres,
                Unknown,
            ),
            ("select u&\"d\\0061ta\" from t", Postgres, Unknown),
            // The conservative cost: a harmless read is unknown too.
            ("SELECT U&\"d\\0061ta\" FROM t", Postgres, Unknown),
            // Stronger kinds stay as they are; the name is kept as written.
            (
                "DELETE FROM U&\"t\\0061\"",
                Postgres,
                Dangerous(DeleteWithoutWhere {
                    table: "U&\"t\\0061\"".into(),
                }),
            ),
            (
                "DROP TABLE s.U&\"t\" UESCAPE '!', b",
                Postgres,
                Dangerous(DropTable {
                    name: "s.U&\"t\", b".into(),
                }),
            ),
            ("INSERT INTO U&\"t\" VALUES (1)", Postgres, Write),
            // Not a Unicode-escape identifier: spaces, or a plain `&` operator.
            ("SELECT u & \"x\" FROM t", Postgres, Read),
            ("SELECT a & b FROM t", Postgres, Read),
            ("SELECT U&'d\\0061ta'", Postgres, Read),
        ]);
    }

    #[test]
    fn use_may_change_the_database_on_mysql_only() {
        for sql in [
            "USE shop",
            "use `my db`;",
            "/*!40000 USE shop */",
            "SELECT 1; USE shop",
        ] {
            assert!(
                may_change_database(sql, MySql, LexerMode::for_flavor(MySql)),
                "{sql}"
            );
        }
        for sql in [
            "SELECT 'USE x'",
            "SELECT use_count FROM t",
            "-- USE x\nSELECT 1",
        ] {
            assert!(
                !may_change_database(sql, MySql, LexerMode::for_flavor(MySql)),
                "{sql}"
            );
        }
        assert!(!may_change_database(
            "USE shop",
            Postgres,
            LexerMode::for_flavor(Postgres)
        ));
    }

    #[test]
    fn unknown_is_write() {
        check_both(&[
            ("FOO BAR", Unknown),
            ("VACUUM", Unknown),
            ("'x'", Unknown),
            ("((", Unknown),
            ("WITH x AS (SELECT 1)", Unknown),
            // ANALYZE runs the explained statement; an unrecognised one is unknown.
            ("EXPLAIN ANALYZE FOO", Unknown),
        ]);
        assert!(classify("FOO BAR", MySql).is_write());
        assert!(classify("VACUUM", Postgres).is_write());
        assert!(!Read.is_write());
        assert!(Write.is_write());
        assert!(Ddl.is_write());
        assert!(drop_table("t").is_write());
    }

    #[test]
    fn comment_only_statement_is_read() {
        check_both(&[("", Read), ("-- nothing\n/* here */", Read)]);
    }

    #[test]
    fn mysql_executable_comments_are_statement_content() {
        check(&[
            // The hidden keyword decides.
            ("/*!40101 SET GLOBAL x = 1 */", MySql, Write),
            // A read hidden in an executable comment is still lifted to unknown.
            ("/*!40101 SET NAMES utf8 */", MySql, Unknown),
            (
                "/*!50003 CREATE*/ /*!50017 DEFINER=`a`@`b`*/ /*!50003 TRIGGER x */",
                MySql,
                Ddl,
            ),
            ("/*!DROP TABLE t */", MySql, drop_table("t")),
            ("/*M!100100 DROP TABLE t */", MySql, drop_table("t")),
            ("SELECT * FROM t /*!FOR UPDATE */", MySql, Write),
            // A version-gated WHERE may not run: it does not count.
            (
                "DELETE FROM t /*!99999 WHERE id = 1 */",
                MySql,
                Dangerous(DeleteWithoutWhere { table: "t".into() }),
            ),
            // Never Read: the server may run what the comment hides.
            ("SELECT /*!STRAIGHT_JOIN*/ a FROM t", MySql, Unknown),
        ]);
    }

    #[test]
    fn delimiter_terminators_split_statements() {
        check(&[(
            "DELIMITER $$\nSELECT 1$$\nDROP TABLE t$$",
            MySql,
            drop_table("t"),
        )]);
    }

    #[test]
    fn serializes_tagged() {
        let json = serde_json::to_value(drop_table("order")).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"t": "dangerous", "v": {"t": "drop_table", "v": {"name": "order"}}})
        );
        assert_eq!(
            serde_json::to_value(Read).unwrap(),
            serde_json::json!({"t": "read"})
        );
    }
}
