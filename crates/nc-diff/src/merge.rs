//! `merge_draft`: carries a designer draft over to the table as it was read
//! again (design §5).

use nc_core::model::{
    Check, Column, ColumnDefault, ColumnPosition, ConflictReason, ElementId, ElementKind, FkAction,
    ForeignKey, GeneratedColumn, IdentityKind, Index, IndexPart, MergeConflict, PrimaryKey,
    SchemaChange, Table, TableChange, TableOption, TableOptions, table_fingerprint,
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
/// restart (design §5).
///
/// `applied` records what ran (Task-3-rereview N1): the changes of a diff of
/// this draft whose statements succeeded, in the order they ran (a change
/// group once its one statement ran; on Postgres all or none of the
/// transactional ones). `Some(&[])` means nothing ran; `None` means it is
/// not known. With a record, `original` is first replayed with those
/// changes (column renames also rename the keys' columns), and the merge
/// below runs against that table, so a change that ran is never offered
/// again: a rename that ran (even half of a temp-name cycle), the drop of
/// a changed index, foreign key or check whose add failed, and so on.
/// A `ConvertCharset` that ran (it is not part of the draft) is replayed on
/// the draft as well: the new table default, and no charset or collation of
/// their own on the columns it converted.
/// Without a record, a pending cycle of renames (a swap) among elements of
/// any kind whose server definitions are identical and which the draft only
/// renames stays pending with a `SwapMayHaveRun` conflict on each member,
/// for the user to keep or drop: the server can look the same whether it
/// ran or not. Column positions do not prove it either way (a draft that
/// also reorders the columns, or a colleague who moves them back, leaves
/// the original's layout; Task-3-rereview-2 I1). A swap the positions show
/// as run is adopted and is no longer pending.
///
/// Per element kind (columns, primary key, indexes, foreign keys, checks):
///
/// 1. Each `fresh` element gets a session id (Task-3-review C1/I1):
///    - when the whole table is the draft again (ids, `auto_increment` and
///      `has_rows` aside) and not the original, the draft fully ran: the
///      draft's ids, and the outcome's draft is the server table with
///      nothing pending, without conflicts;
///    - per kind, when the server holds the same elements as `original`
///      (nothing of this kind ran; columns also in the same order), the
///      original's ids, else when it holds the draft's (all of it ran), the
///      draft's;
///    - else per element: the original's id when the server element equals
///      the original element of its name, for a column also in that
///      column's place among the columns both sides know by name (its
///      pending change has not run, so a pending swap or rename survives a
///      reopen, while a swap that ran is not offered again); else the draft
///      element's of the same name and definition (the change ran); else
///      the draft element's of the same name that renames an original
///      element, when every field of the server element is the original's
///      or the draft's value (the rename ran, a later edit did not). A column
///      that has the draft's new type may also differ in the charset and
///      collation, which a type without them drops and which are no edit of
///      the draft. Only without a record of what ran (with one, the renames
///      that ran are known), and only when the original's old name is gone
///      from the server or now names another element of the draft; else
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
pub fn merge_draft(
    original: &Table,
    draft: &Table,
    fresh: &Table,
    applied: Option<&[SchemaChange]>,
) -> MergeOutcome {
    // A conversion is state beside the draft: one that ran applies to it too.
    let converted = applied.and_then(|changes| converted(original, draft, changes));
    let draft = converted.as_ref().unwrap_or(draft);
    // With a record of what ran, merge against what the server should hold.
    let rebased = applied.map(|changes| rebase(original, changes));
    let original = rebased.as_ref().unwrap_or(original);
    let confirm_swaps = applied.is_none();
    if let Some(applied) = fully_applied(original, draft, fresh) {
        return applied;
    }
    let mut conflicts = Vec::new();
    let columns = merge_elements(
        &original.columns,
        &draft.columns,
        &fresh.columns,
        confirm_swaps,
        &mut conflicts,
    );
    let primary_key = merge_elements(
        original.primary_key.as_slice(),
        draft.primary_key.as_slice(),
        fresh.primary_key.as_slice(),
        confirm_swaps,
        &mut conflicts,
    );
    let indexes = merge_elements(
        &original.indexes,
        &draft.indexes,
        &fresh.indexes,
        confirm_swaps,
        &mut conflicts,
    );
    let foreign_keys = merge_elements(
        &original.foreign_keys,
        &draft.foreign_keys,
        &fresh.foreign_keys,
        confirm_swaps,
        &mut conflicts,
    );
    let checks = merge_elements(
        &original.checks,
        &draft.checks,
        &fresh.checks,
        confirm_swaps,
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
    confirm_swaps: bool,
    conflicts: &mut Vec<MergeConflict>,
) -> Merged<T> {
    // Without a record, what ran is told from the server's elements.
    let merged_original = assign_ids(original, draft, fresh, confirm_swaps);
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
    let merged_draft: Vec<T> = order.iter().map(|id| merged[*id].clone()).collect();
    if confirm_swaps {
        for d in swaps(&merged_original, &merged_draft) {
            conflicts.push(conflict(d, ConflictReason::SwapMayHaveRun));
        }
    }
    Merged {
        draft: merged_draft,
        original: merged_original,
    }
}

/// The draft elements of each pending cycle of renames (a swap, or longer)
/// among elements whose server definitions are identical and which the draft
/// only renames: the server can look the same whether the cycle ran or not
/// (for columns too: a reorder in the draft or on the server hides it).
fn swaps<'a, T: Element>(merged_original: &[T], merged_draft: &'a [T]) -> Vec<&'a T> {
    let originals = by_id(merged_original);
    let renames: Vec<(&T, &T)> = merged_draft
        .iter()
        .filter_map(|d| {
            let o = *originals.get(d.id())?;
            (o.key() != d.key()).then_some((o, d))
        })
        .collect();
    let only_renamed = |o: &T, d: &T| T::differing(o, d).iter().all(|f| *f == "name");
    let mut members: Vec<&T> = Vec::new();
    for &(first, first_draft) in &renames {
        if members.iter().any(|m| m.id() == first.id()) {
            continue;
        }
        let mut cycle = vec![(first, first_draft)];
        let closed = loop {
            let last = cycle[cycle.len() - 1].1;
            match renames.iter().find(|(o, _)| o.key() == last.key()) {
                Some((o, _)) if o.id() == first.id() => break true,
                Some(&next) if !cycle.iter().any(|(c, _)| c.id() == next.0.id()) => {
                    cycle.push(next)
                }
                _ => break false,
            }
        };
        let identical = cycle
            .iter()
            .all(|(o, d)| only_renamed(o, d) && only_renamed(o, first));
        if closed && identical {
            members.extend(cycle.into_iter().map(|(_, d)| d));
        }
    }
    members
}

