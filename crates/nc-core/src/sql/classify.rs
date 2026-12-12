//! Statement classifier: what a statement does to the database.
//!
//! [`classify`] feeds the production safety gate ([`crate::safety`]), so every
//! rule leans towards "write": anything it does not recognise is
//! [`StatementKind::Unknown`], which [`StatementKind::is_write`] treats as a
//! write. Keywords are read from the [`lexer`](super::lexer) tokens, so text in
//! strings, quoted identifiers and comments never counts.
//!
//! Rules, by leading keyword (leading `(` skipped, case-insensitive):
//!
//! - `SELECT`, `VALUES`, `TABLE`: [`StatementKind::Read`] unless a write marker
//!   appears anywhere in the statement (then [`StatementKind::Write`]): `INTO`
//!   (`SELECT .. INTO @x`, `INTO OUTFILE`, Postgres `SELECT INTO newtab`),
//!   `UPDATE`, `DELETE`, `MERGE`, `INSERT`/`REPLACE` not followed by `(` (with
//!   `(` they are MySQL string functions), and the locking clauses `FOR ..
//!   UPDATE`, `FOR SHARE`, `FOR KEY SHARE`, `LOCK IN SHARE MODE`.
//! - `WITH`: the main statement is the first `SELECT`/`VALUES`/`TABLE`/
//!   `INSERT`/`REPLACE`/`UPDATE`/`DELETE`/`MERGE` outside parentheses. A main
//!   query is judged as above over the whole statement, so a data-modifying
//!   CTE makes it a write; a main `UPDATE`/`DELETE` is judged like a plain one.
//! - `SHOW`, `USE`: read.
//! - `EXPLAIN`, `DESCRIBE`, `DESC`: read, unless `ANALYZE`/`ANALYSE` appears
//!   before the explained statement: then the statement really runs and is
//!   classified on its own (`EXPLAIN ANALYZE DELETE FROM t` is dangerous).
//! - `INSERT`, `REPLACE`, `MERGE`, `CALL`, `DO`, `COPY`, `LOAD`, `SET`, `RESET`,
//!   `LOCK`, `HANDLER`: write. Every `SET` counts: `SET SESSION TRANSACTION READ
//!   WRITE` or `SET default_transaction_read_only = off` would lift the
//!   server-side read-only guard.
//! - `UPDATE` / `DELETE`: write, or dangerous when the statement has no `WHERE`
//!   keyword token. Any `WHERE` counts, even one inside a subquery, so `UPDATE
//!   t SET a = (SELECT b FROM u WHERE ..)` is only a write. A `WHERE` inside a
//!   MySQL executable comment does not count (it may be version-gated off).
//! - `TRUNCATE`, `DROP`: always dangerous. MySQL `DROP SCHEMA` is `DROP
//!   DATABASE`; `DROP TEMPORARY TABLE` is a table drop; other objects are
//!   [`DangerReason::DropOther`]. Only the first name of a list is reported.
//! - `CREATE`, `ALTER`, `RENAME`, `COMMENT`, `GRANT`, `REVOKE`: DDL.
//! - Anything else (`VACUUM`, `BEGIN`, `PREPARE`, a lone literal, ..): unknown.
//!
//! Names in [`DangerReason`] are identifier text without quotes or escapes,
//! qualifiers kept: `` `order` `` gives `order`, `"Shop"."Order"` gives
//! `Shop.Order`.
//!
//! A script holding several statements gets the most severe kind among them.
//! A statement with nothing but comments and whitespace is a read (the server
//! runs nothing). MySQL `/*! .. */` and `/*M! .. */` comments are executed by
//! the server, so their content (version number stripped) is classified as
//! part of the statement, and a statement holding one is never a read: it is
//! at least unknown.
//!
//! Known limit: side effects of functions called from a query
//! (`SELECT nextval('s')`, a stored function that writes) are not seen; the
//! server-side read-only session covers those on read-only connections.

use super::SqlFlavor;
use super::lexer::{TokenKind, tokenize};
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
    DropDatabase { name: String },
    DropTable { name: String },
    DropOther { kind: String, name: String },
    Truncate { name: String },
    DeleteWithoutWhere { table: String },
    UpdateWithoutWhere { table: String },
}

