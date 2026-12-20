//! The SQL of primary key, index, foreign key and check changes, and of the
//! keys inside `CREATE TABLE`.
//!
//! An element with attributes the model cannot hold (`unsupported`) is never
//! written out: the designer keeps it read-only, and a change that would
//! restate it is an error here rather than a statement without them. Such an
//! element may still be renamed (an index) or dropped.

use nc_core::ddl::{Impact, ServerVersion, SqlProduct, explain};
use nc_core::model::{
    Check, FkAction, ForeignKey, Index, IndexPart, PrimaryKey, Table, TableChange,
};
use nc_core::{NcResult, SqlDialect};

use super::columns::{Member, Renderer, ident};
use super::online::{CHECKS, Prediction, supports};
use super::refused;
use crate::dialect::MySqlDialect;

/// What an index is, from its `method` (`load_model` reports `BTREE`,
/// `HASH`, `FULLTEXT` or `SPATIAL`; `None` is the engine's default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IndexKind {
    /// `USING BTREE` / `USING HASH`, or nothing for the default.
    Plain(Option<&'static str>),
    FullText,
    Spatial,
}

impl IndexKind {
    pub(super) fn of(index: &Index) -> Option<Self> {
        let Some(method) = index.method.as_deref() else {
            return Some(Self::Plain(None));
        };
        Some(match method.to_ascii_uppercase().as_str() {
            "BTREE" => Self::Plain(Some("BTREE")),
            "HASH" => Self::Plain(Some("HASH")),
            "FULLTEXT" => Self::FullText,
            "SPATIAL" => Self::Spatial,
            _ => return None,
        })
    }
}

/// An element that would be written out without the attributes it has.
fn restated(kind: &str, name: &str, unsupported: &[String]) -> NcResult<()> {
    if unsupported.is_empty() {
        Ok(())
    } else {
        Err(refused(&format!(
            "the {kind} `{name}` has attributes that cannot be written out: {}",
            unsupported.join(", ")
        )))
    }
}

fn names(columns: &[String]) -> NcResult<String> {
    if columns.is_empty() {
        return Err(refused("a key without columns"));
    }
    let quoted: Vec<String> = columns.iter().map(|c| ident(c)).collect();
    Ok(format!("({})", quoted.join(", ")))
}

fn part(p: &IndexPart) -> NcResult<String> {
    let mut sql = match (&p.column, &p.expression) {
        (Some(column), None) => ident(column),
        (None, Some(expression)) => format!("({expression})"),
        _ => return Err(refused("a key part that is not one column or expression")),
    };
    if let Some(length) = p.length {
        sql.push_str(&format!("({length})"));
    }
    if p.descending {
        sql.push_str(" DESC");
    }
    Ok(sql)
}

/// An index as `CREATE TABLE` and `ALTER TABLE` write it.
struct IndexSql {
    /// `UNIQUE `, `FULLTEXT `, `SPATIAL ` or nothing.
    kind: &'static str,
    /// `` `ix` (`a`, `b`(10) DESC)``, then the method.
    body: String,
    /// The server takes a lock to build it: full text, spatial, or a part
    /// that is an expression (a hidden virtual column).
    locks: bool,
}

fn index_sql(index: &Index) -> NcResult<IndexSql> {
    restated("index", &index.name, &index.unsupported)?;
    if index.predicate.is_some() {
        return Err(refused("MySQL has no partial index"));
    }
    if index.parts.is_empty() {
        return Err(refused("an index without parts"));
    }
    let kind = IndexKind::of(index).ok_or_else(|| refused("an unknown index method"))?;
    let parts: Vec<String> = index.parts.iter().map(part).collect::<NcResult<_>>()?;
    let mut body = format!("{} ({})", ident(&index.name), parts.join(", "));
    let expression = index.parts.iter().any(|p| p.expression.is_some());
    let (kind, locks) = match (kind, index.unique) {
        (IndexKind::Plain(method), unique) => {
            if let Some(method) = method {
                body.push_str(&format!(" USING {method}"));
            }
            (if unique { "UNIQUE " } else { "" }, expression)
        }
        (IndexKind::FullText, false) => ("FULLTEXT ", true),
        (IndexKind::Spatial, false) => ("SPATIAL ", true),
        _ => return Err(refused("a unique full-text or spatial index")),
    };
    Ok(IndexSql { kind, body, locks })
}

fn action(a: FkAction) -> &'static str {
    match a {
        FkAction::NoAction => "NO ACTION",
        FkAction::Restrict => "RESTRICT",
        FkAction::Cascade => "CASCADE",
        FkAction::SetNull => "SET NULL",
        FkAction::SetDefault => "SET DEFAULT",
    }
}

