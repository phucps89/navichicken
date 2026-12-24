//! What the renderer refuses, reported per element before it is asked.

use nc_core::ddl::Impact;
use nc_core::model::{
    Column, ColumnDefault, ColumnPosition, ElementId, Index, PrimaryKey, SchemaChange, SchemaDiff,
    Table, TableChange, TableOption, ValidationIssue,
};
use nc_core::{TableRef, codes};

use super::Out;
use super::alter::{Alter, is_retyped};
use super::expr::fits;
use super::sql::{METHODS, method};
use super::state::{How, Namespaces, State, Tables, same_table};
use super::types::{is_serial, is_type};
use crate::model::normalize_pg_type;

/// Table entries that make the table read-only: its columns and keys belong
/// to a parent (a partition), or changes reach other tables (inheritance).
pub(super) const READ_ONLY_TABLE: [&str; 2] = ["partition_of", "inheritance"];
/// Table entries a dropped column could take along without a word (an
/// exclusion constraint, a `NOT VALID` constraint, an invalid index, a
/// partition's own check or index, probed).
pub(super) const DROP_GUARDED: [&str; 4] = [
    "exclusion",
    "not_valid",
    "invalid_index",
    "partition_objects",
];
/// Postgres truncates longer names (`NAMEDATALEN - 1` bytes).
pub(super) const MAX_NAME_BYTES: usize = 63;

/// What [`super::render`] refuses in `diff`, per element:
///
/// - `ddl.reorder_unsupported`: a column added anywhere but last, or moved.
/// - `ddl.invalid_type`: a type that is not one type and nothing more, or of
///   the `serial` family (`params.data_type`, so the UI suggests identity).
/// - `ddl.unsupported_attribute` (`params.column`, `params.attribute`), for
///   what would be lost or changed without a word:
///   - a column the diff writes out (added, created, retyped) with an entry
///     in `unsupported` (`storage`, `compression`, `collation_schema`), and
///     a retyped column's own entries;
///   - a table whose `unsupported` holds `partition_of` or `inheritance`
///     (any change; `params.column` and `params.table` are the table),
///     `exclusion`, `not_valid` or `invalid_index` (a dropped column),
///     `invalid_index` (a change that builds the indexes again, see
///     `Checks::rebuilds_indexes`), or any entry for a created table;
///   - `include`: a dropped column an index with `INCLUDE` columns may name;
///   - `partition_objects`: a dropped column on a partitioned table one of
///     whose partitions has its own check or index (the model holds the
///     parent's only); a partition's invalid index reads as `invalid_index`;
///   - `not_valid`: a foreign key or check added in place of one the diff
///     drops by that name on a table with a `NOT VALID` constraint (it would
///     be validated, or lost when that fails);
///   - `generated` (a changed or virtual generated column, PG < 17 has no
///     `SET EXPRESSION`), `identity` (identity added to an existing column:
///     its sequence would start at 1 whatever the rows hold),
///     `nullability` (a nullable identity column, made NOT NULL by the
///     server), `auto_increment`, `charset`, `on_update` (MySQL only),
///     `default` / `expression` (text that would not stay inside its
///     parentheses), `name_length` (a name Postgres would truncate);
///   - keys: `primary_key_nullable` (a primary key over a nullable column,
///     which the server makes NOT NULL, as on MySQL), `index_type`,
///     `prefix_length`, `expression`, `unique_constraint` (a unique
///     constraint must be a plain ascending B-tree on columns), and an added
///     key's own `unsupported` entries (`params.column` is the element).
/// - `ddl.unknown_column` (`params.kind`, `params.name`, `params.column`):
///   an element that uses a column the diff drops ([`State::uses`]): the
///   server would drop it with the column.
/// - `ddl.duplicate_name` (`params.kind`, `params.name`): a new key, index or
///   constraint named like another of the table in the same namespace
///   (indexes; constraints).
/// - `ddl.read_only_element` (`kind = options`): MySQL table options and a
///   created table's partitioning.
pub(crate) fn design_issues(diff: &SchemaDiff) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let mut tables = Tables::of(diff);
    for (i, change) in diff.changes.iter().enumerate() {
        match change {
            SchemaChange::CreateTable { table } => created_table_issues(table, &mut issues),
            SchemaChange::RenameTable { to, .. } => name_issue(None, to, &mut issues),
            SchemaChange::DropTable { .. } => {}
            SchemaChange::AlterTable { table, change, .. } => {
                let checks = Checks {
                    table,
                    state: tables.get(table),
                    earlier: &diff.changes[..i],
                };
                checks.change(change, &mut issues);
            }
        }
        tables.apply(change);
    }
    let mut unique: Vec<ValidationIssue> = Vec::new();
    for issue in issues {
        if !unique.contains(&issue) {
            unique.push(issue);
        }
    }
    unique
}

