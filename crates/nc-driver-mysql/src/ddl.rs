//! DDL for the table designer: turns the ordered changes of `nc-diff` into
//! MySQL statements, each with its [`Impact`] label and `data_loss` flag.
//!
//! **Clauses.** In [`LockMode::Safe`] every `ALTER TABLE` says how it must
//! run, `ALGORITHM=INSTANT` where this server can do that, otherwise
//! `ALGORITHM=INPLACE, LOCK=NONE`, so that the server refuses (error 1845 or
//! 1846, see [`failure`]) rather than lock the table. That holds for a
//! statement predicted to need a lock too. The label is a separate
//! prediction: adding a default is [`Impact::Instant`] on 5.7, which has no
//! `INSTANT`.
//!
//! **Labels** were checked against real 5.7.44, 8.0.28 and 8.0.46 servers: a
//! statement they refuse to run in place is [`Impact::Locking`]. They assume
//! an ordinary InnoDB table, since a change does not tell more about its
//! table (an engine change in the same diff does, see [`runs_on_innodb`]).
//! In a table with a `FULLTEXT` or `SPATIAL` index, `ROW_FORMAT=COMPRESSED`,
//! a virtual column or another engine, the server may refuse a clause expected
//! to work, and what then runs without it may take a lock.
//!
//! **Definitions.** `MODIFY` and `CHANGE COLUMN` drop every attribute they do
//! not repeat. So they always repeat the whole [`Column`], and a column with
//! an attribute the model cannot hold is refused ([`design_issues`]).
//!
//! **Text** is written for a session without `NO_BACKSLASH_ESCAPES` (see
//! [`session_setup`]): `load_model` keeps expressions and `ENUM` labels as
//! `SHOW CREATE TABLE` prints them, with backslash escapes.

use nc_core::ddl::{
    DdlFailure, DdlOptions, DdlStatement, Impact, LockMode, ServerVersion, SqlProduct, explain,
};
use nc_core::model::{
    Column, ColumnDefault, ColumnPosition, GeneratedColumn, SchemaChange, SchemaDiff, Table,
    TableChange, TableOption, ValidationIssue,
};
use nc_core::{NcError, NcResult, SqlDialect, TableRef, Value, codes};

use crate::dialect::MySqlDialect;
use crate::model::{
    base_type, charset_of, normalize_mysql_type, skip_quoted, type_tokens, unquote, unquoted,
};

// ------------------------------------------------------- server support

type Version = (u16, u16, u16);

const RENAME_COLUMN: Version = (8, 0, 0);
/// `ALGORITHM=INSTANT`: a column added last, defaults, appended labels.
const INSTANT: Version = (8, 0, 12);
const INSTANT_RENAME: Version = (8, 0, 28);
/// A column added anywhere or dropped.
const INSTANT_ANY_COLUMN: Version = (8, 0, 29);
/// The comment of a stored generated column changes in place. 5.7 copies the
/// table; the versions in between were not tried.
const STORED_IN_PLACE: Version = (8, 0, 28);
/// `utf8mb3` is shown under that name.
const UTF8MB3_NAMES: Version = (8, 0, 30);

/// Whether the server has a feature MySQL got in `since`. MariaDB has all of
/// them from 10.6 on.
fn supports(server: &ServerVersion, since: Version) -> bool {
    match server.product {
        SqlProduct::MySql => server.at_least(since.0, since.1, since.2),
        SqlProduct::MariaDb => server.at_least(10, 6, 0),
        SqlProduct::Postgres => false,
    }
}

/// Whether a `TIMESTAMP NOT NULL` without a default may get one, and `ON
/// UPDATE`, from the server (`explicit_defaults_for_timestamp` is off by
/// default).
fn adds_timestamp_default(server: &ServerVersion) -> bool {
    match server.product {
        SqlProduct::MariaDb => !server.at_least(10, 10, 0),
        _ => !server.at_least(8, 0, 2),
    }
}

// ------------------------------------------------------- session, errors

/// What the apply session runs first: the lock timeout, then backslash
/// escapes on (see the module docs), keeping the other SQL modes.
pub(crate) fn session_setup(opts: &DdlOptions) -> Vec<String> {
    vec![
        format!("SET SESSION lock_wait_timeout = {}", opts.lock_timeout_secs),
        "SET SESSION sql_mode = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', @@SESSION.sql_mode, ','), \
         ',NO_BACKSLASH_ESCAPES,', ','))"
            .to_owned(),
    ]
}

pub(crate) fn failure(e: &NcError) -> DdlFailure {
    if e.code != codes::DB_SERVER_ERROR {
        return DdlFailure::Other;
    }
    match e.params.get("server_code").map(String::as_str) {
        Some("1845" | "1846") => DdlFailure::AlgorithmUnsupported,
        Some("1205") => DdlFailure::LockTimeout,
        _ => DdlFailure::Other,
    }
}

/// A change this renderer cannot express, which no valid diff has.
fn refused(detail: &str) -> NcError {
    NcError::new(codes::DDL_VALIDATION_FAILED)
        .with_param("count", 1)
        .with_detail(detail)
}

fn keys_not_rendered() -> NcError {
    NcError::new(codes::DB_NOT_IMPLEMENTED)
        .with_param("what", "render_changes")
        .with_detail("primary keys, indexes, foreign keys and checks")
}

// --------------------------------------------------------- column types

const INTEGERS: [&str; 5] = ["tinyint", "smallint", "mediumint", "int", "bigint"];
const GEOMETRIES: [&str; 8] = [
    "geometry",
    "point",
    "linestring",
    "polygon",
    "multipoint",
    "multilinestring",
    "multipolygon",
    "geometrycollection",
];

/// A type of the MySQL type list, taken apart.
#[derive(Debug, PartialEq, Eq)]
struct ColumnType {
    base: String,
    /// The length, precision and scale.
    numbers: Vec<u32>,
    /// Of `enum` and `set`, unescaped.
    labels: Vec<Vec<u8>>,
    unsigned: bool,
}

impl ColumnType {
    /// `None` for an unknown or malformed type, and for anything after it: the
    /// text goes into the statement, where `int, DROP COLUMN b` would hide a
    /// second change.
    fn parse(data_type: &str) -> Option<Self> {
        // Normalizing joins what is in the parentheses, so the commas are
        // checked before.
        let written = type_tokens(data_type);
        if let Some(open) = written.iter().position(|t| t == "(") {
            let close = written.iter().position(|t| t == ")")?;
            let mut inside = written.get(open + 1..close)?.iter().enumerate();
            if !inside.all(|(i, t)| (t == ",") == (i % 2 == 1)) {
                return None;
            }
        }
        let mut tokens = type_tokens(&normalize_mysql_type(data_type)).into_iter();
        let base = tokens.next()?;
        let mut rest: Vec<String> = tokens.collect();
        let mut args = Vec::new();
        if rest.first().is_some_and(|t| t == "(") {
            let close = rest.iter().position(|t| t == ")")?;
            args = rest.drain(..=close).filter(|t| t != ",").collect();
            args.remove(0);
            args.pop();
        }
        let is_list = matches!(base.as_str(), "enum" | "set");
        let is_number = INTEGERS.contains(&base.as_str())
            || matches!(base.as_str(), "decimal" | "float" | "double");
        let mut labels = Vec::new();
        let mut numbers = Vec::new();
        for arg in &args {
            if is_list {
                labels.push(label(arg)?);
            } else {
                numbers.push(arg.parse().ok()?);
            }
        }
        let count_fits = match base.as_str() {
            "decimal" => args.len() == 2,
            "float" | "double" => matches!(args.len(), 0 | 2),
            "bit" | "char" | "varchar" | "binary" | "varbinary" => args.len() == 1,
            "time" | "datetime" | "timestamp" => args.len() <= 1,
            "enum" | "set" => !args.is_empty(),
            b if INTEGERS.contains(&b) => args.len() <= 1,
            b if text_capacity(b).is_some() || GEOMETRIES.contains(&b) => args.is_empty(),
            "date" | "year" | "json" => args.is_empty(),
            _ => false,
        };
        let attributes: Vec<&str> = rest.iter().map(String::as_str).collect();
        let attributes_fit = match attributes[..] {
            [] => true,
            ["unsigned"] | ["zerofill"] | ["unsigned", "zerofill"] => is_number,
            _ => false,
        };
        (count_fits && attributes_fit).then_some(Self {
            unsigned: !attributes.is_empty(),
            base,
            numbers,
            labels,
        })
    }

    /// The length of a string, binary or bit type, or the precision of a
    /// time.
    fn length(&self) -> u32 {
        self.numbers.first().copied().unwrap_or(0)
    }

