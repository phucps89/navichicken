//! `validate_table`: engine-neutral checks of a designer draft.

use nc_core::codes;
use nc_core::model::{
    Check, Column, ElementId, ForeignKey, Index, PrimaryKey, Table, ValidationIssue,
};
use nc_core::schema::TableRef;
use nc_core::sql::SqlFlavor;
use std::collections::{BTreeMap, HashMap, HashSet};

/// What the draft gets wrong before it is diffed (design §5, "validation
/// before apply"); empty when it may be previewed. Engine-specific checks
/// (types, attributes a renderer cannot keep) are the dialect's
/// `validate_design`. Names compare case-insensitively on
/// [`SqlFlavor::MySql`], exactly on Postgres.
///
/// - Every table, column, index, foreign key and check needs a name
///   (`ddl.name_required`); a table needs a column (`ddl.no_columns`); names
///   are unique per kind (`ddl.duplicate_name`, on each later holder).
/// - Primary key, index and foreign key columns exist in the draft, and so
///   do the referenced columns of a foreign key to its own table or to a
///   table in `referenced` (`ddl.unknown_column`).
/// - An `auto_increment` column is the first part of the primary key or of
///   an index (`ddl.auto_increment_needs_key`).
/// - A foreign key lists as many columns as it references
///   (`ddl.fk_column_count`), each of the referenced column's type
///   (`ddl.fk_type_mismatch`), checked against the draft itself for a
///   self-reference or the table in `referenced`; a table not passed in is
///   not checked.
/// - With `original` (an existing table):
///   - a column another table's foreign key references
///     (`original.referenced_by`) is not dropped or retyped, and the primary
///     key or unique index such a key relies on (the same columns) is not
///     dropped or changed (`ddl.referenced_by_other_table`, `tables` the
///     referencing tables, comma-separated). Renames are fine: both servers
///     carry the foreign key along.
///   - `ddl.read_only_element` for a change to a generated column (a rename
///     excepted: renderers re-emit the clause), to an index with a
///     `predicate` or `unsupported` attributes (a rename of the index or of
///     its columns excepted), or to `options.partition`.
///   - `ddl.read_only_element` (Task-1-review I1) for a primary key, foreign
///     key or check whose original has `unsupported` attributes and whose
///     draft (same id) differs from it in any field, a rename included: a
///     foreign key or check is renamed by drop + add and a changed primary
///     key is replaced, so the attribute would be lost. This is
///     conservative: renaming a column of such a key changes its column
///     list, which is refused too, although the servers would keep the key.
///     Keeping such an element unchanged, or dropping it, is fine.
///   - `ddl.read_only_element` for a new element (new id) that takes the
///     name of a dropped one with `unsupported` attributes (delete + add
///     would lose them), and for any new primary key replacing a dropped one
///     with `unsupported` attributes (a table has one).
///
/// Swapped or cyclic renames are valid: the diff runs them through a
/// temporary name.
pub fn validate_table(
    draft: &Table,
    original: Option<&Table>,
    referenced: &[Table],
    flavor: SqlFlavor,
) -> Vec<ValidationIssue> {
    let mut v = Validator {
        flavor,
        issues: Vec::new(),
    };
    v.names(draft);
    v.duplicates(draft);
    v.unknown_columns(draft);
    v.auto_increment(draft);
    v.foreign_keys(draft, referenced);
    if let Some(original) = original {
        v.referenced_by(original, draft);
        v.read_only(original, draft);
    }
    v.issues
}

const PRIMARY_KEY: &str = "primary_key";
const INDEX: &str = "index";
const FOREIGN_KEY: &str = "foreign_key";
const CHECK: &str = "check";
const COLUMN: &str = "column";

/// The name `ddl.*` messages show for a primary key.
fn pk_name(pk: &PrimaryKey) -> &str {
    pk.name.as_deref().unwrap_or("PRIMARY KEY")
}

/// `schema.table` (Postgres) or `database.table` (MySQL).
fn qualified(t: &TableRef) -> String {
    format!("{}.{}", t.schema.as_deref().unwrap_or(&t.database), t.name)
}

struct Validator {
    flavor: SqlFlavor,
    issues: Vec<ValidationIssue>,
}

impl Validator {
    /// `name` as it compares on this server.
    fn key(&self, name: &str) -> String {
        match self.flavor {
            SqlFlavor::MySql => name.to_lowercase(),
            SqlFlavor::Postgres => name.to_owned(),
        }
    }

    fn same(&self, a: &str, b: &str) -> bool {
        self.key(a) == self.key(b)
    }

    fn same_table(&self, a: &TableRef, b: &TableRef) -> bool {
        self.same(&a.database, &b.database)
            && a.schema.as_deref().map(|s| self.key(s)) == b.schema.as_deref().map(|s| self.key(s))
            && self.same(&a.name, &b.name)
    }