pub(super) fn created_table_issues(table: &Table, issues: &mut Vec<ValidationIssue>) {
    for entry in &table.unsupported {
        issues.push(table_issue(&table.table, entry));
    }
    if table.options.partition.is_some() {
        issues.push(option_issue("partition"));
    }
    name_issue(None, &table.table.name, issues);
    // Across kinds, by namespace (`Checks::name_issues`); nc-diff checks
    // within a kind.
    let mut names: Vec<(&ElementId, &str, &str, Namespaces)> = Vec::new();
    names.extend(
        table
            .primary_key
            .iter()
            .filter_map(|k| Some((&k.id, "primary_key", k.name.as_deref()?, Namespaces::BOTH))),
    );
    names.extend(
        table
            .indexes
            .iter()
            .map(|i| (&i.id, "index", i.name.as_str(), Namespaces::of_index(i))),
    );
    names.extend(table.foreign_keys.iter().map(|f| {
        (
            &f.id,
            "foreign_key",
            f.name.as_str(),
            Namespaces::CONSTRAINT,
        )
    }));
    names.extend(
        table
            .checks
            .iter()
            .map(|c| (&c.id, "check", c.name.as_str(), Namespaces::CONSTRAINT)),
    );
    for (i, (id, kind, name, space)) in names.iter().enumerate() {
        let clash = |(_, k, n, s): &(&ElementId, &str, &str, Namespaces)| {
            n == name && k != kind && s.meets(*space)
        };
        if names[..i].iter().any(clash) {
            issues.push(duplicate_issue(id, kind, name));
        }
    }
    for c in &table.columns {
        column_issues(c, issues);
    }
    if let Some(key) = &table.primary_key {
        primary_key_issues(
            key,
            |name| table.columns.iter().find(|c| c.name == name),
            issues,
        );
    }
    for index in &table.indexes {
        index_issues(index, issues);
    }
    for fk in &table.foreign_keys {
        element_issues(&fk.id, &fk.name, &fk.unsupported, "foreign_key", issues);
    }
    for check in &table.checks {
        check_issues(
            &check.id,
            &check.name,
            &check.expression,
            &check.unsupported,
            issues,
        );
    }
}

/// The checks of one change of an existing table.
pub(super) struct Checks<'a> {
    table: &'a TableRef,
    state: Option<&'a State>,
    earlier: &'a [SchemaChange],
}

