//! `merge_draft`: carries a designer draft over to the table as it was read
//! again (design §5).

use nc_core::model::{
    Check, Column, ColumnDefault, ConflictReason, ElementId, ElementKind, FkAction, ForeignKey,
    GeneratedColumn, IdentityKind, Index, IndexPart, MergeConflict, PrimaryKey, Table,
    TableOptions, table_fingerprint,
};
use nc_core::schema::TableRef;
use std::collections::{HashMap, HashSet};

/// The table as read again, with the ids of the session, and the draft
/// replayed on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOutcome {
    /// `fresh` under the session's ids: what the next diff starts from.
    pub original: Table,
    /// The draft's edits replayed on [`MergeOutcome::original`].
    pub draft: Table,
    /// Edits that could not be replayed as they were, for the user to look
    /// at one by one.
    pub conflicts: Vec<MergeConflict>,
}

/// Merges the draft (edited from `original`) into `fresh`, the same table
/// read again after a concurrent change, a partly applied MySQL change or a
/// restart (design §5). Per element kind (columns, primary key, indexes,
/// foreign keys, checks):
///
/// 1. Each `fresh` element gets a session id (Task-3-review C1/I1):
///    - when the whole table is the draft again (ids, `auto_increment` and
///      `has_rows` aside) and not the original, the draft fully ran: the
///      draft's ids, and the outcome's draft is the server table with
///      nothing pending, without conflicts;
///    - per kind, when the server holds the same elements as `original`
///      (nothing of this kind ran), the original's ids, else when it holds
///      the draft's (all of it ran), the draft's;
///    - else per element: the original's id when the server element equals
///      the original element of its name (its pending change has not run,
///      so a pending swap or rename survives a reopen); else the draft
///      element's of the same name and definition (the change ran); else
///      the draft element's of the same name that renames an original
///      element, when every field of the server element is the original's
///      or the draft's value (the rename ran, a later edit did not); else
///      the original element's of the same name; else a new id (added on
///      the server).
///
///    The primary key matches whatever its name: a table has one. An id
///    goes to one element only.
/// 2. [`MergeOutcome::original`] is `fresh` with those ids (and the table id
///    of `original`), so a pending rename is still a rename.
/// 3. [`MergeOutcome::draft`] replays the draft on it:
///    - an element in both: field by field, the draft's value where the
///      server left the field as it was, the server's where the draft did,
///      and the server's with a `ChangedOnServer { field, draft_value }`
///      where both changed it differently;
///    - an element the draft drops: dropped, unless the server changed it:
///      then kept as the server has it, with one `ChangedOnServer` naming
///      the first field the server changed and an empty `draft_value`;
///    - an element the server removed: gone; a `RemovedOnServer` when the
///      draft had changed it (not when it dropped it too);
///    - an element the draft adds: added, with a `NameTakenOnServer` when a
///      server element now has its name (it is kept with its name, so
///      validation reports the clash; a second primary key is not kept);
///      the same conflict for a pending rename into a name an element the
///      server added now has (the rename stays pending);
///    - an element the server added: kept.
///
///    Columns keep the draft's order when the draft reorders them, else the
///    server's; an element only one side has follows its neighbour on that
///    side. Table options merge field by field the same way (conflicts name
///    the table), except `auto_increment`: a value the draft set wins
///    without conflict (the counter moves with every insert). The table
///    name, inbound foreign keys, `has_rows` and `unsupported` come from
///    `fresh`.
///
/// Names compare exactly; a clash in case only (MySQL) is left to
/// validation (`ddl.duplicate_name`).
pub fn merge_draft(original: &Table, draft: &Table, fresh: &Table) -> MergeOutcome {
    if let Some(applied) = fully_applied(original, draft, fresh) {
        return applied;
    }
    let mut conflicts = Vec::new();
    let columns = merge_elements(
        &original.columns,
        &draft.columns,
        &fresh.columns,
        &mut conflicts,
    );
    let primary_key = merge_elements(
        original.primary_key.as_slice(),
        draft.primary_key.as_slice(),
        fresh.primary_key.as_slice(),
        &mut conflicts,
    );
    let indexes = merge_elements(
        &original.indexes,
        &draft.indexes,
        &fresh.indexes,
        &mut conflicts,
    );
    let foreign_keys = merge_elements(
        &original.foreign_keys,
        &draft.foreign_keys,
        &fresh.foreign_keys,
        &mut conflicts,
    );
    let checks = merge_elements(
        &original.checks,
        &draft.checks,
        &fresh.checks,
        &mut conflicts,
    );

    let (o, f, d) = (&original.options, &fresh.options, &draft.options);
    let mut changed = Vec::new();
    let mut options = TableOptions::merge(o, f, d, &mut changed);
    if d.auto_increment != o.auto_increment {
        options.auto_increment = d.auto_increment;
    }
    conflicts.extend(
        changed
            .into_iter()
            .map(|(field, draft_value)| MergeConflict {
                kind: ElementKind::Options,
                id: draft.id.clone(),
                name: fresh.table.name.clone(),
                reason: ConflictReason::ChangedOnServer {
                    field: field.to_owned(),
                    draft_value,
                },
            }),
    );

    let merged_original = Table {
        id: original.id.clone(),
        columns: columns.original,
        primary_key: primary_key.original.into_iter().next(),
        indexes: indexes.original,
        foreign_keys: foreign_keys.original,
        checks: checks.original,
        ..fresh.clone()
    };
    let merged_draft = Table {
        id: draft.id.clone(),
        columns: columns.draft,
        primary_key: primary_key.draft.into_iter().next(),
        indexes: indexes.draft,
        foreign_keys: foreign_keys.draft,
        checks: checks.draft,
        options,
        ..fresh.clone()
    };
    MergeOutcome {
        original: merged_original,
        draft: merged_draft,
        conflicts,
    }
}