    /// The least and the greatest value of an integer type.
    fn range(&self) -> Option<(i128, i128)> {
        let bits = match self.base.as_str() {
            "tinyint" => 8,
            "smallint" => 16,
            "mediumint" => 24,
            "int" => 32,
            "bigint" => 64,
            _ => return None,
        };
        Some(if self.unsigned {
            (0, (1 << bits) - 1)
        } else {
            (-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
        })
    }

    /// How many bytes a value of `enum` or `set` takes.
    fn label_bytes(&self) -> usize {
        match (self.base.as_str(), self.labels.len()) {
            ("enum", ..=255) => 1,
            ("enum", _) => 2,
            (_, n @ ..=32) => n.div_ceil(8),
            _ => 8,
        }
    }
}

/// The text of the quoted string `sql`; `None` when it is none or does not
/// end.
fn label(sql: &str) -> Option<Vec<u8>> {
    let closed = skip_quoted(format!("{sql} ").as_bytes(), 0) == sql.len();
    (sql.starts_with('\'') && closed).then(|| unquote(sql.as_bytes()))
}

/// How many bytes a `text` or `blob` type holds.
fn text_capacity(base: &str) -> Option<u64> {
    Some(match base {
        "tinytext" | "tinyblob" => 0xFF,
        "text" | "blob" => 0xFFFF,
        "mediumtext" | "mediumblob" => 0xFF_FFFF,
        "longtext" | "longblob" => 0xFFFF_FFFF,
        _ => return None,
    })
}

/// Whether values that fit `from` may not fit `to`, or may come out changed.
/// Another family of types counts as that, even where every value would fit.
fn is_narrowing(from: &str, to: &str) -> bool {
    if normalize_mysql_type(from) == normalize_mysql_type(to) {
        return false;
    }
    let (Some(from), Some(to)) = (ColumnType::parse(from), ColumnType::parse(to)) else {
        return true;
    };
    if let (Some(from), Some(to)) = (from.range(), to.range()) {
        return to.0 > from.0 || to.1 < from.1;
    }
    let (a, b) = (from.base.as_str(), to.base.as_str());
    let loses_sign = to.unsigned && !from.unsigned;
    // Display digits limit what `float(m,d)` stores.
    let digits = |t: &ColumnType| match t.numbers[..] {
        [precision, scale] => Some((precision.saturating_sub(scale), scale)),
        _ => None,
    };
    let fewer_digits = match (digits(&from), digits(&to)) {
        (Some(from), Some(to)) => to.0 < from.0 || to.1 < from.1,
        (None, Some(_)) => true,
        _ => false,
    };
    match (a, b) {
        ("decimal", "decimal") | ("float", "float" | "double") | ("double", "double") => {
            loses_sign || fewer_digits
        }
        // A `char` column drops the spaces a value ends with, and a `binary`
        // one pads it.
        ("char", "char" | "varchar")
        | ("varchar", "varchar")
        | ("binary", "binary" | "varbinary")
        | ("varbinary", "varbinary")
        | ("bit", "bit")
        | ("time", "time")
        | ("datetime", "datetime")
        | ("timestamp", "timestamp") => to.length() < from.length(),
        ("enum", "enum") | ("set", "set") => {
            let mut kept = to.labels.iter();
            !from.labels.iter().all(|l| kept.any(|k| k == l))
        }
        _ if GEOMETRIES.contains(&a) => b != "geometry",
        _ => {
            let bytes = |t: &ColumnType, per_char: u64| match t.base.as_str() {
                "char" | "varchar" => Some(u64::from(t.length()) * per_char),
                "binary" | "varbinary" => Some(u64::from(t.length())),
                base => text_capacity(base),
            };
            let is_text = |base: &str| base.ends_with("char") || base.ends_with("text");
            match (bytes(&from, 4), text_capacity(b)) {
                (Some(needs), Some(holds)) => is_text(a) != is_text(b) || holds < needs,
                _ => true,
            }
        }
    }
}

/// The bytes a character takes at most. A single-byte charset is one the
/// list does not name.
fn bytes_per_char(charset: &str) -> u32 {
    match charset {
        "utf8mb4" | "utf16" | "utf16le" | "utf32" | "gb18030" => 4,
        "utf8mb3" | "ujis" | "eucjpms" => 3,
        "ucs2" | "big5" | "gbk" | "gb2312" | "sjis" | "cp932" | "euckr" => 2,
        _ => 1,
    }
}

/// Whether `from` to `to` only makes a `varchar` longer, with its length
/// still stored in as many bytes (one up to 255 bytes of text, else two).
/// Without a charset of its own the column has the table's, which is not
/// known here: then it must hold for every charset.
fn grows_in_place(from: &ColumnType, to: &ColumnType, column: &Column) -> bool {
    let own = column
        .charset
        .clone()
        .or_else(|| column.collation.as_deref().map(charset_of));
    let widths = match (from.base.as_str(), own) {
        ("varchar", Some(charset)) => {
            let n = bytes_per_char(&normalize_mysql_type(&charset));
            n..=n
        }
        ("varchar", None) => 1..=4,
        ("varbinary", _) => 1..=1,
        _ => return false,
    };
    let (short, long) = (from.length(), to.length());
    let is_short = |length: u32, width: u32| length.saturating_mul(width) <= 255;
    from.base == to.base
        && short <= long
        && widths
            .into_iter()
            .all(|w| is_short(short, w) == is_short(long, w))
}

/// Whether `to` only has more labels at the end, stored in as many bytes.
fn appends_labels(from: &ColumnType, to: &ColumnType) -> bool {
    !from.labels.is_empty()
        && from.base == to.base
        && to.labels.starts_with(&from.labels)
        && from.label_bytes() == to.label_bytes()
}

// ------------------------------------------------------------ rendering

fn ident(name: &str) -> String {
    MySqlDialect.quote_ident(name)
}

/// A charset, collation or engine: as it is when it is a plain word, quoted
/// otherwise, for the server to refuse.
fn word(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if !name.is_empty() && name.chars().all(plain) {
        name.to_owned()
    } else {
        ident(name)
    }
}

/// A charset or collation under the name the server knows: the model says
/// `utf8mb3` for what older ones call `utf8`.
fn charset_name(name: &str, server: &ServerVersion) -> String {
    match name.strip_prefix("utf8mb3") {
        Some(rest) if !supports(server, UTF8MB3_NAMES) => word(&format!("utf8{rest}")),
        _ => word(name),
    }
}

/// A comment, where the grammar takes no hexadecimal literal (which
/// [`SqlDialect::render_literal`] uses for a backslash). The string ends at
/// the same place with and without `NO_BACKSLASH_ESCAPES`.
fn comment_literal(comment: &str) -> String {
    let escaped = comment
        .replace('\\', "\\\\")
        .replace('\'', "''")
        .replace('\0', "\\0");
    format!("'{escaped}'")
}

fn default_sql(c: &Column) -> Option<String> {
    Some(match c.default.as_ref()? {
        // A quoted `1` would be the bits of the character.
        ColumnDefault::Literal { value } if base_type(&c.data_type) == "bit" => value.clone(),
        ColumnDefault::Literal { value } => {
            MySqlDialect.render_literal(&Value::Text(value.clone()))
        }
        ColumnDefault::Expression { sql } => sql.clone(),
    })
}

/// Everything about a column but its name.
fn definition(c: &Column, server: &ServerVersion) -> String {
    let mut sql = normalize_mysql_type(&c.data_type);
    let mut push = |part: &str| {
        sql.push(' ');
        sql.push_str(part);
    };
    if let Some(charset) = &c.charset {
        push(&format!("CHARACTER SET {}", charset_name(charset, server)));
    }
    if let Some(collation) = &c.collation {
        push(&format!("COLLATE {}", charset_name(collation, server)));
    }
    if let Some(GeneratedColumn { expression, stored }) = &c.generated {
        let kind = if *stored { "STORED" } else { "VIRTUAL" };
        push(&format!("GENERATED ALWAYS AS ({expression}) {kind}"));
    }
    // MariaDB has no NULL or NOT NULL on a generated column. Elsewhere it is
    // always said: a 5.7 TIMESTAMP is NOT NULL otherwise.
    if c.generated.is_none() || server.product != SqlProduct::MariaDb {
        push(if c.nullable { "NULL" } else { "NOT NULL" });
    }
    if let Some(default) = default_sql(c) {
        push(&format!("DEFAULT {default}"));
    }
    if let Some(on_update) = &c.on_update {
        push(&format!("ON UPDATE {on_update}"));
    }
    if c.auto_increment {
        push("AUTO_INCREMENT");
    }
    if let Some(comment) = &c.comment {
        push(&format!("COMMENT {}", comment_literal(comment)));
    }
    sql
}

fn charset_options(
    charset: Option<&String>,
    collation: Option<&String>,
    server: &ServerVersion,
) -> Vec<String> {
    let charset = charset.map(|c| format!("DEFAULT CHARSET={}", charset_name(c, server)));
    let collation = collation.map(|c| format!("COLLATE={}", charset_name(c, server)));
    charset.into_iter().chain(collation).collect()
}

/// How an `ALTER TABLE` is told to run, from the weakest demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clause {
    Instant,
    InPlace,
}

/// One change as a part of an `ALTER TABLE`.
struct Member {
    /// `sql` is what follows the table name, without the clause.
    statement: DdlStatement,
    clause: Clause,
}

impl Member {
    fn new(sql: String, clause: Clause, impact: Impact, explain_key: &str) -> Self {
        Self {
            statement: DdlStatement::new(sql, impact, explain_key).non_transactional(),
            clause,
        }
    }

    fn param(mut self, name: &str, value: impl ToString) -> Self {
        self.statement = self.statement.param(name, value);
        self
    }

    fn data_loss_if(mut self, loss: bool) -> Self {
        self.statement.data_loss |= loss;
        self
    }
}

/// Renders the members of one `ALTER TABLE`.
struct Renderer<'a> {
    server: &'a ServerVersion,
    /// Off when another member of the statement needs `INPLACE`, which then
    /// is how all of it runs.
    allow_instant: bool,
}