/// `original` with the changes that ran (`applied`, in the order they ran)
/// replayed on it: what the server should hold, under the session's ids.
/// A column rename also renames the column in the keys, as both servers do.
fn rebase(original: &Table, applied: &[SchemaChange]) -> Table {
    let mut t = original.clone();
    for change in applied {
        if let SchemaChange::AlterTable { change, .. } = change {
            replay(&mut t, change);
        }
    }
    t
}

fn replay(t: &mut Table, change: &TableChange) {
    match change {
        TableChange::AddColumn { column, position } => {
            t.columns.retain(|c| c.id != column.id);
            let at = place(&t.columns, position);
            t.columns.insert(at, column.clone());
        }
        TableChange::DropColumn { column } => t.columns.retain(|c| c.id != column.id),
        TableChange::RenameColumn { from, column } => {
            upsert(&mut t.columns, column);
            rename_references(t, from, &column.name);
        }
        TableChange::AlterColumn { to, position, .. } => {
            upsert(&mut t.columns, to);
            let at = t.columns.iter().position(|c| c.id == to.id);
            if let (Some(position), Some(at)) = (position, at) {
                let moved = t.columns.remove(at);
                let at = place(&t.columns, position);
                t.columns.insert(at, moved);
            }
        }
        TableChange::AddPrimaryKey { key } | TableChange::ReplacePrimaryKey { to: key, .. } => {
            t.primary_key = Some(key.clone());
        }
        TableChange::DropPrimaryKey { .. } => t.primary_key = None,
        TableChange::AddIndex { index } | TableChange::RenameIndex { index, .. } => {
            upsert(&mut t.indexes, index);
        }
        TableChange::DropIndex { index } => t.indexes.retain(|i| i.id != index.id),
        TableChange::AddForeignKey { fk } => upsert(&mut t.foreign_keys, fk),
        TableChange::DropForeignKey { fk } => t.foreign_keys.retain(|f| f.id != fk.id),
        TableChange::AddCheck { check } => upsert(&mut t.checks, check),
        TableChange::DropCheck { check } => t.checks.retain(|c| c.id != check.id),
        TableChange::SetOption { option } => match option {
            TableOption::Engine { engine } => t.options.engine = Some(engine.clone()),
            TableOption::DefaultCharset { charset, collation } => {
                t.options.charset = Some(charset.clone());
                t.options.collation = collation.clone();
            }
            TableOption::Comment { comment } => t.options.comment = comment.clone(),
            TableOption::AutoIncrement { value } => t.options.auto_increment = Some(*value),
            TableOption::Tablespace { tablespace } => {
                t.options.tablespace = Some(tablespace.clone());
            }
        },
        TableChange::ConvertCharset {
            charset, collation, ..
        } => {
            // As the renderers model it: every column takes the new default.
            t.options.charset = Some(charset.clone());
            t.options.collation = collation.clone();
            for c in &mut t.columns {
                c.charset = None;
                c.collation = None;
            }
        }
    }
}

/// `draft` with the conversion in `applied`, if one ran: the new table
/// default, and no charset or collation of their own on the columns that
/// existed then (columns the draft adds are created after it), except a
/// charset or collation the draft edits, which is set after the conversion.
fn converted(original: &Table, draft: &Table, applied: &[SchemaChange]) -> Option<Table> {
    let (charset, collation) = applied.iter().find_map(|c| match c {
        SchemaChange::AlterTable {
            change:
                TableChange::ConvertCharset {
                    charset, collation, ..
                },
            ..
        } => Some((charset, collation)),
        _ => None,
    })?;
    let mut t = draft.clone();
    t.options.charset = Some(charset.clone());
    t.options.collation = collation.clone();
    let unedited = |c: &Column| {
        original
            .columns
            .iter()
            .any(|o| o.id == c.id && crate::diff::same_collation(o, c))
    };
    for c in t.columns.iter_mut().filter(|c| unedited(c)) {
        c.charset = None;
        c.collation = None;
    }
    Some(t)
}

/// Where a column at `position` goes in `columns`.
fn place(columns: &[Column], position: &ColumnPosition) -> usize {
    match position {
        ColumnPosition::First => 0,
        ColumnPosition::Last => columns.len(),
        ColumnPosition::After { column } => columns
            .iter()
            .position(|c| c.name == *column)
            .map_or(columns.len(), |i| i + 1),
    }
}

/// Replaces the element with `item`'s id, or appends `item`.
fn upsert<T: Element>(items: &mut Vec<T>, item: &T) {
    match items.iter_mut().find(|i| i.id() == item.id()) {
        Some(slot) => *slot = item.clone(),
        None => items.push(item.clone()),
    }
}

/// Column `from` is now `to` in the primary key, indexes and foreign keys.
fn rename_references(t: &mut Table, from: &str, to: &str) {
    let rename = |names: &mut Vec<String>| {
        for name in names.iter_mut().filter(|n| *n == from) {
            *name = to.to_owned();
        }
    };
    if let Some(pk) = &mut t.primary_key {
        rename(&mut pk.columns);
    }
    for part in t.indexes.iter_mut().flat_map(|i| &mut i.parts) {
        if part.column.as_deref() == Some(from) {
            part.column = Some(to.to_owned());
        }
    }
    for fk in &mut t.foreign_keys {
        rename(&mut fk.columns);
        if fk.ref_table == t.table {
            rename(&mut fk.ref_columns);
        }
    }
}

