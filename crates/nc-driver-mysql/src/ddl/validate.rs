//! What the renderer refuses, reported per element before it is asked.

use nc_core::ddl::{ServerVersion, SqlProduct};
use nc_core::model::{
    Check, Column, ColumnDefault, ElementId, ForeignKey, Index, PrimaryKey, SchemaChange,
    SchemaDiff, Table, TableChange, TableOption, ValidationIssue,
};
use nc_core::{TableRef, codes};

use super::columns::sets_default_only;
use super::keys::{IndexKind, index_covers, is_covered, may_be_implicit, primary_key_covers};
use super::online::{CHECKS, RENAME_COLUMN, has_descending_keys, supports};
use super::table::Tables;
use super::types::{ColumnType, base_of, label};
use crate::model::{inside, skip_quoted, unquoted};

/// What [`render`] refuses in `diff`: a column it must write out that has an
/// unknown type or something that cannot be repeated, and a key the server
/// would take differently from what it says (see [`Keys`]). A column
/// the diff leaves alone, or changes without restating it, may have both.
pub(crate) fn design_issues(diff: &SchemaDiff, server: &ServerVersion) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let mut tables = Tables::of(diff);
    // The tables as the whole diff leaves them.
    let mut ends = Tables::of(diff);
    for change in &diff.changes {
        ends.apply(change);
    }
    let mut backing = Backing::default();
    for (i, change) in diff.changes.iter().enumerate() {
        let starts = i == 0 || !same_statement(&diff.changes[i - 1], change);
        if starts {
            backing.before(&tables, change);
            if let SchemaChange::AlterTable { table: name, .. } = change
                && let Some(state) = tables.get(name)
            {
                let members = statement_at(&diff.changes, i);
                let mut after = state.clone();
                for member in &members {
                    after.apply(member);
                }
                let end = ends.get(name).map(|t| t.table());
                issues.extend(order_issues(state.table(), after.table(), end, &members));
            }
        }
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
                let keys = Keys { table, server };
                if let Some(key) = &table.primary_key {
                    keys.primary_key(key, &mut issues);
                }
                for index in &table.indexes {
                    keys.index(index, &mut issues);
                }
                for fk in &table.foreign_keys {
                    keys.foreign_key(fk, &mut issues);
                }
                for check in &table.checks {
                    keys.check(check, &mut issues);
                }
            }
            SchemaChange::AlterTable {
                table: name,
                change,
                ..
            } => {
                match change {
                    TableChange::AddColumn { column, .. } => {
                        column_issues(column, &[], server, &mut issues);
                    }
                    TableChange::RenameColumn { column, .. }
                        if !supports(server, RENAME_COLUMN) =>
                    {
                        column_issues(column, &[], server, &mut issues);
                    }
                    TableChange::AlterColumn { from, to, position } => {
                        if sets_default_only(from, to, position.as_ref()) {
                            issues.extend(default_issue(to, server));
                            issues.extend(timestamp_issue(to, server));
                        } else {
                            column_issues(to, &from.unsupported, server, &mut issues);
                            // Reported with the column when `to` is NOT NULL.
                            if to.nullable && !from.nullable && hides_nullability(to, server) {
                                issues.push(attribute_issue(to, None, "nullability"));
                            }
                        }
                    }
                    TableChange::SetOption {
                        option: TableOption::Tablespace { .. },
                    } => issues.push(option_issue("tablespace")),
                    _ => {}
                }
                let unknown;
                let table = match tables.get(name) {
                    Some(state) => state.table(),
                    None => {
                        unknown = unknown_table(name);
                        &unknown
                    }
                };
                Keys { table, server }.change(change, &mut issues);
            }
            SchemaChange::DropTable { .. } | SchemaChange::RenameTable { .. } => {}
        }
        tables.apply(change);
        let ends = diff
            .changes
            .get(i + 1)
            .is_none_or(|next| !same_statement(change, next));
        if ends {
            backing.after(&tables, change);
        }
    }
    issues.extend(backing.issues());
    issues
}

/// The members of the statement that starts at `i`: the change, and the
/// rest of its group.
fn statement_at(changes: &[SchemaChange], i: usize) -> Vec<&TableChange> {
    let mut members = Vec::new();
    for (j, change) in changes.iter().enumerate().skip(i) {
        if j > i && !same_statement(&changes[j - 1], change) {
            break;
        }
        if let SchemaChange::AlterTable { change, .. } = change {
            members.push(change);
        }
    }
    members
}