impl Renderer<'_> {
    /// `INSTANT` when the server got it for this operation in `since`.
    fn clause(&self, since: Version) -> Clause {
        if self.allow_instant && supports(self.server, since) {
            Clause::Instant
        } else {
            Clause::InPlace
        }
    }

    /// Keys and constraints are not rendered yet: an error, never a skipped
    /// change.
    fn member(&self, change: &TableChange) -> NcResult<Member> {
        match change {
            TableChange::AddColumn { column, position } => Ok(self.add_column(column, position)),
            TableChange::DropColumn { column } => Ok(self.drop_column(column)),
            TableChange::RenameColumn { from, column } => Ok(self.rename_column(from, column)),
            TableChange::AlterColumn { from, to, position } => {
                self.alter_column(from, to, position.as_ref())
            }
            TableChange::SetOption { option } => self.set_option(option),
            TableChange::ConvertCharset {
                charset,
                collation,
                affected_columns,
            } => Ok(self.convert_charset(charset, collation.as_deref(), affected_columns)),
            TableChange::AddPrimaryKey { .. }
            | TableChange::DropPrimaryKey { .. }
            | TableChange::ReplacePrimaryKey { .. }
            | TableChange::AddIndex { .. }
            | TableChange::DropIndex { .. }
            | TableChange::RenameIndex { .. }
            | TableChange::AddForeignKey { .. }
            | TableChange::DropForeignKey { .. }
            | TableChange::AddCheck { .. }
            | TableChange::DropCheck { .. } => Err(keys_not_rendered()),
        }
    }

    fn add_column(&self, c: &Column, position: &ColumnPosition) -> Member {
        let place = match position {
            ColumnPosition::First => " FIRST".to_owned(),
            ColumnPosition::After { column } => format!(" AFTER {}", ident(column)),
            ColumnPosition::Last => String::new(),
        };
        let definition = definition(c, self.server);
        let sql = format!("ADD COLUMN {} {definition}{place}", ident(&c.name));
        let last = *position == ColumnPosition::Last;
        // These fill in a value for each row, by copying the table.
        let is_stored = c.generated.as_ref().is_some_and(|g| g.stored);
        let computes_default = matches!(
            &c.default,
            Some(ColumnDefault::Expression { sql }) if sql.trim_start().starts_with('(')
        );
        let (clause, impact, key) = if c.auto_increment || is_stored || computes_default {
            (
                Clause::InPlace,
                Impact::Locking,
                explain::MYSQL_ADD_COLUMN_LOCKING,
            )
        } else {
            let since = if last { INSTANT } else { INSTANT_ANY_COLUMN };
            let clause = self.clause(since);
            // A virtual column takes no room in the rows.
            if clause == Clause::Instant || c.generated.is_some() && last {
                (clause, Impact::Instant, explain::MYSQL_ADD_COLUMN_INSTANT)
            } else {
                (clause, Impact::Rewrite, explain::MYSQL_ADD_COLUMN_REWRITE)
            }
        };
        Member::new(sql, clause, impact, key).param("column", &c.name)
    }

    fn drop_column(&self, c: &Column) -> Member {
        let clause = self.clause(INSTANT_ANY_COLUMN);
        let (impact, key) = match clause {
            Clause::Instant => (Impact::Instant, explain::MYSQL_DROP_COLUMN_INSTANT),
            Clause::InPlace => (Impact::Rewrite, explain::MYSQL_DROP_COLUMN_REWRITE),
        };
        Member::new(
            format!("DROP COLUMN {}", ident(&c.name)),
            clause,
            impact,
            key,
        )
        .param("column", &c.name)
        .data_loss_if(true)
    }

    fn rename_column(&self, from: &str, c: &Column) -> Member {
        let clause = self.clause(INSTANT_RENAME);
        let mut impact = match clause {
            Clause::Instant => Impact::Instant,
            Clause::InPlace => Impact::InPlace,
        };
        let mut key = explain::MYSQL_RENAME_COLUMN;
        let sql = if supports(self.server, RENAME_COLUMN) {
            format!("RENAME COLUMN {} TO {}", ident(from), ident(&c.name))
        } else {
            if c.generated.as_ref().is_some_and(|g| g.stored) {
                impact = Impact::Locking;
                key = explain::MYSQL_RENAME_COLUMN_LOCKING;
            }
            let definition = definition(c, self.server);
            format!(
                "CHANGE COLUMN {} {} {definition}",
                ident(from),
                ident(&c.name)
            )
        };
        Member::new(sql, clause, impact, key)
            .param("from", from)
            .param("column", &c.name)
    }

    fn alter_column(
        &self,
        from: &Column,
        to: &Column,
        position: Option<&ColumnPosition>,
    ) -> NcResult<Member> {
        if from.name != to.name {
            return Err(refused("a column is altered under another name"));
        }
        let name = ident(&to.name);
        if sets_default_only(from, to, position) {
            let sql = match default_sql(to) {
                Some(default) => format!("ALTER COLUMN {name} SET DEFAULT {default}"),
                // `DROP DEFAULT` would leave it without even NULL.
                None if to.nullable => format!("ALTER COLUMN {name} SET DEFAULT NULL"),
                None => format!("ALTER COLUMN {name} DROP DEFAULT"),
            };
            let key = explain::MYSQL_COLUMN_DEFAULT;
            return Ok(Member::new(sql, self.clause(INSTANT), Impact::Instant, key)
                .param("column", &to.name));
        }
        let place = match position {
            None => String::new(),
            Some(ColumnPosition::First) => " FIRST".to_owned(),
            Some(ColumnPosition::After { column }) => format!(" AFTER {}", ident(column)),
            Some(ColumnPosition::Last) => {
                return Err(refused(
                    "a column is moved last without naming the column before",
                ));
            }
        };
        let sql = format!(
            "MODIFY COLUMN {name} {}{place}",
            definition(to, self.server)
        );

        let retyped = normalize_mysql_type(&from.data_type) != normalize_mysql_type(&to.data_type);
        let types = (
            ColumnType::parse(&from.data_type),
            ColumnType::parse(&to.data_type),
        );
        let (grows, appends) = match &types {
            (Some(a), Some(b)) if retyped => (grows_in_place(a, b, to), appends_labels(a, b)),
            _ => (false, false),
        };
        let copies_type = retyped && !grows && !appends;
        let renullable = from.nullable != to.nullable;
        let numbering = from.auto_increment != to.auto_increment;
        let regenerated = from.generated != to.generated;
        let recoded = from.charset != to.charset || from.collation != to.collation;
        let copies_generated = to.generated.as_ref().is_some_and(|g| {
            retyped
                || renullable
                || position.is_some()
                || g.stored && !supports(self.server, STORED_IN_PLACE)
        });
        let (impact, key) = if numbering {
            (Impact::Locking, explain::MYSQL_COLUMN_AUTO_INCREMENT)
        } else if copies_type {
            (Impact::Locking, explain::MYSQL_COLUMN_TYPE)
        } else if regenerated || recoded || copies_generated {
            (Impact::Locking, explain::MYSQL_COLUMN_DEFINITION)
        } else if renullable && to.nullable {
            (Impact::Rewrite, explain::MYSQL_COLUMN_NULLABLE)
        } else if renullable {
            (Impact::Rewrite, explain::MYSQL_COLUMN_NOT_NULL)
        } else if position.is_some() {
            (Impact::Rewrite, explain::MYSQL_COLUMN_POSITION)
        } else if appends {
            (Impact::Instant, explain::MYSQL_COLUMN_LABELS)
        } else if grows || from.comment != to.comment || from == to {
            (Impact::InPlace, explain::MYSQL_COLUMN_METADATA)
        } else {
            (Impact::Instant, explain::MYSQL_COLUMN_DEFAULT)
        };
        let clause = match impact {
            Impact::Instant => self.clause(INSTANT),
            _ => Clause::InPlace,
        };
        let loses = renullable && !to.nullable
            || retyped && is_narrowing(&from.data_type, &to.data_type)
            || from.charset != to.charset
            || regenerated
            // A row holding 0 is given a number.
            || to.auto_increment && !from.auto_increment;
        let mut member = Member::new(sql, clause, impact, key)
            .param("column", &to.name)
            .data_loss_if(loses);
        if copies_type {
            member = member
                .param("from", &from.data_type)
                .param("to", &to.data_type);
        }
        Ok(member)
    }

    fn set_option(&self, option: &TableOption) -> NcResult<Member> {
        let instant = |sql: String, key| Member::new(sql, Clause::InPlace, Impact::Instant, key);
        Ok(match option {
            TableOption::DefaultCharset { charset, collation } => {
                let options = charset_options(Some(charset), collation.as_ref(), self.server);
                instant(options.join(" "), explain::MYSQL_DEFAULT_CHARSET).param("charset", charset)
            }
            TableOption::Comment { comment } => instant(
                format!(
                    "COMMENT={}",
                    comment_literal(comment.as_deref().unwrap_or_default())
                ),
                explain::MYSQL_TABLE_COMMENT,
            ),
            TableOption::AutoIncrement { value } => instant(
                format!("AUTO_INCREMENT={value}"),
                explain::MYSQL_TABLE_AUTO_INCREMENT,
            )
            .param("value", value),
            // Only another engine is a change, and that copies the table.
            TableOption::Engine { engine } => Member::new(
                format!("ENGINE={}", word(engine)),
                Clause::InPlace,
                Impact::Locking,
                explain::MYSQL_ENGINE,
            )
            .param("engine", engine)
            .data_loss_if(!keeps_rows(engine)),
            TableOption::Tablespace { .. } => {
                return Err(refused("the tablespace of a MySQL table is not set here"));
            }
        })
    }

    fn convert_charset(&self, charset: &str, collation: Option<&str>, own: &[String]) -> Member {
        let mut sql = format!(
            "CONVERT TO CHARACTER SET {}",
            charset_name(charset, self.server)
        );
        if let Some(collation) = collation {
            sql.push_str(&format!(
                " COLLATE {}",
                charset_name(collation, self.server)
            ));
        }
        let key = if own.is_empty() {
            explain::MYSQL_CONVERT_CHARSET
        } else {
            explain::MYSQL_CONVERT_CHARSET_COLUMNS
        };
        Member::new(sql, Clause::InPlace, Impact::Locking, key)
            .param("charset", charset)
            .param("columns", own.join(", "))
            .data_loss_if(true)
    }
}

/// Whether the engine stores rows and keeps them over a restart. `BLACKHOLE`
/// drops them and `MEMORY` forgets them; one not listed is not trusted.
fn keeps_rows(engine: &str) -> bool {
    const ENGINES: [&str; 8] = [
        "innodb",
        "myisam",
        "aria",
        "archive",
        "csv",
        "rocksdb",
        "ndb",
        "ndbcluster",
    ];
    ENGINES.contains(&engine.to_ascii_lowercase().as_str())
}

/// Whether `ALTER COLUMN .. SET DEFAULT` (or `DROP DEFAULT`) says it all: it
/// leaves the rest of the column alone. It takes a constant or an expression
/// in parentheses, not `CURRENT_TIMESTAMP`, and no NULL where a column type
/// has no default.
fn sets_default_only(from: &Column, to: &Column, position: Option<&ColumnPosition>) -> bool {
    let same_otherwise = Column {
        default: to.default.clone(),
        ..from.clone()
    } == *to;
    let settable = match &to.default {
        Some(ColumnDefault::Literal { .. }) => true,
        Some(ColumnDefault::Expression { sql }) => {
            let sql = sql.trim_start().to_ascii_lowercase();
            sql.starts_with(|c: char| c == '(' || c == '\'' || c.is_ascii_digit())
                || sql.starts_with("b'")
                || sql.starts_with("x'")
        }
        None => {
            let base = base_type(&to.data_type);
            let base = base.as_str();
            !to.nullable
                || !(base == "json" || text_capacity(base).is_some() || GEOMETRIES.contains(&base))
        }
    };
    position.is_none() && from != to && same_otherwise && to.generated.is_none() && settable
}

/// The engine a change moves `table` to.
fn new_engine<'a>(change: &'a SchemaChange, table: &TableRef) -> Option<&'a str> {
    match change {
        SchemaChange::AlterTable {
            table: t,
            change:
                TableChange::SetOption {
                    option: TableOption::Engine { engine },
                },
            ..
        } if t == table => Some(engine),
        _ => None,
    }
}

/// Whether the change at `at` runs on an InnoDB table, as far as the engine
/// changes of the diff tell: the last one before it, or else the next one,
/// which moves the table to InnoDB only from another engine.
fn runs_on_innodb(changes: &[SchemaChange], at: usize, table: &TableRef) -> bool {
    let is_innodb = |engine: &str| engine.eq_ignore_ascii_case("innodb");
    let (before, after) = changes.split_at(at);
    if let Some(engine) = before.iter().rev().find_map(|c| new_engine(c, table)) {
        return is_innodb(engine);
    }
    let next = after.iter().find_map(|c| new_engine(c, table));
    !next.is_some_and(is_innodb)
}

/// One `ALTER TABLE` of `changes`: a single change or a group. A group runs
/// the way its most demanding member needs, carries the strongest label and
/// is explained as its last member. On a table that is not InnoDB nothing is
/// promised to run online.
fn alter_table(
    table: &TableRef,
    changes: &[&TableChange],
    innodb: bool,
    opts: &DdlOptions,
) -> NcResult<DdlStatement> {
    let members = |allow_instant| -> NcResult<Vec<Member>> {
        let renderer = Renderer {
            server: &opts.server,
            allow_instant,
        };
        changes.iter().map(|c| renderer.member(c)).collect()
    };
    let mut parts = members(innodb)?;
    let instant = parts.iter().all(|m| m.clause == Clause::Instant);
    if !instant {
        // What is instant alone may rebuild the table in place.
        parts = members(false)?;
    }
    let clause = match (opts.lock_mode, instant) {
        (LockMode::AllowLocking, _) => "",
        (LockMode::Safe, true) => ", ALGORITHM=INSTANT",
        (LockMode::Safe, false) => ", ALGORITHM=INPLACE, LOCK=NONE",
    };
    let sql: Vec<&str> = parts.iter().map(|m| m.statement.sql.as_str()).collect();
    let sql = format!(
        "ALTER TABLE {} {}{clause}",
        MySqlDialect.qualified(table),
        sql.join(", ")
    );
    let statements = || parts.iter().map(|m| &m.statement);
    let impact = statements().map(|s| s.impact).max();
    let data_loss = statements().any(|s| s.data_loss);
    let requires_lock = statements().any(|s| s.requires_lock);
    let last = parts.pop().ok_or_else(|| refused("an empty group"))?;
    let mut statement = DdlStatement {
        sql,
        impact: impact.unwrap_or(last.statement.impact),
        data_loss,
        requires_lock,
        ..last.statement
    };
    if !innodb && statement.impact < Impact::Locking {
        statement.impact = Impact::Locking;
        statement.explain_key = explain::MYSQL_OTHER_ENGINE.to_owned();
    }
    Ok(statement)
}

