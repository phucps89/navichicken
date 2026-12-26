//! DDL statements rendered from a [`crate::model::SchemaDiff`], with the
//! protection labels of design §4 (level B): every statement carries an
//! [`Impact`], a separate `data_loss` flag and an explanation key.

use crate::driver::ServerInfo;
use crate::error::{NcError, NcResult, codes};
use crate::schema::{ObjectKind, ObjectRef, TableRef};
use crate::sql::{LexerMode, SqlFlavor};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::RangeInclusive;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum SqlProduct {
    MySql,
    MariaDb,
    Postgres,
}

/// The server a statement is rendered for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ServerVersion {
    pub product: SqlProduct,
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

/// MySQL-protocol servers older than 5.5.5 could not report a major version
/// of 10, so MariaDB prefixes its real version with this.
const MARIADB_VERSION_PREFIX: &str = "5.5.5-";

impl ServerVersion {
    /// Reads a driver's [`ServerInfo`] (MySQL `8.0.36-log`, MariaDB
    /// `5.5.5-10.11.6-MariaDB-..`, Postgres `16.4 (Debian ..)`): the leading
    /// `major[.minor[.patch]]`, missing parts being 0. A product other than
    /// MySQL, MariaDB or PostgreSQL, or a version that does not start with a
    /// number, gives `db.server_error` with `params.reason = "version"`.
    pub fn parse(info: &ServerInfo) -> NcResult<ServerVersion> {
        let unreadable = || {
            NcError::new(codes::DB_SERVER_ERROR)
                .with_param("reason", "version")
                .with_detail(format!(
                    "unrecognized server version: {} {}",
                    info.product, info.version
                ))
        };
        let maria = info.version.to_ascii_lowercase().contains("mariadb");
        let product = match info.product.as_str() {
            "MariaDB" => SqlProduct::MariaDb,
            "MySQL" if maria => SqlProduct::MariaDb,
            "MySQL" => SqlProduct::MySql,
            "PostgreSQL" => SqlProduct::Postgres,
            _ => return Err(unreadable()),
        };
        let text = match product {
            SqlProduct::MariaDb => info
                .version
                .strip_prefix(MARIADB_VERSION_PREFIX)
                .unwrap_or(&info.version),
            _ => &info.version,
        };
        let mut parts = [0u16; 3];
        let mut rest = text;
        for (i, part) in parts.iter_mut().enumerate() {
            if i > 0 {
                match rest.strip_prefix('.') {
                    Some(r) if r.starts_with(|c: char| c.is_ascii_digit()) => rest = r,
                    _ => break,
                }
            }
            let digits = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if digits == 0 {
                return Err(unreadable());
            }
            *part = rest[..digits].parse().map_err(|_| unreadable())?;
            rest = &rest[digits..];
        }
        let [major, minor, patch] = parts;
        Ok(ServerVersion {
            product,
            major,
            minor,
            patch,
        })
    }

    /// Whether this version is `major.minor.patch` or later.
    pub fn at_least(&self, major: u16, minor: u16, patch: u16) -> bool {
        (self.major, self.minor, self.patch) >= (major, minor, patch)
    }
}

/// What running a statement does to the table while it runs, from the
/// weakest to the strongest (the order `Ord` uses).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Impact {
    /// Metadata only.
    Instant,
    /// Rebuilt online; reads and writes go on.
    InPlace,
    /// The table is copied or rewritten.
    Rewrite,
    /// Writes (or all access) wait while it runs.
    Locking,
}

/// One statement of a preview, with its labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct DdlStatement {
    pub sql: String,
    pub impact: Impact,
    /// Data may be lost (drop, narrowing type change): confirmed in every
    /// environment.
    pub data_loss: bool,
    /// A constant of [`explain`], translated as `ddl.explain.<key>`.
    pub explain_key: String,
    /// Parameters of the explanation text.
    pub params: BTreeMap<String, String>,
    /// Runs inside the apply transaction (Postgres); `false` for statements
    /// that cannot (`CREATE INDEX CONCURRENTLY`, `VALIDATE CONSTRAINT`).
    pub transactional: bool,
    /// Refused unless the user picked [`LockMode::AllowLocking`].
    pub requires_lock: bool,
    /// Best-effort SQL the executor runs when this statement fails (e.g. drop
    /// the invalid index a failed Postgres concurrent build leaves).
    pub cleanup_on_failure: Option<String>,
    /// Its lock blocks neither reads nor writes, but it may wait long for
    /// it (Postgres `CREATE` / `DROP INDEX CONCURRENTLY` and `VALIDATE
    /// CONSTRAINT` wait for every older transaction in the database): the
    /// executor runs it with `lock_timeout = 0`, bounded by the query
    /// timeout only.
    #[serde(default)]
    pub no_lock_timeout: bool,
    /// The changes this statement carries out, as indices into the rendered
    /// `SchemaDiff::changes`: one, or every member of a MySQL change group.
    /// A change may give several statements, and a Postgres one may have
    /// statements both in and after the transaction. Set by the renderer so
    /// that the apply engine maps the statements that ran back to changes.
    /// A change no statement names is a no-op (a Postgres `AlterColumn` that
    /// changes nothing it renders) and counts as applied. Empty for a
    /// statement not rendered from a diff.
    #[serde(default)]
    pub changes: Vec<u32>,
}

impl DdlStatement {
    /// A transactional statement without data loss, lock opt-in or cleanup.
    pub fn new(sql: impl Into<String>, impact: Impact, explain_key: &str) -> Self {
        Self {
            sql: sql.into(),
            impact,
            data_loss: false,
            explain_key: explain_key.to_owned(),
            params: BTreeMap::new(),
            transactional: true,
            requires_lock: false,
            cleanup_on_failure: None,
            no_lock_timeout: false,
            changes: Vec::new(),
        }
    }

    #[must_use]
    pub fn data_loss(mut self) -> Self {
        self.data_loss = true;
        self
    }

    #[must_use]
    pub fn non_transactional(mut self) -> Self {
        self.transactional = false;
        self
    }

    #[must_use]
    pub fn requires_lock(mut self) -> Self {
        self.requires_lock = true;
        self
    }

    #[must_use]
    pub fn param(mut self, k: &str, v: impl ToString) -> Self {
        self.params.insert(k.to_owned(), v.to_string());
        self
    }

    #[must_use]
    pub fn no_lock_timeout(mut self) -> Self {
        self.no_lock_timeout = true;
        self
    }

    #[must_use]
    pub fn cleanup(mut self, sql: impl Into<String>) -> Self {
        self.cleanup_on_failure = Some(sql.into());
        self
    }
}

/// Whether statements that lock the table may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
    /// Online forms only; statements with `requires_lock` are refused.
    #[default]
    Safe,
    /// The user picked "Run with lock".
    AllowLocking,
}

/// How to render and run one apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct DdlOptions {
    pub server: ServerVersion,
    pub lock_mode: LockMode,
    /// How long a statement waits for a table lock; in [`LOCK_TIMEOUT_RANGE`].
    pub lock_timeout_secs: u32,
    /// The connection's query timeout (Postgres `statement_timeout`); `None`
    /// when it has none.
    pub statement_timeout_secs: Option<u32>,
}

/// The default of the `ddl.lock_timeout_secs` setting.
pub const DEFAULT_LOCK_TIMEOUT_SECS: u32 = 5;
/// The values `ddl.lock_timeout_secs` accepts.
pub const LOCK_TIMEOUT_RANGE: RangeInclusive<u32> = 1..=600;

/// Why a DDL statement failed, as far as the apply flow cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum DdlFailure {
    /// MySQL refused the `ALGORITHM` / `LOCK` clause.
    AlgorithmUnsupported,
    /// The lock wait timed out (the table is busy).
    LockTimeout,
    Other,
}