/// What the server refuses in one statement that the order of the changes
/// decides. A change group is one statement, and MySQL checks its result
/// as a whole (see `clauses` in the parent module), so the statement is
/// judged by the table `before` it and the table `after` it, not member by
/// member:
///
/// - a column the statement makes nullable that the primary key `after` it
///   still holds (1171): `primary_key_nullable` when the key still holds it
///   at the `end` of the diff (the draft is wrong), else `ddl.change_order`;
/// - a primary key added while `before` has one the statement does not drop
///   (1068): `ddl.change_order`;
/// - a column of a foreign key renamed in the statement that drops an index
///   (or the primary key) backing that foreign key `before` it: InnoDB gives
///   1553 even when the statement backs it again (probed on 5.7.44 and
///   8.0.46). `ddl.change_order`.
///
/// `nc-diff` puts a column made nullable as it leaves the key in the
/// statement of the key change (with a foreign key's backing, or alone with
/// a `ReplacePrimaryKey`), adds a key only after the old one is dropped, and
/// renames a key column in a statement of its own, so its diffs get none of
/// these, but for the last when a foreign key's column is renamed into a
/// name the statement frees (it cannot run before the statement, 1060, nor
/// in it). `ddl.change_order` refuses, before anything runs, what no order
/// of these statements runs.
fn order_issues(
    before: &Table,
    after: &Table,
    end: Option<&Table>,
    members: &[&TableChange],
) -> Vec<ValidationIssue> {
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let in_key = |t: &Table, name: &str| {
        let mut key = t.primary_key.iter().flat_map(|pk| &pk.columns);
        key.any(|c| same(c, name))
    };
    let mut issues = Vec::new();
    for member in members {
        if let TableChange::AlterColumn { from, to, .. } = member
            && to.nullable
            && !from.nullable
            && in_key(after, &to.name)
        {
            if end.is_some_and(|end| in_key(end, &to.name)) {
                issues.push(attribute_issue(to, None, "primary_key_nullable"));
            } else {
                let params = [("name", to.name.as_str())];
                issues.push(issue(Some(&to.id), None, codes::DDL_CHANGE_ORDER, &params));
            }
        }
    }
    let drops_key = members.iter().any(|m| {
        matches!(
            m,
            TableChange::DropPrimaryKey { .. } | TableChange::ReplacePrimaryKey { .. }
        )
    });
    let added = members.iter().find_map(|m| match m {
        TableChange::AddPrimaryKey { key } => Some(key),
        _ => None,
    });
    if let Some(key) = added
        && before.primary_key.is_some()
        && !drops_key
    {
        let params = [("name", "PRIMARY")];
        issues.push(issue(Some(&key.id), None, codes::DDL_CHANGE_ORDER, &params));
    }
    // What backs each foreign key before the statement, and what it drops.
    let dropped = |backs: &dyn Fn(&Index) -> bool, by_key: bool| {
        members.iter().any(|m| match m {
            TableChange::DropIndex { index } => backs(index),
            TableChange::DropPrimaryKey { .. } | TableChange::ReplacePrimaryKey { .. } => by_key,
            _ => false,
        })
    };
    for fk in &before.foreign_keys {
        let by_key = before
            .primary_key
            .as_ref()
            .is_some_and(|pk| primary_key_covers(pk, &fk.columns));
        let backs = |i: &Index| {
            index_covers(i, &fk.columns) && before.indexes.iter().any(|b| same(&b.name, &i.name))
        };
        if !dropped(&backs, by_key) {
            continue;
        }
        for member in members {
            if let TableChange::RenameColumn { from, column } = member
                && fk.columns.iter().any(|c| same(c, from))
            {
                let params = [("name", from.as_str())];
                issues.push(issue(
                    Some(&column.id),
                    None,
                    codes::DDL_CHANGE_ORDER,
                    &params,
                ));
            }
        }
    }
    issues
}

/// Whether `b` runs in the statement of `a`: a change group of one table.
fn same_statement(a: &SchemaChange, b: &SchemaChange) -> bool {
    match (a, b) {
        (
            SchemaChange::AlterTable {
                table: t1,
                group: Some(g1),
                ..
            },
            SchemaChange::AlterTable {
                table: t2,
                group: Some(g2),
                ..
            },
        ) => t1 == t2 && g1 == g2,
        _ => false,
    }
}