/// The keys and checks inside `CREATE TABLE`.
fn inline_keys(table: &Table) -> NcResult<Vec<String>> {
    let none = table.primary_key.is_none()
        && table.indexes.is_empty()
        && table.foreign_keys.is_empty()
        && table.checks.is_empty();
    if none {
        Ok(Vec::new())
    } else {
        Err(keys_not_rendered())
    }
}

fn create_table(table: &Table, server: &ServerVersion) -> NcResult<DdlStatement> {
    let mut lines: Vec<String> = table
        .columns
        .iter()
        .map(|c| format!("{} {}", ident(&c.name), definition(c, server)))
        .collect();
    lines.extend(inline_keys(table)?);
    let mut sql = format!(
        "CREATE TABLE {} (\n  {}\n)",
        MySqlDialect.qualified(&table.table),
        lines.join(",\n  ")
    );
    let o = &table.options;
    let mut options = Vec::new();
    options.extend(o.engine.as_ref().map(|e| format!("ENGINE={}", word(e))));
    options.extend(charset_options(
        o.charset.as_ref(),
        o.collation.as_ref(),
        server,
    ));
    options.extend(
        o.comment
            .as_ref()
            .map(|c| format!("COMMENT={}", comment_literal(c))),
    );
    options.extend(o.auto_increment.map(|n| format!("AUTO_INCREMENT={n}")));
    for option in options {
        sql.push(' ');
        sql.push_str(&option);
    }
    Ok(table_statement(
        sql,
        explain::MYSQL_CREATE_TABLE,
        &table.table,
    ))
}

/// A statement about a whole table, which MySQL runs on its metadata.
fn table_statement(sql: String, explain_key: &str, table: &TableRef) -> DdlStatement {
    DdlStatement::new(sql, Impact::Instant, explain_key)
        .non_transactional()
        .param("table", &table.name)
}

/// The statements for `diff`, in order: one per change, or per group of
/// changes (adjacent, on one table), which must take effect together.
pub(crate) fn render(diff: &SchemaDiff, opts: &DdlOptions) -> NcResult<Vec<DdlStatement>> {
    let issues = design_issues(diff, &opts.server);
    if !issues.is_empty() {
        let found: Vec<String> = issues
            .iter()
            .map(|i| match i.params.get("column") {
                Some(column) => format!("{} (`{column}`)", i.code),
                None => i.code.clone(),
            })
            .collect();
        return Err(NcError::new(codes::DDL_VALIDATION_FAILED)
            .with_param("count", issues.len())
            .with_detail(found.join(", ")));
    }
    let mut out = Vec::new();
    let mut changes = diff.changes.iter().enumerate().peekable();
    while let Some((at, change)) = changes.next() {
        out.push(match change {
            SchemaChange::CreateTable { table } => create_table(table, &opts.server)?,
            SchemaChange::DropTable { table } => {
                let sql = format!("DROP TABLE {}", MySqlDialect.qualified(table));
                table_statement(sql, explain::MYSQL_DROP_TABLE, table).data_loss()
            }
            SchemaChange::RenameTable { from, to } => {
                let target = TableRef {
                    name: to.clone(),
                    ..from.clone()
                };
                let sql = format!(
                    "RENAME TABLE {} TO {}",
                    MySqlDialect.qualified(from),
                    MySqlDialect.qualified(&target)
                );
                table_statement(sql, explain::MYSQL_RENAME_TABLE, &target).param("from", &from.name)
            }
            SchemaChange::AlterTable {
                table,
                change,
                group,
                ..
            } => {
                let mut members = vec![change];
                let same_group = |next: &(usize, &SchemaChange)| {
                    matches!(next.1, SchemaChange::AlterTable { table: t, group: g, .. }
                        if g.is_some() && g == group && t == table)
                };
                while let Some((_, SchemaChange::AlterTable { change, .. })) =
                    changes.next_if(same_group)
                {
                    members.push(change);
                }
                let innodb = runs_on_innodb(&diff.changes, at, table);
                alter_table(table, &members, innodb, opts)?
            }
        });
    }
    Ok(out)
}

// ----------------------------------------------------------- validation

/// What [`render`] refuses in `diff`: a column it must write out that has an
/// unknown type or something that cannot be repeated. A column the diff
/// leaves alone, or changes without restating it, may have both.
pub(crate) fn design_issues(diff: &SchemaDiff, server: &ServerVersion) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    for change in &diff.changes {
        match change {
            SchemaChange::CreateTable { table } => {
                for c in &table.columns {
                    column_issues(c, &[], server, &mut issues);
                }
                let options = [
                    table.options.partition.as_ref().map(|_| "partition"),
                    table.options.tablespace.as_ref().map(|_| "tablespace"),
                ];
                let names = options
                    .into_iter()
                    .flatten()
                    .chain(table.unsupported.iter().map(String::as_str));
                issues.extend(names.map(option_issue));
            }
            SchemaChange::AlterTable { change, .. } => match change {
                TableChange::AddColumn { column, .. } => {
                    column_issues(column, &[], server, &mut issues);
                }
                TableChange::RenameColumn { column, .. } if !supports(server, RENAME_COLUMN) => {
                    column_issues(column, &[], server, &mut issues);
                }
                TableChange::AlterColumn { from, to, position } => {
                    if sets_default_only(from, to, position.as_ref()) {
                        issues.extend(default_issue(to));
                    } else {
                        column_issues(to, &from.unsupported, server, &mut issues);
                    }
                }
                TableChange::SetOption {
                    option: TableOption::Tablespace { .. },
                } => issues.push(option_issue("tablespace")),
                _ => {}
            },
            SchemaChange::DropTable { .. } | SchemaChange::RenameTable { .. } => {}
        }
    }
    issues
}