/// A character set with an optional collation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct CharsetChoice {
    pub charset: String,
    pub collation: Option<String>,
}

/// What the designer offers on a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct DesignCapabilities {
    /// Column order can change (MySQL `FIRST` / `AFTER`).
    pub reorder_columns: bool,
    /// `CHECK` constraints are enforced (MySQL 8.0.16+, MariaDB, Postgres).
    pub checks: bool,
    /// Engine, charset and `AUTO_INCREMENT` options (MySQL, MariaDB).
    pub mysql_table_options: bool,
    /// Tablespace option (Postgres).
    pub tablespace: bool,
}

impl DesignCapabilities {
    pub fn for_server(v: &ServerVersion) -> Self {
        let mysql_like = matches!(v.product, SqlProduct::MySql | SqlProduct::MariaDb);
        Self {
            reorder_columns: mysql_like,
            checks: match v.product {
                SqlProduct::MySql => v.at_least(8, 0, 16),
                SqlProduct::MariaDb | SqlProduct::Postgres => true,
            },
            mysql_table_options: mysql_like,
            tablespace: v.product == SqlProduct::Postgres,
        }
    }
}

/// A database, schema or object operation outside the table designer
/// (rendered by `SqlDialect::render_object_op`). The option values
/// (charset, collation, owner, encoding, locale, template) come from the UI:
/// the app checks them against [`DatabaseOptions::check`] before rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ObjectOp {
    /// MySQL takes `charset` / `collation`; Postgres `owner`, `encoding`,
    /// `locale` (`LC_COLLATE` and `LC_CTYPE`) and `template`.
    CreateDatabase {
        name: String,
        charset: Option<String>,
        collation: Option<String>,
        owner: Option<String>,
        encoding: Option<String>,
        locale: Option<String>,
        template: Option<String>,
    },
    /// MySQL only: the default charset of tables created later.
    AlterDatabase {
        name: String,
        charset: String,
        collation: Option<String>,
    },
    DropDatabase {
        name: String,
    },
    /// Postgres only.
    CreateSchema {
        database: String,
        name: String,
    },
    /// Postgres only; `cascade` drops everything in it.
    DropSchema {
        database: String,
        name: String,
        cascade: bool,
    },
    /// A table, view, procedure, function or trigger (a Postgres trigger
    /// names its table in `parent`).
    DropObject {
        object: ObjectRef,
    },
    RenameTable {
        table: TableRef,
        new_name: String,
    },
}

/// What the `CREATE ..` header of a view, routine or trigger definition
/// names (`SqlDialect::object_header`): the object an editor's text
/// creates or replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectHeader {
    /// `View`, `Procedure`, `Function` or `Trigger`.
    pub kind: ObjectKind,
    /// The schema (MySQL: database) the name is qualified with; a trigger
    /// without one takes its table's.
    pub schema: Option<String>,
    /// Unquoted, as the server stores it (Postgres folds an unquoted name
    /// to lower case).
    pub name: String,
    /// Postgres routines: the normalized identity types
    /// (`pg_signature_types`). `None` otherwise.
    pub signature: Option<Vec<String>>,
    /// MySQL: the `DEFINER` clause's user as written (`` `root`@`%` ``,
    /// `CURRENT_USER`).
    pub definer: Option<String>,
    pub or_replace: bool,
    /// Byte range of the possibly qualified name in the statement.
    pub name_span: (usize, usize),
    /// A trigger's table (unqualified; its schema is in `schema`).
    pub table: Option<String>,
    /// Byte range of a trigger's possibly qualified table name.
    pub table_span: Option<(usize, usize)>,
}

impl ObjectHeader {
    /// Checks that the header names `original`, whose schema (MySQL:
    /// database) is `original_schema`: the same kind
    /// (`ddl.object_kind_mismatch`), name, schema when the header has one,
    /// and table for a trigger (`ddl.object_renamed`). An unqualified name
    /// passes: the plans write the original's qualified name over it.
    /// `name_ignores_case`: the name compares ignoring ASCII case (MySQL
    /// routines).
    pub fn check_identity(
        &self,
        original: &ObjectRef,
        original_schema: Option<&str>,
        name_ignores_case: bool,
    ) -> NcResult<()> {
        let kind = |k: ObjectKind| format!("{k:?}").to_lowercase();
        if self.kind != original.kind {
            return Err(NcError::new(codes::DDL_OBJECT_KIND_MISMATCH)
                .with_param("expected", kind(original.kind))
                .with_param("found", kind(self.kind)));
        }
        let renamed = |expected: String, found: String| {
            Err(NcError::new(codes::DDL_OBJECT_RENAMED)
                .with_param("expected", expected)
                .with_param("found", found))
        };
        let same_name = if name_ignores_case {
            self.name.eq_ignore_ascii_case(&original.name)
        } else {
            self.name == original.name
        };
        if !same_name {
            return renamed(original.name.clone(), self.name.clone());
        }
        if let (Some(found), Some(expected)) = (&self.schema, original_schema)
            && found != expected
        {
            return renamed(
                format!("{expected}.{}", original.name),
                format!("{found}.{}", self.name),
            );
        }
        if let (ObjectKind::Trigger, Some(found), Some(expected)) =
            (self.kind, &self.table, &original.parent)
            && found != expected
        {
            return renamed(
                format!("{} ON {expected}", original.name),
                format!("{} ON {found}", self.name),
            );
        }
        Ok(())
    }
}

/// `stmt` with ` OR REPLACE` after its first token (`CREATE`, as
/// `SqlDialect::object_header` read it); comments before it are kept.
pub fn insert_or_replace(stmt: &str, flavor: SqlFlavor) -> String {
    use crate::sql::lexer::{TokenKind, tokenize};
    let at = tokenize(stmt, flavor)
        .find(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
        .map_or(0, |t| t.end);
    format!("{} OR REPLACE{}", &stmt[..at], &stmt[at..])
}

/// The text of an object editor tab: a new object (`original = None`, the
/// "New…" menu) or a change to the existing `original`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ObjectEdit {
    pub original: Option<ObjectRef>,
    pub kind: ObjectKind,
    pub database: String,
    pub schema: Option<String>,
    pub text: String,
    /// [`object_fingerprint`] of the original's `object_ddl` text when the
    /// tab opened it: the apply refuses when the server's text changed
    /// since. `None` skips the check (drafts saved before it existed).
    #[serde(default)]
    pub original_fingerprint: Option<String>,
}

/// One step of an [`ObjectPlan`], in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectStep {
    /// A statement to run; `recreates` when it drops or recreates the
    /// object (privileges granted on it may be lost).
    Run {
        statement: DdlStatement,
        recreates: bool,
    },
    /// Stop before anything runs unless the connection's user may create
    /// objects with this `DEFINER` (`SchemaIntrospector::definer_allowed`).
    RequireDefiner { definer: String },
    /// A trial copy of the new definition under the temporary name
    /// `object`: `create` then `drop` run before the real object is
    /// touched, and a failing `create` stops the apply.
    Probe {
        create: String,
        drop: String,
        object: String,
    },
}

/// How an [`ObjectEdit`] is applied (`SqlDialect::plan_object_apply`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectPlan {
    pub steps: Vec<ObjectStep>,
    /// Some step drops and recreates the object.
    pub recreates: bool,
    /// The object the edit leaves in place: the one its `CREATE` (for a
    /// Postgres new trigger, the `CREATE TRIGGER` after its functions)
    /// names, in the schema it lands in; in edit mode the original with
    /// the header's name (and, for a changed overload, its new
    /// signature). A "new" tab switches to editing this object.
    pub identity: ObjectRef,
}