/// Classifies `stmt` (normally one statement; see the module docs for
/// scripts). Never fails: what it cannot recognise is
/// [`StatementKind::Unknown`].
pub fn classify(stmt: &str, flavor: SqlFlavor) -> StatementKind {
    let mut toks = Vec::new();
    let executable_comment = collect(stmt, flavor, false, &mut toks);
    let kind = toks
        .split(|t| t.kind == TokenKind::Terminator)
        .filter(|s| !s.is_empty())
        .map(|s| classify_one(s, flavor))
        .fold(StatementKind::Read, |worst, k| {
            if severity(&k) > severity(&worst) {
                k
            } else {
                worst
            }
        });
    if executable_comment && kind == StatementKind::Read {
        StatementKind::Unknown
    } else {
        kind
    }
}

/// A token that carries meaning: not whitespace, a comment or a directive.
#[derive(Debug, Clone, Copy)]
struct Tok<'a> {
    kind: TokenKind,
    text: &'a str,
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
}

/// Pushes the meaningful tokens of `src` onto `out`, splicing in the content of
/// MySQL executable comments. Returns whether there was such a comment.
fn collect<'a>(src: &'a str, flavor: SqlFlavor, hidden: bool, out: &mut Vec<Tok<'a>>) -> bool {
    let mut executable_comment = false;
    for t in tokenize(src, flavor) {
        match t.kind {
            TokenKind::Whitespace | TokenKind::Comment | TokenKind::DelimiterDirective => {}
            TokenKind::ExecutableComment => {
                executable_comment = true;
                collect(executable_body(t.text(src)), flavor, true, out);
            }
            kind => out.push(Tok {
                kind,
                text: t.text(src),
                hidden,
            }),
        }
    }
    executable_comment
}

/// `/*!50003 body */` or `/*M!100100 body */` gives ` body `. The closing `*/`
/// is missing when the comment runs to the end of the input.
fn executable_body(comment: &str) -> &str {
    let body = comment.strip_prefix("/*").unwrap_or(comment);
    let body = body.strip_prefix('M').unwrap_or(body);
    let body = body.strip_prefix('!').unwrap_or(body);
    let body = body.trim_start_matches(|c: char| c.is_ascii_digit());
    body.strip_suffix("*/").unwrap_or(body)
}