    fn column<'t>(&self, table: &'t Table, name: &str) -> Option<&'t Column> {
        table.columns.iter().find(|c| self.same(&c.name, name))
    }

    fn push(
        &mut self,
        element: Option<&ElementId>,
        field: Option<&str>,
        code: &str,
        params: &[(&str, &str)],
    ) {
        self.issues.push(ValidationIssue {
            element: element.cloned(),
            field: field.map(str::to_owned),
            code: code.to_owned(),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
        });
    }

    fn refuse(&mut self, element: Option<&ElementId>, kind: &str, name: &str) {
        let field = (kind == "options").then_some("option");
        self.push(
            element,
            field,
            codes::DDL_READ_ONLY_ELEMENT,
            &[("kind", kind), ("name", name)],
        );
    }

    fn names(&mut self, t: &Table) {
        let required = |v: &mut Self, element: Option<&ElementId>, kind: &str, name: &str| {
            if name.trim().is_empty() {
                v.push(
                    element,
                    Some("name"),
                    codes::DDL_NAME_REQUIRED,
                    &[("kind", kind)],
                );
            }
        };
        required(self, None, "table", &t.table.name);
        for c in &t.columns {
            required(self, Some(&c.id), COLUMN, &c.name);
        }
        for i in &t.indexes {
            required(self, Some(&i.id), INDEX, &i.name);
        }
        for fk in &t.foreign_keys {
            required(self, Some(&fk.id), FOREIGN_KEY, &fk.name);
        }
        for c in &t.checks {
            required(self, Some(&c.id), CHECK, &c.name);
        }
        if t.columns.is_empty() {
            self.push(None, None, codes::DDL_NO_COLUMNS, &[]);
        }
    }

    fn duplicates(&mut self, t: &Table) {
        let columns = t.columns.iter().map(|c| (&c.id, c.name.as_str()));
        self.duplicates_of(COLUMN, columns.collect());
        let indexes = t.indexes.iter().map(|i| (&i.id, i.name.as_str()));
        self.duplicates_of(INDEX, indexes.collect());
        let fks = t.foreign_keys.iter().map(|fk| (&fk.id, fk.name.as_str()));
        self.duplicates_of(FOREIGN_KEY, fks.collect());
        let checks = t.checks.iter().map(|c| (&c.id, c.name.as_str()));
        self.duplicates_of(CHECK, checks.collect());
    }

    fn duplicates_of(&mut self, kind: &str, elements: Vec<(&ElementId, &str)>) {
        let mut seen = HashSet::new();
        for (id, name) in elements {
            if !name.trim().is_empty() && !seen.insert(self.key(name)) {
                self.push(
                    Some(id),
                    Some("name"),
                    codes::DDL_DUPLICATE_NAME,
                    &[("kind", kind), ("name", name)],
                );
            }
        }
    }

    fn unknown(
        &mut self,
        t: &Table,
        element: &ElementId,
        field: &str,
        kind: &str,
        name: &str,
        columns: &[&str],
    ) {
        for column in columns {
            if self.column(t, column).is_none() {
                self.push(
                    Some(element),
                    Some(field),
                    codes::DDL_UNKNOWN_COLUMN,
                    &[("kind", kind), ("name", name), ("column", column)],
                );
            }
        }
    }

    fn unknown_columns(&mut self, t: &Table) {
        if let Some(pk) = &t.primary_key {
            let columns: Vec<&str> = pk.columns.iter().map(String::as_str).collect();
            self.unknown(t, &pk.id, "columns", PRIMARY_KEY, pk_name(pk), &columns);
        }
        for i in &t.indexes {
            let columns: Vec<&str> = i.parts.iter().filter_map(|p| p.column.as_deref()).collect();
            self.unknown(t, &i.id, "columns", INDEX, &i.name, &columns);
        }
        for fk in &t.foreign_keys {
            let columns: Vec<&str> = fk.columns.iter().map(String::as_str).collect();
            self.unknown(t, &fk.id, "columns", FOREIGN_KEY, &fk.name, &columns);
        }
    }

    fn auto_increment(&mut self, t: &Table) {
        let pk_first = t.primary_key.as_ref().and_then(|pk| pk.columns.first());
        let index_firsts = t
            .indexes
            .iter()
            .filter_map(|i| i.parts.first().and_then(|p| p.column.as_ref()));
        let firsts: Vec<&String> = pk_first.into_iter().chain(index_firsts).collect();
        for c in t.columns.iter().filter(|c| c.auto_increment) {
            if !firsts.iter().any(|f| self.same(f, &c.name)) {
                self.push(
                    Some(&c.id),
                    None,
                    codes::DDL_AUTO_INCREMENT_NEEDS_KEY,
                    &[("column", &c.name)],
                );
            }
        }
    }

    fn foreign_keys(&mut self, t: &Table, referenced: &[Table]) {
        for fk in &t.foreign_keys {
            if fk.columns.len() != fk.ref_columns.len() {
                self.push(
                    Some(&fk.id),
                    Some("ref_columns"),
                    codes::DDL_FK_COLUMN_COUNT,
                    &[("foreign_key", &fk.name)],
                );
                continue;
            }
            let target = if self.same_table(&fk.ref_table, &t.table) {
                Some(t)
            } else {
                referenced
                    .iter()
                    .find(|r| self.same_table(&r.table, &fk.ref_table))
            };
            let Some(target) = target else { continue };
            for (column, ref_column) in fk.columns.iter().zip(&fk.ref_columns) {
                let Some(to) = self.column(target, ref_column) else {
                    self.push(
                        Some(&fk.id),
                        Some("ref_columns"),
                        codes::DDL_UNKNOWN_COLUMN,
                        &[
                            ("kind", FOREIGN_KEY),
                            ("name", &fk.name),
                            ("column", ref_column),
                        ],
                    );
                    continue;
                };
                // An unknown own column was reported above.
                let Some(from) = self.column(t, column) else {
                    continue;
                };
                if !from.data_type.eq_ignore_ascii_case(&to.data_type) {
                    self.push(
                        Some(&fk.id),
                        Some("columns"),
                        codes::DDL_FK_TYPE_MISMATCH,
                        &[
                            ("foreign_key", &fk.name),
                            ("column", column),
                            ("ref_column", ref_column),
                        ],
                    );
                }
            }
        }
    }

    /// The referencing tables of the inbound foreign keys `relies` accepts,
    /// each once, in `referenced_by` order.
    fn referencing_tables(
        &self,
        original: &Table,
        relies: impl Fn(&[String]) -> bool,
    ) -> Option<String> {
        let mut tables: Vec<String> = Vec::new();
        for fk in original
            .referenced_by
            .iter()
            .filter(|fk| relies(&fk.ref_columns))
        {
            let name = qualified(&fk.table);
            if !tables.contains(&name) {
                tables.push(name);
            }
        }
        (!tables.is_empty()).then(|| tables.join(", "))
    }

    /// Whether `columns` are the referenced columns `ref_columns`, in any
    /// order.
    fn same_columns(&self, columns: &[&str], ref_columns: &[String]) -> bool {
        let mut a: Vec<String> = columns.iter().map(|c| self.key(c)).collect();
        let mut b: Vec<String> = ref_columns.iter().map(|c| self.key(c)).collect();
        a.sort();
        b.sort();
        a == b
    }

    fn referenced_by(&mut self, original: &Table, draft: &Table) {
        if original.referenced_by.is_empty() {
            return;
        }
        let draft_columns = by_id(&draft.columns, |c| &c.id);
        for o in &original.columns {
            let field = match draft_columns.get(&o.id) {
                None => None,
                Some(d) if !d.data_type.eq_ignore_ascii_case(&o.data_type) => Some("data_type"),
                Some(_) => continue,
            };
            let relies = |refs: &[String]| refs.iter().any(|r| self.same(r, &o.name));
            if let Some(tables) = self.referencing_tables(original, relies) {
                self.push(
                    Some(&o.id),
                    field,
                    codes::DDL_REFERENCED_BY_OTHER_TABLE,
                    &[("column", &o.name), ("tables", &tables)],
                );
            }
        }

        // The keys the draft drops or changes (renames aside).
        let renames = Renames::between(original, draft);
        let mut keys: Vec<(&ElementId, Vec<&str>)> = Vec::new();
        if let Some(o) = &original.primary_key {
            let kept = draft.primary_key.as_ref().is_some_and(|d| {
                *d == PrimaryKey {
                    id: d.id.clone(),
                    ..renames.primary_key(o)
                }
            });
            if !kept {
                keys.push((&o.id, o.columns.iter().map(String::as_str).collect()));
            }
        }
        let draft_indexes = by_id(&draft.indexes, |i| &i.id);
        for o in original.indexes.iter().filter(|i| i.unique) {
            let kept = draft_indexes.get(&o.id).is_some_and(|d| {
                **d == Index {
                    name: d.name.clone(),
                    ..renames.index(o)
                }
            });
            if !kept {
                let columns = o.parts.iter().filter_map(|p| p.column.as_deref());
                keys.push((&o.id, columns.collect()));
            }
        }
        for (id, columns) in keys {
            let relies = |refs: &[String]| self.same_columns(&columns, refs);
            let Some(tables) = self.referencing_tables(original, relies) else {
                continue;
            };
            self.push(
                Some(id),
                Some("columns"),
                codes::DDL_REFERENCED_BY_OTHER_TABLE,
                &[("column", &columns.join(", ")), ("tables", &tables)],
            );
        }
    }

    fn read_only(&mut self, original: &Table, draft: &Table) {
        let renames = Renames::between(original, draft);

        // Generated columns (a rename keeps the clause).
        let original_columns = by_id(&original.columns, |c| &c.id);
        for d in &draft.columns {
            let Some(o) = original_columns.get(&d.id) else {
                continue;
            };
            let renamed = Column {
                name: d.name.clone(),
                ..(*o).clone()
            };
            if (o.generated.is_some() || d.generated.is_some()) && renamed != *d {
                self.refuse(Some(&d.id), COLUMN, &d.name);
            }
        }

        // Primary key.
        match (&original.primary_key, &draft.primary_key) {
            // A new id is a new key in the dropped one's place.
            (Some(o), Some(d)) if !o.unsupported.is_empty() && o != d => {
                self.refuse(Some(&d.id), PRIMARY_KEY, pk_name(d));
            }
            _ => {}
        }

        // Indexes: a predicate or unsupported attributes.
        let original_indexes = by_id(&original.indexes, |i| &i.id);
        for d in &draft.indexes {
            match original_indexes.get(&d.id) {
                Some(o) => {
                    let special = |i: &Index| i.predicate.is_some() || !i.unsupported.is_empty();
                    let kept = Index {
                        name: d.name.clone(),
                        ..renames.index(o)
                    } == *d;
                    if (special(o) || special(d)) && !kept {
                        self.refuse(Some(&d.id), INDEX, &d.name);
                    }
                }
                None => self.reused_name(&original.indexes, &draft.indexes, d, INDEX),
            }
        }

        // Foreign keys and checks with unsupported attributes.
        self.constraints(&original.foreign_keys, &draft.foreign_keys, FOREIGN_KEY);
        self.constraints(&original.checks, &draft.checks, CHECK);

        if draft.options.partition != original.options.partition {
            self.refuse(None, "options", "partition");
        }
    }

    /// Foreign keys or checks: one whose original has `unsupported`
    /// attributes is kept as it is or dropped; a new one does not take the
    /// name of such a dropped one.
    fn constraints<T: Constraint>(&mut self, original: &[T], draft: &[T], kind: &str) {
        let originals = by_id(original, |e| e.id());
        for d in draft {
            match originals.get(d.id()) {
                Some(o) if !o.unsupported().is_empty() && *o != d => {
                    self.refuse(Some(d.id()), kind, d.name());
                }
                Some(_) => {}
                None => self.reused_name(original, draft, d, kind),
            }
        }
    }

    /// `ddl.read_only_element` when the new element `new` takes the name of
    /// an original element with `unsupported` attributes that the draft
    /// drops.
    fn reused_name<T: Constraint>(&mut self, original: &[T], draft: &[T], new: &T, kind: &str) {
        let kept: HashSet<&ElementId> = draft.iter().map(|e| e.id()).collect();
        let reuses = original.iter().any(|o| {
            !o.unsupported().is_empty() && !kept.contains(o.id()) && self.same(o.name(), new.name())
        });
        if reuses {
            self.refuse(Some(new.id()), kind, new.name());
        }
    }
}