/// Follows, statement by statement, the index each foreign key needs: InnoDB
/// creates one for a key added without it, and refuses a statement that
/// leaves a key without one (1553).
#[derive(Default)]
struct Backing {
    /// The table a statement changes, its foreign keys before it, and
    /// whether each was backed.
    statement: Option<(TableRef, Vec<(ElementId, bool)>)>,
    /// Foreign keys left without an index by a statement: id, name, columns.
    lost: Vec<(ElementId, String, Vec<String>)>,
}

impl Backing {
    fn before(&mut self, tables: &Tables, change: &SchemaChange) {
        self.statement = match change {
            SchemaChange::AlterTable { table, .. } => tables.get(table).map(|state| {
                let t = state.table();
                let fks = t.foreign_keys.iter();
                (
                    table.clone(),
                    fks.map(|fk| (fk.id.clone(), is_covered(t, fk))).collect(),
                )
            }),
            SchemaChange::CreateTable { table } => Some((table.table.clone(), Vec::new())),
            _ => None,
        };
    }

    fn after(&mut self, tables: &Tables, change: &SchemaChange) {
        let Some((table, before)) = self.statement.take() else {
            return;
        };
        // A renamed table is followed under its new name.
        let name = match change {
            SchemaChange::RenameTable { to, .. } => TableRef {
                name: to.clone(),
                ..table
            },
            _ => table,
        };
        let Some(state) = tables.get(&name) else {
            return;
        };
        let t = state.table();
        for fk in &t.foreign_keys {
            let was = before.iter().find(|(id, _)| *id == fk.id);
            // Backed before, or added by this statement.
            let checked = was.is_none_or(|(_, backed)| *backed);
            let known = self.lost.iter().any(|(id, ..)| *id == fk.id);
            if checked && !known && !is_covered(t, fk) {
                self.lost
                    .push((fk.id.clone(), fk.name.clone(), fk.columns.clone()));
            }
        }
    }

    /// `ddl.fk_needs_index` for each key some statement leaves without an
    /// index: at the end of the diff, or (an order `nc-diff` does not give)
    /// part-way.
    fn issues(&self) -> Vec<ValidationIssue> {
        self.lost
            .iter()
            .map(|(id, name, columns)| {
                let columns = columns.join(", ");
                let params = [("foreign_key", name.as_str()), ("columns", &columns)];
                issue(
                    Some(id),
                    Some("columns"),
                    codes::DDL_FK_NEEDS_INDEX,
                    &params,
                )
            })
            .collect()
    }
}

/// What MySQL would take differently from what a key says, without an error:
/// it would never load back as the draft, which would then stay pending.
///
/// - `DESC` where the server builds an ascending part (MySQL 5.7, MariaDB
///   before 10.8): `descending`.
/// - `USING HASH` where the engine builds a B-tree (InnoDB, MyISAM):
///   `using_hash`; an unknown method: `index_type`.
/// - A prefix as long as the whole `CHAR` / `VARCHAR` / `BINARY` /
///   `VARBINARY` column, which the server drops: `prefix_length`.
/// - A primary key on a nullable column, which the server makes NOT NULL:
///   `primary_key_nullable`.
/// - A foreign key on a table that is not InnoDB, which MyISAM and others
///   ignore: `engine`.
/// - An expression (key part, check) that would not stay inside its
///   parentheses: `expression`.
///
/// These are `ddl.unsupported_attribute` with `params.column` the column,
/// or else the element. Two concern the index InnoDB needs for a foreign
/// key: `ddl.fk_needs_index` when a foreign key the diff adds, or one that
/// had an index, has none at the end (InnoDB would create one the draft
/// does not have, or refuse to drop the last one, 1553), and
/// `ddl.fk_index_replaced` when a key the diff adds backs a foreign key
/// whose index may be the one InnoDB made for it ([`may_be_implicit`]),
/// which it then drops without a word. Dropping that index in the same
/// draft is the way out: `nc-diff` runs the drop and the new key in one
/// statement. `ddl.check_unsupported` for a check on MySQL before 8.0.16,
/// which parses and ignores it.
struct Keys<'a> {
    /// The table as the changes before leave it.
    table: &'a Table,
    server: &'a ServerVersion,
}

