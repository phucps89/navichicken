//! The SQL of column and table option changes.

use nc_core::ddl::{DdlStatement, Impact, ServerVersion, SqlProduct, explain};
use nc_core::model::{
    Column, ColumnDefault, ColumnPosition, GeneratedColumn, TableChange, TableOption,
};
use nc_core::{NcResult, SqlDialect, Value};

use super::online::{
    Clause, IN_PLACE_8_0, INSTANT, INSTANT_ANY_COLUMN, INSTANT_RENAME, Online, Prediction,
    RENAME_COLUMN, UTF8MB3_NAMES, supports,
};
use super::refused;
use super::table::{TableState, is_virtual};
use super::types::{
    ColumnType, GEOMETRIES, appends_labels, base_of, grows_in_place, has_charset, is_narrowing,
    text_capacity,
};
use crate::dialect::MySqlDialect;
use crate::model::{charset_of, normalize_mysql_type};

pub(super) fn ident(name: &str) -> String {
    MySqlDialect.quote_ident(name)
}

/// A charset, collation or engine: as it is when it is a plain word, quoted
/// otherwise, for the server to refuse.
pub(crate) fn word(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if !name.is_empty() && name.chars().all(plain) {
        name.to_owned()
    } else {
        ident(name)
    }
}

/// A charset or collation under the name the server knows: the model says
/// `utf8mb3` for what older ones call `utf8`.
pub(crate) fn charset_name(name: &str, server: &ServerVersion) -> String {
    match name.strip_prefix("utf8mb3") {
        Some(rest) if !supports(server, UTF8MB3_NAMES) => word(&format!("utf8{rest}")),
        _ => word(name),
    }
}

/// A comment, where the grammar takes no hexadecimal literal (which
/// [`SqlDialect::render_literal`] uses for a backslash). The string ends at
/// the same place with and without `NO_BACKSLASH_ESCAPES`.
pub(super) fn comment_literal(comment: &str) -> String {
    let escaped = comment
        .replace('\\', "\\\\")
        .replace('\'', "''")
        .replace('\0', "\\0");
    format!("'{escaped}'")
}

fn default_sql(c: &Column) -> Option<String> {
    Some(match c.default.as_ref()? {
        // A quoted `1` would be the bits of the character.
        ColumnDefault::Literal { value } if base_of(&c.data_type) == "bit" => value.clone(),
        ColumnDefault::Literal { value } => {
            MySqlDialect.render_literal(&Value::Text(value.clone()))
        }
        ColumnDefault::Expression { sql } => sql.clone(),
    })
}