/// One kind of element, merged.
struct Merged<T> {
    original: Vec<T>,
    draft: Vec<T>,
}

fn merge_elements<T: Element>(
    original: &[T],
    draft: &[T],
    fresh: &[T],
    conflicts: &mut Vec<MergeConflict>,
) -> Merged<T> {
    let merged_original = assign_ids(original, draft, fresh);
    let originals = by_id(original);
    let drafts = by_id(draft);
    let server_ids: HashSet<&ElementId> = merged_original.iter().map(|f| f.id()).collect();
    let conflict = |element: &T, reason| MergeConflict {
        kind: T::KIND,
        id: element.id().clone(),
        name: element.label().to_owned(),
        reason,
    };

    // Names of the elements the server added (no session id before).
    let server_added: HashSet<&str> = merged_original
        .iter()
        .filter(|f| !originals.contains_key(f.id()) && !drafts.contains_key(f.id()))
        .map(|f| f.key())
        .collect();
    let mut merged: HashMap<ElementId, T> = HashMap::new();
    for f in &merged_original {
        let kept = match (originals.get(f.id()), drafts.get(f.id())) {
            (_, Some(d)) if *d == f => Some(f.clone()),
            (Some(o), Some(d)) => {
                let mut changed = Vec::new();
                let m = T::merge(o, f, d, &mut changed);
                conflicts.extend(changed.into_iter().map(|(field, draft_value)| {
                    let field = field.to_owned();
                    conflict(d, ConflictReason::ChangedOnServer { field, draft_value })
                }));
                // A pending rename into a name the server now uses.
                if o.key() != d.key() && m.key() == d.key() && server_added.contains(d.key()) {
                    conflicts.push(conflict(d, ConflictReason::NameTakenOnServer));
                }
                Some(m)
            }
            // Dropped by the draft: holds unless the server changed it.
            (Some(o), None) => T::differing(o, f).first().map(|field| {
                let field = (*field).to_owned();
                let draft_value = String::new();
                conflicts.push(conflict(
                    f,
                    ConflictReason::ChangedOnServer { field, draft_value },
                ));
                f.clone()
            }),
            // Added on the server (an adopted draft add equals `f`).
            (None, _) => Some(f.clone()),
        };
        if let Some(m) = kept {
            merged.insert(m.id().clone(), m);
        }
    }
    for o in original.iter().filter(|o| !server_ids.contains(o.id())) {
        if let Some(d) = drafts.get(o.id()).filter(|d| **d != o) {
            conflicts.push(conflict(d, ConflictReason::RemovedOnServer));
        }
    }
    let taken: HashSet<String> = merged.values().map(|m| m.key().to_owned()).collect();
    for d in draft
        .iter()
        .filter(|d| !originals.contains_key(d.id()) && !server_ids.contains(d.id()))
    {
        if taken.contains(d.key()) {
            conflicts.push(conflict(d, ConflictReason::NameTakenOnServer));
            if T::ONE_PER_TABLE {
                continue;
            }
        }
        merged.insert(d.id().clone(), d.clone());
    }

    let order = merged_order(original, draft, &merged_original, &merged);
    Merged {
        draft: order.iter().map(|id| merged[*id].clone()).collect(),
        original: merged_original,
    }
}

/// `fresh` under the session's ids (design §5, Task-3-review C1/I1).
///
/// When the server holds the same elements as `original` (by name, compared
/// without ids), nothing of this kind ran: the original's ids. Else, when it
/// holds the draft's, everything ran: the draft's ids. Else per element, in
/// this order, each id going to one element only:
/// 1. the original element of the same name when the server element equals
///    it (its pending change, if any, has not run);
/// 2. the draft element of the same name and definition (the change ran);
/// 3. the draft element of the same name that renames an original element,
///    when every field of the server element is the original's or the
///    draft's value (the rename ran, a later edit did not: MySQL stops at
///    the first failing statement);
/// 4. the original element of the same name (changed on the server);
/// 5. a new id (added on the server).
fn assign_ids<T: Element>(original: &[T], draft: &[T], fresh: &[T]) -> Vec<T> {
    if let Some(same) = relabel(original, fresh).or_else(|| relabel(draft, fresh)) {
        return same;
    }
    let originals = by_id(original);
    let mut claimed: HashSet<&ElementId> = HashSet::new();
    let mut ids: Vec<Option<ElementId>> = vec![None; fresh.len()];
    let unchanged = |f: &T, o: &T| o.key() == f.key() && f.with_id(o.id()) == *o;
    claim(fresh, &mut ids, &mut claimed, original, unchanged);
    claim(fresh, &mut ids, &mut claimed, draft, |f, d| {
        f.with_id(d.id()) == *d
    });
    claim(fresh, &mut ids, &mut claimed, draft, |f, d| {
        d.key() == f.key()
            && originals
                .get(d.id())
                .is_some_and(|o| o.key() != d.key() && T::explained(f, o, d))
    });
    claim(fresh, &mut ids, &mut claimed, original, |f, o| {
        o.key() == f.key()
    });
    fresh
        .iter()
        .zip(ids)
        .map(|(f, id)| f.with_id(&id.unwrap_or_else(ElementId::new)))
        .collect()
}