impl Keys<'_> {
    fn change(&self, change: &TableChange, issues: &mut Vec<ValidationIssue>) {
        match change {
            TableChange::AddIndex { index } => {
                self.index(index, issues);
                let covers = |fk: &ForeignKey| index_covers(index, &fk.columns);
                self.implicit_index(&index.id, &index.name, covers, issues);
            }
            TableChange::AddPrimaryKey { key } | TableChange::ReplacePrimaryKey { to: key, .. } => {
                self.primary_key(key, issues);
                let covers = |fk: &ForeignKey| primary_key_covers(key, &fk.columns);
                self.implicit_index(&key.id, "PRIMARY", covers, issues);
            }
            TableChange::AddForeignKey { fk } => self.foreign_key(fk, issues),
            TableChange::AddCheck { check } => self.check(check, issues),
            // None to drop: `load_model` reads none there.
            TableChange::DropCheck { check } => {
                issues.extend(check_version_issue(check, self.server))
            }
            _ => {}
        }
    }

    fn column(&self, name: &str) -> Option<&Column> {
        let columns = self.table.columns.iter();
        columns
            .into_iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    fn index(&self, index: &Index, issues: &mut Vec<ValidationIssue>) {
        let push = |issues: &mut Vec<ValidationIssue>, column: &str, attribute: &str| {
            issues.push(key_issue(
                &index.id,
                column,
                attribute,
                ("index", &index.name),
            ));
        };
        for part in &index.parts {
            let column = part.column.as_deref().unwrap_or(&index.name);
            if part.descending && !has_descending_keys(self.server) {
                push(issues, column, "descending");
            }
            if let (Some(length), Some(c)) = (part.length, part.column.as_deref()) {
                let whole = self
                    .column(c)
                    .and_then(|c| ColumnType::parse(&c.data_type))
                    .and_then(|t| t.fixed_length());
                if whole.is_some_and(|whole| length >= whole) {
                    push(issues, column, "prefix_length");
                }
            }
            if part
                .expression
                .as_deref()
                .is_some_and(|e| !is_one_expression(e))
            {
                push(issues, column, "expression");
            }
        }
        match IndexKind::of(index) {
            None => push(issues, &index.name, "index_type"),
            Some(IndexKind::Plain(Some("HASH"))) if !self.has_hash_indexes() => {
                push(issues, &index.name, "using_hash");
            }
            Some(_) => {}
        }
    }

    /// MEMORY and NDB build hash indexes; the others a B-tree, InnoDB and
    /// MyISAM without a word (8.0 adds a note).
    fn has_hash_indexes(&self) -> bool {
        let engine = self.table.options.engine.as_deref().unwrap_or("InnoDB");
        let engine = engine.to_ascii_lowercase();
        matches!(engine.as_str(), "memory" | "heap" | "ndb" | "ndbcluster")
    }

    fn primary_key(&self, key: &PrimaryKey, issues: &mut Vec<ValidationIssue>) {
        for name in &key.columns {
            if let Some(c) = self.column(name).filter(|c| c.nullable) {
                issues.push(attribute_issue(c, None, "primary_key_nullable"));
            }
        }
    }

    fn foreign_key(&self, fk: &ForeignKey, issues: &mut Vec<ValidationIssue>) {
        let engine = self.table.options.engine.as_deref().unwrap_or("InnoDB");
        let keeps = matches!(
            engine.to_ascii_lowercase().as_str(),
            "innodb" | "ndb" | "ndbcluster"
        );
        if !keeps {
            let issue = key_issue(&fk.id, &fk.name, "engine", ("foreign_key", &fk.name));
            issues.push(issue);
        }
    }

    fn check(&self, check: &Check, issues: &mut Vec<ValidationIssue>) {
        check_issues(check, self.server, issues);
    }

    /// See [`Keys`]: `covers` tells which foreign keys the new key backs.
    fn implicit_index(
        &self,
        id: &ElementId,
        added: &str,
        covers: impl Fn(&ForeignKey) -> bool,
        issues: &mut Vec<ValidationIssue>,
    ) {
        for fk in self.table.foreign_keys.iter().filter(|fk| covers(fk)) {
            let mut implicit = self.table.indexes.iter().filter(|i| {
                !i.name.eq_ignore_ascii_case(added)
                    && may_be_implicit(i, fk, &self.table.table.name)
            });
            if let Some(index) = implicit.next() {
                let params = [("index", index.name.as_str()), ("foreign_key", &fk.name)];
                let code = codes::DDL_FK_INDEX_REPLACED;
                issues.push(issue(Some(id), None, code, &params));
            }
        }
    }
}