impl Checks<'_> {
    pub(super) fn has(&self, entry: &str) -> bool {
        self.state.is_some_and(|s| s.has(entry))
    }

    /// Whether an earlier change drops a foreign key or check named `name`.
    pub(super) fn replaces(&self, name: &str) -> bool {
        self.earlier.iter().any(|c| match c {
            SchemaChange::AlterTable { table, change, .. } if same_table(table, self.table) => {
                matches!(change,
                    TableChange::DropForeignKey { fk } if fk.name == name)
                    || matches!(change, TableChange::DropCheck { check } if check.name == name)
            }
            _ => false,
        })
    }

    pub(super) fn change(&self, change: &TableChange, issues: &mut Vec<ValidationIssue>) {
        for entry in READ_ONLY_TABLE.into_iter().filter(|e| self.has(e)) {
            issues.push(table_issue(self.table, entry));
        }
        if self.has("invalid_index") && self.rebuilds_indexes(change) {
            issues.push(match change {
                TableChange::AddColumn { column, .. } => {
                    attribute_issue(column, None, "invalid_index")
                }
                TableChange::AlterColumn { to, .. } => attribute_issue(to, None, "invalid_index"),
                _ => table_issue(self.table, "invalid_index"),
            });
        }
        self.name_issues(change, issues);
        let guarded = |entries: &[&'static str]| {
            let found: Vec<&str> = entries.iter().copied().filter(|e| self.has(e)).collect();
            found
        };
        match change {
            TableChange::AddColumn { column, position } => {
                // `nc-diff` places each added column after the one before it
                // in the draft: appended when that one is last by then.
                let last = self.state.and_then(|s| s.table.columns.last());
                let appended = match position {
                    ColumnPosition::Last => true,
                    ColumnPosition::After { column: c } => last.is_some_and(|l| l.name == *c),
                    ColumnPosition::First => false,
                };
                if !appended {
                    issues.push(issue(
                        Some(&column.id),
                        None,
                        codes::DDL_REORDER_UNSUPPORTED,
                        &[],
                    ));
                }
                column_issues(column, issues);
            }
            TableChange::DropColumn { column } => {
                for entry in guarded(&DROP_GUARDED) {
                    issues.push(attribute_issue(column, None, entry));
                }
                if let Some(state) = self.state {
                    self.dependents(state, &column.name, issues);
                }
            }
            TableChange::RenameColumn { column, .. } => {
                name_issue(Some(&column.id), &column.name, issues);
            }
            TableChange::AlterColumn { from, to, position } => {
                if position.is_some() {
                    issues.push(issue(
                        Some(&to.id),
                        None,
                        codes::DDL_REORDER_UNSUPPORTED,
                        &[],
                    ));
                }
                if from.generated != to.generated {
                    issues.push(attribute_issue(to, Some("expression"), "generated"));
                }
                if from.identity.is_none() && to.identity.is_some() {
                    issues.push(attribute_issue(to, None, "identity"));
                }
                if !is_retyped(from, to) && is_serial(&to.data_type) {
                    // `serial` reads as the integer type underneath.
                    type_issue(to, issues);
                }
                if is_retyped(from, to) {
                    let forgotten = from
                        .unsupported
                        .iter()
                        .filter(|a| !to.unsupported.contains(a));
                    for entry in to.unsupported.iter().chain(forgotten) {
                        issues.push(attribute_issue(to, None, entry));
                    }
                    type_issue(to, issues);
                }
                attribute_issues(to, issues);
            }
            TableChange::AddPrimaryKey { key } | TableChange::ReplacePrimaryKey { to: key, .. } => {
                let column = |name: &str| self.state.and_then(|s| s.column(name));
                primary_key_issues(key, column, issues);
            }
            TableChange::AddIndex { index } => index_issues(index, issues),
            TableChange::RenameIndex { index, .. } => {
                name_issue(Some(&index.id), &index.name, issues)
            }
            TableChange::AddForeignKey { fk } => {
                element_issues(&fk.id, &fk.name, &fk.unsupported, "foreign_key", issues);
                if self.has("not_valid") && self.replaces(&fk.name) {
                    issues.push(key_issue(
                        &fk.id,
                        &fk.name,
                        "not_valid",
                        ("foreign_key", &fk.name),
                    ));
                }
            }
            TableChange::AddCheck { check } => {
                check_issues(
                    &check.id,
                    &check.name,
                    &check.expression,
                    &check.unsupported,
                    issues,
                );
                if self.has("not_valid") && self.replaces(&check.name) {
                    issues.push(key_issue(
                        &check.id,
                        &check.name,
                        "not_valid",
                        ("check", &check.name),
                    ));
                }
            }
            TableChange::SetOption { option } => match option {
                TableOption::Engine { .. } => issues.push(option_issue("engine")),
                TableOption::DefaultCharset { .. } => issues.push(option_issue("charset")),
                TableOption::AutoIncrement { .. } => issues.push(option_issue("auto_increment")),
                TableOption::Comment { .. } | TableOption::Tablespace { .. } => {}
            },
            TableChange::ConvertCharset { .. } => issues.push(option_issue("charset")),
            TableChange::DropPrimaryKey { .. }
            | TableChange::DropIndex { .. }
            | TableChange::DropForeignKey { .. }
            | TableChange::DropCheck { .. } => {}
        }
    }

    /// Whether `change` would build the table's indexes again, which makes
    /// an invalid one valid (probed): a statement labelled `Rewrite` (a
    /// rewrite rebuilds every index; `SET TABLESPACE`, which does not, is
    /// refused with them), or a type change of a column an index uses
    /// ([`State::uses`]), even one that keeps the stored values.
    fn rebuilds_indexes(&self, change: &TableChange) -> bool {
        let retypes_indexed = match change {
            // A partition's own index may use it too (not in the model).
            TableChange::AlterColumn { from, to, .. } if is_retyped(from, to) => {
                self.state.is_none_or(|s| {
                    s.has("partition_objects") || s.uses(&to.name).iter().any(|u| u.is_index())
                })
            }
            _ => false,
        };
        let mut out = Out::default();
        let mut alter = Alter {
            table: self.table,
            state: self.state,
            rows: true,
            later: &[],
            built_later: &mut Vec::new(),
        };
        let rewrites = alter.change(change, &mut out).is_ok()
            && out
                .now
                .iter()
                .chain(&out.later)
                .any(|s| s.impact == Impact::Rewrite);
        retypes_indexed || rewrites
    }

    /// A new key, index or constraint named like another of the table in
    /// the same namespace (probed): an index (plain, or behind a primary key
    /// or unique constraint) is a relation and takes a name no other index
    /// has (42P07); a constraint (primary key, unique, foreign key, check)
    /// takes a name no other constraint of the table has (42710). A plain
    /// index and a check may share one. (A failed `ADD CONSTRAINT` outside
    /// the transaction must not be cleaned up by dropping that other one.)
    fn name_issues(&self, change: &TableChange, issues: &mut Vec<ValidationIssue>) {
        let Some(state) = self.state else {
            return;
        };
        let (id, kind, name, except) = match change {
            TableChange::AddIndex { index } | TableChange::RenameIndex { index, .. } => {
                (&index.id, "index", index.name.as_str(), None)
            }
            TableChange::AddPrimaryKey { key } => match &key.name {
                Some(name) => (&key.id, "primary_key", name.as_str(), None),
                None => return,
            },
            TableChange::ReplacePrimaryKey { from, to } => match &to.name {
                Some(name) => (&to.id, "primary_key", name.as_str(), from.name.as_deref()),
                None => return,
            },
            TableChange::AddForeignKey { fk } => (&fk.id, "foreign_key", fk.name.as_str(), None),
            TableChange::AddCheck { check } => (&check.id, "check", check.name.as_str(), None),
            _ => return,
        };
        let space = match change {
            TableChange::AddIndex { index } | TableChange::RenameIndex { index, .. } => {
                Namespaces::of_index(index)
            }
            TableChange::AddPrimaryKey { .. } | TableChange::ReplacePrimaryKey { .. } => {
                Namespaces::BOTH
            }
            _ => Namespaces::CONSTRAINT,
        };
        let taken = state
            .names()
            .into_iter()
            .any(|(n, s)| n == name && Some(n) != except && s.meets(space));
        if taken {
            issues.push(duplicate_issue(id, kind, name));
        }
    }

    /// The elements that use a dropped column ([`State::uses`]): the server
    /// drops them with it (probed, an `INCLUDE` column too).
    pub(super) fn dependents(
        &self,
        state: &State,
        column: &str,
        issues: &mut Vec<ValidationIssue>,
    ) {
        for u in state.uses(column) {
            issues.push(match u.how {
                // The model cannot tell whether it names this column.
                How::MaybeIncluded => key_issue(u.id, column, "include", (u.kind, u.name)),
                _ => {
                    let params = [("kind", u.kind), ("name", u.name), ("column", column)];
                    issue(Some(u.id), None, codes::DDL_UNKNOWN_COLUMN, &params)
                }
            });
        }
    }
}