/// What the read-only checks need of an index, foreign key or check.
trait Constraint: PartialEq {
    fn id(&self) -> &ElementId;
    fn name(&self) -> &str;
    fn unsupported(&self) -> &[String];
}

macro_rules! constraint {
    ($($t:ty),*) => {$(
        impl Constraint for $t {
            fn id(&self) -> &ElementId {
                &self.id
            }
            fn name(&self) -> &str {
                &self.name
            }
            fn unsupported(&self) -> &[String] {
                &self.unsupported
            }
        }
    )*};
}
constraint!(Index, ForeignKey, Check);

fn by_id<T>(items: &[T], id: impl Fn(&T) -> &ElementId) -> HashMap<&ElementId, &T> {
    items.iter().map(|item| (id(item), item)).collect()
}

/// Original column name → draft name, for the columns the draft renames.
struct Renames(HashMap<String, String>);

impl Renames {
    fn between(original: &Table, draft: &Table) -> Self {
        let draft_columns = by_id(&draft.columns, |c| &c.id);
        Self(
            original
                .columns
                .iter()
                .filter_map(|o| {
                    let d = draft_columns.get(&o.id)?;
                    (d.name != o.name).then(|| (o.name.clone(), d.name.clone()))
                })
                .collect(),
        )
    }

    fn name(&self, name: &str) -> String {
        self.0.get(name).cloned().unwrap_or_else(|| name.to_owned())
    }