/// A table the diff says nothing about: no columns, keys or engine to go by.
fn unknown_table(name: &TableRef) -> Table {
    Table {
        id: ElementId(String::new()),
        table: name.clone(),
        columns: Vec::new(),
        primary_key: None,
        indexes: Vec::new(),
        foreign_keys: Vec::new(),
        checks: Vec::new(),
        options: Default::default(),
        referenced_by: Vec::new(),
        has_rows: None,
        unsupported: Vec::new(),
    }
}

/// MySQL before 8.0.16 parses a check and ignores it.
fn check_version_issue(check: &Check, server: &ServerVersion) -> Option<ValidationIssue> {
    let ignored = server.product == SqlProduct::MySql && !supports(server, CHECKS);
    ignored.then(|| {
        let version = format!("{}.{}.{}", server.major, server.minor, server.patch);
        let params = [("version", version.as_str())];
        issue(Some(&check.id), None, codes::DDL_CHECK_UNSUPPORTED, &params)
    })
}

fn check_issues(check: &Check, server: &ServerVersion, issues: &mut Vec<ValidationIssue>) {
    issues.extend(check_version_issue(check, server));
    if !is_one_expression(&check.expression) {
        let field = Some("expression");
        let attribute = ("check", check.name.as_str());
        let mut issue = key_issue(&check.id, &check.name, "expression", attribute);
        issue.field = field.map(str::to_owned);
        issues.push(issue);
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

fn issue(
    element: Option<&ElementId>,
    field: Option<&str>,
    code: &str,
    params: &[(&str, &str)],
) -> ValidationIssue {
    ValidationIssue {
        element: element.cloned(),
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
    issue(
        Some(&c.id),
        field,
        codes::DDL_UNSUPPORTED_ATTRIBUTE,
        &params,
    )
}

/// `ddl.unsupported_attribute` of a key or check `element`; `column` is the
/// column at fault or the element's name, `named` names the element.
fn key_issue(
    element: &ElementId,
    column: &str,
    attribute: &str,
    named: (&str, &str),
) -> ValidationIssue {
    let params = [("column", column), ("attribute", attribute), named];
    issue(
        Some(element),
        None,
        codes::DDL_UNSUPPORTED_ATTRIBUTE,
        &params,
    )
}

/// A default that would not stay a default in the statement.
fn default_issue(c: &Column, server: &ServerVersion) -> Option<ValidationIssue> {
    let fits = match &c.default {
        None => true,
        Some(ColumnDefault::Literal { value }) if base_of(&c.data_type) == "bit" => {
            !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
        }
        Some(ColumnDefault::Literal { .. }) => true,
        Some(ColumnDefault::Expression { sql }) => is_default(sql, server.product),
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
        issues.push(issue(Some(&c.id), Some("data_type"), code, &params));
    }
    let forgotten = also.iter().filter(|a| !c.unsupported.contains(a));
    for attribute in c.unsupported.iter().chain(forgotten) {
        issues.push(attribute_issue(c, None, attribute));
    }
    if c.identity.is_some() {
        issues.push(attribute_issue(c, None, "identity"));
    }
    issues.extend(default_issue(c, server));
    let generated = c.generated.as_ref().map(|g| g.expression.as_str());
    if generated.is_some_and(|sql| !is_one_expression(sql)) {
        issues.push(attribute_issue(c, Some("expression"), "generated"));
    }
    if c.on_update.as_deref().is_some_and(|s| !is_current_time(s)) {
        issues.push(attribute_issue(c, None, "on_update"));
    }
    if !c.nullable && hides_nullability(c, server) {
        issues.push(attribute_issue(c, None, "nullability"));
    }
    issues.extend(timestamp_issue(c, server));
}

/// A `TIMESTAMP NOT NULL` left without a default where the server then adds
/// attributes, also when only the default is dropped.
fn timestamp_issue(c: &Column, server: &ServerVersion) -> Option<ValidationIssue> {
    let is_bare = base_of(&c.data_type) == "timestamp"
        && !c.nullable
        && c.default.is_none()
        && c.generated.is_none();
    let attribute = "timestamp_without_default";
    (is_bare && adds_timestamp_default(server))
        .then(|| attribute_issue(c, Some("default"), attribute))
}

/// MariaDB takes no `NULL` or `NOT NULL` for a generated column, so that one
/// cannot be asked for.
fn hides_nullability(c: &Column, server: &ServerVersion) -> bool {
    server.product == SqlProduct::MariaDb && c.generated.is_some()
}

/// Whether `sql` is a default and nothing more: what follows one would be read
/// as further attributes of the column (`0 NOT NULL`, `1 UNIQUE`), which the
/// labels do not know of. That leaves one group in parentheses, one constant,
/// the current time and, on MariaDB, one function call or one column.
fn is_default(sql: &str, product: SqlProduct) -> bool {
    let sql = sql.trim();
    if !is_one_expression(sql) {
        return false;
    }
    let word = sql.to_ascii_lowercase();
    matches!(word.as_str(), "null" | "true" | "false")
        || is_group(sql)
        || is_constant(sql)
        || is_current_time(sql)
        || product == SqlProduct::MariaDb && (is_call(sql) || is_name(sql))
}

/// `( .. )` from the first character to the last.
fn is_group(sql: &str) -> bool {
    inside(sql.as_bytes()).is_some_and(|i| i.len() + 2 == sql.len())
}

/// A number or a string, which may be hexadecimal or binary and may name its
/// character set.
fn is_constant(sql: &str) -> bool {
    let is_string = |sql: &str| {
        let prefix = sql.get(..1).unwrap_or_default().to_ascii_lowercase();
        let bytes = matches!(prefix.as_str(), "b" | "x");
        let is_hex =
            |digits: &str| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit());
        label(if bytes { &sql[1..] } else { sql }).is_some()
            || sql.strip_prefix("0x").is_some_and(is_hex)
    };
    let in_charset = || {
        let name = sql.strip_prefix('_')?;
        let end = name.find(|c: char| !c.is_ascii_alphanumeric())?;
        (end > 0).then(|| name[end..].trim_start())
    };
    is_number(sql) || is_string(sql) || in_charset().is_some_and(is_string)
}

/// `[+-]digits[.digits][e[+-]digits]`
fn is_number(sql: &str) -> bool {
    let sql = sql.strip_prefix(['+', '-']).unwrap_or(sql);
    sql.starts_with(|c: char| c.is_ascii_digit() || c == '.') && sql.parse::<f64>().is_ok()
}

/// The current time with an optional precision, in any of its names. `NOW`
/// needs its parentheses.
fn is_current_time(sql: &str) -> bool {
    let sql = sql.trim().to_ascii_lowercase();
    let (name, precision) = match sql.find('(') {
        Some(open) => (sql[..open].trim_end(), Some(&sql[open..])),
        None => (sql.as_str(), None),
    };
    let is_precision = |p: &str| {
        let digits = p.strip_prefix('(').and_then(|p| p.strip_suffix(')'));
        digits.is_some_and(|d| d.trim().bytes().all(|b| b.is_ascii_digit()))
    };
    match name {
        "current_timestamp" | "localtime" | "localtimestamp" => precision.is_none_or(is_precision),
        "now" => precision.is_some_and(is_precision),
        _ => false,
    }
}

/// `name( .. )`, as MariaDB shows a default that is one function call.
fn is_call(sql: &str) -> bool {
    let in_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let end = sql.find(|c: char| !in_name(c)).unwrap_or(sql.len());
    end > 0 && is_group(&sql[end..])
}

/// A name in backticks, as MariaDB shows a default that is another column.
fn is_name(sql: &str) -> bool {
    sql.starts_with('`') && skip_quoted(format!("{sql} ").as_bytes(), 0) == sql.len()
}

/// Whether `sql` stays one expression wherever it is put: its quotes and
/// parentheses are closed, and it has no comment (which could hide the rest
/// of the statement), `;` or list.
fn is_one_expression(sql: &str) -> bool {
    // After `--`, any control character starts a comment.
    let is_blank = |b: Option<&u8>| b.is_none_or(|b| *b <= b' ' || *b == 0x7F);
    let padded = format!("{sql} ");
    let s = padded.as_bytes();
    let mut open = 0usize;
    for (i, _) in unquoted(s) {
        match s[i] {
            b'\'' | b'"' | b'`' if skip_quoted(s, i) > sql.len() => return false,
            // With `ANSI_QUOTES` a backslash does not escape in here, and the
            // text ends elsewhere. No server prints such a string.
            b'"' if s[i..skip_quoted(s, i)].contains(&b'\\') => return false,
            b'(' => open += 1,
            b')' if open == 0 => return false,
            b')' => open -= 1,
            b',' if open == 0 => return false,
            b';' | b'#' => return false,
            b'/' if s[i..].starts_with(b"/*") => return false,
            b'-' if s[i..].starts_with(b"--") && is_blank(s.get(i + 2)) => {
                return false;
            }
            _ => {}
        }
    }
    open == 0 && !sql.trim().is_empty()
}