/// Gives each server element without an id yet the id of the first
/// unclaimed candidate that `fits` it.
fn claim<'a, T: Element>(
    fresh: &[T],
    ids: &mut [Option<ElementId>],
    claimed: &mut HashSet<&'a ElementId>,
    candidates: &'a [T],
    fits: impl Fn(&T, &T) -> bool,
) {
    for (slot, f) in ids.iter_mut().zip(fresh).filter(|(slot, _)| slot.is_none()) {
        if let Some(c) = candidates
            .iter()
            .find(|c| !claimed.contains(c.id()) && fits(f, c))
        {
            claimed.insert(c.id());
            *slot = Some(c.id().clone());
        }
    }
}

/// `fresh` under the ids of `reference` when both hold the same elements
/// (matched by name, compared without ids), else `None`.
fn relabel<T: Element>(reference: &[T], fresh: &[T]) -> Option<Vec<T>> {
    if reference.len() != fresh.len() {
        return None;
    }
    let mut used: HashSet<&ElementId> = HashSet::new();
    let mut relabelled = Vec::with_capacity(fresh.len());
    for f in fresh {
        let r = reference
            .iter()
            .find(|r| r.key() == f.key() && !used.contains(r.id()) && f.with_id(r.id()) == **r)?;
        used.insert(r.id());
        relabelled.push(f.with_id(r.id()));
    }
    Some(relabelled)
}

/// When `fresh` is the draft (ids, `auto_increment` and `has_rows` aside)
/// and not the original, the draft fully ran: `fresh` under the draft's
/// ids, with nothing pending.
fn fully_applied(original: &Table, draft: &Table, fresh: &Table) -> Option<MergeOutcome> {
    let server = table_fingerprint(fresh);
    if server != table_fingerprint(draft) || server == table_fingerprint(original) {
        return None;
    }
    let applied = Table {
        id: original.id.clone(),
        columns: relabel(&draft.columns, &fresh.columns)?,
        primary_key: relabel(draft.primary_key.as_slice(), fresh.primary_key.as_slice())?
            .into_iter()
            .next(),
        indexes: relabel(&draft.indexes, &fresh.indexes)?,
        foreign_keys: relabel(&draft.foreign_keys, &fresh.foreign_keys)?,
        checks: relabel(&draft.checks, &fresh.checks)?,
        ..fresh.clone()
    };
    Some(MergeOutcome {
        draft: Table {
            id: draft.id.clone(),
            ..applied.clone()
        },
        original: applied,
        conflicts: Vec::new(),
    })
}

/// The ids of `merged` in draft order: the draft's when it reorders the
/// elements it shares with `original`, else the server's; an element only
/// the other side has goes right after its nearest neighbour on that side
/// (and after the elements only the first side has that follow it).
fn merged_order<'a, T: Element>(
    original: &'a [T],
    draft: &'a [T],
    fresh: &'a [T],
    merged: &HashMap<ElementId, T>,
) -> Vec<&'a ElementId> {
    let draft_ids: Vec<&ElementId> = draft.iter().map(|d| d.id()).collect();
    let fresh_ids: Vec<&ElementId> = fresh.iter().map(|f| f.id()).collect();
    let shared_in_original: Vec<&ElementId> = original
        .iter()
        .map(|o| o.id())
        .filter(|id| draft_ids.contains(id))
        .collect();
    let original_ids: HashSet<&ElementId> = original.iter().map(|o| o.id()).collect();
    let shared_in_draft: Vec<&ElementId> = draft_ids
        .iter()
        .copied()
        .filter(|id| original_ids.contains(id))
        .collect();
    let (base, other) = if shared_in_original != shared_in_draft {
        (&draft_ids, &fresh_ids)
    } else {
        (&fresh_ids, &draft_ids)
    };

    let mut order: Vec<&ElementId> = base
        .iter()
        .copied()
        .filter(|id| merged.contains_key(*id))
        .collect();
    for (i, id) in other.iter().enumerate() {
        if !merged.contains_key(*id) || order.contains(id) {
            continue;
        }
        let neighbour = other[..i]
            .iter()
            .rev()
            .find_map(|p| order.iter().position(|o| o == p));
        let mut at = neighbour.map_or(0, |n| n + 1);
        while at < order.len() && !other.contains(&order[at]) {
            at += 1;
        }
        order.insert(at, id);
    }
    order
}

fn by_id<T: Element>(items: &[T]) -> HashMap<&ElementId, &T> {
    items.iter().map(|item| (item.id(), item)).collect()
}

/// A model element as the merge sees it.
trait Element: Fields + Clone + PartialEq {
    const KIND: ElementKind;
    /// At most one per table: a second one is not kept.
    const ONE_PER_TABLE: bool = false;
    fn id(&self) -> &ElementId;
    fn with_id(&self, id: &ElementId) -> Self;
    /// What it is matched by: its name (the primary key: always the same).
    fn key(&self) -> &str;
    /// The name a conflict shows.
    fn label(&self) -> &str;
}

macro_rules! element {
    ($t:ty, $kind:ident) => {
        impl Element for $t {
            const KIND: ElementKind = ElementKind::$kind;
            fn id(&self) -> &ElementId {
                &self.id
            }
            fn with_id(&self, id: &ElementId) -> Self {
                Self {
                    id: id.clone(),
                    ..self.clone()
                }
            }
            fn key(&self) -> &str {
                &self.name
            }
            fn label(&self) -> &str {
                &self.name
            }
        }
    };
}
element!(Column, Column);
element!(Index, Index);
element!(ForeignKey, ForeignKey);
element!(Check, Check);