/// `fresh` under the session's ids (design §5, Task-3-review C1/I1).
///
/// When the server holds the same elements as `original` (by name, compared
/// without ids; columns in the same order), nothing of this kind ran: the
/// original's ids. Else, when it
/// holds the draft's, everything ran: the draft's ids. Else per element, in
/// this order, each id going to one element only:
/// 1. the original element of the same name when the server element equals
///    it, a column also in its place ([`Ranks`]) (its pending change, if
///    any, has not run);
/// 2. the draft element of the same name and definition (the change ran);
/// 3. the draft element of the same name that renames an original element,
///    when every field of the server element is the original's or the
///    draft's value (the rename ran, a later edit did not: MySQL stops at
///    the first failing statement), a retyped column's charset and collation
///    aside ([`Element::retyped`]). Only when `find_renames`, and when the
///    original's old name was given up ([`gave_up_name`]): otherwise the
///    element is one a colleague added;
/// 4. the original element of the same name (changed on the server);
/// 5. a new id (added on the server).
fn assign_ids<T: Element>(original: &[T], draft: &[T], fresh: &[T], find_renames: bool) -> Vec<T> {
    if let Some(same) = relabel(original, fresh).or_else(|| relabel(draft, fresh)) {
        return same;
    }
    let originals = by_id(original);
    let ranks = T::ORDERED.then(|| Ranks::new(original, draft, fresh));
    let in_place = |i: usize, o: &T| {
        ranks
            .as_ref()
            .is_none_or(|r| r.fresh[i].is_some() && r.fresh[i] == r.original.get(o.id()).copied())
    };
    let mut claimed: HashSet<&ElementId> = HashSet::new();
    let mut ids: Vec<Option<ElementId>> = vec![None; fresh.len()];
    claim(fresh, &mut ids, &mut claimed, original, |i, f, o| {
        o.key() == f.key() && f.with_id(o.id()) == *o && in_place(i, o)
    });
    claim(fresh, &mut ids, &mut claimed, draft, |_, f, d| {
        f.with_id(d.id()) == *d
    });
    if find_renames {
        let unknown: HashSet<&str> = fresh
            .iter()
            .zip(&ids)
            .filter(|(_, id)| id.is_none())
            .map(|(f, _)| f.key())
            .collect();
        claim(fresh, &mut ids, &mut claimed, draft, |_, f, d| {
            d.key() == f.key()
                && originals.get(d.id()).is_some_and(|o| {
                    o.key() != d.key()
                        && (T::explained(f, o, d) || T::retyped(f, o, d))
                        && gave_up_name(*o, &originals, draft, &unknown)
                })
        });
    }
    claim(fresh, &mut ids, &mut claimed, original, |_, f, o| {
        o.key() == f.key()
    });
    fresh
        .iter()
        .zip(ids)
        .map(|(f, id)| f.with_id(&id.unwrap_or_else(ElementId::new)))
        .collect()
}

/// Whether the server no longer has `o` under its old name. That name is gone,
/// or names an element known to be another one, or one the draft renames to it
/// and that gave up its own name in turn (a chain or a swap of names).
/// `unknown` holds the names of the server elements without an id yet.
fn gave_up_name<T: Element>(
    o: &T,
    originals: &HashMap<&ElementId, &T>,
    draft: &[T],
    unknown: &HashSet<&str>,
) -> bool {
    let mut name = o.key();
    // Each step follows one rename of the draft.
    for _ in 0..=draft.len() {
        if !unknown.contains(name) {
            return true;
        }
        let taker = draft.iter().filter(|d| d.key() == name).find_map(|d| {
            let from = originals.get(d.id())?.key();
            (from != name).then_some(from)
        });
        match taker {
            Some(from) if from == o.key() => return true,
            Some(from) => name = from,
            None => return false,
        }
    }
    false
}

/// Gives each server element without an id yet the id of the first
/// unclaimed candidate that `fits` it.
fn claim<'a, T: Element>(
    fresh: &[T],
    ids: &mut [Option<ElementId>],
    claimed: &mut HashSet<&'a ElementId>,
    candidates: &'a [T],
    fits: impl Fn(usize, &T, &T) -> bool,
) {
    for (i, (slot, f)) in ids.iter_mut().zip(fresh).enumerate() {
        if slot.is_some() {
            continue;
        }
        if let Some(c) = candidates
            .iter()
            .find(|c| !claimed.contains(c.id()) && fits(i, f, c))
        {
            claimed.insert(c.id());
            *slot = Some(c.id().clone());
        }
    }
}

/// Positions of columns among the columns the session knows by name, so
/// that a server column counts as the original column of its name only in
/// that column's place (a rename never moves a column; Task-3-rereview N1).
struct Ranks<'a> {
    /// Per server element: its rank among the server elements whose name is
    /// an original name or a draft name of an original element.
    fresh: Vec<Option<usize>>,
    /// Per original element: its rank among the original elements whose
    /// name, or draft name, the server has.
    original: HashMap<&'a ElementId, usize>,
}

impl<'a> Ranks<'a> {
    fn new<T: Element>(original: &'a [T], draft: &[T], fresh: &[T]) -> Self {
        let draft_keys: HashMap<&ElementId, &str> =
            draft.iter().map(|d| (d.id(), d.key())).collect();
        let known: HashSet<&str> = original
            .iter()
            .flat_map(|o| [Some(o.key()), draft_keys.get(o.id()).copied()])
            .flatten()
            .collect();
        let fresh_keys: HashSet<&str> = fresh.iter().map(|f| f.key()).collect();
        let mut next = 0;
        let fresh = fresh
            .iter()
            .map(|f| {
                known.contains(f.key()).then(|| {
                    next += 1;
                    next - 1
                })
            })
            .collect();
        let present = |o: &T| {
            fresh_keys.contains(o.key())
                || draft_keys
                    .get(o.id())
                    .is_some_and(|k| fresh_keys.contains(k))
        };
        let original = original
            .iter()
            .filter(|o| present(o))
            .enumerate()
            .map(|(rank, o)| (o.id(), rank))
            .collect();
        Self { fresh, original }
    }
}