/// Everything about a column but its name.
pub(super) fn definition(c: &Column, server: &ServerVersion) -> String {
    let mut sql = normalize_mysql_type(&c.data_type);
    let mut push = |part: &str| {
        sql.push(' ');
        sql.push_str(part);
    };
    // A text column that gets another type still has both in the draft.
    let is_text = has_charset(&c.data_type);
    if let Some(charset) = c.charset.as_ref().filter(|_| is_text) {
        push(&format!("CHARACTER SET {}", charset_name(charset, server)));
    }
    if let Some(collation) = c.collation.as_ref().filter(|_| is_text) {
        push(&format!("COLLATE {}", charset_name(collation, server)));
    }
    if let Some(GeneratedColumn { expression, stored }) = &c.generated {
        let kind = if *stored { "STORED" } else { "VIRTUAL" };
        push(&format!("GENERATED ALWAYS AS ({expression}) {kind}"));
    }
    // MariaDB has no NULL or NOT NULL on a generated column, and NOT NULL on
    // one is refused ([`super::design_issues`]). Elsewhere it is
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

/// Where `MODIFY` or `CHANGE COLUMN` puts the column: nowhere else when
/// `None`. `Last` names no column to follow, which no diff gives.
pub(super) fn moved_to(position: Option<&ColumnPosition>) -> NcResult<String> {
    Ok(match position {
        None => String::new(),
        Some(ColumnPosition::First) => " FIRST".to_owned(),
        Some(ColumnPosition::After { column }) => format!(" AFTER {}", ident(column)),
        Some(ColumnPosition::Last) => {
            return Err(refused(
                "a column is moved last without naming the column before",
            ));
        }
    })
}

pub(super) fn charset_options(
    charset: Option<&String>,
    collation: Option<&String>,
    server: &ServerVersion,
) -> Vec<String> {
    let charset = charset.map(|c| format!("DEFAULT CHARSET={}", charset_name(c, server)));
    let collation = collation.map(|c| format!("COLLATE={}", charset_name(c, server)));
    charset.into_iter().chain(collation).collect()
}

/// One change as a part of an `ALTER TABLE`.
pub(super) struct Member {
    /// `sql` is what follows the table name, without the clause.
    pub(super) statement: DdlStatement,
    pub(super) clause: Clause,
}

impl Member {
    /// `explain_key` is for a change that runs as it should; one the table
    /// keeps from that says so instead.
    pub(super) fn new(sql: String, prediction: Prediction, explain_key: &'static str) -> Self {
        let key = prediction.blocked.unwrap_or(explain_key);
        Self {
            statement: DdlStatement::new(sql, prediction.impact, key).non_transactional(),
            clause: prediction.clause,
        }
    }

    pub(super) fn param(mut self, name: &str, value: impl ToString) -> Self {
        self.statement = self.statement.param(name, value);
        self
    }

    pub(super) fn data_loss_if(mut self, loss: bool) -> Self {
        self.statement.data_loss |= loss;
        self
    }

    pub(super) fn requires_lock_if(mut self, lock: bool) -> Self {
        self.statement.requires_lock |= lock;
        self
    }
}

/// Renders the members of one `ALTER TABLE`.
pub(super) struct Renderer<'a>(pub(super) Online<'a>);