impl Element for PrimaryKey {
    const KIND: ElementKind = ElementKind::PrimaryKey;
    const ONE_PER_TABLE: bool = true;
    fn id(&self) -> &ElementId {
        &self.id
    }
    fn with_id(&self, id: &ElementId) -> Self {
        Self {
            id: id.clone(),
            ..self.clone()
        }
    }
    fn key(&self) -> &str {
        ""
    }
    fn label(&self) -> &str {
        self.name.as_deref().unwrap_or("PRIMARY KEY")
    }
}

/// Field-by-field merge of the fields the macro lists.
trait Fields: Sized {
    /// `f` with, per field, the draft's value where `o` and `f` agree; where
    /// all three differ, `f`'s value and `(field, draft value)` in `changed`.
    fn merge(o: &Self, f: &Self, d: &Self, changed: &mut Vec<(&'static str, String)>) -> Self;
    /// The fields in which `a` and `b` differ.
    fn differing(a: &Self, b: &Self) -> Vec<&'static str>;
    /// Whether every field of `f` has `o`'s or `d`'s value.
    fn explained(f: &Self, o: &Self, d: &Self) -> bool;
}

/// `fields!(T [not merged..]; merged..)`: every field of `T` is listed
/// (a new field fails to compile until it is).
macro_rules! fields {
    ($t:ty [$($skip:ident),*]; $($field:ident),+) => {
        impl Fields for $t {
            fn merge(
                o: &Self,
                f: &Self,
                d: &Self,
                changed: &mut Vec<(&'static str, String)>,
            ) -> Self {
                let mut merged = f.clone();
                $(
                    if o.$field == f.$field {
                        merged.$field = d.$field.clone();
                    } else if o.$field != d.$field && f.$field != d.$field {
                        changed.push((stringify!($field), d.$field.draft_value()));
                    }
                )+
                merged
            }

            fn differing(a: &Self, b: &Self) -> Vec<&'static str> {
                let Self { $($skip: _,)* $($field: _,)+ } = a;
                let mut fields = Vec::new();
                $(
                    if a.$field != b.$field {
                        fields.push(stringify!($field));
                    }
                )+
                fields
            }

            fn explained(f: &Self, o: &Self, d: &Self) -> bool {
                $( (f.$field == o.$field || f.$field == d.$field) )&&+
            }
        }
    };
}
fields!(Column [id]; name, data_type, nullable, default, auto_increment, identity, comment,
    charset, collation, generated, on_update, unsupported);
fields!(PrimaryKey [id]; name, columns, unsupported);
fields!(Index [id]; name, parts, unique, method, is_constraint, predicate, unsupported);
fields!(ForeignKey [id]; name, columns, ref_table, ref_columns, on_delete, on_update,
    unsupported);
fields!(Check [id]; name, expression, unsupported);
fields!(TableOptions [auto_increment]; engine, charset, collation, comment, tablespace,
    partition);

/// A field value as `ChangedOnServer.draft_value` shows it.
trait DraftValue {
    fn draft_value(&self) -> String;
}

impl DraftValue for String {
    fn draft_value(&self) -> String {
        self.clone()
    }
}

impl DraftValue for bool {
    fn draft_value(&self) -> String {
        self.to_string()
    }
}

impl<T: DraftValue> DraftValue for Option<T> {
    fn draft_value(&self) -> String {
        self.as_ref().map(T::draft_value).unwrap_or_default()
    }
}

impl<T: DraftValue> DraftValue for Vec<T> {
    fn draft_value(&self) -> String {
        let values: Vec<String> = self.iter().map(T::draft_value).collect();
        values.join(", ")
    }
}

impl DraftValue for ColumnDefault {
    fn draft_value(&self) -> String {
        match self {
            ColumnDefault::Literal { value } => value.clone(),
            ColumnDefault::Expression { sql } => sql.clone(),
        }
    }
}

impl DraftValue for IdentityKind {
    fn draft_value(&self) -> String {
        match self {
            IdentityKind::Always => "always",
            IdentityKind::ByDefault => "by_default",
        }
        .to_owned()
    }
}

impl DraftValue for GeneratedColumn {
    fn draft_value(&self) -> String {
        self.expression.clone()
    }
}

/// `column(length) DESC`, or the expression.
impl DraftValue for IndexPart {
    fn draft_value(&self) -> String {
        let mut value = self
            .column
            .clone()
            .or_else(|| self.expression.clone())
            .unwrap_or_default();
        if let Some(length) = self.length {
            value.push_str(&format!("({length})"));
        }
        if self.descending {
            value.push_str(" DESC");
        }
        value
    }
}

impl DraftValue for FkAction {
    fn draft_value(&self) -> String {
        match self {
            FkAction::NoAction => "no_action",
            FkAction::Restrict => "restrict",
            FkAction::Cascade => "cascade",
            FkAction::SetNull => "set_null",
            FkAction::SetDefault => "set_default",
        }
        .to_owned()
    }
}

/// `schema.table` (Postgres) or `database.table` (MySQL).
impl DraftValue for TableRef {
    fn draft_value(&self) -> String {
        let scope = self.schema.as_deref().unwrap_or(&self.database);
        format!("{scope}.{}", self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff_table;
    use crate::fixtures::*;

    /// `t` as `load_model` returns it: the same table under new ids.
    fn reload(t: &Table) -> Table {
        let mut t = t.clone();
        t.id = ElementId::new();
        for c in &mut t.columns {
            c.id = ElementId::new();
        }
        if let Some(pk) = &mut t.primary_key {
            pk.id = ElementId::new();
        }
        for i in &mut t.indexes {
            i.id = ElementId::new();
        }
        for fk in &mut t.foreign_keys {
            fk.id = ElementId::new();
        }
        for c in &mut t.checks {
            c.id = ElementId::new();
        }
        t
    }

    fn diff_kinds(m: &MergeOutcome) -> Vec<&'static str> {
        kinds(&diff_table(Some(&m.original), &m.draft, None).changes)
    }

    fn names(t: &Table) -> Vec<&str> {
        t.columns.iter().map(|c| c.name.as_str()).collect()
    }

    fn conflict(
        kind: ElementKind,
        id: &ElementId,
        name: &str,
        reason: ConflictReason,
    ) -> MergeConflict {
        MergeConflict {
            kind,
            id: id.clone(),
            name: name.into(),
            reason,
        }
    }

    fn changed(field: &str, draft_value: &str) -> ConflictReason {
        ConflictReason::ChangedOnServer {
            field: field.into(),
            draft_value: draft_value.into(),
        }
    }

    #[test]
    fn unchanged_reload_keeps_the_draft_and_its_ids() {
        let (orig, mut draft) = orders_with_keys();
        draft.columns[2].comment = Some("free text".into());
        let m = merge_draft(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original, orig);
        assert_eq!(m.draft, draft);
    }

    #[test]
    fn merge_keeps_pending_rename_as_rename() {
        // The draft renames customer_id → customer; meanwhile someone added
        // a column `remark` (the fixture already has a `note`).
        let (orig, mut draft) = orders();
        draft.columns[1].name = "customer".into();
        let mut server = orig.clone();
        server.columns.push(column("remark", "text"));
        let fresh = reload(&server);

        let m = merge_draft(&orig, &draft, &fresh);
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["RenameColumn"]);
        assert!(m.draft.columns.iter().any(|c| c.name == "remark"));
        assert_eq!(names(&m.draft), ["id", "customer", "note", "remark"]);
        // Kept elements keep their ids; the server's column has a new one.
        assert_eq!(m.original.columns[1].id, orig.columns[1].id);
        assert_eq!(
            m.original.primary_key.as_ref().unwrap().id,
            orig.primary_key.as_ref().unwrap().id
        );
        let remark = &m.original.columns[3].id;
        assert!(orig.columns.iter().all(|c| c.id != *remark));
        assert_eq!(m.draft.columns[3].id, *remark);
        assert_eq!(m.original.id, orig.id);
    }

    #[test]
    fn merge_adopts_already_applied_changes() {
        // The rename ran, then MySQL stopped before the index.
        let (orig, mut draft) = orders();
        draft.columns[1].name = "customer".into();
        draft.indexes = vec![index("ix_customer", "customer")];
        let mut server = orig.clone();
        server.columns[1].name = "customer".into();
        let fresh = reload(&server);

        let m = merge_draft(&orig, &draft, &fresh);
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddIndex"]);
        assert_eq!(m.original.columns[1].id, draft.columns[1].id);
        assert_eq!(m.draft.indexes, draft.indexes);
    }

    #[test]
    fn merge_adopts_an_applied_rename_whose_retype_did_not_run() {
        // MySQL ran `RenameColumn`, then the `AlterColumn` failed.
        let (orig, mut draft) = orders();
        draft.columns[1].name = "customer".into();
        draft.columns[1].data_type = "bigint".into();
        let mut server = orig.clone();
        server.columns[1].name = "customer".into();
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original.columns[1].id, draft.columns[1].id);
        assert_eq!(m.draft.columns[1], draft.columns[1]);
        assert_eq!(diff_kinds(&m), ["AlterColumn"]);

        // While the old name is still there unchanged, the rename has not
        // run: a server column of the new name is someone else's, and the
        // pending rename now collides with it.
        let mut server = orig.clone();
        server.columns.push(column("customer", "int"));
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert_eq!(
            m.conflicts,
            [conflict(
                ElementKind::Column,
                &orig.columns[1].id,
                "customer",
                ConflictReason::NameTakenOnServer
            )]
        );
        assert_eq!(m.original.columns[1].id, orig.columns[1].id);
        assert_ne!(m.original.columns[3].id, draft.columns[1].id);
        assert_eq!(names(&m.draft), ["id", "customer", "note", "customer"]);
    }

    /// `orders` plus `first_name` and `last_name`, both `varchar(50)`, and a
    /// draft that swaps their names.
    fn name_swap() -> (Table, Table) {
        let (mut orig, _) = orders();
        orig.columns.push(column("first_name", "varchar(50)"));
        orig.columns.push(column("last_name", "varchar(50)"));
        let mut draft = orig.clone();
        draft.columns[3].name = "last_name".into();
        draft.columns[4].name = "first_name".into();
        (orig, draft)
    }

    #[test]
    fn merge_keeps_a_same_type_swap_on_reopen() {
        // (Task-3-review C1)
        let (orig, draft) = name_swap();
        let m = merge_draft(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original, orig);
        assert_eq!(m.draft, draft);
        assert_eq!(diff_kinds(&m), ["RenameColumn"; 3]);

        // Also when the server changed something else meanwhile.
        let mut server = orig.clone();
        server.indexes = vec![index("ix_note", "note")];
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original.columns[3].id, orig.columns[3].id);
        assert_eq!(diff_kinds(&m), ["RenameColumn"; 3]);
    }