/// A column the diff writes out whole.
pub(super) fn column_issues(c: &Column, issues: &mut Vec<ValidationIssue>) {
    type_issue(c, issues);
    for entry in &c.unsupported {
        issues.push(attribute_issue(c, None, entry));
    }
    attribute_issues(c, issues);
}

/// What any column the diff touches must not have.
pub(super) fn attribute_issues(c: &Column, issues: &mut Vec<ValidationIssue>) {
    let flags = [
        (c.auto_increment, "auto_increment"),
        (c.charset.is_some(), "charset"),
        (c.on_update.is_some(), "on_update"),
        (c.identity.is_some() && c.nullable, "nullability"),
    ];
    for (_, attribute) in flags.into_iter().filter(|(on, _)| *on) {
        issues.push(attribute_issue(c, None, attribute));
    }
    if let Some(g) = &c.generated
        && (!g.stored || !fits(&g.expression))
    {
        issues.push(attribute_issue(c, Some("expression"), "generated"));
    }
    if let Some(ColumnDefault::Expression { sql }) = &c.default
        && !fits(sql)
    {
        issues.push(attribute_issue(c, Some("default"), "default"));
    }
    name_issue(Some(&c.id), &c.name, issues);
}

pub(super) fn type_issue(c: &Column, issues: &mut Vec<ValidationIssue>) {
    let t = normalize_pg_type(&c.data_type);
    if !is_type(&t) || is_serial(&c.data_type) {
        let params = [
            ("column", c.name.as_str()),
            ("data_type", c.data_type.as_str()),
        ];
        issues.push(issue(
            Some(&c.id),
            Some("data_type"),
            codes::DDL_INVALID_TYPE,
            &params,
        ));
    }
}