fn issue(
    c: Option<&Column>,
    field: Option<&str>,
    code: &str,
    params: &[(&str, &str)],
) -> ValidationIssue {
    ValidationIssue {
        element: c.map(|c| c.id.clone()),
        field: field.map(str::to_owned),
        code: code.to_owned(),
        params: params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

fn option_issue(name: &str) -> ValidationIssue {
    let params = [("kind", "options"), ("name", name)];
    issue(None, Some("option"), codes::DDL_READ_ONLY_ELEMENT, &params)
}

fn attribute_issue(c: &Column, field: Option<&str>, attribute: &str) -> ValidationIssue {
    let params = [("column", c.name.as_str()), ("attribute", attribute)];
    issue(Some(c), field, codes::DDL_UNSUPPORTED_ATTRIBUTE, &params)
}

/// A default that would not stay a default in the statement.
fn default_issue(c: &Column) -> Option<ValidationIssue> {
    let fits = match &c.default {
        None => true,
        Some(ColumnDefault::Literal { value }) if base_type(&c.data_type) == "bit" => {
            !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
        }
        Some(ColumnDefault::Literal { .. }) => true,
        Some(ColumnDefault::Expression { sql }) => is_one_expression(sql),
    };
    (!fits).then(|| attribute_issue(c, Some("default"), "default"))
}

/// The issues of a column that is written out. `also` lists attributes the
/// column has on the server, should the draft no longer mention them.
fn column_issues(
    c: &Column,
    also: &[String],
    server: &ServerVersion,
    issues: &mut Vec<ValidationIssue>,
) {
    if ColumnType::parse(&c.data_type).is_none() {
        let params = [
            ("column", c.name.as_str()),
            ("data_type", c.data_type.as_str()),
        ];
        let code = codes::DDL_INVALID_TYPE;
        issues.push(issue(Some(c), Some("data_type"), code, &params));
    }
    let forgotten = also.iter().filter(|a| !c.unsupported.contains(a));
    for attribute in c.unsupported.iter().chain(forgotten) {
        issues.push(attribute_issue(c, None, attribute));
    }
    if c.identity.is_some() {
        issues.push(attribute_issue(c, None, "identity"));
    }
    issues.extend(default_issue(c));
    let generated = c.generated.as_ref().map(|g| g.expression.as_str());
    if generated.is_some_and(|sql| !is_one_expression(sql)) {
        issues.push(attribute_issue(c, Some("expression"), "generated"));
    }
    if c.on_update
        .as_deref()
        .is_some_and(|s| !is_one_expression(s))
    {
        issues.push(attribute_issue(c, None, "on_update"));
    }
    if base_type(&c.data_type) == "timestamp"
        && !c.nullable
        && c.default.is_none()
        && c.generated.is_none()
        && adds_timestamp_default(server)
    {
        issues.push(attribute_issue(
            c,
            Some("default"),
            "timestamp_without_default",
        ));
    }
}

/// Whether `sql` stays one expression wherever it is put: its quotes and
/// parentheses are closed, and it has no comment (which could hide the rest
/// of the statement), `;` or list.
fn is_one_expression(sql: &str) -> bool {
    let padded = format!("{sql} ");
    let s = padded.as_bytes();
    let mut open = 0usize;
    for (i, _) in unquoted(s) {
        match s[i] {
            b'\'' | b'"' | b'`' if skip_quoted(s, i) > sql.len() => return false,
            b'(' => open += 1,
            b')' if open == 0 => return false,
            b')' => open -= 1,
            b',' if open == 0 => return false,
            b';' | b'#' => return false,
            b'/' if s[i..].starts_with(b"/*") => return false,
            b'-' if s[i..].starts_with(b"--") && s.get(i + 2).is_none_or(|b| *b <= b' ') => {
                return false;
            }
            _ => {}
        }
    }
    open == 0 && !sql.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::TableRef;
    use nc_core::model::{Check, ElementId, Index, IndexPart, PrimaryKey, Table, TableOptions};

    const INPLACE: &str = ", ALGORITHM=INPLACE, LOCK=NONE";
    const INSTANT: &str = ", ALGORITHM=INSTANT";

    fn server(product: SqlProduct, (major, minor, patch): (u16, u16, u16)) -> ServerVersion {
        ServerVersion {
            product,
            major,
            minor,
            patch,
        }
    }

    fn mysql(major: u16, minor: u16, patch: u16) -> ServerVersion {
        server(SqlProduct::MySql, (major, minor, patch))
    }

    fn v5_7() -> ServerVersion {
        mysql(5, 7, 44)
    }

    fn v8_0_36() -> ServerVersion {
        mysql(8, 0, 36)
    }

    /// The columns of the impact table.
    fn matrix() -> [ServerVersion; 6] {
        [
            v5_7(),
            mysql(8, 0, 11),
            mysql(8, 0, 28),
            v8_0_36(),
            mysql(8, 4, 3),
            server(SqlProduct::MariaDb, (10, 11, 6)),
        ]
    }

    fn opts(server: ServerVersion, lock_timeout_secs: u32) -> DdlOptions {
        DdlOptions {
            server,
            lock_mode: LockMode::Safe,
            lock_timeout_secs,
            statement_timeout_secs: None,
        }
    }

    fn tref(name: &str) -> TableRef {
        TableRef {
            database: "shop".into(),
            schema: None,
            name: name.into(),
        }
    }

    fn column(name: &str, data_type: &str) -> Column {
        Column {
            id: ElementId(name.into()),
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default: None,
            auto_increment: false,
            identity: None,
            comment: None,
            charset: None,
            collation: None,
            generated: None,
            on_update: None,
            unsupported: vec![],
        }
    }

    fn with(mut c: Column, edit: impl FnOnce(&mut Column)) -> Column {
        edit(&mut c);
        c
    }

    fn not_null(c: Column) -> Column {
        with(c, |c| c.nullable = false)
    }

    fn literal(value: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Literal {
            value: value.into(),
        })
    }

    fn expression(sql: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Expression { sql: sql.into() })
    }

    fn generated(expression: &str, stored: bool) -> Option<GeneratedColumn> {
        Some(GeneratedColumn {
            expression: expression.into(),
            stored,
        })
    }

    fn after(column: &str) -> ColumnPosition {
        ColumnPosition::After {
            column: column.into(),
        }
    }

    fn add(column: Column, position: ColumnPosition) -> TableChange {
        TableChange::AddColumn { column, position }
    }

    fn change(from: &Column, edit: impl FnOnce(&mut Column)) -> TableChange {
        TableChange::AlterColumn {
            from: from.clone(),
            to: with(from.clone(), edit),
            position: None,
        }
    }

    fn retype(from: &str, to: &str) -> TableChange {
        change(&column("c", from), |c| c.data_type = to.into())
    }

    fn option(option: TableOption) -> TableChange {
        TableChange::SetOption { option }
    }

    fn convert(columns: &[&str]) -> TableChange {
        TableChange::ConvertCharset {
            charset: "utf8mb4".into(),
            collation: Some("utf8mb4_unicode_ci".into()),
            affected_columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    fn alter(change: TableChange) -> SchemaChange {
        in_group(change, None)
    }

    fn in_group(change: TableChange, group: Option<u32>) -> SchemaChange {
        SchemaChange::AlterTable {
            table: tref("orders"),
            has_rows: None,
            change,
            group,
        }
    }

    fn diff(changes: Vec<SchemaChange>) -> SchemaDiff {
        SchemaDiff { changes }
    }

    fn try_render(
        changes: Vec<SchemaChange>,
        server: ServerVersion,
        lock_mode: LockMode,
    ) -> NcResult<Vec<DdlStatement>> {
        let opts = DdlOptions {
            lock_mode,
            ..opts(server, 5)
        };
        MySqlDialect.render_changes(&diff(changes), &opts)
    }

    /// The one statement `change` renders to.
    fn one(change: TableChange, server: ServerVersion) -> DdlStatement {
        let mut s = try_render(vec![alter(change)], server, LockMode::Safe).unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        s.remove(0)
    }

    /// Its SQL after `ALTER TABLE ..`, without the clause.
    fn body(change: TableChange, server: ServerVersion) -> String {
        let sql = one(change, server).sql;
        let sql = sql.strip_prefix("ALTER TABLE `shop`.`orders` ").unwrap();
        let sql = sql.strip_suffix(INPLACE).unwrap_or(sql);
        sql.strip_suffix(INSTANT).unwrap_or(sql).to_owned()
    }

    fn issues(changes: Vec<SchemaChange>, server: ServerVersion) -> Vec<(String, String)> {
        MySqlDialect
            .validate_design(&table(vec![]), &diff(changes), &server)
            .into_iter()
            .map(|i| {
                let params: Vec<String> =
                    i.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
                (i.code, params.join(" "))
            })
            .collect()
    }

    fn table(columns: Vec<Column>) -> Table {
        Table {
            id: ElementId("t".into()),
            table: tref("orders"),
            columns,
            primary_key: None,
            indexes: vec![],
            foreign_keys: vec![],
            checks: vec![],
            options: TableOptions::default(),
            referenced_by: vec![],
            has_rows: Some(false),
            unsupported: vec![],
        }
    }

    fn index(name: &str, column: &str) -> Index {
        Index {
            id: ElementId(name.into()),
            name: name.into(),
            parts: vec![IndexPart {
                column: Some(column.into()),
                expression: None,
                length: None,
                descending: false,
            }],
            unique: false,
            method: None,
            is_constraint: false,
            predicate: None,
            unsupported: vec![],
        }
    }

    fn primary_key(column: &str) -> PrimaryKey {
        PrimaryKey {
            id: ElementId("pk".into()),
            name: None,
            columns: vec![column.into()],
            unsupported: vec![],
        }
    }

    /// Every kind of column and option change, named.
    fn every_change() -> Vec<(&'static str, TableChange)> {
        let c = column("c", "int");
        let note = column("note", "varchar(20)");
        let twice = with(column("twice", "int"), |c| {
            c.generated = generated("`c` * 2", true)
        });
        let moved = |position| TableChange::AlterColumn {
            from: c.clone(),
            to: c.clone(),
            position: Some(position),
        };
        vec![
            ("add last", add(c.clone(), ColumnPosition::Last)),
            ("add first", add(c.clone(), ColumnPosition::First)),
            ("add after", add(c.clone(), after("id"))),
            (
                "add virtual",
                add(
                    with(c.clone(), |c| c.generated = generated("`id` + 1", false)),
                    ColumnPosition::Last,
                ),
            ),
            ("add stored", add(twice.clone(), ColumnPosition::Last)),
            (
                "add auto_increment",
                add(
                    with(not_null(c.clone()), |c| c.auto_increment = true),
                    ColumnPosition::First,
                ),
            ),
            (
                "add expression default",
                add(
                    with(c.clone(), |c| c.default = expression("(1 + 1)")),
                    ColumnPosition::Last,
                ),
            ),
            ("drop", TableChange::DropColumn { column: c.clone() }),
            (
                "rename",
                TableChange::RenameColumn {
                    from: "old".into(),
                    column: c.clone(),
                },
            ),
            (
                "rename stored",
                TableChange::RenameColumn {
                    from: "old".into(),
                    column: twice.clone(),
                },
            ),
            ("set default", change(&c, |c| c.default = literal("5"))),
            (
                "drop default",
                change(
                    &with(not_null(c.clone()), |c| c.default = literal("5")),
                    |c| c.default = None,
                ),
            ),
            (
                "default now",
                change(&column("at", "datetime"), |c| {
                    c.default = expression("CURRENT_TIMESTAMP")
                }),
            ),
            (
                "on update",
                change(&column("at", "datetime"), |c| {
                    c.on_update = Some("CURRENT_TIMESTAMP".into())
                }),
            ),
            ("comment", change(&note, |c| c.comment = Some("hi".into()))),
            (
                "comment of stored",
                change(&twice, |c| c.comment = Some("hi".into())),
            ),
            ("varchar growth", retype("varchar(20)", "varchar(40)")),
            (
                "varchar crossing 255 bytes",
                retype("varchar(20)", "varchar(80)"),
            ),
            ("not null", change(&c, |c| c.nullable = false)),
            (
                "nullable",
                change(&not_null(c.clone()), |c| c.nullable = true),
            ),
            ("type wider", retype("int", "bigint")),
            ("type narrower", retype("bigint", "int")),
            (
                "labels appended",
                retype("enum('a','b')", "enum('a','b','c')"),
            ),
            ("label removed", retype("enum('a','b')", "enum('a')")),
            (
                "auto_increment on",
                change(&not_null(c.clone()), |c| c.auto_increment = true),
            ),
            (
                "auto_increment off",
                change(
                    &with(not_null(c.clone()), |c| c.auto_increment = true),
                    |c| c.auto_increment = false,
                ),
            ),
            (
                "collation",
                change(&note, |c| c.collation = Some("utf8mb4_bin".into())),
            ),
            (
                "charset",
                change(&note, |c| c.charset = Some("latin1".into())),
            ),
            ("move first", moved(ColumnPosition::First)),
            ("move after", moved(after("note"))),
            (
                "default charset",
                option(TableOption::DefaultCharset {
                    charset: "utf8mb4".into(),
                    collation: Some("utf8mb4_bin".into()),
                }),
            ),
            (
                "table comment",
                option(TableOption::Comment {
                    comment: Some("it's".into()),
                }),
            ),
            (
                "auto_increment value",
                option(TableOption::AutoIncrement { value: 100 }),
            ),
            (
                "engine",
                option(TableOption::Engine {
                    engine: "MyISAM".into(),
                }),
            ),
            ("convert", convert(&["note"])),
        ]
    }

    fn named(name: &str) -> TableChange {
        every_change()
            .into_iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("no change {name}"))
            .1
    }

    /// Per server of [`matrix`]: `n` for `ALGORITHM=INSTANT`, `p` for
    /// `ALGORITHM=INPLACE, LOCK=NONE`, then the impact. Where a real 5.7.44,
    /// 8.0.28 or 8.0.46 refuses `p`, the impact is Locking.
    #[test]
    fn mysql_impact_table() {
        const I: Impact = Impact::Instant;
        const P: Impact = Impact::InPlace;
        const R: Impact = Impact::Rewrite;
        const L: Impact = Impact::Locking;
        let same = |impact| [('p', impact); 6];
        let p_then_n = |first, n_from: usize| {
            let mut row = [('n', I); 6];
            row[..n_from].fill(('p', first));
            row
        };
        type Row = (&'static str, [(char, Impact); 6], bool);
        let rows: Vec<Row> = vec![
            ("add last", p_then_n(R, 2), false),
            ("add first", p_then_n(R, 3), false),
            ("add after", p_then_n(R, 3), false),
            ("add virtual", p_then_n(I, 2), false),
            ("add stored", same(L), false),
            ("add auto_increment", same(L), false),
            ("add expression default", same(L), false),
            ("drop", p_then_n(R, 3), true),
            ("rename", p_then_n(P, 2), false),
            (
                "rename stored",
                [('p', L), ('p', P), ('n', I), ('n', I), ('n', I), ('n', I)],
                false,
            ),
            ("set default", p_then_n(I, 2), false),
            ("drop default", p_then_n(I, 2), false),
            ("default now", p_then_n(I, 2), false),
            ("on update", p_then_n(I, 2), false),
            ("comment", same(P), false),
            (
                "comment of stored",
                [('p', L), ('p', L), ('p', P), ('p', P), ('p', P), ('p', P)],
                false,
            ),
            ("varchar growth", same(P), false),
            ("varchar crossing 255 bytes", same(L), false),
            ("not null", same(R), true),
            ("nullable", same(R), false),
            ("type wider", same(L), false),
            ("type narrower", same(L), true),
            ("labels appended", p_then_n(I, 2), false),
            ("label removed", same(L), true),
            // A row holding 0 gets a new number.
            ("auto_increment on", same(L), true),
            ("auto_increment off", same(L), false),
            ("collation", same(L), false),
            ("charset", same(L), true),
            ("move first", same(R), false),
            ("move after", same(R), false),
            ("default charset", same(I), false),
            ("table comment", same(I), false),
            ("auto_increment value", same(I), false),
            ("engine", same(L), false),
            ("convert", same(L), true),
        ];
        let names: Vec<&str> = rows.iter().map(|(n, ..)| *n).collect();
        let all: Vec<&str> = every_change().iter().map(|(n, _)| *n).collect();
        assert_eq!(names, all);
        for (name, expected, data_loss) in rows {
            for (server, (clause, impact)) in matrix().into_iter().zip(expected) {
                let at = format!("{name} on {server:?}");
                let s = one(named(name), server);
                let suffix = if clause == 'n' { INSTANT } else { INPLACE };
                assert!(s.sql.ends_with(suffix), "{at}: {}", s.sql);
                assert_eq!(s.sql.matches("ALGORITHM=").count(), 1, "{at}");
                assert_eq!(s.impact, impact, "{at}");
                assert_eq!(s.data_loss, data_loss, "{at}");
                assert!(!s.transactional && !s.requires_lock, "{at}");
            }
        }
    }

    #[test]
    fn table_statements_carry_no_clause() {
        let columns = vec![not_null(column("id", "int"))];
        let changes = vec![
            SchemaChange::CreateTable {
                table: table(columns),
            },
            SchemaChange::RenameTable {
                from: tref("orders"),
                to: "orders 2".into(),
            },
            SchemaChange::DropTable {
                table: tref("orders"),
            },
        ];
        for server in matrix() {
            let s = try_render(changes.clone(), server, LockMode::Safe).unwrap();
            let sql: Vec<&str> = s.iter().map(|s| s.sql.as_str()).collect();
            assert_eq!(
                sql,
                [
                    "CREATE TABLE `shop`.`orders` (\n  `id` int NOT NULL\n)",
                    "RENAME TABLE `shop`.`orders` TO `shop`.`orders 2`",
                    "DROP TABLE `shop`.`orders`",
                ]
            );
            assert!(s.iter().all(|s| s.impact == Impact::Instant));
            let loss: Vec<bool> = s.iter().map(|s| s.data_loss).collect();
            assert_eq!(loss, [false, false, true]);
        }
    }

    #[test]
    fn create_table_emits_only_the_options_set() {
        let mut t = table(vec![column("a", "int"), column("b", "varchar(20)")]);
        t.options = TableOptions {
            engine: Some("InnoDB".into()),
            charset: Some("utf8mb3".into()),
            collation: Some("utf8mb3_bin".into()),
            comment: Some("a\\b'c".into()),
            auto_increment: Some(7),
            ..TableOptions::default()
        };
        let create = |t: &Table, server| {
            let changes = vec![SchemaChange::CreateTable { table: t.clone() }];
            try_render(changes, server, LockMode::Safe).map(|mut s| s.remove(0).sql)
        };
        assert_eq!(
            create(&t, v5_7()).unwrap(),
            "CREATE TABLE `shop`.`orders` (\n  `a` int NULL,\n  `b` varchar(20) NULL\n) \
             ENGINE=InnoDB DEFAULT CHARSET=utf8 COLLATE=utf8_bin COMMENT='a\\\\b''c' \
             AUTO_INCREMENT=7"
        );
        // What cannot be rendered is refused.
        for edit in [
            (|t| t.options.partition = Some("PARTITION BY HASH (a)".into())) as fn(&mut Table),
            |t| t.options.tablespace = Some("ts".into()),
            |t| t.unsupported.push("row_format=COMPRESSED".into()),
            |t| t.primary_key = Some(primary_key("a")),
            |t| t.indexes.push(index("ix", "a")),
            |t| {
                t.checks.push(Check {
                    id: ElementId("ck".into()),
                    name: "ck".into(),
                    expression: "a > 0".into(),
                    unsupported: vec![],
                })
            },
        ] {
            let mut t = t.clone();
            edit(&mut t);
            assert!(create(&t, v8_0_36()).is_err());
        }
    }

    #[test]
    fn session_setup_sets_lock_wait_timeout_and_backslash_escapes() {
        assert_eq!(
            MySqlDialect.ddl_session_setup(&opts(v8_0_36(), 5)),
            [
                "SET SESSION lock_wait_timeout = 5",
                "SET SESSION sql_mode = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', \
                 @@SESSION.sql_mode, ','), ',NO_BACKSLASH_ESCAPES,', ','))",
            ]
        );
    }

    #[test]
    fn allow_locking_drops_algorithm_and_lock() {
        for server in matrix() {
            for (name, change) in every_change() {
                let safe = one(change.clone(), server.clone());
                let mut s = try_render(vec![alter(change)], server.clone(), LockMode::AllowLocking)
                    .unwrap();
                let s = s.remove(0);
                assert!(!s.sql.contains("ALGORITHM="), "{name}: {}", s.sql);
                assert!(!s.sql.contains("LOCK="), "{name}: {}", s.sql);
                assert!(safe.sql.starts_with(&s.sql), "{name}");
                assert_eq!((s.impact, s.data_loss), (safe.impact, safe.data_loss));
            }
        }
    }

    #[test]
    fn rename_column_57_uses_change_column_with_full_definition() {
        let c = with(not_null(column("total", "decimal(10,2)")), |c| {
            c.default = literal("0.00");
            c.comment = Some("tổng".into());
        });
        let rename = || TableChange::RenameColumn {
            from: "amount".into(),
            column: c.clone(),
        };
        assert_eq!(
            body(rename(), v5_7()),
            "CHANGE COLUMN `amount` `total` decimal(10,2) NOT NULL DEFAULT '0.00' COMMENT 'tổng'"
        );
        assert_eq!(
            body(rename(), mysql(8, 0, 11)),
            "RENAME COLUMN `amount` TO `total`"
        );
    }

    #[test]
    fn modify_column_keeps_collation_on_update_and_comment() {
        let c = with(not_null(column("at", "timestamp(3)")), |c| {
            c.default = expression("CURRENT_TIMESTAMP(3)");
            c.on_update = Some("CURRENT_TIMESTAMP(3)".into());
            c.comment = Some("khi nào".into());
        });
        assert_eq!(
            body(change(&c, |c| c.nullable = true), v5_7()),
            "MODIFY COLUMN `at` timestamp(3) NULL DEFAULT CURRENT_TIMESTAMP(3) \
             ON UPDATE CURRENT_TIMESTAMP(3) COMMENT 'khi nào'"
        );
        let c = with(column("code", "varchar(20)"), |c| {
            c.charset = Some("utf8mb3".into());
            c.collation = Some("utf8mb3_bin".into());
            c.default = literal("x");
            c.comment = Some("mã".into());
        });
        let grow = || change(&c, |c| c.data_type = "varchar(40)".into());
        assert_eq!(
            body(grow(), v8_0_36()),
            "MODIFY COLUMN `code` varchar(40) CHARACTER SET utf8mb3 COLLATE utf8mb3_bin \
             NULL DEFAULT 'x' COMMENT 'mã'"
        );
        for old in [v5_7(), mysql(8, 0, 28)] {
            assert!(body(grow(), old).contains(" CHARACTER SET utf8 COLLATE utf8_bin "));
        }
        let c = with(not_null(column("twice", "bigint unsigned")), |c| {
            c.generated = generated("`qty` * 2", true)
        });
        assert_eq!(
            body(change(&c, |c| c.comment = Some("k".into())), v8_0_36()),
            "MODIFY COLUMN `twice` bigint unsigned GENERATED ALWAYS AS (`qty` * 2) STORED \
             NOT NULL COMMENT 'k'"
        );
        let c = with(not_null(column("id", "int")), |c| c.auto_increment = true);
        let moved = TableChange::AlterColumn {
            from: c.clone(),
            to: c,
            position: Some(after("note")),
        };
        assert_eq!(
            body(moved, v8_0_36()),
            "MODIFY COLUMN `id` int NOT NULL AUTO_INCREMENT AFTER `note`"
        );
    }

    #[test]
    fn redefinition_with_unsupported_attribute_is_refused() {
        let hidden = with(column("c", "int"), |c| {
            c.unsupported = vec!["invisible".into()]
        });
        let retype = change(&hidden, |c| c.data_type = "bigint".into());
        let refused = [(
            codes::DDL_UNSUPPORTED_ATTRIBUTE.to_owned(),
            "attribute=invisible column=c".to_owned(),
        )];
        assert_eq!(issues(vec![alter(retype.clone())], v8_0_36()), refused);
        let e = try_render(vec![alter(retype.clone())], v8_0_36(), LockMode::Safe).unwrap_err();
        assert_eq!(e.code, codes::DDL_VALIDATION_FAILED);
        assert_eq!(e.params["count"], "1");
        // Even when the draft lost the note about it.
        let mut forgotten = retype;
        if let TableChange::AlterColumn { to, .. } = &mut forgotten {
            to.unsupported.clear();
        }
        assert_eq!(issues(vec![alter(forgotten)], v8_0_36()), refused);

        let comment = change(&column("d", "int"), |c| c.comment = Some("x".into()));
        assert_eq!(issues(vec![alter(comment)], v8_0_36()), []);
        // These do not state the definition again.
        let default = change(&hidden, |c| c.default = literal("1"));
        let drop = TableChange::DropColumn {
            column: hidden.clone(),
        };
        let rename = TableChange::RenameColumn {
            from: "b".into(),
            column: hidden,
        };
        for kept in [default, drop, rename.clone()] {
            assert_eq!(issues(vec![alter(kept)], v8_0_36()), []);
        }
        // `CHANGE COLUMN` does.
        assert_eq!(issues(vec![alter(rename)], v5_7()), refused);
    }

    #[test]
    fn invalid_types_are_refused() {
        let add_type = |t: &str| alter(add(column("c", t), ColumnPosition::Last));
        for good in [
            "int",
            "INT(11) unsigned",
            "int(5) unsigned zerofill",
            "tinyint(1)",
            "decimal",
            "decimal(10,2)",
            "double",
            "float(7,3) unsigned",
            "bit(3)",
            "char",
            "varchar(20)",
            "varbinary(20)",
            "mediumtext",
            "longblob",
            "enum('a','it''s','x,y')",
            "set('a')",
            "year",
            "datetime(6)",
            "json",
            "geomcollection",
            "point",
        ] {
            assert_eq!(issues(vec![add_type(good)], v8_0_36()), [], "{good}");
        }
        for bad in [
            "",
            "foo",
            "serial",
            "varchar",
            "varchar(x)",
            "varchar(20",
            "varchar(20) charset latin1",
            "decimal(1,2,3)",
            "text(5)",
            "json(1)",
            "enum",
            "enum()",
            "enum(a)",
            "enum('a)",
            "enum('a\\')",
            "enum('a' 'b')",
            "int unsigned unsigned",
            "varchar(5) unsigned",
            "int, DROP COLUMN b",
            "int NOT NULL",
            "int /* x */",
            "int -- ",
        ] {
            let found = issues(vec![add_type(bad)], v8_0_36());
            assert_eq!(found.len(), 1, "{bad}: {found:?}");
            assert_eq!(found[0].0, codes::DDL_INVALID_TYPE, "{bad}");
            assert_eq!(found[0].1, format!("column=c data_type={bad}"));
        }
    }

    /// An expression that ends its clause could drop a column or comment out
    /// `ALGORITHM` under a harmless label.
    #[test]
    fn expressions_stay_inside_their_clause() {
        let check = |sql: &str| {
            let c = with(column("c", "int"), |c| c.default = expression(sql));
            issues(vec![alter(add(c, ColumnPosition::Last))], v8_0_36())
        };
        for good in [
            "CURRENT_TIMESTAMP",
            "(concat('a;,)#-- ', `x,y`))",
            "b'101'",
            "0xFF00",
            "(1 - -1)",
        ] {
            assert_eq!(check(good), [], "{good}");
        }
        for bad in [
            "",
            "1, DROP COLUMN b",
            "1; DROP TABLE t",
            "(1",
            "1)",
            "1 -- ",
            "1 --",
            "1 #",
            "1 /* x",
            "'a",
            "('a\\')",
        ] {
            assert_eq!(
                check(bad),
                [(
                    codes::DDL_UNSUPPORTED_ATTRIBUTE.to_owned(),
                    "attribute=default column=c".to_owned()
                )],
                "{bad}"
            );
        }
        let c = with(column("c", "int"), |c| {
            c.generated = generated("1) STORED, DROP COLUMN b --", false);
        });
        let found = issues(vec![alter(add(c, ColumnPosition::Last))], v8_0_36());
        assert_eq!(found[0].1, "attribute=generated column=c");
    }

    /// Without `explicit_defaults_for_timestamp` the server would give such a
    /// column `DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP`.
    #[test]
    fn timestamp_without_default_is_refused_on_old_servers() {
        let c = not_null(column("at", "timestamp"));
        let add = |c: &Column| vec![alter(add(c.clone(), ColumnPosition::Last))];
        let refused = "attribute=timestamp_without_default column=at";
        for old in [v5_7(), server(SqlProduct::MariaDb, (10, 6, 18))] {
            assert_eq!(issues(add(&c), old)[0].1, refused);
        }
        for new in [v8_0_36(), server(SqlProduct::MariaDb, (10, 11, 6))] {
            assert_eq!(issues(add(&c), new), []);
        }
        for fine in [
            column("at", "timestamp"),
            with(c, |c| c.default = expression("CURRENT_TIMESTAMP")),
        ] {
            assert_eq!(issues(add(&fine), v5_7()), []);
        }
    }

    #[test]
    fn render_default_literals_escape() {
        let default = |d: Option<ColumnDefault>| {
            body(
                change(&column("c", "varchar(20)"), |c| c.default = d),
                v8_0_36(),
            )
        };
        assert_eq!(
            default(literal("it's")),
            "ALTER COLUMN `c` SET DEFAULT 'it''s'"
        );
        assert_eq!(
            default(literal("C:\\path")),
            "ALTER COLUMN `c` SET DEFAULT _utf8mb4 X'433A5C70617468'"
        );
        assert_eq!(default(literal("")), "ALTER COLUMN `c` SET DEFAULT ''");
        assert_eq!(
            default(expression("(concat('a', `b`))")),
            "ALTER COLUMN `c` SET DEFAULT (concat('a', `b`))"
        );
        let added = with(column("c", "varchar(20)"), |c| c.default = literal("it's"));
        assert_eq!(
            body(add(added, ColumnPosition::Last), v8_0_36()),
            "ADD COLUMN `c` varchar(20) NULL DEFAULT 'it''s'"
        );
        // `DEFAULT '5'` on a bit column is the character 5, 0x35.
        let bit = |v: &str| {
            let c = with(column("c", "bit(8)"), |c| c.default = literal(v));
            add(c, ColumnPosition::Last)
        };
        assert_eq!(
            body(bit("5"), v8_0_36()),
            "ADD COLUMN `c` bit(8) NULL DEFAULT 5"
        );
        assert_eq!(
            issues(vec![alter(bit("a"))], v8_0_36())[0].1,
            "attribute=default column=c"
        );
    }

    #[test]
    fn removing_a_default() {
        let drop = |c: Column| change(&with(c, |c| c.default = literal("1")), |c| c.default = None);
        // `DROP DEFAULT` would leave a nullable column without any default,
        // so that an INSERT that leaves it out fails.
        assert_eq!(
            body(drop(column("c", "int")), v5_7()),
            "ALTER COLUMN `c` SET DEFAULT NULL"
        );
        assert_eq!(
            body(drop(not_null(column("c", "int"))), v5_7()),
            "ALTER COLUMN `c` DROP DEFAULT"
        );
        // Error 1101 for `SET DEFAULT NULL`.
        assert_eq!(
            body(drop(column("c", "json")), v8_0_36()),
            "MODIFY COLUMN `c` json NULL"
        );
        // `SET DEFAULT CURRENT_TIMESTAMP` is a syntax error.
        assert_eq!(
            body(named("default now"), v8_0_36()),
            "MODIFY COLUMN `at` datetime NULL DEFAULT CURRENT_TIMESTAMP"
        );
    }

    #[test]
    fn varchar_growth_depends_on_the_charset() {
        let impact = |charset: Option<&str>, from: u32, to: u32| {
            let c = with(column("c", &format!("varchar({from})")), |c| {
                c.charset = charset.map(str::to_owned)
            });
            let grow = change(&c, |c| c.data_type = format!("varchar({to})"));
            one(grow, v8_0_36()).impact
        };
        assert_eq!(impact(Some("utf8mb4"), 20, 63), Impact::InPlace);
        assert_eq!(impact(Some("utf8mb4"), 20, 64), Impact::Locking);
        assert_eq!(impact(Some("utf8mb4"), 64, 200), Impact::InPlace);
        assert_eq!(impact(Some("utf8mb3"), 20, 85), Impact::InPlace);
        assert_eq!(impact(Some("utf8mb3"), 20, 86), Impact::Locking);
        assert_eq!(impact(Some("latin1"), 20, 255), Impact::InPlace);
        assert_eq!(impact(Some("latin1"), 100, 300), Impact::Locking);
        // The table's charset is not known here: every one must agree.
        assert_eq!(impact(None, 20, 63), Impact::InPlace);
        assert_eq!(impact(None, 20, 64), Impact::Locking);
        assert_eq!(impact(None, 100, 200), Impact::Locking);
        assert_eq!(impact(None, 256, 500), Impact::InPlace);
        // A collation of its own names the charset.
        let c = with(column("c", "varchar(100)"), |c| {
            c.collation = Some("utf8mb4_bin".into())
        });
        let grow = change(&c, |c| c.data_type = "varchar(200)".into());
        assert_eq!(one(grow, v8_0_36()).impact, Impact::InPlace);
        assert_eq!(
            one(retype("varbinary(100)", "varbinary(200)"), v8_0_36()).impact,
            Impact::InPlace
        );
    }

    #[test]
    fn enum_and_set_labels() {
        let labels = |kind: &str, n: usize| {
            let list: Vec<String> = (0..n).map(|i| format!("'l{i}'")).collect();
            format!("{kind}({})", list.join(","))
        };
        let of = |from: &str, to: &str| {
            let s = one(retype(from, to), v8_0_36());
            (s.impact, s.data_loss)
        };
        let appended = (Impact::Instant, false);
        assert_eq!(of("enum('a')", "enum('a','b')"), appended);
        assert_eq!(of("set('a')", "set('a','b')"), appended);
        // The same label, escaped in another way.
        assert_eq!(of("enum('it\\'s')", "enum('it''s','b')"), appended);
        for (from, to) in [(("enum", 255), 256), (("set", 8), 9), (("set", 32), 33)] {
            assert_eq!(
                of(&labels(from.0, from.1), &labels(from.0, to)),
                (Impact::Locking, false),
                "{from:?} to {to}"
            );
        }
        assert_eq!(of(&labels("set", 33), &labels("set", 64)), appended);
        // Inserted before the end: the values keep their labels.
        assert_eq!(
            of("enum('a','b')", "enum('a','x','b')"),
            (Impact::Locking, false)
        );
        for to in ["enum('a')", "enum('b','a')", "enum('a','B')"] {
            assert_eq!(of("enum('a','b')", to), (Impact::Locking, true), "{to}");
        }
    }

    #[test]
    fn narrowing() {
        for (from, to) in [
            ("varchar(20)", "varchar(10)"),
            ("char(20)", "varchar(10)"),
            ("varchar(20)", "char(20)"),
            ("varbinary(20)", "varbinary(10)"),
            ("decimal(10,2)", "decimal(9,2)"),
            ("decimal(10,2)", "decimal(10,1)"),
            ("decimal(10,2)", "decimal(10,3)"),
            ("bigint", "int"),
            ("int", "int unsigned"),
            ("bigint unsigned", "bigint"),
            ("int", "decimal(20,0)"),
            ("double", "float"),
            ("double", "double(5,2)"),
            ("bit(8)", "bit(7)"),
            ("text", "varchar(1000)"),
            ("longtext", "text"),
            ("varchar(300)", "tinytext"),
            ("varchar(20)", "varbinary(80)"),
            ("varchar(20)", "int"),
            ("datetime(6)", "datetime(3)"),
            ("datetime", "date"),
            ("datetime", "timestamp"),
            ("enum('a')", "varchar(5)"),
            ("geometry", "point"),
            ("json", "text"),
            ("int", "nonsense"),
        ] {
            assert!(is_narrowing(from, to), "{from} to {to}");
        }
        for (from, to) in [
            ("int(11)", "int"),
            ("int", "bigint"),
            ("int unsigned", "bigint"),
            ("varchar(20)", "varchar(40)"),
            ("char(20)", "varchar(20)"),
            ("varchar(300)", "text"),
            ("binary(16)", "blob"),
            ("text", "mediumtext"),
            ("decimal(10,2)", "decimal(12,4)"),
            ("float", "double"),
            ("bit(7)", "bit(8)"),
            ("datetime", "datetime(6)"),
            ("enum('a','b')", "enum('a','b','c')"),
            ("point", "geometry"),
        ] {
            assert!(!is_narrowing(from, to), "{from} to {to}");
        }
    }

    /// An engine change tells what the changes around it run on.
    #[test]
    fn labels_around_an_engine_change() {
        let impacts = |engine: &str| {
            let engine = engine.into();
            let changes = vec![
                alter(named("comment")),
                alter(option(TableOption::Engine { engine })),
                alter(named("add last")),
            ];
            let s = try_render(changes, v8_0_36(), LockMode::Safe).unwrap();
            assert!(s[1].sql.contains(" ENGINE="));
            s.into_iter()
                .map(|s| (s.impact, s.sql.ends_with(INSTANT), s.explain_key))
                .collect::<Vec<_>>()
        };
        let other = explain::MYSQL_OTHER_ENGINE.to_owned();
        let engine = (Impact::Locking, false, explain::MYSQL_ENGINE.to_owned());
        assert_eq!(
            impacts("MyISAM"),
            [
                (
                    Impact::InPlace,
                    false,
                    explain::MYSQL_COLUMN_METADATA.to_owned()
                ),
                engine.clone(),
                (Impact::Locking, false, other.clone()),
            ]
        );
        assert_eq!(
            impacts("InnoDB"),
            [
                (Impact::Locking, false, other),
                engine,
                (
                    Impact::Instant,
                    true,
                    explain::MYSQL_ADD_COLUMN_INSTANT.to_owned()
                ),
            ]
        );
    }

    #[test]
    fn engines_that_do_not_keep_rows_lose_data() {
        let loses = |engine: &str| {
            let engine = engine.into();
            one(option(TableOption::Engine { engine }), v8_0_36()).data_loss
        };
        assert!(loses("BLACKHOLE") && loses("MEMORY") && loses("Unheard_of"));
        assert!(!loses("innodb") && !loses("MyISAM") && !loses("Aria"));
    }

    #[test]
    fn render_quotes_weird_identifiers_mysql() {
        for (name, quoted) in [
            ("order", "`order`"),
            ("tên khách", "`tên khách`"),
            ("a`b", "`a``b`"),
        ] {
            let c = not_null(column(name, "int"));
            let mut changes: Vec<TableChange> = vec![
                add(c.clone(), after(name)),
                TableChange::DropColumn { column: c.clone() },
                TableChange::RenameColumn {
                    from: name.into(),
                    column: c.clone(),
                },
                change(&c, |c| c.default = literal("1")),
                change(&c, |c| c.comment = Some("x".into())),
                TableChange::AlterColumn {
                    from: c.clone(),
                    to: c.clone(),
                    position: Some(after(name)),
                },
            ];
            let with_column = changes.len();
            changes.extend([
                option(TableOption::Comment { comment: None }),
                convert(&[name]),
            ]);
            let target = tref(name);
            let mut all: Vec<SchemaChange> = changes
                .into_iter()
                .map(|change| SchemaChange::AlterTable {
                    table: target.clone(),
                    has_rows: None,
                    change,
                    group: None,
                })
                .collect();
            all.push(SchemaChange::CreateTable {
                table: Table {
                    table: target.clone(),
                    ..table(vec![c])
                },
            });
            all.push(SchemaChange::RenameTable {
                from: target.clone(),
                to: name.into(),
            });
            all.push(SchemaChange::DropTable { table: target });
            for server in [v5_7(), v8_0_36()] {
                let s = try_render(all.clone(), server, LockMode::Safe).unwrap();
                for (i, s) in s.iter().enumerate() {
                    let at = format!("{} {}", i, s.sql);
                    assert!(s.sql.contains(&format!(" `shop`.{quoted}")), "{at}");
                    // All backticks belong to quoted names.
                    let rest = s.sql.replace("`shop`", "").replace(quoted, "");
                    assert!(!rest.contains('`'), "{at}");
                    if i < with_column {
                        let uses = s.sql.matches(quoted).count();
                        assert!(uses >= 2, "{at}");
                    }
                }
            }
        }
        // A charset or engine is a bare word or quoted as a name.
        let engine = option(TableOption::Engine {
            engine: "x, DROP COLUMN b".into(),
        });
        assert_eq!(body(engine, v8_0_36()), "ENGINE=`x, DROP COLUMN b`");
    }

    #[test]
    fn ddl_failure_maps_1845_1846_1205() {
        let failure = |code: &str, server_code: Option<&str>| {
            let mut e = NcError::new(code);
            if let Some(c) = server_code {
                e = e.with_param("server_code", c);
            }
            MySqlDialect.ddl_failure(&e)
        };
        let server = codes::DB_SERVER_ERROR;
        assert_eq!(
            failure(server, Some("1845")),
            DdlFailure::AlgorithmUnsupported
        );
        assert_eq!(
            failure(server, Some("1846")),
            DdlFailure::AlgorithmUnsupported
        );
        assert_eq!(failure(server, Some("1205")), DdlFailure::LockTimeout);
        assert_eq!(failure(server, Some("1064")), DdlFailure::Other);
        assert_eq!(failure(server, None), DdlFailure::Other);
        assert_eq!(
            failure(codes::DB_NOT_IMPLEMENTED, Some("1845")),
            DdlFailure::Other
        );
    }

    #[test]
    fn change_group_renders_as_one_alter_table() {
        let grow = || retype("int", "bigint");
        let drop = || TableChange::DropColumn {
            column: column("old", "int"),
        };
        let s = try_render(
            vec![
                in_group(named("add last"), Some(1)),
                in_group(grow(), Some(1)),
                in_group(named("add last"), Some(2)),
                in_group(drop(), Some(2)),
                in_group(named("comment"), None),
            ],
            v8_0_36(),
            LockMode::Safe,
        )
        .unwrap();
        let sql: Vec<&str> = s.iter().map(|s| s.sql.as_str()).collect();
        assert_eq!(
            sql,
            [
                "ALTER TABLE `shop`.`orders` ADD COLUMN `c` int NULL, \
                 MODIFY COLUMN `c` bigint NULL, ALGORITHM=INPLACE, LOCK=NONE",
                "ALTER TABLE `shop`.`orders` ADD COLUMN `c` int NULL, \
                 DROP COLUMN `old`, ALGORITHM=INSTANT",
                "ALTER TABLE `shop`.`orders` MODIFY COLUMN `note` varchar(20) NULL \
                 COMMENT 'hi', ALGORITHM=INPLACE, LOCK=NONE",
            ]
        );
        assert_eq!(
            (s[0].impact, s[0].data_loss, s[0].explain_key.as_str()),
            (Impact::Locking, false, explain::MYSQL_COLUMN_TYPE)
        );
        assert_eq!(s[0].params["to"], "bigint");
        assert_eq!((s[1].impact, s[1].data_loss), (Impact::Instant, true));
    }

    /// Adding a column is instant alone; under another member's `INPLACE` it
    /// rebuilds the table.
    #[test]
    fn group_impact_follows_the_group_clause() {
        let s = try_render(
            vec![
                in_group(named("add last"), Some(1)),
                in_group(named("comment"), Some(1)),
            ],
            v8_0_36(),
            LockMode::Safe,
        )
        .unwrap();
        assert!(s[0].sql.ends_with(INPLACE));
        assert_eq!(s[0].impact, Impact::Rewrite);
    }

    #[test]
    fn key_changes_are_refused_not_skipped() {
        let key = || TableChange::AddIndex {
            index: index("ix", "c"),
        };
        for changes in [
            vec![alter(key())],
            vec![
                in_group(named("add last"), Some(1)),
                in_group(key(), Some(1)),
            ],
        ] {
            let e = try_render(changes, v8_0_36(), LockMode::Safe).unwrap_err();
            assert_eq!(e.code, codes::DB_NOT_IMPLEMENTED);
            assert_eq!(e.params["what"], "render_changes");
        }
    }

    #[test]
    fn what_mysql_cannot_do_is_refused() {
        let identity = with(column("c", "int"), |c| {
            c.identity = Some(nc_core::model::IdentityKind::Always)
        });
        let to_last = TableChange::AlterColumn {
            from: column("c", "int"),
            to: column("c", "int"),
            position: Some(ColumnPosition::Last),
        };
        for change in [
            add(identity, ColumnPosition::Last),
            option(TableOption::Tablespace {
                tablespace: "ts".into(),
            }),
            to_last,
        ] {
            let e = try_render(vec![alter(change)], v8_0_36(), LockMode::Safe).unwrap_err();
            assert_eq!(e.code, codes::DDL_VALIDATION_FAILED);
        }
    }

    #[test]
    fn explanations_name_what_they_are_about() {
        let s = one(convert(&["note", "code"]), v8_0_36());
        assert_eq!(s.explain_key, explain::MYSQL_CONVERT_CHARSET_COLUMNS);
        assert_eq!(s.params["columns"], "note, code");
        assert_eq!(s.params["charset"], "utf8mb4");
        assert_eq!(
            one(convert(&[]), v8_0_36()).explain_key,
            explain::MYSQL_CONVERT_CHARSET
        );
        for (name, change) in every_change() {
            let s = one(change, v8_0_36());
            if s.explain_key.contains("column") && !name.starts_with("convert") {
                assert!(s.params.contains_key("column"), "{name}: {s:?}");
            }
        }
    }

    /// Every kind of change, per version: what each turns into.
    #[test]
    fn render_snapshots_mysql_57_80_84() {
        let mut t = table(vec![
            with(not_null(column("id", "int")), |c| {
                c.comment = Some("mã".into())
            }),
            with(column("note", "varchar(20)"), |c| {
                c.charset = Some("utf8mb3".into());
                c.collation = Some("utf8mb3_bin".into());
            }),
        ]);
        t.options.engine = Some("InnoDB".into());
        t.options.charset = Some("utf8mb4".into());
        let mut changes = vec![SchemaChange::CreateTable { table: t }];
        changes.extend(every_change().into_iter().map(|(_, c)| alter(c)));
        changes.push(in_group(named("add auto_increment"), Some(1)));
        changes.push(in_group(named("type wider"), Some(1)));
        changes.push(SchemaChange::RenameTable {
            from: tref("orders"),
            to: "invoices".into(),
        });
        changes.push(SchemaChange::DropTable {
            table: tref("orders"),
        });
        for (name, server) in [("5_7", v5_7()), ("8_0", v8_0_36()), ("8_4", mysql(8, 4, 3))] {
            let text: String = try_render(changes.clone(), server, LockMode::Safe)
                .unwrap()
                .iter()
                .map(|s| {
                    let loss = if s.data_loss { " data_loss" } else { "" };
                    let params: Vec<String> =
                        s.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    format!(
                        "-- {:?}{loss} {} [{}]\n{};\n",
                        s.impact,
                        s.explain_key,
                        params.join(" "),
                        s.sql
                    )
                })
                .collect();
            insta::assert_snapshot!(format!("mysql_{name}"), text);
        }
    }
}