impl ObjectPlan {
    /// `recreates` set from the steps.
    pub fn new(steps: Vec<ObjectStep>, identity: ObjectRef) -> Self {
        let recreates = steps.iter().any(|s| {
            matches!(
                s,
                ObjectStep::Run {
                    recreates: true,
                    ..
                }
            )
        });
        Self {
            steps,
            recreates,
            identity,
        }
    }
}

/// Refuses (`ddl.object_body_unbalanced`) a plan with a `Run` or `Probe`
/// statement that [`crate::sql::split_object_statements_checked`], in the
/// lexer `mode` the text was split with, does not read as exactly one
/// statement with balanced blocks: with multi-statements on, the server
/// would run the rest as part of it, unseen by the gate. Pieces the user
/// cut with `DELIMITER` lines get the same check.
pub fn check_plan_statements(
    plan: &ObjectPlan,
    flavor: SqlFlavor,
    mode: LexerMode,
) -> NcResult<()> {
    let one = |sql: &str| {
        let c = crate::sql::split_object_statements_checked(sql, flavor, mode);
        c.spans.len() == 1 && c.balanced
    };
    let all_one = plan.steps.iter().all(|step| match step {
        ObjectStep::Run { statement, .. } => one(&statement.sql),
        ObjectStep::Probe { create, drop, .. } => one(create) && one(drop),
        ObjectStep::RequireDefiner { .. } => true,
    });
    if all_one {
        Ok(())
    } else {
        Err(NcError::new(codes::DDL_OBJECT_BODY_UNBALANCED))
    }
}