pub(super) fn primary_key_issues<'a>(
    key: &PrimaryKey,
    column: impl Fn(&str) -> Option<&'a Column>,
    issues: &mut Vec<ValidationIssue>,
) {
    let name = key.name.as_deref().unwrap_or("PRIMARY");
    element_issues(&key.id, name, &key.unsupported, "primary_key", issues);
    for c in key
        .columns
        .iter()
        .filter_map(|n| column(n))
        .filter(|c| c.nullable)
    {
        issues.push(attribute_issue(c, None, "primary_key_nullable"));
    }
}

pub(super) fn index_issues(index: &Index, issues: &mut Vec<ValidationIssue>) {
    let named = ("index", index.name.as_str());
    let mut push = |column: &str, attribute: &str| {
        issues.push(key_issue(&index.id, column, attribute, named));
    };
    let method = method(index);
    if !METHODS.contains(&method.as_str()) {
        push(&index.name, "index_type");
    }
    for part in &index.parts {
        let column = part.column.as_deref().unwrap_or(&index.name);
        if part.length.is_some() {
            push(column, "prefix_length");
        }
        let expression_fits = part.expression.as_deref().is_some_and(fits);
        if part.column.is_none() && !expression_fits {
            push(column, "expression");
        }
    }
    if index.predicate.as_deref().is_some_and(|p| !fits(p)) {
        push(&index.name, "expression");
    }
    let constraint_shape = index.unique
        && method == "btree"
        && index.predicate.is_none()
        && index
            .parts
            .iter()
            .all(|p| p.column.is_some() && !p.descending);
    if index.is_constraint && !constraint_shape {
        push(&index.name, "unique_constraint");
    }
    element_issues(&index.id, &index.name, &index.unsupported, "index", issues);
}

pub(super) fn check_issues(
    id: &ElementId,
    name: &str,
    expression: &str,
    unsupported: &[String],
    issues: &mut Vec<ValidationIssue>,
) {
    if !fits(expression) {
        issues.push(key_issue(id, name, "expression", ("check", name)));
    }
    element_issues(id, name, unsupported, "check", issues);
}

/// An added key's own `unsupported` entries and its name.
pub(super) fn element_issues(
    id: &ElementId,
    name: &str,
    unsupported: &[String],
    kind: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    for entry in unsupported {
        issues.push(key_issue(id, name, entry, (kind, name)));
    }
    name_issue(Some(id), name, issues);
}

pub(super) fn name_issue(
    element: Option<&ElementId>,
    name: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    if name.len() > MAX_NAME_BYTES {
        let params = [("column", name), ("attribute", "name_length")];
        issues.push(issue(
            element,
            Some("name"),
            codes::DDL_UNSUPPORTED_ATTRIBUTE,
            &params,
        ));
    }
}

pub(super) fn issue(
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

pub(super) fn attribute_issue(c: &Column, field: Option<&str>, attribute: &str) -> ValidationIssue {
    let params = [("column", c.name.as_str()), ("attribute", attribute)];
    issue(
        Some(&c.id),
        field,
        codes::DDL_UNSUPPORTED_ATTRIBUTE,
        &params,
    )
}

/// `ddl.unsupported_attribute` of a key or check; `column` is the column at
/// fault or the element's name, `named` names the element.
pub(super) fn key_issue(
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

pub(super) fn table_issue(table: &TableRef, entry: &str) -> ValidationIssue {
    let name = table.name.as_str();
    let params = [("column", name), ("attribute", entry), ("table", name)];
    issue(None, None, codes::DDL_UNSUPPORTED_ATTRIBUTE, &params)
}

pub(super) fn duplicate_issue(id: &ElementId, kind: &str, name: &str) -> ValidationIssue {
    let params = [("kind", kind), ("name", name)];
    issue(Some(id), Some("name"), codes::DDL_DUPLICATE_NAME, &params)
}

fn option_issue(name: &str) -> ValidationIssue {
    let params = [("kind", "options"), ("name", name)];
    issue(None, Some("option"), codes::DDL_READ_ONLY_ELEMENT, &params)
}