    fn primary_key(&self, pk: &PrimaryKey) -> PrimaryKey {
        PrimaryKey {
            columns: pk.columns.iter().map(|c| self.name(c)).collect(),
            ..pk.clone()
        }
    }

    fn index(&self, index: &Index) -> Index {
        let mut index = index.clone();
        for part in &mut index.parts {
            if let Some(column) = &mut part.column {
                *column = self.name(column);
            }
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::*;
    use nc_core::codes;
    use nc_core::model::*;
    use std::collections::BTreeMap;

    /// `(code, params)` of each issue, in order.
    fn found(issues: &[ValidationIssue]) -> Vec<(String, BTreeMap<String, String>)> {
        issues
            .iter()
            .map(|i| (i.code.clone(), i.params.clone()))
            .collect()
    }

    fn expect(code: &str, params: &[(&str, &str)]) -> (String, BTreeMap<String, String>) {
        (
            code.to_owned(),
            params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn my(draft: &Table, original: Option<&Table>) -> Vec<ValidationIssue> {
        validate_table(draft, original, &[], SqlFlavor::MySql)
    }

    fn pg(draft: &Table, original: Option<&Table>) -> Vec<ValidationIssue> {
        validate_table(draft, original, &[], SqlFlavor::Postgres)
    }

    fn read_only(kind: &str, name: &str) -> (String, BTreeMap<String, String>) {
        expect(
            codes::DDL_READ_ONLY_ELEMENT,
            &[("kind", kind), ("name", name)],
        )
    }

    /// `shop.customers (id <id_type> PK)`.
    fn customers(id_type: &str) -> Table {
        let (mut t, _) = orders();
        t.table = tref("customers");
        t.columns = vec![column("id", id_type)];
        t
    }

    /// `orders` with `fk_c (customer_id) -> customers (id)`.
    fn orders_with_fk() -> (Table, Table) {
        let (mut t, _) = orders();
        t.foreign_keys = vec![foreign_key("fk_c", "customer_id", "customers")];
        (t.clone(), t)
    }

    fn inbound(table: &str, columns: &[&str], ref_columns: &[&str]) -> InboundForeignKey {
        InboundForeignKey {
            name: format!("fk_{table}"),
            table: tref(table),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            ref_columns: ref_columns.iter().map(|c| c.to_string()).collect(),
        }
    }

    #[test]
    fn valid_draft_has_no_issues() {
        let (orig, draft) = orders_with_keys();
        assert!(my(&draft, Some(&orig)).is_empty());
        assert!(my(&draft, None).is_empty());
        assert!(pg(&draft, Some(&orig)).is_empty());
    }

    #[test]
    fn validate_reports_duplicates_case_insensitive_on_mysql() {
        let (_, mut draft) = orders();
        draft.columns[0].name = "ID".into();
        draft.columns.push(column("id", "int"));
        let issues = my(&draft, None);
        assert_eq!(
            found(&issues),
            [expect(
                codes::DDL_DUPLICATE_NAME,
                &[("kind", "column"), ("name", "id")]
            )]
        );
        assert_eq!(issues[0].element, Some(draft.columns[3].id.clone()));
        assert_eq!(issues[0].field.as_deref(), Some("name"));
        assert!(pg(&draft, None).is_empty());
    }

    #[test]
    fn duplicates_are_reported_per_kind() {
        let (_, mut draft) = orders_with_keys();
        draft.indexes.push(index("IX_CUSTOMER", "note"));
        draft
            .foreign_keys
            .push(foreign_key("fk_customer", "note", "customers"));
        draft.checks = vec![check("ck", "id > 0"), check("ck", "id < 9")];
        // A foreign key may share its name with an index (other namespace).
        draft.indexes.push(index("fk_customer", "note"));
        assert_eq!(
            found(&my(&draft, None)),
            [
                expect(
                    codes::DDL_DUPLICATE_NAME,
                    &[("kind", "index"), ("name", "IX_CUSTOMER")]
                ),
                expect(
                    codes::DDL_DUPLICATE_NAME,
                    &[("kind", "foreign_key"), ("name", "fk_customer")]
                ),
                expect(
                    codes::DDL_DUPLICATE_NAME,
                    &[("kind", "check"), ("name", "ck")]
                ),
            ]
        );
        // Postgres: only the exact duplicates.
        assert_eq!(found(&pg(&draft, None)).len(), 2);
    }

    #[test]
    fn empty_names_and_no_columns() {
        let (_, mut draft) = orders_with_keys();
        draft.table.name = " ".into();
        draft.columns[2].name = String::new();
        draft.indexes[0].name = String::new();
        draft.foreign_keys[0].name = String::new();
        draft.checks = vec![check("", "id > 0")];
        let issues = my(&draft, None);
        let kinds: Vec<_> = issues
            .iter()
            .map(|i| (i.code.as_str(), i.params["kind"].as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                (codes::DDL_NAME_REQUIRED, "table"),
                (codes::DDL_NAME_REQUIRED, "column"),
                (codes::DDL_NAME_REQUIRED, "index"),
                (codes::DDL_NAME_REQUIRED, "foreign_key"),
                (codes::DDL_NAME_REQUIRED, "check"),
            ]
        );
        assert_eq!(issues[0].element, None);
        assert_eq!(issues[1].element, Some(draft.columns[2].id.clone()));
        // Two empty names are not also a duplicate.
        draft.columns[1].name = String::new();
        assert!(
            my(&draft, None)
                .iter()
                .all(|i| i.code != codes::DDL_DUPLICATE_NAME)
        );

        let (_, mut empty) = orders();
        empty.columns.clear();
        empty.primary_key = None;
        assert_eq!(
            found(&my(&empty, None)),
            [expect(codes::DDL_NO_COLUMNS, &[])]
        );
    }

    #[test]
    fn unknown_columns_of_keys() {
        let (_, mut draft) = orders_with_keys();
        draft.primary_key.as_mut().unwrap().columns = vec!["Id".into(), "nope".into()];
        draft.indexes[0].parts.push(IndexPart {
            column: None,
            expression: Some("lower(note)".into()),
            length: None,
            descending: false,
        });
        draft.indexes[0].parts[0].column = Some("missing".into());
        draft.foreign_keys[0].columns = vec!["gone".into()];
        let issues = my(&draft, None);
        assert_eq!(
            found(&issues),
            [
                expect(
                    codes::DDL_UNKNOWN_COLUMN,
                    &[
                        ("kind", "primary_key"),
                        ("name", "PRIMARY KEY"),
                        ("column", "nope")
                    ]
                ),
                expect(
                    codes::DDL_UNKNOWN_COLUMN,
                    &[
                        ("kind", "index"),
                        ("name", "ix_customer"),
                        ("column", "missing")
                    ]
                ),
                expect(
                    codes::DDL_UNKNOWN_COLUMN,
                    &[
                        ("kind", "foreign_key"),
                        ("name", "fk_customer"),
                        ("column", "gone")
                    ]
                ),
            ]
        );
        assert_eq!(issues[0].field.as_deref(), Some("columns"));
        // Postgres compares exactly: `Id` is unknown too.
        assert_eq!(found(&pg(&draft, None)).len(), 4);
    }

    #[test]
    fn validate_auto_increment_needs_key() {
        let needs =
            |column: &str| expect(codes::DDL_AUTO_INCREMENT_NEEDS_KEY, &[("column", column)]);
        let (_, mut draft) = orders();
        draft.columns[0].auto_increment = true;
        assert!(my(&draft, None).is_empty(), "first part of the primary key");

        draft.columns[1].auto_increment = true;
        let issues = my(&draft, None);
        assert_eq!(found(&issues), [needs("customer_id")]);
        assert_eq!(issues[0].element, Some(draft.columns[1].id.clone()));

        // The second part of a key does not count.
        let mut ix = index("ix_note_customer", "note");
        ix.parts.push(IndexPart {
            column: Some("customer_id".into()),
            ..ix.parts[0].clone()
        });
        draft.indexes = vec![ix];
        assert_eq!(found(&my(&draft, None)), [needs("customer_id")]);

        // The first part of an index does (case-insensitive on MySQL).
        draft.indexes.push(index("ix_customer", "CUSTOMER_ID"));
        assert!(my(&draft, None).is_empty());
        // Postgres compares exactly: `CUSTOMER_ID` is another column there.
        assert!(found(&pg(&draft, None)).contains(&needs("customer_id")));

        // Nor does the second column of the primary key.
        let (_, mut draft) = orders();
        draft.primary_key.as_mut().unwrap().columns = vec!["customer_id".into(), "id".into()];
        draft.columns[0].auto_increment = true;
        assert_eq!(found(&my(&draft, None)), [needs("id")]);
    }

    #[test]
    fn validate_fk_type_mismatch_against_referenced() {
        let (_, draft) = orders_with_fk();
        let issues = validate_table(&draft, None, &[customers("bigint")], SqlFlavor::MySql);
        assert_eq!(
            found(&issues),
            [expect(
                codes::DDL_FK_TYPE_MISMATCH,
                &[
                    ("foreign_key", "fk_c"),
                    ("column", "customer_id"),
                    ("ref_column", "id")
                ]
            )]
        );
        assert_eq!(issues[0].element, Some(draft.foreign_keys[0].id.clone()));
        // Same type (types compare case-insensitively): fine.
        assert!(validate_table(&draft, None, &[customers("INT")], SqlFlavor::MySql).is_empty());
        // Referenced table not loaded: nothing to compare with.
        assert!(my(&draft, None).is_empty());
    }

    #[test]
    fn fk_against_its_own_table_and_missing_ref_columns() {
        let (_, mut draft) = orders();
        draft.columns.push(column("parent_id", "bigint"));
        draft.foreign_keys = vec![foreign_key("fk_parent", "parent_id", "orders")];
        assert_eq!(
            found(&my(&draft, None)),
            [expect(
                codes::DDL_FK_TYPE_MISMATCH,
                &[
                    ("foreign_key", "fk_parent"),
                    ("column", "parent_id"),
                    ("ref_column", "id")
                ]
            )]
        );
        draft.columns[3].data_type = "int".into();
        assert!(my(&draft, None).is_empty());

        // A referenced column that does not exist.
        draft.foreign_keys[0].ref_columns = vec!["nope".into()];
        let issues = my(&draft, None);
        assert_eq!(
            found(&issues),
            [expect(
                codes::DDL_UNKNOWN_COLUMN,
                &[
                    ("kind", "foreign_key"),
                    ("name", "fk_parent"),
                    ("column", "nope")
                ]
            )]
        );
        assert_eq!(issues[0].field.as_deref(), Some("ref_columns"));
        let (_, mut other) = orders_with_fk();
        other.foreign_keys[0].ref_columns = vec!["code".into()];
        assert_eq!(
            found(&validate_table(
                &other,
                None,
                &[customers("int")],
                SqlFlavor::MySql
            )),
            [expect(
                codes::DDL_UNKNOWN_COLUMN,
                &[
                    ("kind", "foreign_key"),
                    ("name", "fk_c"),
                    ("column", "code")
                ]
            )]
        );
    }

    #[test]
    fn fk_column_count() {
        let (_, mut draft) = orders_with_fk();
        draft.foreign_keys[0].ref_columns = vec!["id".into(), "code".into()];
        let issues = validate_table(&draft, None, &[customers("int")], SqlFlavor::MySql);
        assert_eq!(
            found(&issues),
            [expect(
                codes::DDL_FK_COLUMN_COUNT,
                &[("foreign_key", "fk_c")]
            )]
        );
        assert_eq!(issues[0].field.as_deref(), Some("ref_columns"));
    }

    #[test]
    fn validate_refuses_retype_of_referenced_column() {
        let (mut orig, _) = orders();
        orig.referenced_by = vec![inbound("order_items", &["order_id"], &["id"])];
        let mut draft = orig.clone();
        draft.columns[0].data_type = "bigint".into();
        let issues = my(&draft, Some(&orig));
        assert_eq!(
            found(&issues),
            [expect(
                codes::DDL_REFERENCED_BY_OTHER_TABLE,
                &[("column", "id"), ("tables", "shop.order_items")]
            )]
        );
        assert_eq!(issues[0].element, Some(orig.columns[0].id.clone()));
        assert_eq!(issues[0].field.as_deref(), Some("data_type"));

        // Two referencing tables (one in a Postgres schema), listed once each.
        let mut invoices = inbound("invoices", &["order_id"], &["ID"]);
        invoices.table.schema = Some("billing".into());
        orig.referenced_by.push(invoices);
        orig.referenced_by
            .push(inbound("order_items", &["order_id2"], &["id"]));
        draft.referenced_by = orig.referenced_by.clone();
        assert_eq!(
            found(&my(&draft, Some(&orig))),
            [expect(
                codes::DDL_REFERENCED_BY_OTHER_TABLE,
                &[
                    ("column", "id"),
                    ("tables", "shop.order_items, billing.invoices")
                ]
            )]
        );

        // Dropping it is refused too (and the key that names it).
        let mut dropped = orig.clone();
        dropped.columns.remove(0);
        dropped.primary_key = None;
        let issues = my(&dropped, Some(&orig));
        assert_eq!(issues[0].code, codes::DDL_REFERENCED_BY_OTHER_TABLE);
        assert_eq!(issues[0].params["column"], "id");
        assert_eq!(issues[0].field, None);
    }

    #[test]
    fn validate_refuses_change_of_a_key_another_table_relies_on() {
        let (mut orig, _) = orders();
        orig.referenced_by = vec![inbound("order_items", &["order_id"], &["id"])];
        let mut draft = orig.clone();
        draft
            .primary_key
            .as_mut()
            .unwrap()
            .columns
            .push("customer_id".into());
        let issues = my(&draft, Some(&orig));
        assert_eq!(
            found(&issues),
            [expect(
                codes::DDL_REFERENCED_BY_OTHER_TABLE,
                &[("column", "id"), ("tables", "shop.order_items")]
            )]
        );
        assert_eq!(
            issues[0].element,
            Some(orig.primary_key.as_ref().unwrap().id.clone())
        );
        draft.primary_key = None;
        assert_eq!(my(&draft, Some(&orig)).len(), 1);

        // A unique index on the referenced columns.
        let mut ux = index("ux_customer", "customer_id");
        ux.unique = true;
        orig.indexes = vec![ux];
        orig.referenced_by = vec![inbound("payments", &["customer_id"], &["customer_id"])];
        let mut draft = orig.clone();
        draft.indexes[0].unique = false;
        assert_eq!(
            found(&my(&draft, Some(&orig))),
            [expect(
                codes::DDL_REFERENCED_BY_OTHER_TABLE,
                &[("column", "customer_id"), ("tables", "shop.payments")]
            )]
        );
        draft.indexes.clear();
        assert_eq!(my(&draft, Some(&orig)).len(), 1);
        // Renaming the index keeps it: fine.
        let mut renamed = orig.clone();
        renamed.indexes[0].name = "ux_customer_2".into();
        assert!(my(&renamed, Some(&orig)).is_empty());
        // A key no foreign key relies on may change.
        orig.referenced_by.clear();
        assert!(my(&draft, Some(&orig)).is_empty());
    }

    #[test]
    fn validate_allows_rename_of_referenced_column() {
        let (mut orig, _) = orders();
        orig.referenced_by = vec![inbound("order_items", &["order_id"], &["id"])];
        let mut draft = orig.clone();
        draft.columns[0].name = "order_id".into();
        draft.primary_key.as_mut().unwrap().columns = vec!["order_id".into()];
        assert!(my(&draft, Some(&orig)).is_empty());
        assert!(pg(&draft, Some(&orig)).is_empty());
    }

    #[test]
    fn validate_allows_swapped_renames() {
        // The diff runs a swap through a temp name (`__nc_tmp_<n>`).
        let (orig, mut draft) = orders_with_keys();
        draft.columns[1].name = "note".into();
        draft.columns[2].name = "customer_id".into();
        draft.indexes[0].parts[0].column = Some("note".into());
        draft.foreign_keys[0].columns = vec!["note".into()];
        assert!(my(&draft, Some(&orig)).is_empty());
        assert!(pg(&draft, Some(&orig)).is_empty());
    }

    #[test]
    fn validate_generated_column_is_read_only() {
        let (mut orig, _) = orders();
        orig.columns.push(Column {
            generated: Some(GeneratedColumn {
                expression: "id * 2".into(),
                stored: false,
            }),
            ..column("total", "int")
        });
        let mut draft = orig.clone();
        draft.columns[3].generated.as_mut().unwrap().expression = "id * 3".into();
        let issues = my(&draft, Some(&orig));
        assert_eq!(found(&issues), [read_only("column", "total")]);
        assert_eq!(issues[0].element, Some(orig.columns[3].id.clone()));

        // Renaming or dropping it is fine (renderers re-emit the clause).
        let mut renamed = orig.clone();
        renamed.columns[3].name = "twice".into();
        assert!(my(&renamed, Some(&orig)).is_empty());
        let mut dropped = orig.clone();
        dropped.columns.pop();
        assert!(my(&dropped, Some(&orig)).is_empty());

        // Making a plain column generated is a change to a generated column.
        let mut made = orig.clone();
        made.columns[2].generated = Some(GeneratedColumn {
            expression: "'x'".into(),
            stored: true,
        });
        assert_eq!(
            found(&my(&made, Some(&orig))),
            [read_only("column", "note")]
        );
    }

    #[test]
    fn index_with_predicate_or_unsupported_is_read_only() {
        let (mut orig, _) = orders_with_keys();
        orig.indexes[0].predicate = Some("note IS NOT NULL".into());
        let mut ux = index("ix_note", "note");
        ux.unsupported = vec!["fulltext_parser".into()];
        orig.indexes.push(ux);

        let mut draft = orig.clone();
        draft.indexes[0].unique = true;
        draft.indexes[1].parts[0].length = Some(4);
        assert_eq!(
            found(&pg(&draft, Some(&orig))),
            [
                read_only("index", "ix_customer"),
                read_only("index", "ix_note")
            ]
        );
        // Renaming keeps the index as it is; so does renaming its column.
        let mut renamed = orig.clone();
        renamed.indexes[0].name = "ix_c".into();
        renamed.columns[2].name = "remark".into();
        renamed.indexes[1].parts[0].column = Some("remark".into());
        assert!(pg(&renamed, Some(&orig)).is_empty());
        // Adding a predicate to a plain index is a change too.
        let (orig, mut draft) = orders_with_keys();
        draft.indexes[0].predicate = Some("id > 0".into());
        assert_eq!(
            found(&pg(&draft, Some(&orig))),
            [read_only("index", "ix_customer")]
        );
    }

    #[test]
    fn partition_is_read_only() {
        let (mut orig, _) = orders();
        orig.options.partition = Some("PARTITION BY HASH (id)".into());
        let mut draft = orig.clone();
        draft.options.partition = None;
        let issues = my(&draft, Some(&orig));
        assert_eq!(found(&issues), [read_only("options", "partition")]);
        assert_eq!(issues[0].element, None);
        assert_eq!(issues[0].field.as_deref(), Some("option"));
    }

    #[test]
    fn validate_pk_with_unsupported_attribute_is_read_only() {
        // (Task-1-review I1)
        let (mut orig, _) = orders();
        let pk = orig.primary_key.as_mut().unwrap();
        pk.name = Some("orders_pkey".into());
        pk.unsupported = vec!["include".into()];
        let pk_id = pk.id.clone();

        let mut draft = orig.clone();
        draft
            .primary_key
            .as_mut()
            .unwrap()
            .columns
            .push("customer_id".into());
        let issues = pg(&draft, Some(&orig));
        assert_eq!(found(&issues), [read_only("primary_key", "orders_pkey")]);
        assert_eq!(issues[0].element, Some(pk_id));

        assert!(pg(&orig.clone(), Some(&orig)).is_empty(), "unchanged");
        let mut dropped = orig.clone();
        dropped.primary_key = None;
        assert!(pg(&dropped, Some(&orig)).is_empty(), "dropped");

        // Unnamed key.
        orig.primary_key.as_mut().unwrap().name = None;
        draft.primary_key.as_mut().unwrap().name = None;
        assert_eq!(
            found(&pg(&draft, Some(&orig))),
            [read_only("primary_key", "PRIMARY KEY")]
        );
    }

    #[test]
    fn column_rename_that_only_renames_a_read_only_pk_column_is_refused() {
        // Conservative: the key's column list differs, so it counts as a
        // change, although both servers would keep the key as it is.
        let (mut orig, _) = orders();
        let pk = orig.primary_key.as_mut().unwrap();
        pk.name = Some("orders_pkey".into());
        pk.unsupported = vec!["deferrable".into()];
        let mut draft = orig.clone();
        draft.columns[0].name = "order_id".into();
        draft.primary_key.as_mut().unwrap().columns = vec!["order_id".into()];
        assert_eq!(
            found(&pg(&draft, Some(&orig))),
            [read_only("primary_key", "orders_pkey")]
        );
    }

    #[test]
    fn validate_fk_with_unsupported_attribute_is_read_only() {
        // (Task-1-review I1)
        let (mut orig, _) = orders_with_fk();
        orig.foreign_keys[0].unsupported = vec!["deferrable".into()];
        let fk_id = orig.foreign_keys[0].id.clone();

        let mut draft = orig.clone();
        draft.foreign_keys[0].on_delete = FkAction::Restrict;
        let issues = pg(&draft, Some(&orig));
        assert_eq!(found(&issues), [read_only("foreign_key", "fk_c")]);
        assert_eq!(issues[0].element, Some(fk_id.clone()));

        let mut renamed = orig.clone();
        renamed.foreign_keys[0].name = "fk_customer".into();
        let issues = pg(&renamed, Some(&orig));
        assert_eq!(found(&issues), [read_only("foreign_key", "fk_customer")]);
        assert_eq!(issues[0].element, Some(fk_id));

        let mut dropped = orig.clone();
        dropped.foreign_keys.clear();
        assert!(pg(&dropped, Some(&orig)).is_empty());
        assert!(pg(&orig.clone(), Some(&orig)).is_empty());
    }

    #[test]
    fn validate_check_with_unsupported_attribute_is_read_only() {
        // (Task-1-review I1)
        let (mut orig, _) = orders();
        let mut ck = check("ck_qty", "id > 0");
        ck.unsupported = vec!["not_enforced".into()];
        orig.checks = vec![ck, check("ck_plain", "id < 100")];

        let mut draft = orig.clone();
        draft.checks[0].expression = "id > 1".into();
        let issues = my(&draft, Some(&orig));
        assert_eq!(found(&issues), [read_only("check", "ck_qty")]);
        assert_eq!(issues[0].element, Some(orig.checks[0].id.clone()));

        // A check without unsupported attributes may change the same way.
        let mut plain = orig.clone();
        plain.checks[1].expression = "id < 101".into();
        assert!(my(&plain, Some(&orig)).is_empty());
    }

    #[test]
    fn new_element_reusing_the_name_of_a_dropped_read_only_one_is_refused() {
        // Delete + add in the UI would recreate it without the attribute.
        let (mut orig, _) = orders_with_fk();
        orig.foreign_keys[0].unsupported = vec!["match_full".into()];
        let mut ck = check("ck_qty", "id > 0");
        ck.unsupported = vec!["no_inherit".into()];
        orig.checks = vec![ck];
        let mut ix = index("ix_note", "note");
        ix.unsupported = vec!["include".into()];
        orig.indexes = vec![ix];

        let mut draft = orig.clone();
        draft.foreign_keys = vec![foreign_key("FK_C", "customer_id", "customers")];
        draft.checks = vec![check("ck_qty", "id > 0")];
        draft.indexes = vec![index("ix_note", "note")];
        let issues = my(&draft, Some(&orig));
        assert_eq!(
            found(&issues),
            [
                read_only("index", "ix_note"),
                read_only("foreign_key", "FK_C"),
                read_only("check", "ck_qty"),
            ]
        );
        assert_eq!(issues[1].element, Some(draft.foreign_keys[0].id.clone()));
        // Postgres compares names exactly: `FK_C` is another name there.
        assert_eq!(pg(&draft, Some(&orig)).len(), 2);
        // A new element under another name is fine.
        draft.foreign_keys[0].name = "fk_other".into();
        draft.checks[0].name = "ck_other".into();
        draft.indexes[0].name = "ix_other".into();
        assert!(my(&draft, Some(&orig)).is_empty());
    }

    #[test]
    fn new_primary_key_replacing_a_dropped_read_only_one_is_refused() {
        // One primary key per table: any new key takes the dropped one's place.
        let (mut orig, _) = orders();
        let pk = orig.primary_key.as_mut().unwrap();
        pk.name = Some("orders_pkey".into());
        pk.unsupported = vec!["include".into()];
        let mut draft = orig.clone();
        draft.primary_key = Some(primary_key(&["id", "customer_id"]));
        let issues = pg(&draft, Some(&orig));
        assert_eq!(found(&issues), [read_only("primary_key", "PRIMARY KEY")]);
        assert_eq!(issues[0].element, Some(draft.primary_key.unwrap().id));
    }
}