impl Renderer<'_> {
    /// Keys and constraints are rendered in [`super::keys`].
    pub(super) fn member(&self, change: &TableChange) -> NcResult<Member> {
        let table = self.0.table;
        let shifts_virtual = table.is_some_and(|t| t.shifts_virtual_column(change));
        match change {
            TableChange::AddColumn { column, position } => {
                Ok(self.add_column(column, position, shifts_virtual))
            }
            TableChange::DropColumn { column } => Ok(self.drop_column(column, shifts_virtual)),
            TableChange::RenameColumn { from, column } => Ok(self.rename_column(from, column)),
            TableChange::AlterColumn { from, to, position } => {
                self.alter_column(from, to, position.as_ref(), shifts_virtual)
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
            | TableChange::DropCheck { .. } => self.key_member(change),
        }
    }

    fn add_column(&self, c: &Column, position: &ColumnPosition, shifts_virtual: bool) -> Member {
        let place = match position {
            ColumnPosition::First => " FIRST".to_owned(),
            ColumnPosition::After { column } => format!(" AFTER {}", ident(column)),
            ColumnPosition::Last => String::new(),
        };
        let definition = definition(c, self.0.server);
        let sql = format!("ADD COLUMN {} {definition}{place}", ident(&c.name));
        let last = match self.0.table {
            Some(table) => table.is_last(position),
            None => *position == ColumnPosition::Last,
        };
        // These fill in a value for each row, by copying the table.
        let is_stored = c.generated.as_ref().is_some_and(|g| g.stored);
        let computes_default = matches!(
            &c.default,
            Some(ColumnDefault::Expression { sql }) if sql.trim_start().starts_with('(')
        );
        let prediction = if c.auto_increment || is_stored || computes_default {
            Prediction::copy()
        } else if is_virtual(c) {
            self.0.add_virtual_column(shifts_virtual)
        } else {
            let since = if last { INSTANT } else { INSTANT_ANY_COLUMN };
            self.0.column(since, shifts_virtual)
        };
        let key = match prediction.impact {
            Impact::Instant => explain::MYSQL_ADD_COLUMN_INSTANT,
            Impact::Locking => explain::MYSQL_ADD_COLUMN_LOCKING,
            _ => explain::MYSQL_ADD_COLUMN_REWRITE,
        };
        Member::new(sql, prediction, key).param("column", &c.name)
    }

    fn drop_column(&self, c: &Column, shifts_virtual: bool) -> Member {
        // `INSTANT` is refused while a key holds the column, which a change
        // group that replaces the key leaves for later.
        let in_key = self.0.table.is_some_and(|t| t.is_in_key(&c.name));
        let prediction = if is_virtual(c) {
            self.0.drop_virtual_column()
        } else if in_key {
            self.0.rebuild(shifts_virtual)
        } else {
            self.0.column(INSTANT_ANY_COLUMN, shifts_virtual)
        };
        let key = match prediction.impact {
            Impact::Instant => explain::MYSQL_DROP_COLUMN_INSTANT,
            _ => explain::MYSQL_DROP_COLUMN_REWRITE,
        };
        Member::new(format!("DROP COLUMN {}", ident(&c.name)), prediction, key)
            .param("column", &c.name)
            .data_loss_if(true)
    }

    fn rename_column(&self, from: &str, c: &Column) -> Member {
        let instant = self.0.definition(Some(INSTANT_RENAME), Impact::Instant);
        // InnoDB also renames it in the foreign keys that point at it, which
        // `INSTANT` does not do.
        let is_referenced = self.0.table.is_some_and(|t| t.is_referenced(from));
        let mut prediction = match instant.clause {
            Clause::Instant if !is_referenced => instant,
            _ => self.0.definition(None, Impact::InPlace),
        };
        let mut key = explain::MYSQL_RENAME_COLUMN;
        let sql = if supports(self.0.server, RENAME_COLUMN) {
            format!("RENAME COLUMN {} TO {}", ident(from), ident(&c.name))
        } else {
            if c.generated.as_ref().is_some_and(|g| g.stored) {
                prediction = Prediction::copy();
                key = explain::MYSQL_RENAME_COLUMN_LOCKING;
            }
            let definition = definition(c, self.0.server);
            format!(
                "CHANGE COLUMN {} {} {definition}",
                ident(from),
                ident(&c.name)
            )
        };
        Member::new(sql, prediction, key)
            .param("from", from)
            .param("column", &c.name)
    }

    fn alter_column(
        &self,
        from: &Column,
        to: &Column,
        position: Option<&ColumnPosition>,
        shifts_virtual: bool,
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
            let prediction = self.0.definition(Some(INSTANT), Impact::Instant);
            return Ok(Member::new(sql, prediction, explain::MYSQL_COLUMN_DEFAULT)
                .param("column", &to.name));
        }
        let sql = format!(
            "MODIFY COLUMN {name} {}{}",
            definition(to, self.0.server),
            moved_to(position)?
        );

        let retyped = normalize_mysql_type(&from.data_type) != normalize_mysql_type(&to.data_type);
        let types = (
            ColumnType::parse(&from.data_type),
            ColumnType::parse(&to.data_type),
        );
        // The column's own, or the table's.
        let of_collation = to.collation.as_deref().map(charset_of);
        let of_table = || self.0.table.and_then(TableState::charset);
        let charset = to.charset.clone().or(of_collation).or_else(of_table);
        let (grows, appends) = match &types {
            (Some(a), Some(b)) if retyped => (
                grows_in_place(a, b, charset.as_deref()),
                appends_labels(a, b),
            ),
            _ => (false, false),
        };
        let copies_type = retyped && !grows && !appends;
        let renullable = from.nullable != to.nullable;
        let numbering = from.auto_increment != to.auto_increment;
        let regenerated = from.generated != to.generated;
        let both_text = has_charset(&from.data_type) && has_charset(&to.data_type);
        let other_charset = both_text && from.charset != to.charset;
        let recoded = other_charset || both_text && from.collation != to.collation;
        let copies_generated = to.generated.as_ref().is_some_and(|g| {
            retyped
                || renullable
                || position.is_some()
                || g.stored && !supports(self.0.server, IN_PLACE_8_0)
        });
        let copy = Prediction::copy();
        let (prediction, key) = if numbering {
            (copy, explain::MYSQL_COLUMN_AUTO_INCREMENT)
        } else if copies_type {
            (copy, explain::MYSQL_COLUMN_TYPE)
        } else if regenerated || recoded || copies_generated {
            (copy, explain::MYSQL_COLUMN_DEFINITION)
        } else if renullable && to.nullable {
            (
                self.0.rebuild(shifts_virtual),
                explain::MYSQL_COLUMN_NULLABLE,
            )
        } else if renullable {
            (
                self.0.rebuild(shifts_virtual),
                explain::MYSQL_COLUMN_NOT_NULL,
            )
        } else if position.is_some() {
            (
                self.0.rebuild(shifts_virtual),
                explain::MYSQL_COLUMN_POSITION,
            )
        } else if grows {
            let prediction = self.0.metadata(Impact::InPlace);
            (prediction, explain::MYSQL_COLUMN_METADATA)
        } else if appends {
            let prediction = self.0.definition(Some(INSTANT), Impact::Instant);
            (prediction, explain::MYSQL_COLUMN_LABELS)
        } else if from.comment != to.comment || from == to {
            let prediction = self.0.definition(None, Impact::InPlace);
            (prediction, explain::MYSQL_COLUMN_METADATA)
        } else {
            let prediction = self.0.definition(Some(INSTANT), Impact::Instant);
            (prediction, explain::MYSQL_COLUMN_DEFAULT)
        };
        let loses = renullable && !to.nullable
            || retyped && is_narrowing(&from.data_type, &to.data_type)
            || other_charset
            || regenerated
            // A row holding 0 is given a number.
            || to.auto_increment && !from.auto_increment;
        let mut member = Member::new(sql, prediction, key)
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
        let metadata = self.0.metadata(Impact::Instant);
        Ok(match option {
            TableOption::DefaultCharset { charset, collation } => {
                let options = charset_options(Some(charset), collation.as_ref(), self.0.server);
                Member::new(options.join(" "), metadata, explain::MYSQL_DEFAULT_CHARSET)
                    .param("charset", charset)
            }
            TableOption::Comment { comment } => Member::new(
                format!(
                    "COMMENT={}",
                    comment_literal(comment.as_deref().unwrap_or_default())
                ),
                self.0.definition(None, Impact::Instant),
                explain::MYSQL_TABLE_COMMENT,
            ),
            TableOption::AutoIncrement { value } => Member::new(
                format!("AUTO_INCREMENT={value}"),
                metadata,
                explain::MYSQL_TABLE_AUTO_INCREMENT,
            )
            .param("value", value),
            // Only another engine is a change, and that copies the table.
            TableOption::Engine { engine } => Member::new(
                format!("ENGINE={}", word(engine)),
                Prediction::copy(),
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
            charset_name(charset, self.0.server)
        );
        if let Some(collation) = collation {
            sql.push_str(&format!(
                " COLLATE {}",
                charset_name(collation, self.0.server)
            ));
        }
        let key = if own.is_empty() {
            explain::MYSQL_CONVERT_CHARSET
        } else {
            explain::MYSQL_CONVERT_CHARSET_COLUMNS
        };
        Member::new(sql, Prediction::copy(), key)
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
pub(super) fn sets_default_only(
    from: &Column,
    to: &Column,
    position: Option<&ColumnPosition>,
) -> bool {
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
            let base = base_of(&to.data_type);
            let base = base.as_str();
            !to.nullable
                || !(base == "json" || text_capacity(base).is_some() || GEOMETRIES.contains(&base))
        }
    };
    position.is_none() && from != to && same_otherwise && to.generated.is_none() && settable
}