/// Orders kinds for scripts: the most severe statement decides. Drops that
/// need the name typed on Prod outrank the other dangers.
fn severity(kind: &StatementKind) -> u8 {
    match kind {
        StatementKind::Read => 0,
        StatementKind::Write => 1,
        StatementKind::Unknown => 2,
        StatementKind::Ddl => 3,
        StatementKind::Dangerous(
            DangerReason::DropDatabase { .. } | DangerReason::DropTable { .. },
        ) => 5,
        StatementKind::Dangerous(_) => 4,
    }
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

/// One statement's tokens: non-empty, no terminator.
fn classify_one(toks: &[Tok<'_>], flavor: SqlFlavor) -> StatementKind {
    let start = toks
        .iter()
        .position(|t| !t.is_punct("("))
        .unwrap_or(toks.len());
    let rest = &toks[start..];
    let Some(first) = rest.first().filter(|t| t.kind == TokenKind::Word) else {
        return StatementKind::Unknown;
    };
    match first.text.to_ascii_uppercase().as_str() {
        "SELECT" | "VALUES" | "TABLE" => query(rest),
        "WITH" => with(rest, flavor),
        "SHOW" | "USE" => StatementKind::Read,
        "EXPLAIN" | "DESCRIBE" | "DESC" => explain(&rest[1..], flavor),
        "INSERT" | "REPLACE" | "MERGE" | "CALL" | "DO" | "COPY" | "LOAD" | "SET" | "RESET"
        | "LOCK" | "HANDLER" => StatementKind::Write,
        "UPDATE" => update(rest),
        "DELETE" => delete(rest),
        "TRUNCATE" => truncate(rest),
        "DROP" => drop(rest, flavor),
        "CREATE" | "ALTER" | "RENAME" | "COMMENT" | "GRANT" | "REVOKE" => StatementKind::Ddl,
        _ => StatementKind::Unknown,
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
    })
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

fn with(toks: &[Tok<'_>], flavor: SqlFlavor) -> StatementKind {
    let Some(main) = find_top_level(&toks[1..], WITH_MAIN).map(|i| i + 1) else {
        return StatementKind::Unknown;
    };
    if toks[main].is_any(&["SELECT", "VALUES", "TABLE"]) {
        query(toks)
    } else {
        classify_one(&toks[main..], flavor)
    }
}

fn explain(after: &[Tok<'_>], flavor: SqlFlavor) -> StatementKind {
    let explained = find_top_level(after, EXPLAINED);
    let options = &after[..explained.unwrap_or(after.len())];
    if !options.iter().any(|t| t.is_any(&["ANALYZE", "ANALYSE"])) {
        // Plain EXPLAIN / DESCRIBE only plans or describes.
        return StatementKind::Read;
    }
    match explained {
        Some(i) => classify_one(&after[i..], flavor),
        None => StatementKind::Unknown,
    }
}

/// Index of the first token at or after `i` that is none of `keywords`.
fn skip(toks: &[Tok<'_>], mut i: usize, keywords: &[&str]) -> usize {
    while toks.get(i).is_some_and(|t| t.is_any(keywords)) {
        i += 1;
    }
    i
}

fn has_where(toks: &[Tok<'_>]) -> bool {
    toks.iter().any(|t| !t.hidden && t.is("WHERE"))
}

fn update(toks: &[Tok<'_>]) -> StatementKind {
    if has_where(toks) {
        return StatementKind::Write;
    }
    let i = skip(toks, 1, &["LOW_PRIORITY", "IGNORE", "ONLY"]);
    StatementKind::Dangerous(DangerReason::UpdateWithoutWhere {
        table: name_at(toks, i),
    })
}

fn delete(toks: &[Tok<'_>]) -> StatementKind {
    if has_where(toks) {
        return StatementKind::Write;
    }
    let i = skip(
        toks,
        1,
        &["LOW_PRIORITY", "QUICK", "IGNORE", "FROM", "ONLY"],
    );
    StatementKind::Dangerous(DangerReason::DeleteWithoutWhere {
        table: name_at(toks, i),
    })
}

fn truncate(toks: &[Tok<'_>]) -> StatementKind {
    let i = skip(toks, 1, &["TABLE", "ONLY"]);
    StatementKind::Dangerous(DangerReason::Truncate {
        name: name_at(toks, i),
    })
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

fn drop(toks: &[Tok<'_>], flavor: SqlFlavor) -> StatementKind {
    let after = &toks[1..];
    let single_word = usize::from(after.first().is_some_and(|t| t.kind == TokenKind::Word));
    let kind_len = MULTI_WORD_KINDS
        .iter()
        .find(|words| words.len() <= after.len() && words.iter().zip(after).all(|(w, t)| t.is(w)))
        .map_or(single_word, |words| words.len());
    let kind = after[..kind_len]
        .iter()
        .map(|t| t.text.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(" ");
    let name = name_at(
        toks,
        skip(toks, 1 + kind_len, &["IF", "EXISTS", "CONCURRENTLY"]),
    );
    let reason = match kind.as_str() {
        "DATABASE" => DangerReason::DropDatabase { name },
        "SCHEMA" if flavor == SqlFlavor::MySql => DangerReason::DropDatabase { name },
        "TABLE" | "TEMPORARY TABLE" => DangerReason::DropTable { name },
        _ => DangerReason::DropOther { kind, name },
    };
    StatementKind::Dangerous(reason)
}

/// The possibly qualified object name starting at `toks[i]`, parts unquoted
/// and joined with `.`. Empty when there is none (invalid SQL).
fn name_at(toks: &[Tok<'_>], mut i: usize) -> String {
    let mut parts = Vec::new();
    while let Some(t) = toks.get(i) {
        match t.kind {
            // MySQL identifiers may start with a digit (`1abc` lexes as a number).
            TokenKind::Word | TokenKind::Number => parts.push(t.text.to_owned()),
            TokenKind::QuotedIdent => parts.push(unquote(t.text)),
            _ => break,
        }
        if !toks.get(i + 1).is_some_and(|t| t.is_punct(".")) {
            break;
        }
        i += 2;
    }
    parts.join(".")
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
                    kind: "VIEW".into(),
                    name: "v".into(),
                }),
            ),
            (
                "drop index if exists idx",
                Dangerous(DropOther {
                    kind: "INDEX".into(),
                    name: "idx".into(),
                }),
            ),
            ("SELECT 1; DROP TABLE t", drop_table("t")),
            ("WITH x AS (SELECT 1) DELETE FROM t", delete_all("t")),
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
                    kind: "MATERIALIZED VIEW".into(),
                    name: "mv".into(),
                }),
            ),
            (
                "DROP SCHEMA s CASCADE",
                Postgres,
                Dangerous(DropOther {
                    kind: "SCHEMA".into(),
                    name: "s".into(),
                }),
            ),
            ("EXPLAIN ANALYZE DELETE FROM t", Postgres, delete_all("t")),
        ]);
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
            ("/*!40101 SET NAMES utf8 */", MySql, Write),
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