/// Refuses (`ddl.object_body_unbalanced`) object text with a statement
/// after its `CREATE` (read as `header`) that is not one of: `GRANT`,
/// `REVOKE`, `ALTER` of the same object (MySQL: a view, procedure or
/// function; Postgres also a trigger, `ON` its table), and on Postgres
/// `COMMENT ON`. A body the splitter cut always leaves such a statement
/// (its `END ..` or `UNTIL ..` tail, or the statements between), so no cut
/// is applied, whatever caused it.
///
/// "The same object" is the header's name in the schema (MySQL: database)
/// the `CREATE` lands in: the header's, else `default_schema`, where an
/// unqualified name resolves (in edit mode the original's). MySQL routine
/// names compare ignoring ASCII case, as the server does. An `ALTER` that
/// renames or moves the object (`RENAME`, `SET SCHEMA`) is refused: it
/// would get round `ddl.object_renamed`. MySQL view options (`ALGORITHM`,
/// `DEFINER`, `SQL SECURITY`) may come before `VIEW`, and Postgres `ALTER
/// VIEW IF EXISTS` is read.
pub fn check_trailing_statements(
    header: &ObjectHeader,
    default_schema: Option<&str>,
    rest: &[String],
    flavor: SqlFlavor,
    mode: LexerMode,
) -> NcResult<()> {
    use crate::sql::lexer::{TokenKind, tokenize_with};
    let pg = flavor == SqlFlavor::Postgres;
    let schema = header.schema.as_deref().or(default_schema);
    let ignore_case = !pg && matches!(header.kind, ObjectKind::Procedure | ObjectKind::Function);
    let same = |a: &str, b: &str| {
        if ignore_case {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let allowed = |stmt: &str| {
        let tokens: Vec<_> = tokenize_with(stmt, flavor, mode)
            .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
            .collect();
        let is = |i: usize, w: &str| {
            tokens
                .get(i)
                .is_some_and(|t| t.kind == TokenKind::Word && t.text(stmt).eq_ignore_ascii_case(w))
        };
        // A name part as the server stores it.
        let ident = |i: usize| {
            let t = tokens.get(i)?;
            let text = t.text(stmt);
            match t.kind {
                // `U&".."` (a Unicode-escaped name) is not read.
                TokenKind::Word if tokens.get(i + 1).is_some_and(|n| n.text(stmt) == "&") => None,
                TokenKind::Word if pg => Some(text.to_ascii_lowercase()),
                TokenKind::Word => Some(text.to_owned()),
                TokenKind::QuotedIdent => unquote_ident(text, text.chars().next()?),
                _ => None,
            }
        };
        // `[schema.]name` at `i` naming `name` in `schema`: the index after.
        let names = |i: usize, name: &str| {
            let dot = tokens.get(i + 1).is_some_and(|t| t.text(stmt) == ".");
            let (qualifier, found, next) = if dot {
                (Some(ident(i)?), ident(i + 2)?, i + 3)
            } else {
                (None, ident(i)?, i + 1)
            };
            (same(&found, name) && qualifier.as_deref().or(default_schema) == schema)
                .then_some(next)
        };
        if is(0, "grant") || is(0, "revoke") {
            return true;
        }
        if is(0, "comment") {
            return pg && is(1, "on");
        }
        if !is(0, "alter") {
            return false;
        }
        let kind_word = match header.kind {
            ObjectKind::View => "view",
            ObjectKind::Procedure => "procedure",
            ObjectKind::Function => "function",
            ObjectKind::Trigger if pg => "trigger",
            _ => return false,
        };
        // MySQL `ALTER [ALGORITHM = ..] [DEFINER = ..] [SQL SECURITY ..] VIEW`.
        let view_options =
            !pg && kind_word == "view" && ["algorithm", "definer", "sql"].iter().any(|w| is(1, w));
        let Some(at) = (1..tokens.len())
            .find(|&i| is(i, kind_word))
            .filter(|&i| i == 1 || view_options)
        else {
            return false;
        };
        let at = if pg && is(at + 1, "if") && is(at + 2, "exists") {
            at + 3
        } else {
            at + 1
        };
        let same_object = match header.kind {
            // A trigger's name is never qualified; its table carries the schema.
            ObjectKind::Trigger => {
                ident(at).as_deref() == Some(header.name.as_str())
                    && is(at + 1, "on")
                    && header
                        .table
                        .as_deref()
                        .is_some_and(|table| names(at + 2, table).is_some())
            }
            _ => names(at, &header.name).is_some(),
        };
        let renames =
            (0..tokens.len()).any(|i| is(i, "rename") || (is(i, "set") && is(i + 1, "schema")));
        same_object && !renames
    };
    if rest.iter().all(|s| allowed(s)) {
        Ok(())
    } else {
        Err(NcError::new(codes::DDL_OBJECT_BODY_UNBALANCED))
    }
}

/// The content of a terminated quoted identifier `q..q` (`` `a``b` ``,
/// `"a""b"`), `qq` read as `q`; `None` for anything else.
pub fn unquote_ident(text: &str, q: char) -> Option<String> {
    let mut chars = text.strip_prefix(q)?.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c != q {
            out.push(c);
        } else if chars.clone().next() == Some(q) {
            chars.next();
            out.push(q);
        } else {
            return chars.next().is_none().then_some(out);
        }
    }
    None
}

/// `stmt` with each `(span, text)` written over its byte range; the spans
/// must not overlap.
pub fn splice(stmt: &str, mut edits: Vec<((usize, usize), String)>) -> String {
    edits.sort_by_key(|((start, _), _)| std::cmp::Reverse(*start));
    let mut out = stmt.to_owned();
    for ((start, end), text) in edits {
        out.replace_range(start..end, &text);
    }
    out
}

/// The fingerprint of an object's definition: the hex SHA-256 of its
/// `object_ddl` text ([`ObjectEdit::original_fingerprint`]).
pub fn object_fingerprint(ddl: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(ddl.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The probe name suffix of an edit: the first 8 hex characters of the
/// SHA-256 of its `text`. Deterministic, so preview, confirmation and
/// apply carry the same probe SQL.
pub fn probe_suffix(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A character set and its collations (MySQL).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct CharsetInfo {
    pub name: String,
    pub default_collation: String,
    pub collations: Vec<String>,
}

/// What the server offers for a new database: the only values
/// [`ObjectOp::CreateDatabase`] and [`ObjectOp::AlterDatabase`] may use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DatabaseOptions {
    MySql {
        charsets: Vec<CharsetInfo>,
        default_charset: String,
        default_collation: String,
    },
    Postgres {
        roles: Vec<String>,
        current_user: String,
        encodings: Vec<String>,
        templates: Vec<String>,
        /// `LC_COLLATE` / `LC_CTYPE` values.
        locales: Vec<String>,
    },
}

impl DatabaseOptions {
    /// Refuses a value of `op` that the server does not offer, compared
    /// exactly: `ddl.option_not_offered {option, value}`. A MySQL collation
    /// must belong to the charset given (to any charset without one); an
    /// option of the other engine (a MySQL owner) is never offered. Other
    /// operations carry no option and pass, and so does a Postgres
    /// `AlterDatabase` (the renderer refuses it).
    pub fn check(&self, op: &ObjectOp) -> NcResult<()> {
        match (self, op) {
            (
                Self::MySql { charsets, .. },
                ObjectOp::CreateDatabase {
                    charset,
                    collation,
                    owner,
                    encoding,
                    locale,
                    template,
                    ..
                },
            ) => {
                let others = [
                    ("owner", owner),
                    ("encoding", encoding),
                    ("locale", locale),
                    ("template", template),
                ];
                for (option, value) in others {
                    if let Some(v) = value {
                        return Err(not_offered(option, v));
                    }
                }
                mysql_charset(charsets, charset.as_deref(), collation.as_deref())
            }
            (
                Self::MySql { charsets, .. },
                ObjectOp::AlterDatabase {
                    charset, collation, ..
                },
            ) => mysql_charset(charsets, Some(charset), collation.as_deref()),
            (
                Self::Postgres {
                    roles,
                    encodings,
                    templates,
                    locales,
                    ..
                },
                ObjectOp::CreateDatabase {
                    charset,
                    collation,
                    owner,
                    encoding,
                    locale,
                    template,
                    ..
                },
            ) => {
                let checks = [
                    ("charset", charset, &[][..]),
                    ("collation", collation, &[]),
                    ("owner", owner, roles.as_slice()),
                    ("encoding", encoding, encodings),
                    ("locale", locale, locales),
                    ("template", template, templates),
                ];
                for (option, value, offered) in checks {
                    if let Some(v) = value
                        && !offered.contains(v)
                    {
                        return Err(not_offered(option, v));
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

fn not_offered(option: &str, value: &str) -> NcError {
    NcError::new(codes::DDL_OPTION_NOT_OFFERED)
        .with_param("option", option)
        .with_param("value", value)
}

/// `charset` must be offered, and `collation` must belong to it (to any
/// charset when `charset` is `None`).
fn mysql_charset(
    charsets: &[CharsetInfo],
    charset: Option<&str>,
    collation: Option<&str>,
) -> NcResult<()> {
    let set = match charset {
        Some(c) => Some(
            charsets
                .iter()
                .find(|s| s.name == c)
                .ok_or_else(|| not_offered("charset", c))?,
        ),
        None => None,
    };
    if let Some(c) = collation {
        let sets: Vec<&CharsetInfo> = match set {
            Some(set) => vec![set],
            None => charsets.iter().collect(),
        };
        if !sets.iter().any(|s| s.collations.iter().any(|x| x == c)) {
            return Err(not_offered("collation", c));
        }
    }
    Ok(())
}

/// Counts shown above a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ChangeSummary {
    pub statements: u32,
    pub rewrite: u32,
    pub locking: u32,
    pub data_loss: u32,
    pub requires_lock: u32,
}

impl ChangeSummary {
    pub fn of(s: &[DdlStatement]) -> Self {
        let count = |f: fn(&DdlStatement) -> bool| s.iter().filter(|x| f(x)).count() as u32;
        Self {
            statements: s.len() as u32,
            rewrite: count(|x| x.impact == Impact::Rewrite),
            locking: count(|x| x.impact == Impact::Locking),
            data_loss: count(|x| x.data_loss),
            requires_lock: count(|x| x.requires_lock),
        }
    }
}

/// Explanation keys: one constant per kind of statement, translated as
/// `ddl.explain.<value>` in both UI languages
/// (`src-tauri/tests/explain_keys_translated.rs`). Added by the tasks that
/// render each kind.
pub mod explain {
    pub const MYSQL_CREATE_TABLE: &str = "mysql_create_table";
    pub const MYSQL_DROP_TABLE: &str = "mysql_drop_table";
    /// `params.from`, `params.table` (the new name). Views, triggers and
    /// routines name tables by text, so the text says they may break.
    pub const MYSQL_RENAME_TABLE: &str = "mysql_rename_table";
    /// `params.column`, as for every `mysql_*_column_*` and `mysql_column_*` key.
    pub const MYSQL_ADD_COLUMN_INSTANT: &str = "mysql_add_column_instant";
    pub const MYSQL_ADD_COLUMN_REWRITE: &str = "mysql_add_column_rewrite";
    /// An `AUTO_INCREMENT` or stored generated column, or an expression default.
    pub const MYSQL_ADD_COLUMN_LOCKING: &str = "mysql_add_column_locking";
    pub const MYSQL_DROP_COLUMN_INSTANT: &str = "mysql_drop_column_instant";
    pub const MYSQL_DROP_COLUMN_REWRITE: &str = "mysql_drop_column_rewrite";
    /// `params.from`, `params.column` (the new name).
    pub const MYSQL_RENAME_COLUMN: &str = "mysql_rename_column";
    /// A stored generated column on 5.7.
    pub const MYSQL_RENAME_COLUMN_LOCKING: &str = "mysql_rename_column_locking";
    pub const MYSQL_COLUMN_DEFAULT: &str = "mysql_column_default";
    /// `ENUM` / `SET` labels appended.
    pub const MYSQL_COLUMN_LABELS: &str = "mysql_column_labels";
    /// The comment, or a longer `VARCHAR` with the same length prefix.
    pub const MYSQL_COLUMN_METADATA: &str = "mysql_column_metadata";
    pub const MYSQL_COLUMN_NOT_NULL: &str = "mysql_column_not_null";
    pub const MYSQL_COLUMN_NULLABLE: &str = "mysql_column_nullable";
    pub const MYSQL_COLUMN_POSITION: &str = "mysql_column_position";
    /// `params.from`, `params.to`: the types.
    pub const MYSQL_COLUMN_TYPE: &str = "mysql_column_type";
    pub const MYSQL_COLUMN_AUTO_INCREMENT: &str = "mysql_column_auto_increment";
    /// Charset, collation or generated expression.
    pub const MYSQL_COLUMN_DEFINITION: &str = "mysql_column_definition";
    /// `params.charset`.
    pub const MYSQL_DEFAULT_CHARSET: &str = "mysql_default_charset";
    pub const MYSQL_TABLE_COMMENT: &str = "mysql_table_comment";
    /// `params.value`.
    pub const MYSQL_TABLE_AUTO_INCREMENT: &str = "mysql_table_auto_increment";
    /// `params.engine`.
    pub const MYSQL_ENGINE: &str = "mysql_engine";
    // The table keeps a change from running online that others run so:
    // it is not InnoDB,
    pub const MYSQL_OTHER_ENGINE: &str = "mysql_other_engine";
    // has a full-text index,
    pub const MYSQL_FULLTEXT_TABLE: &str = "mysql_fulltext_table";
    // a spatial index,
    pub const MYSQL_SPATIAL_TABLE: &str = "mysql_spatial_table";
    // a virtual column or an index on an expression,
    pub const MYSQL_VIRTUAL_COLUMN_TABLE: &str = "mysql_virtual_column_table";
    // is partitioned,
    pub const MYSQL_PARTITIONED_TABLE: &str = "mysql_partitioned_table";
    // or is not known.
    pub const MYSQL_UNKNOWN_TABLE: &str = "mysql_unknown_table";
    /// `params.charset`, `params.columns` (empty).
    pub const MYSQL_CONVERT_CHARSET: &str = "mysql_convert_charset";
    /// `params.charset`, `params.columns`: those with their own collation.
    pub const MYSQL_CONVERT_CHARSET_COLUMNS: &str = "mysql_convert_charset_columns";
    /// `params.index`, as for every `mysql_*_index*` key.
    pub const MYSQL_ADD_INDEX: &str = "mysql_add_index";
    /// A full-text or spatial index, or one with an expression part.
    pub const MYSQL_ADD_INDEX_LOCKING: &str = "mysql_add_index_locking";
    pub const MYSQL_DROP_INDEX: &str = "mysql_drop_index";
    /// `params.from`, `params.index` (the new name).
    pub const MYSQL_RENAME_INDEX: &str = "mysql_rename_index";
    /// `params.columns`, comma-separated.
    pub const MYSQL_ADD_PRIMARY_KEY: &str = "mysql_add_primary_key";
    /// `params.columns`: those of the new key.
    pub const MYSQL_REPLACE_PRIMARY_KEY: &str = "mysql_replace_primary_key";
    pub const MYSQL_DROP_PRIMARY_KEY: &str = "mysql_drop_primary_key";
    /// `params.foreign_key`, `params.table` (the referenced one): a table
    /// that may have rows.
    pub const MYSQL_ADD_FOREIGN_KEY: &str = "mysql_add_foreign_key";
    /// The same params, on an empty table.
    pub const MYSQL_ADD_FOREIGN_KEY_EMPTY: &str = "mysql_add_foreign_key_empty";
    /// `params.foreign_key`.
    pub const MYSQL_DROP_FOREIGN_KEY: &str = "mysql_drop_foreign_key";
    /// `params.check`, as for `mysql_drop_check`.
    pub const MYSQL_ADD_CHECK: &str = "mysql_add_check";
    pub const MYSQL_DROP_CHECK: &str = "mysql_drop_check";
    /// A change group that locks the table and loses data in another member
    /// than the one that locks it; `params.columns`, comma-separated.
    pub const MYSQL_LOCKING_WITH_DATA_LOSS: &str = "mysql_locking_with_data_loss";

    // Databases and objects (Task 11).
    /// `params.database`, as for every `*_database` key.
    pub const MYSQL_CREATE_DATABASE: &str = "mysql_create_database";
    /// `params.charset`: the default of tables created later only.
    pub const MYSQL_ALTER_DATABASE: &str = "mysql_alter_database";
    pub const MYSQL_DROP_DATABASE: &str = "mysql_drop_database";
    /// `params.name`, as for the other `mysql_drop_*` keys of this block.
    pub const MYSQL_DROP_VIEW: &str = "mysql_drop_view";
    pub const MYSQL_DROP_PROCEDURE: &str = "mysql_drop_procedure";
    pub const MYSQL_DROP_FUNCTION: &str = "mysql_drop_function";
    pub const MYSQL_DROP_TRIGGER: &str = "mysql_drop_trigger";

    // PostgreSQL (Task 8). Labels and locks as probed on 12 and 16.
    pub const PG_CREATE_TABLE: &str = "pg_create_table";
    pub const PG_DROP_TABLE: &str = "pg_drop_table";
    /// `params.from`, `params.table` (the new name).
    pub const PG_RENAME_TABLE: &str = "pg_rename_table";
    /// `params.table`.
    pub const PG_TABLE_COMMENT: &str = "pg_table_comment";
    /// `params.tablespace`: a table with storage, rewritten.
    pub const PG_SET_TABLESPACE: &str = "pg_set_tablespace";
    /// `params.tablespace`: a partitioned table, only future partitions.
    pub const PG_SET_TABLESPACE_PARTITIONED: &str = "pg_set_tablespace_partitioned";
    /// `params.column`, as for every `pg_*_column*`, `pg_column_*` and
    /// `pg_drop_identity` key.
    pub const PG_ADD_COLUMN: &str = "pg_add_column";
    /// An identity, a stored generated column, a default that may differ per
    /// row, or a type that may check every row.
    pub const PG_ADD_COLUMN_REWRITE: &str = "pg_add_column_rewrite";
    pub const PG_DROP_COLUMN: &str = "pg_drop_column";
    /// `params.from`, `params.column` (the new name).
    pub const PG_RENAME_COLUMN: &str = "pg_rename_column";
    /// `params.from`, `params.to`: the types. The rows are kept as they are.
    pub const PG_COLUMN_TYPE: &str = "pg_column_type";
    /// The same params: rows kept, but a check or an index is checked or
    /// rebuilt under the lock.
    pub const PG_COLUMN_TYPE_LOCKING: &str = "pg_column_type_locking";
    /// The same params: every row rewritten.
    pub const PG_COLUMN_TYPE_REWRITE: &str = "pg_column_type_rewrite";
    pub const PG_COLUMN_NOT_NULL: &str = "pg_column_not_null";
    pub const PG_COLUMN_NULLABLE: &str = "pg_column_nullable";
    pub const PG_COLUMN_DEFAULT: &str = "pg_column_default";
    /// `SET GENERATED ALWAYS | BY DEFAULT`.
    pub const PG_COLUMN_IDENTITY: &str = "pg_column_identity";
    pub const PG_DROP_IDENTITY: &str = "pg_drop_identity";
    pub const PG_COLUMN_COMMENT: &str = "pg_column_comment";
    /// `params.index`, as for `pg_add_index_*`, `pg_drop_index`,
    /// `pg_drop_unique` and `pg_rename_index` (with `params.from`). An empty
    /// table.
    pub const PG_ADD_INDEX: &str = "pg_add_index";
    /// `CREATE INDEX CONCURRENTLY`; its `params.index` is also what the apply
    /// engine reports when the build fails (`ddl.concurrent_index_failed`).
    pub const PG_ADD_INDEX_CONCURRENTLY: &str = "pg_add_index_concurrently";
    /// A partitioned table with rows: built while writers wait.
    pub const PG_ADD_INDEX_LOCKING: &str = "pg_add_index_locking";
    /// `ADD CONSTRAINT .. UNIQUE USING INDEX`; `params.name` (not `index`:
    /// its failure is not a failed build).
    pub const PG_ATTACH_UNIQUE: &str = "pg_attach_unique";
    pub const PG_DROP_INDEX: &str = "pg_drop_index";
    /// `params.name`, for the same reason as `pg_attach_unique`.
    pub const PG_DROP_INDEX_CONCURRENTLY: &str = "pg_drop_index_concurrently";
    /// A unique constraint.
    pub const PG_DROP_UNIQUE: &str = "pg_drop_unique";
    pub const PG_RENAME_INDEX: &str = "pg_rename_index";
    /// `params.columns`, comma-separated, as for the other primary key keys.
    pub const PG_ADD_PRIMARY_KEY: &str = "pg_add_primary_key";
    pub const PG_ADD_PRIMARY_KEY_EMPTY: &str = "pg_add_primary_key_empty";
    pub const PG_DROP_PRIMARY_KEY: &str = "pg_drop_primary_key";
    /// `params.foreign_key`, `params.table` (the referenced one), as for
    /// every `pg_*_foreign_key*` key but `pg_drop_foreign_key` (no table).
    /// An empty table.
    pub const PG_ADD_FOREIGN_KEY: &str = "pg_add_foreign_key";
    pub const PG_ADD_FOREIGN_KEY_NOT_VALID: &str = "pg_add_foreign_key_not_valid";
    /// A partitioned table, which takes no `NOT VALID` foreign key.
    pub const PG_ADD_FOREIGN_KEY_LOCKING: &str = "pg_add_foreign_key_locking";
    pub const PG_VALIDATE_FOREIGN_KEY: &str = "pg_validate_foreign_key";
    pub const PG_DROP_FOREIGN_KEY: &str = "pg_drop_foreign_key";
    /// `params.check`, as for every `pg_*_check*` key. An empty table.
    pub const PG_ADD_CHECK: &str = "pg_add_check";
    pub const PG_ADD_CHECK_NOT_VALID: &str = "pg_add_check_not_valid";
    pub const PG_VALIDATE_CHECK: &str = "pg_validate_check";
    pub const PG_DROP_CHECK: &str = "pg_drop_check";

    // Databases, schemas and objects (Task 11).
    pub const PG_CREATE_DATABASE: &str = "pg_create_database";
    pub const PG_DROP_DATABASE: &str = "pg_drop_database";
    /// `params.schema`, as for the `pg_drop_schema*` keys.
    pub const PG_CREATE_SCHEMA: &str = "pg_create_schema";
    /// Without `CASCADE`: the server refuses a schema that is not empty.
    pub const PG_DROP_SCHEMA: &str = "pg_drop_schema";
    pub const PG_DROP_SCHEMA_CASCADE: &str = "pg_drop_schema_cascade";
    /// `params.name`, as for the other `pg_drop_*` keys of this block;
    /// `pg_drop_trigger` also has `params.table`.
    pub const PG_DROP_VIEW: &str = "pg_drop_view";
    pub const PG_DROP_FUNCTION: &str = "pg_drop_function";
    pub const PG_DROP_PROCEDURE: &str = "pg_drop_procedure";
    pub const PG_DROP_TRIGGER: &str = "pg_drop_trigger";

    // Views, routines and triggers from the object editor (Task 13).
    // `params.name`, as for every key of this block.
    /// A new object, as written.
    pub const MYSQL_CREATE_OBJECT: &str = "mysql_create_object";
    /// `CREATE OR REPLACE VIEW`.
    pub const MYSQL_REPLACE_VIEW: &str = "mysql_replace_view";
    /// The `DROP` and the `CREATE` of a changed routine: privileges granted
    /// on it may be lost.
    pub const MYSQL_ROUTINE_RECREATE: &str = "mysql_routine_recreate";
    /// The `DROP` and the `CREATE` of a changed trigger; `params.table`.
    pub const MYSQL_TRIGGER_RECREATE: &str = "mysql_trigger_recreate";
    /// A statement after the `CREATE` (`GRANT`, ..), as written.
    pub const MYSQL_OBJECT_STATEMENT: &str = "mysql_object_statement";
    pub const PG_CREATE_OBJECT: &str = "pg_create_object";
    /// `CREATE OR REPLACE` of a view, routine or trigger; the server refuses
    /// a change of a view's columns or a function's result type.
    pub const PG_REPLACE_OBJECT: &str = "pg_replace_object";
    /// The `DROP` of the old overload and the `CREATE` of the new one, in
    /// one transaction; `name` is `f(<types>)`.
    pub const PG_SIGNATURE_CHANGED: &str = "pg_signature_changed";
    /// The `DROP` and the `CREATE` of a trigger before PG 14 (or a
    /// constraint trigger), in one transaction; `params.table`.
    pub const PG_TRIGGER_RECREATE: &str = "pg_trigger_recreate";
    pub const PG_OBJECT_STATEMENT: &str = "pg_object_statement";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ServerInfo;
    use crate::model::ColumnDefault;

    fn info(product: &str, version: &str) -> ServerInfo {
        ServerInfo {
            product: product.into(),
            version: version.into(),
        }
    }

    fn version(product: &str, version: &str) -> ServerVersion {
        ServerVersion::parse(&info(product, version)).unwrap()
    }

    /// The header of an unqualified `kind name` (a trigger on table `x`).
    fn target(kind: ObjectKind, name: &str) -> ObjectHeader {
        ObjectHeader {
            kind,
            schema: None,
            name: name.into(),
            signature: None,
            definer: None,
            or_replace: false,
            name_span: (0, 0),
            table: (kind == ObjectKind::Trigger).then(|| "x".into()),
            table_span: None,
        }
    }

    /// Re-review 3: an unterminated quoted name that ends in a multibyte
    /// character is refused, not a panic.
    #[test]
    fn unterminated_multibyte_names_are_refused() {
        for (flavor, tails) in [
            (SqlFlavor::MySql, ["`é", "`vé", "`v``é"]),
            (SqlFlavor::Postgres, ["\"é", "\"vé", "\"v\"\"é"]),
        ] {
            for tail in tails {
                let stmt = format!("ALTER VIEW {tail}");
                let r = check_trailing_statements(
                    &target(ObjectKind::View, "v"),
                    None,
                    &[stmt],
                    flavor,
                    LexerMode::for_flavor(flavor),
                );
                assert_eq!(r.unwrap_err().code, codes::DDL_OBJECT_BODY_UNBALANCED);
            }
        }
        assert_eq!(unquote_ident("`a``é`", '`').as_deref(), Some("a`é"));
        for text in ["`é", "`", "\"é", "`a`é", "", "é"] {
            assert_eq!(
                unquote_ident(text, text.chars().next().unwrap_or('`')),
                None,
                "{text}"
            );
        }
    }

    #[test]
    fn trailing_statements_allow_list() {
        let mysql = LexerMode::for_flavor(SqlFlavor::MySql);
        let pg = LexerMode::for_flavor(SqlFlavor::Postgres);
        let ok = |kind, name, tail: &str, flavor, mode| {
            let default = if flavor == SqlFlavor::Postgres {
                "s"
            } else {
                "db"
            };
            check_trailing_statements(
                &target(kind, name),
                Some(default),
                &[tail.to_owned()],
                flavor,
                mode,
            )
            .is_ok()
        };
        use ObjectKind::{Function, Procedure, Trigger, View};
        use SqlFlavor::{MySql, Postgres};
        for (kind, name, tail) in [
            (Procedure, "p", "GRANT EXECUTE ON PROCEDURE p TO u"),
            (Procedure, "p", "revoke execute on procedure p from u"),
            (Procedure, "p", "ALTER PROCEDURE `p` COMMENT 'x'"),
            (Procedure, "p`q", "ALTER PROCEDURE db.`p``q` COMMENT 'x'"),
            (Function, "f", "/* c */ ALTER FUNCTION f COMMENT 'x'"),
            (View, "v", "ALTER VIEW v AS SELECT 2"),
            // Routine names ignore case (ruling, round 4); view options.
            (Procedure, "p", "ALTER PROCEDURE P COMMENT 'x'"),
            (Function, "F", "ALTER FUNCTION db.f COMMENT 'x'"),
            (
                View,
                "v",
                "ALTER ALGORITHM = MERGE DEFINER = `a`@`%` SQL SECURITY INVOKER VIEW db.v AS SELECT 2",
            ),
        ] {
            assert!(ok(kind, name, tail, MySql, mysql), "{tail}");
        }
        for (kind, name, tail) in [
            (Procedure, "p", "SELECT 1"),
            (Procedure, "p", "UNTIL 1 END REPEAT"),
            (Procedure, "p", "END"),
            (Procedure, "p", "SET @a = 1"),
            (Procedure, "p", "DELIMITER ;"),
            (Procedure, "p", "ALTER PROCEDURE p2 COMMENT 'x'"),
            (Procedure, "p", "ALTER PROCEDURE db2.p COMMENT 'x'"),
            (Procedure, "p", "ALTER FUNCTION p COMMENT 'x'"),
            (View, "v", "ALTER VIEW V AS SELECT 2"),
            (View, "v", "ALTER ALGORITHM=MERGE PROCEDURE v"),
            (Trigger, "t", "ALTER TRIGGER t"),
            (Function, "f", "COMMENT ON FUNCTION f IS 'x'"),
            (View, "v", "ALTER VIEW"),
        ] {
            assert!(!ok(kind, name, tail, MySql, mysql), "{tail}");
        }
        assert!(ok(
            Function,
            "f",
            "ALTER FUNCTION S.F() OWNER TO a",
            Postgres,
            pg
        ));
        assert!(ok(
            Function,
            "F",
            "ALTER FUNCTION \"F\"() OWNER TO a",
            Postgres,
            pg
        ));
        assert!(!ok(
            Function,
            "F",
            "ALTER FUNCTION F() OWNER TO a",
            Postgres,
            pg
        ));
        assert!(ok(
            Trigger,
            "t",
            "ALTER TRIGGER t ON s.x DEPENDS ON EXTENSION e",
            Postgres,
            pg
        ));
        for tail in [
            "ALTER TRIGGER t ON s.x RENAME TO u",
            "ALTER TRIGGER t ON y DEPENDS ON EXTENSION e",
            "ALTER TRIGGER t DEPENDS ON EXTENSION e",
            "ALTER VIEW t RENAME TO u",
        ] {
            assert!(!ok(Trigger, "t", tail, Postgres, pg), "{tail}");
        }
        assert!(ok(
            View,
            "v",
            "ALTER VIEW IF EXISTS s.v OWNER TO a",
            Postgres,
            pg
        ));
        assert!(!ok(View, "v", "ALTER VIEW s.v RENAME TO w", Postgres, pg));
        assert!(!ok(View, "v", "ALTER VIEW t.v OWNER TO a", Postgres, pg));
        assert!(!ok(
            Function,
            "f",
            "ALTER FUNCTION f() SET SCHEMA t",
            Postgres,
            pg
        ));
        assert!(ok(View, "v", "COMMENT ON VIEW v IS 'x'", Postgres, pg));
        // `U&".."` names another object than `u` (re-review 4).
        for tail in [
            "ALTER VIEW U&\"x\" OWNER TO a",
            "ALTER VIEW u&\"u\" OWNER TO a",
            "ALTER VIEW s.U&\"x\" OWNER TO a",
        ] {
            assert!(!ok(View, "u", tail, Postgres, pg), "{tail}");
        }
        assert!(ok(View, "u", "ALTER VIEW U OWNER TO a", Postgres, pg));
        // ANSI_QUOTES: `".."` is a name.
        let ansi = LexerMode {
            backslash_escapes: true,
            ansi_quotes: true,
        };
        assert!(ok(View, "v", "ALTER VIEW \"v\" AS SELECT 1", MySql, ansi));
        assert!(!ok(View, "v", "ALTER VIEW \"v\" AS SELECT 1", MySql, mysql));
        // Several statements: each must pass.
        let e = check_trailing_statements(
            &target(Procedure, "p"),
            None,
            &[
                "GRANT EXECUTE ON PROCEDURE p TO u".into(),
                "SELECT 1".into(),
            ],
            MySql,
            mysql,
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED);
    }
    #[test]
    fn server_version_parses_products() {
        let v = version;
        assert_eq!(
            v("MySQL", "8.0.36"),
            ServerVersion {
                product: SqlProduct::MySql,
                major: 8,
                minor: 0,
                patch: 36
            }
        );
        assert_eq!(v("MySQL", "5.7.44-log").minor, 7);
        let maria = v("MariaDB", "5.5.5-10.11.6-MariaDB-1:10.11.6+maria~ubu2204");
        assert_eq!(maria.product, SqlProduct::MariaDb);
        assert_eq!((maria.major, maria.minor, maria.patch), (10, 11, 6));
        assert_eq!(v("MariaDB", "10.6.18-MariaDB").major, 10);
        assert_eq!(
            v("PostgreSQL", "16.4 (Debian 16.4-1.pgdg120+1)"),
            ServerVersion {
                product: SqlProduct::Postgres,
                major: 16,
                minor: 4,
                patch: 0
            }
        );
        assert_eq!(v("PostgreSQL", "17beta1").major, 17);
        assert!(
            v("MySQL", "8.0.12").at_least(8, 0, 12) && !v("MySQL", "8.0.11").at_least(8, 0, 12)
        );
        assert!(v("MySQL", "8.4.0").at_least(8, 0, 16) && !v("MySQL", "5.7.44").at_least(8, 0, 0));
    }

    #[test]
    fn server_version_rejects_unreadable_versions() {
        for (product, ver) in [("MySQL", "unknown"), ("PostgreSQL", ""), ("Redis", "7.2.5")] {
            let e = ServerVersion::parse(&info(product, ver)).unwrap_err();
            assert_eq!(e.code, crate::codes::DB_SERVER_ERROR, "{product} {ver}");
            assert_eq!(e.params["reason"], "version");
        }
    }

    #[test]
    fn ddl_statement_builder() {
        let s = DdlStatement::new("ALTER TABLE t ADD c int", Impact::Instant, "k");
        assert!(s.transactional);
        assert!(!s.data_loss && !s.requires_lock && !s.no_lock_timeout);
        assert_eq!(s.cleanup_on_failure, None);
        assert!(s.params.is_empty() && s.changes.is_empty());
        let s = s
            .data_loss()
            .non_transactional()
            .requires_lock()
            .no_lock_timeout()
            .param("column", "c")
            .cleanup("DROP INDEX IF EXISTS i");
        assert!(s.data_loss && s.requires_lock && !s.transactional && s.no_lock_timeout);
        assert_eq!(s.params["column"], "c");
        assert_eq!(
            s.cleanup_on_failure.as_deref(),
            Some("DROP INDEX IF EXISTS i")
        );
        assert_eq!(s.explain_key, "k");
        assert_eq!(LockMode::default(), LockMode::Safe);
        assert!(LOCK_TIMEOUT_RANGE.contains(&DEFAULT_LOCK_TIMEOUT_SECS));
        assert_eq!(
            (*LOCK_TIMEOUT_RANGE.start(), *LOCK_TIMEOUT_RANGE.end()),
            (1, 600)
        );
    }

    #[test]
    fn ddl_statement_reads_without_newer_fields() {
        let json = serde_json::json!({
            "sql": "a", "impact": "instant", "data_loss": false, "explain_key": "k",
            "params": {}, "transactional": true, "requires_lock": false,
            "cleanup_on_failure": null
        });
        let s: DdlStatement = serde_json::from_value(json).unwrap();
        assert!(!s.no_lock_timeout && s.changes.is_empty());
    }

    fn mysql_options() -> DatabaseOptions {
        DatabaseOptions::MySql {
            charsets: vec![
                CharsetInfo {
                    name: "utf8mb4".into(),
                    default_collation: "utf8mb4_general_ci".into(),
                    collations: vec!["utf8mb4_general_ci".into(), "utf8mb4_unicode_ci".into()],
                },
                CharsetInfo {
                    name: "latin1".into(),
                    default_collation: "latin1_swedish_ci".into(),
                    collations: vec!["latin1_swedish_ci".into()],
                },
            ],
            default_charset: "utf8mb4".into(),
            default_collation: "utf8mb4_general_ci".into(),
        }
    }

    fn pg_options() -> DatabaseOptions {
        DatabaseOptions::Postgres {
            roles: vec!["app".into(), "postgres".into()],
            current_user: "postgres".into(),
            encodings: vec!["LATIN1".into(), "UTF8".into()],
            templates: vec!["template0".into(), "template1".into()],
            locales: vec!["C".into(), "en_US.utf8".into()],
        }
    }

    fn create(f: impl FnOnce(&mut [Option<String>; 6])) -> ObjectOp {
        let mut v: [Option<String>; 6] = Default::default();
        f(&mut v);
        let [charset, collation, owner, encoding, locale, template] = v;
        ObjectOp::CreateDatabase {
            name: "shop".into(),
            charset,
            collation,
            owner,
            encoding,
            locale,
            template,
        }
    }

    fn refused(options: &DatabaseOptions, op: &ObjectOp) -> (String, String) {
        let e = options.check(op).unwrap_err();
        assert_eq!(e.code, codes::DDL_OPTION_NOT_OFFERED);
        (e.params["option"].clone(), e.params["value"].clone())
    }

    #[test]
    fn database_options_check_mysql_values() {
        let o = mysql_options();
        let set = |i: usize, v: &str| {
            let v = v.to_owned();
            create(move |a| a[i] = Some(v))
        };
        o.check(&create(|_| {})).unwrap();
        o.check(&create(|a| {
            a[0] = Some("utf8mb4".into());
            a[1] = Some("utf8mb4_unicode_ci".into());
        }))
        .unwrap();
        // A collation alone belongs to some charset.
        o.check(&set(1, "latin1_swedish_ci")).unwrap();
        let evil = "utf8mb4'; DROP DATABASE x; -- `Việt`";
        assert_eq!(refused(&o, &set(0, evil)), ("charset".into(), evil.into()));
        assert_eq!(
            refused(&o, &set(1, "utf8mb4_bin")),
            ("collation".into(), "utf8mb4_bin".into())
        );
        // A collation of another charset than the one given.
        let mixed = create(|a| {
            a[0] = Some("latin1".into());
            a[1] = Some("utf8mb4_unicode_ci".into());
        });
        assert_eq!(refused(&o, &mixed).0, "collation");
        // Charset names compare exactly.
        assert_eq!(refused(&o, &set(0, "UTF8MB4")).0, "charset");
        // Postgres options are never offered by MySQL.
        assert_eq!(refused(&o, &set(2, "app")), ("owner".into(), "app".into()));
        assert_eq!(refused(&o, &set(5, "template0")).0, "template");
        let alter = |charset: &str, collation: Option<&str>| ObjectOp::AlterDatabase {
            name: "shop".into(),
            charset: charset.into(),
            collation: collation.map(str::to_owned),
        };
        o.check(&alter("latin1", None)).unwrap();
        o.check(&alter("utf8mb4", Some("utf8mb4_general_ci")))
            .unwrap();
        assert_eq!(refused(&o, &alter("koi8r", None)).0, "charset");
        assert_eq!(
            refused(&o, &alter("latin1", Some("utf8mb4_general_ci"))).0,
            "collation"
        );
        o.check(&ObjectOp::DropDatabase { name: evil.into() })
            .unwrap();
    }

    #[test]
    fn database_options_check_postgres_values() {
        let o = pg_options();
        let set = |i: usize, v: &str| {
            let v = v.to_owned();
            create(move |a| a[i] = Some(v))
        };
        o.check(&create(|a| {
            a[2] = Some("app".into());
            a[3] = Some("UTF8".into());
            a[4] = Some("en_US.utf8".into());
            a[5] = Some("template0".into());
        }))
        .unwrap();
        let evil = "app\"; DROP ROLE x; --";
        assert_eq!(refused(&o, &set(2, evil)), ("owner".into(), evil.into()));
        assert_eq!(refused(&o, &set(3, "utf8")).0, "encoding");
        assert_eq!(refused(&o, &set(4, "vi_VN.utf8")).0, "locale");
        assert_eq!(refused(&o, &set(5, "shop")).0, "template");
        assert_eq!(refused(&o, &set(0, "utf8mb4")).0, "charset");
        assert_eq!(refused(&o, &set(1, "C")).0, "collation");
        // Left to the renderer, which refuses it.
        let alter = ObjectOp::AlterDatabase {
            name: "shop".into(),
            charset: "UTF8".into(),
            collation: None,
        };
        o.check(&alter).unwrap();
    }

    #[test]
    fn object_op_and_options_serde() {
        let op = ObjectOp::DropSchema {
            database: "shop".into(),
            name: "s".into(),
            cascade: true,
        };
        let json = serde_json::to_value(&op).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind": "drop_schema", "database": "shop", "name": "s", "cascade": true})
        );
        assert_eq!(serde_json::from_value::<ObjectOp>(json).unwrap(), op);
        assert_eq!(
            serde_json::to_value(pg_options()).unwrap()["kind"],
            "postgres"
        );
        assert_eq!(
            serde_json::to_value(mysql_options()).unwrap()["kind"],
            "my_sql"
        );
    }

    #[test]
    fn change_summary_counts() {
        let statements = [
            DdlStatement::new("a", Impact::Instant, "k"),
            DdlStatement::new("b", Impact::Rewrite, "k").data_loss(),
            DdlStatement::new("c", Impact::Locking, "k").requires_lock(),
        ];
        assert_eq!(
            ChangeSummary::of(&statements),
            ChangeSummary {
                statements: 3,
                rewrite: 1,
                locking: 1,
                data_loss: 1,
                requires_lock: 1
            }
        );
        assert_eq!(ChangeSummary::of(&[]), ChangeSummary::default());
    }

    #[test]
    fn design_capabilities_by_version() {
        let caps = |p: &str, s: &str| DesignCapabilities::for_server(&version(p, s));
        assert_eq!(
            caps("MySQL", "5.7.44"),
            DesignCapabilities {
                reorder_columns: true,
                checks: false,
                mysql_table_options: true,
                tablespace: false
            }
        );
        assert!(!caps("MySQL", "8.0.15").checks);
        assert!(caps("MySQL", "8.0.16").checks);
        assert!(caps("MariaDB", "10.6.18-MariaDB").checks);
        assert_eq!(
            caps("PostgreSQL", "12.20"),
            DesignCapabilities {
                reorder_columns: false,
                checks: true,
                mysql_table_options: false,
                tablespace: true
            }
        );
    }

    #[test]
    fn impact_and_column_default_serde() {
        assert_eq!(serde_json::to_value(Impact::InPlace).unwrap(), "in_place");
        assert_eq!(serde_json::to_value(Impact::Instant).unwrap(), "instant");
        assert_eq!(serde_json::to_value(Impact::Rewrite).unwrap(), "rewrite");
        assert_eq!(serde_json::to_value(Impact::Locking).unwrap(), "locking");
        assert_eq!(
            serde_json::to_value(ColumnDefault::Literal { value: "a".into() }).unwrap(),
            serde_json::json!({"kind": "literal", "value": "a"})
        );
        assert_eq!(
            serde_json::to_value(ColumnDefault::Expression {
                sql: "now()".into()
            })
            .unwrap(),
            serde_json::json!({"kind": "expression", "sql": "now()"})
        );
        assert_eq!(
            serde_json::to_value(LockMode::AllowLocking).unwrap(),
            "allow_locking"
        );
    }
}