/// `fresh` under the ids of `reference` when both hold the same elements
/// (matched by name, compared without ids; columns position by position),
/// else `None`.
fn relabel<T: Element>(reference: &[T], fresh: &[T]) -> Option<Vec<T>> {
    if reference.len() != fresh.len() {
        return None;
    }
    if T::ORDERED {
        // In the same order too (a rename never moves a column).
        return fresh
            .iter()
            .zip(reference)
            .map(|(f, r)| (f.with_id(r.id()) == *r).then(|| f.with_id(r.id())))
            .collect();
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
    /// The order is part of the table (columns).
    const ORDERED: bool = false;
    fn id(&self) -> &ElementId;
    fn with_id(&self, id: &ElementId) -> Self;
    /// What it is matched by: its name (the primary key: always the same).
    fn key(&self) -> &str;
    /// The name a conflict shows.
    fn label(&self) -> &str;
    /// Whether `f` is `o` with the type `d` gives it, which may have cost it a
    /// charset and collation the draft left alone: every other field has
    /// `o`'s or `d`'s value. Columns only.
    fn retyped(_f: &Self, _o: &Self, _d: &Self) -> bool {
        false
    }
}

macro_rules! element {
    ($t:ty, $kind:ident, $ordered:expr $(, $retyped:item)?) => {
        impl Element for $t {
            const KIND: ElementKind = ElementKind::$kind;
            const ORDERED: bool = $ordered;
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
            $($retyped)?
        }
    };
}
element!(
    Column,
    Column,
    true,
    fn retyped(f: &Self, o: &Self, d: &Self) -> bool {
        let text = |c: &Self| (c.charset.clone(), c.collation.clone());
        let (charset, collation) = text(d);
        let aside = Self {
            charset,
            collation,
            ..f.clone()
        };
        f.data_type == d.data_type
            && d.data_type != o.data_type
            && text(d) == text(o)
            && Self::explained(&aside, o, d)
    }
);
element!(Index, Index, false);
element!(ForeignKey, ForeignKey, false);
element!(Check, Check, false);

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

    /// A column retyped to one without a character set loses the one it had:
    /// the change is done, with or without a rename or a record of it.
    #[test]
    fn retyped_column_without_its_charset_is_applied() {
        let (mut orig, _) = orders();
        orig.columns[2].charset = Some("latin1".into());
        orig.columns[2].collation = Some("latin1_bin".into());
        for name in ["note", "amount"] {
            let mut draft = orig.clone();
            draft.columns[2].name = name.into();
            draft.columns[2].data_type = "int".into();
            let mut fresh = reload(&draft);
            fresh.columns[2].charset = None;
            fresh.columns[2].collation = None;
            let ran = diff_table(Some(&orig), &draft, None).changes;
            for applied in [None, Some(ran.as_slice())] {
                let merged = merge_draft(&orig, &draft, &fresh, applied);
                assert_eq!(merged.conflicts, [], "{name}");
                assert_eq!(merged.draft.columns[2].id, orig.columns[2].id, "{name}");
                let left = diff_table(Some(&merged.original), &merged.draft, None);
                assert_eq!(left.changes, [], "{name}");
            }
        }
        // Not run yet: the draft is still pending as it was.
        let mut draft = orig.clone();
        draft.columns[2].data_type = "int".into();
        let merged = merge_draft(&orig, &draft, &reload(&orig), None);
        assert_eq!(merged.draft.columns, draft.columns);
    }

    /// `orders` with `note` as `varchar(50)` latin1 and a last column `body`
    /// as `text` with `charset` and `collation`.
    fn two_text_columns(charset: Option<&str>, collation: Option<&str>) -> Table {
        let (mut orig, _) = orders();
        orig.columns[2].data_type = "varchar(50)".into();
        orig.columns[2].charset = Some("latin1".into());
        orig.columns[2].collation = Some("latin1_bin".into());
        let mut body = column("body", "text");
        body.charset = charset.map(str::to_owned);
        body.collation = collation.map(str::to_owned);
        orig.columns.push(body);
        orig
    }

    /// A reload on which nothing of the draft ran leaves it as it was, also
    /// when a server column already has the new name and type.
    #[test]
    fn retype_into_a_name_in_use_stays_pending_as_it_was() {
        for (charset, collation) in [
            (None, None),
            (Some("utf8mb4"), Some("utf8mb4_bin")),
            // Only the collation is another.
            (Some("latin1"), Some("latin1_swedish_ci")),
        ] {
            let orig = two_text_columns(charset, collation);
            // `body` is dropped and `note` takes its name and type.
            let mut replaced = orig.clone();
            replaced.columns.remove(3);
            replaced.columns[2].name = "body".into();
            replaced.columns[2].data_type = "text".into();
            // `note` and `body` swap names, `note` gets the type of `body`.
            let mut swapped = orig.clone();
            swapped.columns[2].name = "body".into();
            swapped.columns[2].data_type = "text".into();
            swapped.columns[3].name = "note".into();
            for draft in [replaced, swapped] {
                let same = reload(&orig);
                // A change of no concern to the draft.
                let mut elsewhere = reload(&orig);
                elsewhere.columns[1].comment = Some("x".into());
                for fresh in [same, elsewhere] {
                    for applied in [None, Some(&[][..])] {
                        let merged = merge_draft(&orig, &draft, &fresh, applied);
                        let at = format!("{:?} {collation:?} {applied:?}", draft.columns[2]);
                        assert_eq!(merged.conflicts, [], "{at}");
                        assert_eq!(merged.draft.columns[2..], draft.columns[2..], "{at}");
                        assert_eq!(merged.original.columns[2..], orig.columns[2..], "{at}");
                    }
                }
            }
        }
    }

    /// A colleague's column with the new name and type is not the draft's
    /// while the column the draft renames is still there.
    #[test]
    fn retype_does_not_adopt_a_colleagues_column() {
        let orig = two_text_columns(None, None);
        let mut draft = orig.clone();
        draft.columns[2].name = "amount".into();
        draft.columns[2].data_type = "int".into();
        let mut fresh = reload(&orig);
        fresh.columns[2].comment = Some("x".into());
        fresh.columns.push(column("amount", "int"));
        // Also when the new column does not look like the draft's, only
        // explained by it: the old type under the new name.
        let mut as_renamed = fresh.clone();
        as_renamed.columns[4] = Column {
            id: ElementId::new(),
            name: "amount".into(),
            ..orig.columns[2].clone()
        };
        for fresh in [fresh, as_renamed] {
            for applied in [None, Some(&[][..])] {
                let merged = merge_draft(&orig, &draft, &fresh, applied);
                assert_eq!(
                    reasons(&merged),
                    [ConflictReason::NameTakenOnServer],
                    "{applied:?}"
                );
                let pending = &merged.draft.columns[2];
                assert_eq!(pending.id, orig.columns[2].id);
                assert_eq!(pending.name, "amount");
                assert_eq!(pending.data_type, "int");
                assert_eq!(pending.charset, orig.columns[2].charset);
                let theirs = &merged.draft.columns[4];
                assert!(orig.columns.iter().all(|c| c.id != theirs.id));
            }
        }
    }

    /// Renames in a chain free each other's names: both are found although a
    /// later edit of each did not run.
    #[test]
    fn chained_renames_that_ran_are_found_by_their_freed_names() {
        let (orig, mut draft) = orders();
        draft.columns[1].name = "note".into();
        draft.columns[2].name = "remark".into();
        let mut fresh = reload(&draft);
        for (i, c) in draft.columns.iter_mut().enumerate().skip(1) {
            c.comment = Some(format!("c{i}"));
        }
        fresh.columns[0].comment = Some("colleague".into());
        let merged = merge_draft(&orig, &draft, &fresh, None);
        assert_eq!(merged.conflicts, []);
        for i in 1..3 {
            assert_eq!(merged.original.columns[i].id, orig.columns[i].id);
            assert_eq!(merged.draft.columns[i], draft.columns[i]);
        }
    }

    /// A swap of names with a retype that ran is done, with or without a
    /// record: the old name is on the server, but as the other column.
    #[test]
    fn swap_with_a_retype_that_ran_is_applied() {
        let orig = two_text_columns(None, None);
        let mut draft = orig.clone();
        draft.columns[2].name = "body".into();
        draft.columns[2].data_type = "int".into();
        draft.columns[3].name = "note".into();
        let mut fresh = reload(&draft);
        fresh.columns[2].charset = None;
        fresh.columns[2].collation = None;
        let ran = diff_table(Some(&orig), &draft, None).changes;
        for applied in [None, Some(ran.as_slice())] {
            let merged = merge_draft(&orig, &draft, &fresh, applied);
            assert_eq!(merged.conflicts, [], "{applied:?}");
            let left = diff_table(Some(&merged.original), &merged.draft, None);
            assert_eq!(left.changes, [], "{applied:?}");
            assert_eq!(merged.draft.columns[2].id, orig.columns[2].id);
            assert_eq!(merged.draft.columns[3].id, orig.columns[3].id);
        }
    }

    /// [`merge_draft`] without a record of what ran.
    fn merge(original: &Table, draft: &Table, fresh: &Table) -> MergeOutcome {
        merge_draft(original, draft, fresh, None)
    }

    /// `t` as `load_model` returns it: the same table under new ids.
    fn reasons(merged: &MergeOutcome) -> Vec<ConflictReason> {
        merged.conflicts.iter().map(|c| c.reason.clone()).collect()
    }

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
        let m = merge(&orig, &draft, &reload(&orig));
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

        let m = merge(&orig, &draft, &fresh);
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

        let m = merge(&orig, &draft, &fresh);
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
        let m = merge(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original.columns[1].id, draft.columns[1].id);
        assert_eq!(m.draft.columns[1], draft.columns[1]);
        assert_eq!(diff_kinds(&m), ["AlterColumn"]);

        // While the old name is still there unchanged, the rename has not
        // run: a server column of the new name is someone else's, and the
        // pending rename now collides with it.
        let mut server = orig.clone();
        server.columns.push(column("customer", "int"));
        let m = merge(&orig, &draft, &reload(&server));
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
        // Without a record it needs confirmation (Task-3-rereview-2 I1).
        let (orig, draft) = name_swap();
        let m = merge(&orig, &draft, &reload(&orig));
        assert_eq!(m.conflicts, column_swap_conflicts(&orig));
        assert_eq!(m.original, orig);
        assert_eq!(m.draft, draft);
        assert_eq!(diff_kinds(&m), ["RenameColumn"; 3]);
        let m = merge_draft(&orig, &draft, &reload(&orig), Some(&[]));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.draft, draft);

        // Also when the server changed something else meanwhile.
        let mut server = orig.clone();
        server.indexes = vec![index("ix_note", "note")];
        let m = merge_draft(&orig, &draft, &reload(&server), Some(&[]));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original.columns[3].id, orig.columns[3].id);
        assert_eq!(diff_kinds(&m), ["RenameColumn"; 3]);
    }

    /// `SwapMayHaveRun` on both columns of [`name_swap`].
    fn column_swap_conflicts(orig: &Table) -> Vec<MergeConflict> {
        vec![
            conflict(
                ElementKind::Column,
                &orig.columns[3].id,
                "last_name",
                ConflictReason::SwapMayHaveRun,
            ),
            conflict(
                ElementKind::Column,
                &orig.columns[4].id,
                "first_name",
                ConflictReason::SwapMayHaveRun,
            ),
        ]
    }

    #[test]
    fn merge_column_swap_with_a_reorder_that_ran_needs_confirmation() {
        // (Task-3-rereview-2 I1) The draft swaps the names and moves the
        // columns so the display order stays; renames and move ran, the
        // index failed. The server looks like the original.
        let (orig, mut draft) = name_swap();
        let moved = draft.columns.remove(4);
        draft.columns.insert(3, moved);
        draft.indexes = vec![index("ix_note", "note")];
        let mut server = swapped(&orig);
        let moved = server.columns.remove(4);
        server.columns.insert(3, moved);
        assert_eq!(table_fingerprint(&server), table_fingerprint(&orig));

        let m = merge(&orig, &draft, &reload(&server));
        let reasons: Vec<_> = m.conflicts.iter().map(|c| (&c.id, &c.reason)).collect();
        let swap = ConflictReason::SwapMayHaveRun;
        assert_eq!(
            reasons,
            [(&orig.columns[4].id, &swap), (&orig.columns[3].id, &swap)]
        );
        // Still pending, for the user to keep or drop.
        assert_eq!(m.draft.columns, draft.columns);

        // With the record of what ran: only the index.
        let changes = diff_table(Some(&orig), &draft, None).changes;
        let log = &changes[..changes.len() - 1];
        let m = merge_draft(&orig, &draft, &reload(&server), Some(log));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddIndex"]);
    }

    #[test]
    fn merge_column_swap_moved_back_by_a_colleague_needs_confirmation() {
        // (Task-3-rereview-2 I1) The swap ran, then a colleague moved the
        // columns back: the server looks like the original again.
        let (orig, mut draft) = name_swap();
        draft.indexes = vec![index("ix_note", "note")];
        let mut server = swapped(&orig);
        let moved = server.columns.remove(4);
        server.columns.insert(3, moved);
        let m = merge(&orig, &draft, &reload(&server));
        assert_eq!(m.conflicts, column_swap_conflicts(&orig));
        assert_eq!(
            diff_kinds(&m),
            ["RenameColumn", "RenameColumn", "RenameColumn", "AddIndex"]
        );
    }

    #[test]
    fn merge_keeps_an_index_swap_on_reopen() {
        // (Task-3-review C1) Without a record of what ran, the swap stays
        // pending but needs confirmation (Task-3-rereview N1): the server
        // looks the same either way.
        let (orig, draft) = index_swap();
        let swap_conflicts = vec![
            conflict(
                ElementKind::Index,
                &orig.indexes[0].id,
                "ix_b",
                ConflictReason::SwapMayHaveRun,
            ),
            conflict(
                ElementKind::Index,
                &orig.indexes[1].id,
                "ix_a",
                ConflictReason::SwapMayHaveRun,
            ),
        ];
        let m = merge(&orig, &draft, &reload(&orig));
        assert_eq!(m.conflicts, swap_conflicts);
        assert_eq!(diff_kinds(&m), ["RenameIndex"; 3]);

        let mut server = orig.clone();
        server.columns.push(column("remark", "text"));
        let m = merge(&orig, &draft, &reload(&server));
        assert_eq!(m.conflicts, swap_conflicts);
        assert_eq!(diff_kinds(&m), ["RenameIndex"; 3]);

        // With a record that nothing ran: a plain pending swap.
        let m = merge_draft(&orig, &draft, &reload(&orig), Some(&[]));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["RenameIndex"; 3]);
    }

    /// `orders` with indexes `ix_a`, `ix_b` (both on `note`) and a draft
    /// that swaps their names.
    fn index_swap() -> (Table, Table) {
        let (mut orig, _) = orders();
        orig.indexes = vec![index("ix_a", "note"), index("ix_b", "note")];
        let mut draft = orig.clone();
        draft.indexes[0].name = "ix_b".into();
        draft.indexes[1].name = "ix_a".into();
        (orig, draft)
    }

    /// The changes of the diff from `orig` to `draft` that ran: the first
    /// `count`.
    fn ran(orig: &Table, draft: &Table, count: usize) -> Vec<SchemaChange> {
        let mut changes = diff_table(Some(orig), draft, None).changes;
        changes.truncate(count);
        changes
    }

    /// `orig` with the column names swapped as [`name_swap`] does.
    fn swapped(orig: &Table) -> Table {
        let mut server = orig.clone();
        server.columns[3].name = "last_name".into();
        server.columns[4].name = "first_name".into();
        server
    }

    #[test]
    fn merge_column_swap_that_ran_before_a_failure_is_not_offered_again() {
        // (Task-3-rereview N1) No record of what ran: the column positions
        // tell (a rename never moves a column).
        let (orig, draft) = name_swap();
        let mut with_index = draft.clone();
        with_index.indexes = vec![index("ux_note", "note")];
        let m = merge(&orig, &with_index, &reload(&swapped(&orig)));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddIndex"]);
        assert_eq!(m.original.columns[3].id, draft.columns[3].id);

        let mut retyped = draft.clone();
        retyped.columns[2].data_type = "varchar(5)".into();
        let m = merge(&orig, &retyped, &reload(&swapped(&orig)));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AlterColumn"]);

        let mut added = draft.clone();
        added.columns.push(column("total", "int"));
        let m = merge(&orig, &added, &reload(&swapped(&orig)));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddColumn"]);

        // The swap fully ran and a colleague added a column.
        let mut server = swapped(&orig);
        server.columns.push(column("x", "int"));
        let m = merge(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert!(diff_kinds(&m).is_empty());

        // A swap that has not run is still offered, also with a colleague
        // column, or after an earlier drop of the same draft ran.
        // Without a record it needs confirmation (Task-3-rereview-2 I1).
        let mut server = orig.clone();
        server.columns.insert(1, column("x", "int"));
        let m = merge(&orig, &draft, &reload(&server));
        assert_eq!(m.conflicts, column_swap_conflicts(&orig));
        assert_eq!(diff_kinds(&m), ["RenameColumn"; 3]);
        let mut dropping = draft.clone();
        dropping.columns.remove(1);
        let mut server = orig.clone();
        server.columns.remove(1);
        let m = merge(&orig, &dropping, &reload(&server));
        assert_eq!(m.conflicts, column_swap_conflicts(&orig));
        assert_eq!(diff_kinds(&m), ["RenameColumn"; 3]);
    }

    #[test]
    fn merge_with_a_log_never_offers_a_column_change_again() {
        // (Task-3-rereview N1)
        let (orig, draft) = name_swap();
        let mut with_index = draft.clone();
        with_index.indexes = vec![index("ux_note", "note")];
        // The three renames (through a temp name) ran, the index failed.
        let log = ran(&orig, &with_index, 3);
        assert_eq!(kinds(&log), ["RenameColumn"; 3]);
        let m = merge_draft(&orig, &with_index, &reload(&swapped(&orig)), Some(&log));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddIndex"]);

        // Only the first step ran: the server holds `__nc_tmp_1`.
        let log = ran(&orig, &draft, 1);
        let mut server = orig.clone();
        server.columns[3].name = "__nc_tmp_1".into();
        let m = merge_draft(&orig, &draft, &reload(&server), Some(&log));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.original.columns[3].id, orig.columns[3].id);
        assert_eq!(diff_kinds(&m), ["RenameColumn"; 2]);

        // Drop, rename, retype and add ran; the index did not.
        let (orig, mut draft) = orders();
        draft.columns.remove(1);
        draft.columns[1].name = "remark".into();
        draft.columns[1].data_type = "varchar(40)".into();
        draft.columns.insert(1, column("total", "int"));
        draft.indexes = vec![index("ix_total", "total")];
        let log = ran(&orig, &draft, 4);
        assert_eq!(
            kinds(&log),
            ["DropColumn", "RenameColumn", "AlterColumn", "AddColumn"]
        );
        let mut server = draft.clone();
        server.indexes.clear();
        let m = merge_draft(&orig, &draft, &reload(&server), Some(&log));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddIndex"]);
        assert_eq!(m.original.columns[2].id, draft.columns[2].id);
        assert_eq!(m.original.columns[1].id, draft.columns[1].id);
    }

    #[test]
    fn merge_with_a_log_never_offers_an_index_change_again() {
        // (Task-3-rereview N1)
        let (orig, mut draft) = index_swap();
        draft.columns.push(column("total", "int"));
        let log = ran(&orig, &draft, 3);
        assert_eq!(kinds(&log), ["RenameIndex"; 3]);
        let mut server = orig.clone();
        server.indexes[0].name = "ix_b".into();
        server.indexes[1].name = "ix_a".into();
        let m = merge_draft(&orig, &draft, &reload(&server), Some(&log));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddColumn"]);
        // The server's `ix_b` is the original `ix_a`, renamed.
        assert_eq!(m.original.indexes[0].id, orig.indexes[0].id);

        // A changed index whose drop ran and whose add failed.
        let (orig, mut draft) = orders_with_keys();
        draft.indexes[0].unique = true;
        let log = ran(&orig, &draft, 1);
        assert_eq!(kinds(&log), ["DropIndex"]);
        let mut server = orig.clone();
        server.indexes.clear();
        let m = merge_draft(&orig, &draft, &reload(&server), Some(&log));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddIndex"]);
        // Without the log it looks removed on the server.
        let m = merge(&orig, &draft, &reload(&server));
        assert_eq!(m.conflicts[0].reason, ConflictReason::RemovedOnServer);
    }

    #[test]
    fn merge_with_a_log_never_offers_a_foreign_key_change_again() {
        // (Task-3-rereview N1)
        let (orig, mut draft) = orders_with_keys();
        draft.foreign_keys[0].on_delete = FkAction::Restrict;
        draft.columns.push(column("total", "int"));
        let log = ran(&orig, &draft, 1);
        assert_eq!(kinds(&log), ["DropForeignKey"]);
        let mut server = orig.clone();
        server.foreign_keys.clear();
        let m = merge_draft(&orig, &draft, &reload(&server), Some(&log));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddColumn", "AddForeignKey"]);

        // A swap of identical keys that ran (drops and adds).
        let (orig, draft) = fk_swap();
        let log = ran(&orig, &draft, 4);
        let m = merge_draft(&orig, &draft, &reload(&draft), Some(&log));
        assert!(m.conflicts.is_empty());
        assert!(diff_kinds(&m).is_empty());
    }

    #[test]
    fn merge_with_a_log_never_offers_a_check_change_again() {
        // (Task-3-rereview N1)
        let (mut orig, _) = orders();
        orig.checks = vec![check("ck_id", "id > 0")];
        let mut draft = orig.clone();
        draft.checks[0].expression = "id > 1".into();
        draft.columns.push(column("total", "int"));
        let log = ran(&orig, &draft, 1);
        assert_eq!(kinds(&log), ["DropCheck"]);
        let mut server = orig.clone();
        server.checks.clear();
        let m = merge_draft(&orig, &draft, &reload(&server), Some(&log));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["AddColumn", "AddCheck"]);

        let (orig, draft) = check_swap();
        let log = ran(&orig, &draft, 4);
        let m = merge_draft(&orig, &draft, &reload(&draft), Some(&log));
        assert!(m.conflicts.is_empty());
        assert!(diff_kinds(&m).is_empty());
    }

    /// Two identical foreign keys `fk_a`, `fk_b` and a draft that swaps
    /// their names.
    fn fk_swap() -> (Table, Table) {
        let (mut orig, _) = orders();
        orig.foreign_keys = vec![
            foreign_key("fk_a", "customer_id", "customers"),
            foreign_key("fk_b", "customer_id", "customers"),
        ];
        let mut draft = orig.clone();
        draft.foreign_keys[0].name = "fk_b".into();
        draft.foreign_keys[1].name = "fk_a".into();
        (orig, draft)
    }

    /// Two identical checks `ck_a`, `ck_b` and a draft that swaps their
    /// names.
    fn check_swap() -> (Table, Table) {
        let (mut orig, _) = orders();
        orig.checks = vec![check("ck_a", "id > 0"), check("ck_b", "id > 0")];
        let mut draft = orig.clone();
        draft.checks[0].name = "ck_b".into();
        draft.checks[1].name = "ck_a".into();
        (orig, draft)
    }

    #[test]
    fn merge_foreign_key_and_check_swaps_without_a_log_need_confirmation() {
        // (Task-3-rereview N1)
        let (orig, draft) = fk_swap();
        let m = merge(&orig, &draft, &reload(&orig));
        let reasons: Vec<_> = m.conflicts.iter().map(|c| (c.kind, &c.reason)).collect();
        let swap = ConflictReason::SwapMayHaveRun;
        assert_eq!(
            reasons,
            [
                (ElementKind::ForeignKey, &swap),
                (ElementKind::ForeignKey, &swap)
            ]
        );
        // Still pending.
        assert_eq!(m.draft.foreign_keys, draft.foreign_keys);

        let (orig, draft) = check_swap();
        let m = merge(&orig, &draft, &reload(&draft));
        let reasons: Vec<_> = m.conflicts.iter().map(|c| (c.kind, &c.reason)).collect();
        assert_eq!(
            reasons,
            [(ElementKind::Check, &swap), (ElementKind::Check, &swap)]
        );

        // Not a swap: two renames of keys with different definitions.
        let (mut orig, _) = orders();
        orig.checks = vec![check("ck_a", "id > 0"), check("ck_b", "id < 9")];
        let mut draft = orig.clone();
        draft.checks[0].name = "ck_b".into();
        draft.checks[1].name = "ck_a".into();
        let m = merge(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
    }

    #[test]
    fn merge_keeps_rename_to_old_plus_a_new_column_of_the_old_name() {
        // (Task-3-review C1) note → note_old, and a new `note` of the same type.
        let (orig, mut draft) = orders();
        draft.columns[2].name = "note_old".into();
        draft.columns.push(column("note", "varchar(20)"));
        let m = merge(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.draft, draft);
        assert_eq!(diff_kinds(&m), ["RenameColumn", "AddColumn"]);

        let mut server = orig.clone();
        server.checks = vec![check("ck_id", "id > 0")];
        let m = merge(&orig, &draft, &reload(&server));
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
        let m = merge(&orig, &draft, &reload(&server));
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
        let m = merge(&orig, &draft, &reload(&server));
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
        let m = merge(&orig, &draft, &reload(&server));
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
        let m = merge(&orig, &draft, &reload(&draft));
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
        let m = merge(&orig, &draft, &reload(&orig));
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

        let m = merge(&orig, &draft, &fresh);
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
        let m = merge(&orig, &draft, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(m.draft.columns[1].data_type, "bigint");
        assert_eq!(m.draft.columns[1].comment.as_deref(), Some("buyer"));
        assert_eq!(diff_kinds(&m), ["AlterColumn"]);

        // Both changed the type to the same value: nothing left to do.
        let mut same = orig.clone();
        same.columns[1].data_type = "bigint".into();
        let mut draft = orig.clone();
        draft.columns[1].data_type = "bigint".into();
        let m = merge(&orig, &draft, &reload(&same));
        assert!(m.conflicts.is_empty());
        assert!(diff_kinds(&m).is_empty());

        // Both changed it differently: the server's value, and a conflict.
        let mut other = orig.clone();
        other.columns[1].data_type = "decimal(12,0)".into();
        let m = merge(&orig, &draft, &reload(&other));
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
        let m = merge(&orig, &draft, &reload(&server));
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
        let m = merge(&orig, &orig, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert_eq!(names(&m.draft), ["id", "customer_id"]);
        let mut dropped = orig.clone();
        dropped.columns.remove(2);
        let m = merge(&orig, &dropped, &reload(&server));
        assert!(m.conflicts.is_empty());
        assert!(diff_kinds(&m).is_empty());
    }

    #[test]
    fn merge_new_element_name_taken_on_server() {
        let (orig, mut draft) = orders();
        draft.columns.push(column("remark", "varchar(10)"));
        let mut server = orig.clone();
        server.columns.push(column("remark", "text"));
        let m = merge(&orig, &draft, &reload(&server));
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
        let m = merge(&orig, &draft, &reload(&orig));
        assert!(m.conflicts.is_empty());
        assert_eq!(diff_kinds(&m), ["DropIndex", "DropColumn"]);

        // The server changed both meanwhile: kept, with a conflict each.
        let mut server = orig.clone();
        server.columns[2].nullable = false;
        server.indexes[0].unique = true;
        let fresh = reload(&server);
        let m = merge(&orig, &draft, &fresh);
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

        let m = merge(&orig, &draft, &fresh);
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
        let m = merge(&orig, &draft, &reload(&server));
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
        let m = merge(&orig, &draft, &fresh);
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
        let m = merge(&orig, &draft, &reload(&server));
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
        let m = merge(&orig, &draft, &fresh);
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
        let m = merge(&orig, &orig, &fresh);
        assert_eq!(m.draft.options.auto_increment, Some(42));

        let mut both = orig.clone();
        both.options.comment = Some("server".into());
        let m = merge(&orig, &draft, &reload(&both));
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

    /// (Task 18 re-review) A conversion that ran before a failure: the next
    /// diff neither restores the old table default nor the columns' own
    /// collations, and the server's concrete collation is no conflict.
    #[test]
    fn merge_with_a_log_adopts_a_conversion_that_ran() {
        let (mut orig, _) = orders();
        orig.options.charset = Some("latin1".into());
        orig.options.collation = Some("latin1_swedish_ci".into());
        orig.columns[2].collation = Some("latin1_bin".into());
        let convert = nc_core::ddl::CharsetChoice {
            charset: "utf8mb4".into(),
            collation: None,
        };
        let mut server = orig.clone();
        server.options.charset = Some("utf8mb4".into());
        server.options.collation = Some("utf8mb4_0900_ai_ci".into());
        server.columns[2].collation = None;
        // A pure conversion, and one under an edited table default.
        let mut edited = orig.clone();
        edited.options.charset = Some("utf8mb3".into());
        edited.options.collation = None;
        for draft in [orig.clone(), edited] {
            let mut draft = draft;
            draft.indexes = vec![index("ix_note", "note")];
            let changes = diff_table(Some(&orig), &draft, Some(&convert)).changes;
            let at = kinds(&changes)
                .iter()
                .position(|k| *k == "ConvertCharset")
                .unwrap();
            let ran = &changes[..=at];
            let m = merge_draft(&orig, &draft, &reload(&server), Some(ran));
            assert_eq!(m.conflicts, []);
            assert_eq!(diff_kinds(&m), ["AddIndex"]);
        }
    }

    /// (Final review M1) A conversion ran, the collation edit after it did
    /// not: the merged draft keeps the edit, and the next diff sets it.
    #[test]
    fn merge_after_a_conversion_keeps_a_collation_edit_still_pending() {
        let (mut orig, _) = orders();
        orig.options.charset = Some("latin1".into());
        orig.columns[2].charset = Some("latin1".into());
        orig.columns[2].collation = Some("latin1_bin".into());
        let convert = nc_core::ddl::CharsetChoice {
            charset: "utf8mb4".into(),
            collation: None,
        };
        let mut draft = orig.clone();
        draft.columns[2].charset = Some("utf8mb4".into());
        draft.columns[2].collation = Some("utf8mb4_bin".into());
        let changes = diff_table(Some(&orig), &draft, Some(&convert)).changes;
        assert_eq!(kinds(&changes), ["ConvertCharset", "AlterColumn"]);
        let mut server = orig.clone();
        server.options.charset = Some("utf8mb4".into());
        server.options.collation = Some("utf8mb4_0900_ai_ci".into());
        server.columns[2].charset = None;
        server.columns[2].collation = None;
        let m = merge_draft(&orig, &draft, &reload(&server), Some(&changes[..1]));
        assert_eq!(m.conflicts, []);
        assert_eq!(m.draft.columns[2].collation.as_deref(), Some("utf8mb4_bin"));
        assert_eq!(diff_kinds(&m), ["AlterColumn"]);
    }

    #[test]
    fn merge_places_server_columns_by_their_server_neighbour() {
        // A server column in the middle stays there; draft-new columns
        // follow their draft neighbour.
        let (orig, mut draft) = orders();
        draft.columns.insert(1, column("placed", "int"));
        let mut server = orig.clone();
        server.columns.insert(2, column("added", "int"));
        let m = merge(&orig, &draft, &reload(&server));
        assert_eq!(
            names(&m.draft),
            ["id", "placed", "customer_id", "added", "note"]
        );

        // A draft that reorders keeps its order; the server's column follows
        // its server neighbour.
        let (orig, mut draft) = orders();
        draft.columns.swap(1, 2);
        let m = merge(&orig, &draft, &reload(&server));
        assert_eq!(names(&m.draft), ["id", "note", "customer_id", "added"]);

        // Server columns at the front stay at the front.
        let mut front = orig.clone();
        front.columns.insert(0, column("first", "int"));
        front.columns.insert(1, column("second", "int"));
        let m = merge(&orig, &draft, &reload(&front));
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
        let m = merge(&orig, &draft, &reload(&server));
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