/// `CONSTRAINT .. FOREIGN KEY ..` with both rules: what a server fills in
/// for one left out differs (5.7 `RESTRICT`, 8.0 `NO ACTION`).
fn foreign_key_sql(fk: &ForeignKey) -> NcResult<String> {
    restated("foreign key", &fk.name, &fk.unsupported)?;
    if fk.ref_table.database.is_empty() {
        return Err(refused("a foreign key to a table of no named database"));
    }
    Ok(format!(
        "CONSTRAINT {} FOREIGN KEY {} REFERENCES {} {} ON DELETE {} ON UPDATE {}",
        ident(&fk.name),
        names(&fk.columns)?,
        MySqlDialect.qualified(&fk.ref_table),
        names(&fk.ref_columns)?,
        action(fk.on_delete),
        action(fk.on_update),
    ))
}

fn check_sql(check: &Check) -> NcResult<String> {
    restated("check", &check.name, &check.unsupported)?;
    Ok(format!(
        "CONSTRAINT {} CHECK ({})",
        ident(&check.name),
        check.expression
    ))
}

fn primary_key_sql(key: &PrimaryKey) -> NcResult<String> {
    restated("primary key", "PRIMARY", &key.unsupported)?;
    Ok(format!("PRIMARY KEY {}", names(&key.columns)?))
}

/// The keys and checks inside `CREATE TABLE`, in the order `SHOW CREATE
/// TABLE` prints them. `nc-diff` adds indexes and foreign keys as changes of
/// their own, but those it leaves in the table (an index that keys an
/// `AUTO_INCREMENT` column) are written here.
pub(super) fn inline_keys(table: &Table, server: &ServerVersion) -> NcResult<Vec<String>> {
    let mut lines = Vec::new();
    if let Some(key) = &table.primary_key {
        lines.push(primary_key_sql(key)?);
    }
    for index in &table.indexes {
        let sql = index_sql(index)?;
        lines.push(format!("{}KEY {}", sql.kind, sql.body));
    }
    for fk in &table.foreign_keys {
        lines.push(foreign_key_sql(fk)?);
    }
    if !table.checks.is_empty() && !checks_enforced(server) {
        return Err(refused("this server does not enforce checks"));
    }
    for check in &table.checks {
        lines.push(check_sql(check)?);
    }
    Ok(lines)
}

fn checks_enforced(server: &ServerVersion) -> bool {
    server.product != SqlProduct::MySql || supports(server, CHECKS)
}

impl Renderer<'_> {
    pub(super) fn key_member(&self, change: &TableChange) -> NcResult<Member> {
        match change {
            TableChange::AddIndex { index } => self.add_index(index),
            TableChange::DropIndex { index } => Ok(self.drop_index(index)),
            TableChange::RenameIndex { from, index } => Ok(self.rename_index(from, index)),
            TableChange::AddPrimaryKey { key } => {
                let sql = format!("ADD {}", primary_key_sql(key)?);
                Ok(self.primary_key(sql, key, explain::MYSQL_ADD_PRIMARY_KEY))
            }
            TableChange::ReplacePrimaryKey { from, to } => {
                restated("primary key", "PRIMARY", &from.unsupported)?;
                let sql = format!("DROP PRIMARY KEY, ADD {}", primary_key_sql(to)?);
                Ok(self.primary_key(sql, to, explain::MYSQL_REPLACE_PRIMARY_KEY))
            }
            // Alone, the server refuses it in place; with a new key in the
            // same statement it rebuilds the table in place (8.0.46).
            TableChange::DropPrimaryKey { .. } => Ok(Member::new(
                "DROP PRIMARY KEY".to_owned(),
                if self.0.adds_primary_key {
                    self.0.rebuild(false)
                } else {
                    Prediction::copy()
                },
                explain::MYSQL_DROP_PRIMARY_KEY,
            )),
            TableChange::AddForeignKey { fk } => self.add_foreign_key(fk),
            TableChange::DropForeignKey { fk } => Ok(Member::new(
                format!("DROP FOREIGN KEY {}", ident(&fk.name)),
                self.0.metadata(Impact::Instant),
                explain::MYSQL_DROP_FOREIGN_KEY,
            )
            .param("foreign_key", &fk.name)),
            TableChange::AddCheck { check } => {
                if !checks_enforced(self.0.server) {
                    return Err(refused("this server does not enforce checks"));
                }
                Ok(Member::new(
                    format!("ADD {}", check_sql(check)?),
                    Prediction::copy(),
                    explain::MYSQL_ADD_CHECK,
                )
                .param("check", &check.name))
            }
            TableChange::DropCheck { check } => {
                let verb = match self.0.server.product {
                    SqlProduct::MariaDb => "DROP CONSTRAINT",
                    _ => "DROP CHECK",
                };
                Ok(Member::new(
                    format!("{verb} {}", ident(&check.name)),
                    self.0.innodb_definition(CHECKS, Impact::Instant),
                    explain::MYSQL_DROP_CHECK,
                )
                .param("check", &check.name))
            }
            _ => Err(refused("not a key change")),
        }
    }

    /// Built in place without a rebuild, except what needs a lock.
    fn add_index(&self, index: &Index) -> NcResult<Member> {
        let sql = index_sql(index)?;
        let online = self.0.metadata(Impact::InPlace);
        let (prediction, key) = if sql.locks && online.blocked.is_none() {
            (Prediction::copy(), explain::MYSQL_ADD_INDEX_LOCKING)
        } else {
            (online, explain::MYSQL_ADD_INDEX)
        };
        let statement = format!("ADD {}INDEX {}", sql.kind, sql.body);
        Ok(Member::new(statement, prediction, key).param("index", &index.name))
    }

    /// Dropping a unique index lets rows repeat what it kept unique.
    fn drop_index(&self, index: &Index) -> Member {
        Member::new(
            format!("DROP INDEX {}", ident(&index.name)),
            self.0.metadata(Impact::Instant),
            explain::MYSQL_DROP_INDEX,
        )
        .param("index", &index.name)
        .data_loss_if(index.unique)
    }

    /// `INSTANT` is refused (1845), also on 8.0.46.
    fn rename_index(&self, from: &str, index: &Index) -> Member {
        Member::new(
            format!("RENAME INDEX {} TO {}", ident(from), ident(&index.name)),
            self.0.definition(None, Impact::Instant),
            explain::MYSQL_RENAME_INDEX,
        )
        .param("from", from)
        .param("index", &index.name)
    }

    /// Adding or replacing the primary key rebuilds the table, in one
    /// statement so that an `AUTO_INCREMENT` column always stays keyed.
    fn primary_key(&self, sql: String, key: &PrimaryKey, explain_key: &'static str) -> Member {
        Member::new(sql, self.0.rebuild(false), explain_key)
            .param("columns", key.columns.join(", "))
    }

    /// `ALGORITHM=COPY`: the server checks the rows, and refuses to do that
    /// in place while `foreign_key_checks` is on (the app never turns it
    /// off). A table that may have rows (`has_rows` not `Some(false)`) is
    /// locked while it is copied.
    fn add_foreign_key(&self, fk: &ForeignKey) -> NcResult<Member> {
        // Nothing known of the table: taken to lock it, as every change of
        // such a table.
        let known = self.0.table.is_some();
        let empty = known && self.0.has_rows == Some(false);
        let (impact, key) = if empty {
            (Impact::Instant, explain::MYSQL_ADD_FOREIGN_KEY_EMPTY)
        } else {
            (Impact::Locking, explain::MYSQL_ADD_FOREIGN_KEY)
        };
        let mut prediction = Prediction::copy_algorithm(impact);
        if !known {
            prediction.blocked = Some(explain::MYSQL_UNKNOWN_TABLE);
        }
        Ok(
            Member::new(format!("ADD {}", foreign_key_sql(fk)?), prediction, key)
                .param("foreign_key", &fk.name)
                .param("table", &fk.ref_table.name)
                .requires_lock_if(!empty),
        )
    }
}