    #[test]
    fn merge_keeps_an_index_swap_on_reopen() {
        // (Task-3-review C1)
        let (mut orig, _) = orders();
        orig.indexes = vec![index("ix_a", "note"), index("ix_b", "note")];
        let mut draft = orig.clone();
        draft.indexes[0].name = "ix_b".into();
        draft.indexes[1].name = "ix_a".into();
        let m = merge_draft(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["RenameIndex"; 3]);

        let mut server = orig.clone();
        server.columns.push(column("remark", "text"));
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["RenameIndex"; 3]);
    }

    #[test]
    fn merge_keeps_rename_to_old_plus_a_new_column_of_the_old_name() {
        // (Task-3-review C1) note → note_old, and a new `note` of the same type.
        let (orig, mut draft) = orders();
        draft.columns[2].name = "note_old".into();
        draft.columns.push(column("note", "varchar(20)"));
        let m = merge_draft(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.draft, draft);
        assert_eq!(diff_kinds(&m), ["RenameColumn", "AddColumn"]);

        let mut server = orig.clone();
        server.checks = vec![check("ck_id", "id > 0")];
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original.columns[2].id, orig.columns[2].id);
        assert_eq!(diff_kinds(&m), ["RenameColumn", "AddColumn"]);
    }

    #[test]
    fn merge_colleague_column_with_the_rename_target_is_a_conflict() {
        // (Task-3-review C1) The draft renames note → remark; a colleague
        // added `remark` with the same definition, `note` is still there.
        let (orig, mut draft) = orders();
        draft.columns[2].name = "remark".into();
        let mut server = orig.clone();
        server.columns.push(column("remark", "varchar(20)"));
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert_eq!(
            m.conflicts,
            [conflict(
                ElementKind::Column,
                &orig.columns[2].id,
                "remark",
                ConflictReason::NameTakenOnServer
            )]
        );
        // The rename is still pending (validation reports the clash).
        assert_eq!(m.original.columns[2].id, orig.columns[2].id);
        assert_eq!(m.draft.columns[2].name, "remark");
        assert_eq!(names(&m.draft), ["id", "customer_id", "remark", "remark"]);
    }

    #[test]
    fn merge_does_not_adopt_an_unrelated_column_under_the_new_name() {
        // (Task-3-review I1) The draft renames note → remark; someone dropped
        // `note` and created an unrelated `remark text`.
        let (orig, mut draft) = orders();
        draft.columns[2].name = "remark".into();
        let mut server = orig.clone();
        server.columns.remove(2);
        let mut remark = column("remark", "text");
        remark.comment = Some("someone else's".into());
        server.columns.push(remark);
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert_eq!(
            m.conflicts,
            [conflict(
                ElementKind::Column,
                &orig.columns[2].id,
                "remark",
                ConflictReason::RemovedOnServer
            )]
        );
        assert_ne!(m.original.columns[2].id, orig.columns[2].id);
        assert!(diff_kinds(&m).is_empty());
    }

    #[test]
    fn merge_reopen_after_a_full_apply_has_no_pending_changes() {
        // (Task-3-review C1)
        let (orig, mut draft) = orders_with_keys();
        draft.columns[2].name = "remark".into();
        draft.columns[1].data_type = "bigint".into();
        draft.columns.push(column("total", "int"));
        draft.indexes.clear();
        let mut server = draft.clone();
        server.options.auto_increment = Some(77);
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert!(diff_kinds(&m).is_empty());
        assert_eq!(
            m.draft,
            Table {
                id: draft.id.clone(),
                ..m.original.clone()
            }
        );
        assert_eq!(m.original.columns[2].id, draft.columns[2].id);
        assert_eq!(m.draft.options.auto_increment, Some(77));

        // A swap that ran.
        let (orig, draft) = name_swap();
        let m = merge_draft(&orig, &draft, &reload(&draft));
        assert!(diff_kinds(&m).is_empty());
        assert_eq!(m.original.columns[3].id, draft.columns[3].id);
    }

    #[test]
    fn merge_reopen_when_nothing_ran_returns_the_draft() {
        // (Task-3-review C1)
        let (orig, mut draft) = orders_with_keys();
        draft.columns[2].name = "remark".into();
        draft.columns[1].data_type = "bigint".into();
        draft.columns.push(column("total", "int"));
        draft.indexes.clear();
        let m = merge_draft(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original, orig);
        assert_eq!(m.draft, draft);
        assert_eq!(
            diff_kinds(&m),
            diff_table(Some(&orig), &draft, None)
                .changes
                .iter()
                .map(|c| kinds(std::slice::from_ref(c))[0])
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn merge_adopts_an_applied_add() {
        // A new column and its index ran; a check did not.
        let (orig, mut draft) = orders();
        draft.columns.push(column("total", "int"));
        draft.indexes = vec![index("ix_total", "total")];
        draft.checks = vec![check("ck_total", "total > 0")];
        let mut server = draft.clone();
        server.checks.clear();
        let fresh = reload(&server);

        let m = merge_draft(&orig, &draft, &fresh);
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddCheck"]);
        assert_eq!(m.original.columns[3].id, draft.columns[3].id);
        assert_eq!(m.original.indexes[0].id, draft.indexes[0].id);
    }

    #[test]
    fn merge_three_way_fields() {
        // The draft changed a comment, the server the type: both kept.
        let (orig, mut draft) = orders();
        draft.columns[1].comment = Some("buyer".into());
        let mut server = orig.clone();
        server.columns[1].data_type = "bigint".into();
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.draft.columns[1].data_type, "bigint");
        assert_eq!(m.draft.columns[1].comment.as_deref(), Some("buyer"));
        assert_eq!(diff_kinds(&m), ["AlterColumn"]);

        // Both changed the type to the same value: nothing left to do.
        let mut same = orig.clone();
        same.columns[1].data_type = "bigint".into();
        let mut draft = orig.clone();
        draft.columns[1].data_type = "bigint".into();
        let m = merge_draft(&orig, &draft, &reload(&same));
        assert!(m.conflicts.is_empty());
        assert!(diff_kinds(&m).is_empty());

        // Both changed it differently: the server's value, and a conflict.
        let mut other = orig.clone();
        other.columns[1].data_type = "decimal(12,0)".into();
        let m = merge_draft(&orig, &draft, &reload(&other));
        assert_eq!(
            m.conflicts,
            [conflict(
                ElementKind::Column,
                &orig.columns[1].id,
                "customer_id",
                changed("data_type", "bigint")
            )]
        );
        assert_eq!(m.draft.columns[1].data_type, "decimal(12,0)");
        assert!(diff_kinds(&m).is_empty());
    }

    #[test]
    fn merge_when_server_dropped_edited_column_reports_conflict() {
        let (orig, mut draft) = orders();
        draft.columns[2].data_type = "varchar(40)".into();
        let mut server = orig.clone();
        server.columns.remove(2);
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert_eq!(
            m.conflicts,
            [conflict(
                ElementKind::Column,
                &orig.columns[2].id,
                "note",
                ConflictReason::RemovedOnServer
            )]
        );
        assert_eq!(names(&m.draft), ["id", "customer_id"]);
        assert!(diff_kinds(&m).is_empty());

        // Left unchanged, or dropped by the draft too: silently gone.
        let m = merge_draft(&orig, &orig, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(names(&m.draft), ["id", "customer_id"]);
        let mut dropped = orig.clone();
        dropped.columns.remove(2);
        let m = merge_draft(&orig, &dropped, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert!(diff_kinds(&m).is_empty());
    }

    #[test]
    fn merge_new_element_name_taken_on_server() {
        let (orig, mut draft) = orders();
        draft.columns.push(column("remark", "varchar(10)"));
        let mut server = orig.clone();
        server.columns.push(column("remark", "text"));
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert_eq!(
            m.conflicts,
            [conflict(
                ElementKind::Column,
                &draft.columns[3].id,
                "remark",
                ConflictReason::NameTakenOnServer
            )]
        );
        // The draft's column is kept with its name, after the server's.
        assert_eq!(
            names(&m.draft),
            ["id", "customer_id", "note", "remark", "remark"]
        );
        assert_eq!(m.draft.columns[4], draft.columns[3]);
    }

    #[test]
    fn merge_drop_holds_unless_the_server_changed_the_element() {
        let (orig, mut draft) = orders_with_keys();
        draft.columns.remove(2);
        draft.indexes.clear();
        let m = merge_draft(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["DropIndex", "DropColumn"]);

        // The server changed both meanwhile: kept, with a conflict each.
        let mut server = orig.clone();
        server.columns[2].nullable = false;
        server.indexes[0].unique = true;
        let fresh = reload(&server);
        let m = merge_draft(&orig, &draft, &fresh);
        assert_eq!(
            m.conflicts,
            [
                conflict(
                    ElementKind::Column,
                    &orig.columns[2].id,
                    "note",
                    changed("nullable", "")
                ),
                conflict(
                    ElementKind::Index,
                    &orig.indexes[0].id,
                    "ix_customer",
                    changed("unique", "")
                ),
            ]
        );
        assert_eq!(m.draft.columns[2], m.original.columns[2]);
        assert_eq!(m.draft.indexes, m.original.indexes);
        assert!(diff_kinds(&m).is_empty());
    }

    #[test]
    fn merge_keys_checks_and_foreign_keys_by_name() {
        let (mut orig, _) = orders_with_keys();
        orig.checks = vec![check("ck_id", "id > 0")];
        let mut draft = orig.clone();
        draft.foreign_keys[0].on_delete = FkAction::Restrict;
        draft.checks[0].expression = "id > 1".into();
        draft
            .primary_key
            .as_mut()
            .unwrap()
            .columns
            .push("customer_id".into());
        // The server renamed the index (a removal plus an add, by name).
        let mut server = orig.clone();
        server.indexes[0].name = "ix_c".into();
        server.foreign_keys[0].on_update = FkAction::Cascade;
        let fresh = reload(&server);

        let m = merge_draft(&orig, &draft, &fresh);
        assert!(m.conflicts.is_empty());
        assert_eq!(m.draft.foreign_keys[0].on_delete, FkAction::Restrict);
        assert_eq!(m.draft.foreign_keys[0].on_update, FkAction::Cascade);
        assert_eq!(m.draft.foreign_keys[0].id, orig.foreign_keys[0].id);
        assert_eq!(m.draft.checks[0].expression, "id > 1");
        assert_eq!(m.draft.indexes[0].name, "ix_c");
        assert_ne!(m.draft.indexes[0].id, orig.indexes[0].id);
        assert_eq!(
            diff_kinds(&m),
            [
                "DropForeignKey",
                "DropCheck",
                "ReplacePrimaryKey",
                "AddCheck",
                "AddForeignKey"
            ]
        );
    }

    #[test]
    fn merge_primary_key_one_per_table() {
        // A PK matches whatever its name (one per table).
        let (orig, mut draft) = orders();
        draft.primary_key.as_mut().unwrap().columns = vec!["id".into(), "customer_id".into()];
        let mut server = orig.clone();
        server.primary_key.as_mut().unwrap().name = Some("orders_pkey".into());
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        let pk = m.draft.primary_key.as_ref().unwrap();
        assert_eq!(
            (pk.name.as_deref(), pk.columns.len()),
            (Some("orders_pkey"), 2)
        );
        assert_eq!(pk.id, orig.primary_key.as_ref().unwrap().id);

        // The draft adds a key while the server added one: the server's
        // stays (a table has one), and the conflict says why.
        let (mut orig, _) = orders();
        orig.primary_key = None;
        let mut draft = orig.clone();
        draft.primary_key = Some(primary_key(&["id"]));
        let mut server = orig.clone();
        server.primary_key = Some(primary_key(&["customer_id"]));
        let fresh = reload(&server);
        let m = merge_draft(&orig, &draft, &fresh);
        let draft_pk = draft.primary_key.as_ref().unwrap();
        assert_eq!(
            m.conflicts,
            [conflict(
                ElementKind::PrimaryKey,
                &draft_pk.id,
                "PRIMARY KEY",
                ConflictReason::NameTakenOnServer
            )]
        );
        assert_eq!(m.draft.primary_key, m.original.primary_key);

        // The server dropped the key the draft edited.
        let (orig, mut draft) = orders();
        draft
            .primary_key
            .as_mut()
            .unwrap()
            .columns
            .push("note".into());
        let mut server = orig.clone();
        server.primary_key = None;
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert_eq!(m.conflicts.len(), 1);
        assert_eq!(m.conflicts[0].reason, ConflictReason::RemovedOnServer);
        assert_eq!(m.draft.primary_key, None);
    }

    #[test]
    fn merge_table_options_three_way() {
        let (orig, mut draft) = orders();
        draft.options.comment = Some("orders".into());
        draft.options.auto_increment = Some(500);
        let mut server = orig.clone();
        server.options.engine = Some("MyISAM".into());
        server.options.auto_increment = Some(42);
        server.has_rows = Some(false);
        let fresh = reload(&server);
        let m = merge_draft(&orig, &draft, &fresh);
        assert!(m.conflicts.is_empty());
        assert_eq!(m.draft.options.engine.as_deref(), Some("MyISAM"));
        assert_eq!(m.draft.options.comment.as_deref(), Some("orders"));
        // The counter moves with every insert: a draft value always wins.
        assert_eq!(m.draft.options.auto_increment, Some(500));
        assert_eq!(m.original.options.auto_increment, Some(42));
        assert_eq!(
            (m.original.has_rows, m.draft.has_rows),
            (Some(false), Some(false))
        );
        // An untouched counter follows the server.
        let m = merge_draft(&orig, &orig, &fresh);
        assert_eq!(m.draft.options.auto_increment, Some(42));

        let mut both = orig.clone();
        both.options.comment = Some("server".into());
        let m = merge_draft(&orig, &draft, &reload(&both));
        assert_eq!(
            m.conflicts,
            [conflict(
                ElementKind::Options,
                &orig.id,
                "orders",
                changed("comment", "orders")
            )]
        );
        assert_eq!(m.draft.options.comment.as_deref(), Some("server"));
    }

    #[test]
    fn merge_places_server_columns_by_their_server_neighbour() {
        // A server column in the middle stays there; draft-new columns
        // follow their draft neighbour.
        let (orig, mut draft) = orders();
        draft.columns.insert(1, column("placed", "int"));
        let mut server = orig.clone();
        server.columns.insert(2, column("added", "int"));
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert_eq!(
            names(&m.draft),
            ["id", "placed", "customer_id", "added", "note"]
        );

        // A draft that reorders keeps its order; the server's column follows
        // its server neighbour.
        let (orig, mut draft) = orders();
        draft.columns.swap(1, 2);
        let m = merge_draft(&orig, &draft, &reload(&server));
        assert_eq!(names(&m.draft), ["id", "note", "customer_id", "added"]);

        // Server columns at the front stay at the front.
        let mut front = orig.clone();
        front.columns.insert(0, column("first", "int"));
        front.columns.insert(1, column("second", "int"));
        let m = merge_draft(&orig, &draft, &reload(&front));
        assert_eq!(
            names(&m.draft),
            ["first", "second", "id", "note", "customer_id"]
        );
    }

    #[test]
    fn conflict_values_are_readable() {
        let (orig, mut draft) = orders_with_keys();
        let mut server = orig.clone();
        draft.columns[2].default = Some(ColumnDefault::Literal {
            value: "n/a".into(),
        });
        server.columns[2].default = Some(ColumnDefault::Expression {
            sql: "uuid()".into(),
        });
        draft.columns[1].identity = Some(IdentityKind::ByDefault);
        server.columns[1].identity = Some(IdentityKind::Always);
        draft.indexes[0].parts[0].length = Some(4);
        draft.indexes[0].parts[0].descending = true;
        server.indexes[0].parts.push(IndexPart {
            column: None,
            expression: Some("lower(note)".into()),
            length: None,
            descending: false,
        });
        draft.foreign_keys[0].on_delete = FkAction::SetNull;
        server.foreign_keys[0].on_delete = FkAction::SetDefault;
        draft.foreign_keys[0].ref_table = tref("buyers");
        server.foreign_keys[0].ref_table.schema = Some("crm".into());
        draft.foreign_keys[0].columns = vec!["customer_id".into(), "note".into()];
        server.foreign_keys[0].columns = vec![];
        let m = merge_draft(&orig, &draft, &reload(&server));
        let values: Vec<(String, String)> = m
            .conflicts
            .iter()
            .map(|c| match &c.reason {
                ConflictReason::ChangedOnServer { field, draft_value } => {
                    (field.clone(), draft_value.clone())
                }
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        let expected = [
            ("identity", "by_default"),
            ("default", "n/a"),
            ("parts", "customer_id(4) DESC"),
            ("columns", "customer_id, note"),
            ("ref_table", "shop.buyers"),
            ("on_delete", "set_null"),
        ];
        assert_eq!(
            values,
            expected.map(|(f, v)| (f.to_string(), v.to_string()))
        );
    }
}