/// Whether `columns` are the first parts of `index`, whole and in order:
/// what InnoDB needs to back a foreign key on them.
pub(super) fn index_covers(index: &Index, columns: &[String]) -> bool {
    let usable = matches!(IndexKind::of(index), Some(IndexKind::Plain(_)));
    usable
        && !columns.is_empty()
        && index.parts.len() >= columns.len()
        && index.parts.iter().zip(columns).all(|(p, c)| {
            p.length.is_none()
                && p.column
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(c))
        })
}

pub(super) fn primary_key_covers(key: &PrimaryKey, columns: &[String]) -> bool {
    !columns.is_empty()
        && key.columns.len() >= columns.len()
        && key
            .columns
            .iter()
            .zip(columns)
            .all(|(k, c)| k.eq_ignore_ascii_case(c))
}

/// Whether an index or the primary key of `table` backs `fk`.
pub(super) fn is_covered(table: &Table, fk: &ForeignKey) -> bool {
    let by_pk = table
        .primary_key
        .as_ref()
        .is_some_and(|pk| primary_key_covers(pk, &fk.columns));
    by_pk || table.indexes.iter().any(|i| index_covers(i, &fk.columns))
}

/// Whether `index` may be the one InnoDB made for `fk` when no index backed
/// it, which it drops as soon as another one does. Such an index is named
/// after the constraint, or, for a constraint named by the server
/// (`<table>_ibfk_<n>`), after its first column (`col`, `col_2`, ..). An
/// index created by hand under such a name looks the same: the server does
/// not tell them apart.
pub(super) fn may_be_implicit(index: &Index, fk: &ForeignKey, table: &str) -> bool {
    if !index_covers(index, &fk.columns) {
        return false;
    }
    let name = index.name.to_lowercase();
    if name == fk.name.to_lowercase() {
        return true;
    }
    let auto_named = fk
        .name
        .to_lowercase()
        .strip_prefix(&format!("{}_ibfk_", table.to_lowercase()))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let first = fk.columns[0].to_lowercase();
    let numbered = |rest: &str| {
        rest.strip_prefix('_')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    auto_named
        && name
            .strip_prefix(&first)
            .is_some_and(|rest| rest.is_empty() || numbered(rest))
}
