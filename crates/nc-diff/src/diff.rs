//! `diff_table`: original table vs the designer's draft, matched by id.

use crate::order::order_changes;
use nc_core::ddl::CharsetChoice;
use nc_core::model::{
    Column, ColumnPosition, ElementId, ForeignKey, Index, PrimaryKey, SchemaChange, SchemaDiff,
    Table, TableChange, TableOption,
};
use std::collections::{HashMap, HashSet};

/// The changes that turn `original` into `draft`, ordered by
/// [`order_changes`].
///
/// - `original = None` (a new table): `CreateTable` with the columns,
///   primary key and checks (`has_rows = Some(false)`), then one `AddIndex`
///   per index and one `AddForeignKey` per foreign key.
/// - Otherwise elements are matched by [`ElementId`] only: same id and
///   another name is a rename, an id only in `original` a drop, an id only
///   in `draft` an add. Original column names are mapped through the
///   renames before keys are compared, so a column rename leaves its
///   primary key, indexes and foreign keys unchanged. A changed index,
///   foreign key or check is dropped and added again; a changed primary key
///   is replaced.
/// - Every change names columns as they are when it runs: drops (which run
///   first) use the original names, `AlterColumn`, `ReplacePrimaryKey` and
///   the adds (which run after the renames) the new ones.
/// - `convert` adds a `ConvertCharset` listing the existing columns that keep
///   a collation of their own the draft does not edit (it resets them). A
///   charset or collation the draft edits on an existing column is set by
///   an `AlterColumn` after the conversion, so it is kept; the rest of that
///   column's change runs before it. An edited table default is still
///   overridden: its `SetOption` runs before the conversion.
/// - Renames run in dependency order (a rename takes a name only once its
///   holder has left it); a cycle (`a`↔`b`) goes through a temporary name
///   `__nc_tmp_<n>` (the smallest `n` no current or draft name uses), shown
///   in the preview like any other rename.
/// - A primary key that loses a dropped column is dropped before the column
///   and the draft's key added after the columns it needs, never replaced
///   (dropping the column already removes or alters the key). A dropped
///   `AUTO_INCREMENT` column whose key is dropped loses `AUTO_INCREMENT`
///   first (MySQL error 1075).
/// - An `AUTO_INCREMENT` column must stay keyed: a new table keeps inline the
///   index that keys it (when the primary key does not start with it), and
///   the drop and add of a changed index that keys it share a group (see
///   [`order_changes`] for groups).
/// - A foreign key the draft keeps must stay backed by an index (MySQL error
///   1553): when the draft drops or changes every index or primary key that
///   backs it and backs it with another one, those drops and the add of the
///   other one share a group. A group that touches the primary key holds
///   the whole key change, the drops of the columns the old key loses
///   included (see [`bridge_foreign_key_indexes`]), and takes the changes
///   that could not run before it (`pull_into_group`).
/// - A column made nullable as a `ReplacePrimaryKey` takes it out of the key
///   shares the key change's group (MySQL error 1171 before it, see
///   `group_released_key_columns`).
/// - `SchemaDiff::tables` holds `original` when there are changes to it; it
///   is empty for a new table.
pub fn diff_table(
    original: Option<&Table>,
    draft: &Table,
    convert: Option<&CharsetChoice>,
) -> SchemaDiff {
    let changes = match original {
        None => create_table(draft),
        Some(original) => {
            let alter = |(change, group)| SchemaChange::AlterTable {
                table: original.table.clone(),
                has_rows: original.has_rows,
                change,
                group,
            };
            alter_table(original, draft, convert)
                .into_iter()
                .map(alter)
                .collect()
        }
    };
    let altered = original.filter(|_| !changes.is_empty());
    SchemaDiff {
        tables: altered.cloned().into_iter().collect(),
        changes: order_changes(changes),
    }
}

fn create_table(draft: &Table) -> Vec<SchemaChange> {
    let alter = |change| SchemaChange::AlterTable {
        table: draft.table.clone(),
        has_rows: Some(false),
        change,
        group: None,
    };
    // An AUTO_INCREMENT column the primary key does not start with keeps
    // the first index that does inline (MySQL error 1075 otherwise).
    let pk_first = draft.primary_key.as_ref().and_then(|pk| pk.columns.first());
    let inline: HashSet<&ElementId> = draft
        .columns
        .iter()
        .filter(|c| c.auto_increment && pk_first != Some(&c.name))
        .filter_map(|c| {
            draft
                .indexes
                .iter()
                .find(|i| first_part(i) == Some(c.name.as_str()))
        })
        .map(|i| &i.id)
        .collect();
    let (inline, separate): (Vec<&Index>, Vec<&Index>) =
        draft.indexes.iter().partition(|i| inline.contains(&i.id));
    let mut table = draft.clone();
    table.indexes = inline.into_iter().cloned().collect();
    table.foreign_keys.clear();
    table.has_rows = Some(false);
    let mut changes = vec![SchemaChange::CreateTable { table }];
    changes.extend(separate.into_iter().map(|index| {
        alter(TableChange::AddIndex {
            index: index.clone(),
        })
    }));
    changes.extend(
        draft
            .foreign_keys
            .iter()
            .map(|fk| alter(TableChange::AddForeignKey { fk: fk.clone() })),
    );
    changes
}

/// Original column name -> draft name, for the columns renamed in the draft.
struct Renames<'a>(HashMap<&'a str, &'a str>);

impl Renames<'_> {
    fn name(&self, name: &str) -> String {
        self.0.get(name).copied().unwrap_or(name).to_owned()
    }

    fn names(&self, names: &[String]) -> Vec<String> {
        names.iter().map(|n| self.name(n)).collect()
    }

    fn primary_key(&self, pk: &PrimaryKey) -> PrimaryKey {
        PrimaryKey {
            columns: self.names(&pk.columns),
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

    /// `own_table`: the foreign key references its own table, so its
    /// referenced columns are renamed too.
    fn foreign_key(&self, fk: &ForeignKey, own_table: bool) -> ForeignKey {
        let mut fk = fk.clone();
        fk.columns = self.names(&fk.columns);
        if own_table {
            fk.ref_columns = self.names(&fk.ref_columns);
        }
        fk
    }
}

fn by_id<T>(items: &[T], id: impl Fn(&T) -> &ElementId) -> HashMap<&ElementId, &T> {
    items.iter().map(|item| (id(item), item)).collect()
}

/// The column an index starts with (`None` for an expression).
fn first_part(index: &Index) -> Option<&str> {
    index.parts.first().and_then(|p| p.column.as_deref())
}

/// Rename steps `(id, from, to)` for one namespace, in an order where each
/// step takes a name nobody holds at that point (drops have run, adds have
/// not): a rename waits until the rename of the current holder of its target
/// has run. When every remaining rename waits (a cycle), the first one goes
/// to `__nc_tmp_<n>` first, `n` the smallest number whose name is not in
/// `taken` (every current and draft name) nor held by a pending rename.
/// Input order is kept where the dependencies allow, so the output is
/// deterministic.
fn rename_steps<'a>(
    mut pending: Vec<(&'a ElementId, String, String)>,
    taken: &HashSet<&str>,
) -> Vec<(&'a ElementId, String, String)> {
    let mut steps = Vec::new();
    while !pending.is_empty() {
        let free = pending
            .iter()
            .position(|(_, _, to)| !pending.iter().any(|(_, from, _)| from == to));
        match free {
            Some(i) => steps.push(pending.remove(i)),
            None => {
                let temp = (1..)
                    .map(|n| format!("__nc_tmp_{n}"))
                    .find(|t| {
                        !taken.contains(t.as_str()) && !pending.iter().any(|(_, from, _)| from == t)
                    })
                    .expect("an unused temp name exists");
                let from = std::mem::replace(&mut pending[0].1, temp.clone());
                steps.push((pending[0].0, from, temp));
            }
        }
    }
    steps
}

/// Table changes in an order that is already right within each phase of
/// [`order_changes`] (it sorts stably): drops of checks, then indexes, then
/// the primary key; adds of the primary key, then indexes, then checks;
/// column changes in draft order.
fn alter_table(
    original: &Table,
    draft: &Table,
    convert: Option<&CharsetChoice>,
) -> Vec<(TableChange, Option<u32>)> {
    let draft_columns = by_id(&draft.columns, |c| &c.id);
    let original_columns = by_id(&original.columns, |c| &c.id);
    let renames = Renames(
        original
            .columns
            .iter()
            .filter_map(|o| {
                let d = draft_columns.get(&o.id)?;
                (d.name != o.name).then_some((o.name.as_str(), d.name.as_str()))
            })
            .collect(),
    );

    let mut drops = Vec::new();
    let mut fk_adds = Vec::new();

    // Foreign keys: never renamed in place.
    let draft_fks = by_id(&draft.foreign_keys, |fk| &fk.id);
    let own_table = |fk: &ForeignKey| fk.ref_table == original.table;
    for fk in &original.foreign_keys {
        match draft_fks.get(&fk.id) {
            Some(d) if renames.foreign_key(fk, own_table(fk)) == **d => {}
            d => {
                drops.push(TableChange::DropForeignKey { fk: fk.clone() });
                if let Some(d) = d {
                    fk_adds.push(TableChange::AddForeignKey { fk: (*d).clone() });
                }
            }
        }
    }
    let original_fks = by_id(&original.foreign_keys, |fk| &fk.id);
    for fk in draft
        .foreign_keys
        .iter()
        .filter(|fk| !original_fks.contains_key(&fk.id))
    {
        fk_adds.push(TableChange::AddForeignKey { fk: fk.clone() });
    }

    // Checks: opaque SQL, compared as written; never renamed in place.
    let draft_checks = by_id(&draft.checks, |c| &c.id);
    let original_checks = by_id(&original.checks, |c| &c.id);
    let mut check_adds = Vec::new();
    for check in &original.checks {
        match draft_checks.get(&check.id) {
            Some(d) if *d == check => {}
            d => {
                drops.push(TableChange::DropCheck {
                    check: check.clone(),
                });
                if let Some(d) = d {
                    check_adds.push(TableChange::AddCheck {
                        check: (*d).clone(),
                    });
                }
            }
        }
    }
    for check in draft
        .checks
        .iter()
        .filter(|c| !original_checks.contains_key(&c.id))
    {
        check_adds.push(TableChange::AddCheck {
            check: check.clone(),
        });
    }

    // Indexes: renamed in place when nothing else changed.
    let draft_indexes = by_id(&draft.indexes, |i| &i.id);
    let original_indexes = by_id(&original.indexes, |i| &i.id);
    // A changed index that keys a column which keeps AUTO_INCREMENT is
    // dropped and added in one group (the column is never left unkeyed).
    let keeps_auto_increment = |index: &Index| {
        let name = first_part(index);
        original.columns.iter().any(|c| {
            Some(c.name.as_str()) == name
                && c.auto_increment
                && draft_columns.get(&c.id).is_some_and(|d| d.auto_increment)
        })
    };
    let mut groups = 0;
    let mut grouped = Vec::new();
    let mut index_renames = Vec::new();
    let mut index_adds = Vec::new();
    for index in &original.indexes {
        match draft_indexes.get(&index.id) {
            Some(d) => {
                let mapped = Index {
                    name: d.name.clone(),
                    ..renames.index(index)
                };
                if mapped != **d && keeps_auto_increment(index) {
                    groups += 1;
                    grouped.push((
                        TableChange::DropIndex {
                            index: index.clone(),
                        },
                        Some(groups),
                    ));
                    grouped.push((
                        TableChange::AddIndex {
                            index: (*d).clone(),
                        },
                        Some(groups),
                    ));
                } else if mapped != **d {
                    drops.push(TableChange::DropIndex {
                        index: index.clone(),
                    });
                    index_adds.push(TableChange::AddIndex {
                        index: (*d).clone(),
                    });
                } else if d.name != index.name {
                    index_renames.push((&index.id, index.name.clone(), d.name.clone()));
                }
            }
            None => drops.push(TableChange::DropIndex {
                index: index.clone(),
            }),
        }
    }
    let index_names: HashSet<&str> = original
        .indexes
        .iter()
        .chain(&draft.indexes)
        .map(|i| i.name.as_str())
        .chain(
            [&original.primary_key, &draft.primary_key]
                .into_iter()
                .flatten()
                .filter_map(|pk| pk.name.as_deref()),
        )
        .collect();
    let renamed_indexes: Vec<TableChange> = rename_steps(index_renames, &index_names)
        .into_iter()
        .map(|(id, from, to)| TableChange::RenameIndex {
            from,
            index: Index {
                name: to,
                ..draft_indexes[id].clone()
            },
        })
        .collect();
    for index in draft
        .indexes
        .iter()
        .filter(|i| !original_indexes.contains_key(&i.id))
    {
        index_adds.push(TableChange::AddIndex {
            index: index.clone(),
        });
    }

    // Primary key: at most one, compared without its id.
    let dropped: HashSet<&str> = original
        .columns
        .iter()
        .filter(|c| !draft_columns.contains_key(&c.id))
        .map(|c| c.name.as_str())
        .collect();
    let mut pk_adds = Vec::new();
    match (&original.primary_key, &draft.primary_key) {
        // Dropping the column removes or alters the key: drop it first,
        // add the new one once its columns exist.
        (Some(o), Some(d)) if o.columns.iter().any(|c| dropped.contains(c.as_str())) => {
            drops.push(TableChange::DropPrimaryKey { key: o.clone() });
            pk_adds.push(TableChange::AddPrimaryKey { key: d.clone() });
        }
        (Some(o), Some(d)) => {
            let from = renames.primary_key(o);
            let same = PrimaryKey {
                id: d.id.clone(),
                ..from.clone()
            } == *d;
            if !same {
                pk_adds.push(TableChange::ReplacePrimaryKey {
                    from,
                    to: d.clone(),
                });
            }
        }
        (Some(o), None) => drops.push(TableChange::DropPrimaryKey { key: o.clone() }),
        (None, Some(d)) => pk_adds.push(TableChange::AddPrimaryKey { key: d.clone() }),
        (None, None) => {}
    }

    // Columns.
    for column in &original.columns {
        if !draft_columns.contains_key(&column.id) {
            drops.push(TableChange::DropColumn {
                column: column.clone(),
            });
        }
    }
    let column_renames = original
        .columns
        .iter()
        .filter_map(|o| {
            let d = draft_columns.get(&o.id)?;
            (d.name != o.name).then(|| (&o.id, o.name.clone(), d.name.clone()))
        })
        .collect();
    let column_names: HashSet<&str> = original
        .columns
        .iter()
        .chain(&draft.columns)
        .map(|c| c.name.as_str())
        .collect();
    // The old definition under the new name (MySQL 5.7 `CHANGE COLUMN`
    // restates it); any other change is an `AlterColumn`.
    let renamed_columns: Vec<TableChange> = rename_steps(column_renames, &column_names)
        .into_iter()
        .map(|(id, from, to)| TableChange::RenameColumn {
            from,
            column: Column {
                name: to,
                ..original_columns[id].clone()
            },
        })
        .collect();
    let mut altered_columns = alter_columns(original, draft, &draft_columns);
    // A dropped AUTO_INCREMENT column whose key is dropped loses
    // AUTO_INCREMENT first; `order_changes` puts that before the key drop.
    for column in original
        .columns
        .iter()
        .filter(|c| c.auto_increment && dropped.contains(c.name.as_str()))
    {
        let in_dropped_key = drops.iter().any(|d| match d {
            TableChange::DropPrimaryKey { key } => key.columns.contains(&column.name),
            TableChange::DropIndex { index } => index
                .parts
                .iter()
                .any(|p| p.column.as_deref() == Some(&column.name)),
            _ => false,
        });
        if in_dropped_key {
            altered_columns.push(TableChange::AlterColumn {
                from: column.clone(),
                to: Column {
                    auto_increment: false,
                    ..column.clone()
                },
                position: None,
            });
        }
    }
    let recollated = convert
        .map(|_| split_recollations(&mut altered_columns))
        .unwrap_or_default();
    let mut column_adds = Vec::new();
    for (i, column) in draft.columns.iter().enumerate() {
        if original_columns.contains_key(&column.id) {
            continue;
        }
        let position = if i + 1 == draft.columns.len() {
            ColumnPosition::Last
        } else if i == 0 {
            ColumnPosition::First
        } else {
            ColumnPosition::After {
                column: draft.columns[i - 1].name.clone(),
            }
        };
        column_adds.push(TableChange::AddColumn {
            column: column.clone(),
            position,
        });
    }

    let options = set_options(original, draft);
    let convert = convert.map(|c| TableChange::ConvertCharset {
        charset: c.charset.clone(),
        collation: c.collation.clone(),
        // Columns added by this diff are created after the conversion, and a
        // collation the draft edits is set after it.
        affected_columns: draft
            .columns
            .iter()
            .filter(|c| {
                c.collation.is_some()
                    && original_columns
                        .get(&c.id)
                        .is_some_and(|o| same_collation(o, c))
            })
            .map(|c| c.name.clone())
            .collect(),
    });

    let mut changes = drops;
    changes.extend(renamed_indexes);
    changes.extend(renamed_columns);
    changes.extend(altered_columns);
    changes.extend(options);
    changes.extend(convert);
    changes.extend(recollated);
    changes.extend(column_adds);
    changes.extend(pk_adds);
    changes.extend(index_adds);
    changes.extend(check_adds);
    changes.extend(fk_adds);
    let mut changes: Vec<_> = changes.into_iter().map(|c| (c, None)).collect();
    changes.extend(grouped);
    group_released_key_columns(&mut changes, &mut groups);
    let bridged = bridge_foreign_key_indexes(original, draft, &renames, &mut changes, &mut groups);
    for group in bridged {
        pull_into_group(original, draft, &mut changes, group);
    }
    changes
}

/// Whether an `AlterColumn` from `from` to `to` makes the column nullable
/// without turning `AUTO_INCREMENT` on.
fn makes_nullable(from: &Column, to: &Column) -> bool {
    to.nullable && !from.nullable && !(to.auto_increment && !from.auto_increment)
}

/// MySQL refuses a nullable column in the primary key (error 1171), and a
/// `ReplacePrimaryKey` runs after the column changes (phase 7). So an
/// `AlterColumn` that makes nullable a column the old key holds and the new
/// one does not shares a group with the `ReplacePrimaryKey`: one statement,
/// whose result is what MySQL checks (Task-6 fix round 4, the deferred
/// Task 2 case). An `AUTO_INCREMENT` toggle joins too when it turns it off
/// (the result keeps the column out of every key, 1075 included). A move of
/// the column stays where it was ([`join_group`]).
fn group_released_key_columns(changes: &mut Vec<(TableChange, Option<u32>)>, groups: &mut u32) {
    let Some(at) = changes
        .iter()
        .position(|(c, _)| matches!(c, TableChange::ReplacePrimaryKey { .. }))
    else {
        return;
    };
    let TableChange::ReplacePrimaryKey { from: old, to: new } = changes[at].0.clone() else {
        unreachable!("matched a ReplacePrimaryKey")
    };
    let holds =
        |key: &PrimaryKey, name: &str| key.columns.iter().any(|c| c.eq_ignore_ascii_case(name));
    let released: Vec<usize> = (0..changes.len())
        .filter(|&i| match &changes[i] {
            (TableChange::AlterColumn { from, to, .. }, None) => {
                makes_nullable(from, to) && holds(&old, &to.name) && !holds(&new, &to.name)
            }
            _ => false,
        })
        .collect();
    if released.is_empty() {
        return;
    }
    let group = changes[at].1.unwrap_or_else(|| {
        *groups += 1;
        *groups
    });
    changes[at].1 = Some(group);
    // Joining appends a split change at the end, which leaves earlier
    // indexes in place.
    for i in released {
        join_group(changes, i, group);
    }
}

/// Puts the change at `at` in `group`. An `AlterColumn` that also moves
/// the column is split: the move stays where it was (as an `AlterColumn`
/// with `from == to`), since later moves count on it, and the definition
/// change joins the group.
fn join_group(changes: &mut Vec<(TableChange, Option<u32>)>, at: usize, group: u32) {
    match changes[at].0.clone() {
        TableChange::AlterColumn {
            from,
            to,
            position: Some(position),
        } => {
            changes[at].0 = TableChange::AlterColumn {
                from: from.clone(),
                to: from.clone(),
                position: Some(position),
            };
            let change = TableChange::AlterColumn {
                from,
                to,
                position: None,
            };
            changes.push((change, Some(group)));
        }
        _ => changes[at].1 = Some(group),
    }
}

/// Whether `columns` are the first parts of `index`, whole and in order (an
/// index MySQL can back a foreign key with). Names compare without case.
fn index_backs(index: &Index, columns: &[String]) -> bool {
    let special = index
        .method
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("fulltext") || m.eq_ignore_ascii_case("spatial"));
    !special
        && !columns.is_empty()
        && index.parts.len() >= columns.len()
        && index.parts.iter().zip(columns).all(|(p, c)| {
            p.length.is_none()
                && p.column
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(c))
        })
}

fn key_backs(key: &PrimaryKey, columns: &[String]) -> bool {
    !columns.is_empty()
        && key.columns.len() >= columns.len()
        && key
            .columns
            .iter()
            .zip(columns)
            .all(|(k, c)| k.eq_ignore_ascii_case(c))
}

/// MySQL needs an index on the columns of a foreign key at all times, and
/// refuses to drop the last one (error 1553). For a foreign key the draft
/// keeps as it is, when every index (or primary key) that backs it is
/// dropped or changed and the draft backs it with a new or changed one,
/// those drops and the add of that one share a group: one statement.
///
/// A group that touches the primary key holds the whole key change: the
/// drop of the old key, the drops of the columns it loses, the new key
/// (with the `AUTO_INCREMENT` column added for it, which `order_changes`
/// puts in the key's group) and the new index. MySQL applies the clauses of
/// one `ALTER TABLE` together, so the old key never shrinks onto repeated
/// values (1062) and is gone before the new one is added (1068). Elsewhere
/// the order rules stay as they are: `DropPrimaryKey` before `DropColumn`,
/// `AddPrimaryKey` after `AddColumn`.
fn bridge_foreign_key_indexes(
    original: &Table,
    draft: &Table,
    renames: &Renames,
    changes: &mut [(TableChange, Option<u32>)],
    groups: &mut u32,
) -> Vec<u32> {
    let mut bridged = Vec::new();
    let draft_fks = by_id(&draft.foreign_keys, |fk| &fk.id);
    let draft_indexes = by_id(&draft.indexes, |i| &i.id);
    let draft_columns = by_id(&draft.columns, |c| &c.id);
    let dropped: HashSet<&str> = original
        .columns
        .iter()
        .filter(|c| !draft_columns.contains_key(&c.id))
        .map(|c| c.name.as_str())
        .collect();
    // The columns of the old primary key that the draft drops.
    let key_loses: Vec<&str> = original
        .primary_key
        .iter()
        .flat_map(|pk| &pk.columns)
        .filter(|c| dropped.contains(c.as_str()))
        .map(String::as_str)
        .collect();
    let is_key_change = |c: &TableChange| {
        matches!(
            c,
            TableChange::DropPrimaryKey { .. }
                | TableChange::AddPrimaryKey { .. }
                | TableChange::ReplacePrimaryKey { .. }
        )
    };
    for fk in &original.foreign_keys {
        let own_table = fk.ref_table == original.table;
        let Some(kept) = draft_fks.get(&fk.id) else {
            continue;
        };
        // A changed foreign key is dropped first and added last.
        if renames.foreign_key(fk, own_table) != **kept {
            continue;
        }
        let by_key = original
            .primary_key
            .as_ref()
            .filter(|pk| key_backs(pk, &fk.columns));
        let by_index: Vec<&Index> = original
            .indexes
            .iter()
            .filter(|i| index_backs(i, &fk.columns))
            .collect();
        let key_stays = by_key.is_some_and(|pk| {
            let pk = renames.primary_key(pk);
            draft
                .primary_key
                .as_ref()
                .is_some_and(|d| d.columns == pk.columns)
        });
        let index_stays = by_index.iter().any(|i| {
            draft_indexes.get(&i.id).is_some_and(|d| {
                Index {
                    name: d.name.clone(),
                    ..renames.index(i)
                } == **d
            })
        });
        if key_stays || index_stays {
            continue;
        }
        let mut members: Vec<usize> = (0..changes.len())
            .filter(|&i| match &changes[i].0 {
                TableChange::DropIndex { index } => by_index.iter().any(|b| b.id == index.id),
                TableChange::DropPrimaryKey { .. } | TableChange::ReplacePrimaryKey { .. } => {
                    by_key.is_some()
                }
                _ => false,
            })
            .collect();
        let backing = (0..changes.len()).find(|&i| match &changes[i].0 {
            TableChange::AddIndex { index } => index_backs(index, &kept.columns),
            TableChange::AddPrimaryKey { key } | TableChange::ReplacePrimaryKey { to: key, .. } => {
                key_backs(key, &kept.columns)
            }
            _ => false,
        });
        let Some(backing) = backing else { continue };
        if !members.contains(&backing) {
            members.push(backing);
        }
        if members.iter().any(|&i| is_key_change(&changes[i].0)) {
            let whole_key_change = |c: &TableChange| match c {
                TableChange::DropColumn { column } => key_loses.contains(&column.name.as_str()),
                c => is_key_change(c),
            };
            let rest: Vec<usize> = changes
                .iter()
                .enumerate()
                .filter(|(i, (c, _))| whole_key_change(c) && !members.contains(i))
                .map(|(i, _)| i)
                .collect();
            members.extend(rest);
            members.sort_unstable();
        }
        if members.len() < 2 {
            continue;
        }
        let group = members
            .iter()
            .find_map(|&i| changes[i].1)
            .unwrap_or_else(|| {
                *groups += 1;
                *groups
            });
        let joined: Vec<u32> = members.iter().filter_map(|&i| changes[i].1).collect();
        for (_, g) in changes.iter_mut() {
            if g.is_some_and(|g| joined.contains(&g)) {
                *g = Some(group);
            }
        }
        for i in members {
            changes[i].1 = Some(group);
            bridged.push(i);
        }
    }
    let mut groups: Vec<u32> = bridged.iter().filter_map(|&i| changes[i].1).collect();
    groups.sort_unstable();
    groups.dedup();
    groups
}

/// The changes of the table that cannot run before a foreign key backing
/// group (Task-6 re-review N3), which is placed at its last member: MySQL
/// would refuse them part-way. They join the group, one `ALTER TABLE`:
///
/// - when the group touches the primary key, an `AlterColumn` of a column
///   of the old or the new key (not an `AUTO_INCREMENT` toggle, which
///   `order_changes` places around the key, unless it turns it off and makes
///   the column nullable); a rename of such a column runs before the group,
///   as InnoDB refuses to rename a foreign key's column in the statement
///   that drops its index (1553);
/// - an `AddColumn` or `RenameColumn` into a name a member frees (a dropped
///   column, the old name of a renamed one), a `RenameIndex` or `AddIndex`
///   into a name a member frees (a dropped or renamed index);
/// - the `AddColumn` of an `AUTO_INCREMENT` column a member key starts with,
///   which `order_changes` would put in the group later, after the
///   positions around the group are set;
/// - an `AlterColumn` of a column a member renames, and an `AddIndex` on a
///   column a member adds or renames to.
///
/// An `AlterColumn` that also moves the column leaves the move where it was
/// ([`join_group`]). Positions outside the group that name a column the
/// group adds or renames to are rewritten so the final order holds.
///
/// A column may so have several members in the group (a rename through a
/// temporary name, a rename and a definition change): they describe one
/// statement, and the renderer writes one clause per column.
fn pull_into_group(
    original: &Table,
    draft: &Table,
    changes: &mut Vec<(TableChange, Option<u32>)>,
    group: u32,
) {
    let lower = |s: &str| s.to_lowercase();
    loop {
        let members: Vec<usize> = (0..changes.len())
            .filter(|&i| changes[i].1 == Some(group))
            .collect();
        let member = |f: &dyn Fn(&TableChange) -> bool| members.iter().any(|&i| f(&changes[i].0));
        let touches_key = member(&|c| {
            matches!(
                c,
                TableChange::DropPrimaryKey { .. }
                    | TableChange::AddPrimaryKey { .. }
                    | TableChange::ReplacePrimaryKey { .. }
            )
        });
        let mut freed_columns = Vec::new();
        let mut freed_indexes = Vec::new();
        let mut new_columns = Vec::new();
        let mut renamed_ids = Vec::new();
        // The first column of each key a member adds.
        let mut keyed_first = Vec::new();
        for &i in &members {
            match &changes[i].0 {
                TableChange::AddPrimaryKey { key }
                | TableChange::ReplacePrimaryKey { to: key, .. } => {
                    keyed_first.extend(key.columns.first().map(|c| lower(c)));
                }
                TableChange::AddIndex { index } => {
                    keyed_first.extend(
                        index
                            .parts
                            .first()
                            .and_then(|p| p.column.as_deref())
                            .map(lower),
                    );
                }
                TableChange::DropColumn { column } => freed_columns.push(lower(&column.name)),
                TableChange::RenameColumn { from, column } => {
                    freed_columns.push(lower(from));
                    new_columns.push(lower(&column.name));
                    renamed_ids.push(column.id.clone());
                }
                TableChange::AddColumn { column, .. } => new_columns.push(lower(&column.name)),
                TableChange::DropIndex { index } => freed_indexes.push(lower(&index.name)),
                TableChange::RenameIndex { from, .. } => freed_indexes.push(lower(from)),
                _ => {}
            }
        }
        let key_ids: Vec<&ElementId> = if touches_key {
            let of = |t: &'_ Table, names: &[String]| -> Vec<ElementId> {
                t.columns
                    .iter()
                    .filter(|c| names.iter().any(|n| n.eq_ignore_ascii_case(&c.name)))
                    .map(|c| c.id.clone())
                    .collect()
            };
            let old = original
                .primary_key
                .iter()
                .flat_map(|pk| of(original, &pk.columns));
            let new = draft
                .primary_key
                .iter()
                .flat_map(|pk| of(draft, &pk.columns));
            let ids: Vec<ElementId> = old.chain(new).collect();
            original
                .columns
                .iter()
                .chain(&draft.columns)
                .map(|c| &c.id)
                .filter(|id| ids.contains(id))
                .collect()
        } else {
            Vec::new()
        };
        let conflicts = |c: &TableChange| match c {
            TableChange::AlterColumn { from, to, .. } => {
                let changed = from != to;
                // Placed around the key by `order_changes`, unless it makes
                // the column nullable too (1171 before the key change).
                let placed = from.auto_increment != to.auto_increment && !makes_nullable(from, to);
                changed && !placed && (key_ids.contains(&&to.id) || renamed_ids.contains(&to.id))
            }
            // A rename of a key column runs before the group, by itself:
            // InnoDB refuses to rename a foreign key's column in the
            // statement that drops its index (1553).
            TableChange::RenameColumn { column, .. } => {
                freed_columns.contains(&lower(&column.name))
            }
            // A new AUTO_INCREMENT column joins the key that keys it
            // (`order_changes`), so it does now, before positions are set.
            TableChange::AddColumn { column, .. } => {
                let name = lower(&column.name);
                freed_columns.contains(&name)
                    || column.auto_increment && keyed_first.contains(&name)
            }
            TableChange::RenameIndex { index, .. } => freed_indexes.contains(&lower(&index.name)),
            TableChange::AddIndex { index } => {
                freed_indexes.contains(&lower(&index.name))
                    || index
                        .parts
                        .iter()
                        .filter_map(|p| p.column.as_deref())
                        .any(|c| new_columns.contains(&lower(c)))
            }
            _ => false,
        };
        let Some(at) =
            (0..changes.len()).find(|&i| changes[i].1.is_none() && conflicts(&changes[i].0))
        else {
            break;
        };
        join_group(changes, at, group);
    }
    reposition_around_group(changes, group);
}

/// Positions outside `group` that name a column the group adds take that
/// column's own position; those that name a column the group renames to name
/// its old name, which it still has then, as does a move of that column.
fn reposition_around_group(changes: &mut [(TableChange, Option<u32>)], group: u32) {
    let mut added: Vec<(String, ColumnPosition)> = Vec::new();
    let mut renamed: Vec<(String, String)> = Vec::new();
    let mut renamed_ids: Vec<(ElementId, String)> = Vec::new();
    for (change, g) in changes.iter() {
        if *g != Some(group) {
            continue;
        }
        match change {
            TableChange::AddColumn { column, position } => {
                added.push((column.name.clone(), position.clone()));
            }
            TableChange::RenameColumn { from, column } => {
                renamed.push((column.name.clone(), from.clone()));
                renamed_ids.push((column.id.clone(), from.clone()));
            }
            _ => {}
        }
    }
    for (change, g) in changes.iter_mut() {
        if let (TableChange::AlterColumn { from, to, .. }, None) = (change, *g)
            && let Some((_, old)) = renamed_ids.iter().find(|(id, _)| *id == to.id)
        {
            from.name = old.clone();
            to.name = old.clone();
        }
    }
    for _ in 0..=added.len() {
        let mut moved = false;
        for (change, g) in changes.iter_mut() {
            if *g == Some(group) {
                continue;
            }
            let position = match change {
                TableChange::AddColumn { position, .. } => position,
                TableChange::AlterColumn {
                    position: Some(position),
                    ..
                } => position,
                _ => continue,
            };
            let ColumnPosition::After { column } = position else {
                continue;
            };
            if let Some((_, own)) = added.iter().find(|(name, _)| name == column) {
                *position = own.clone();
                moved = true;
            } else if let Some((_, old)) = renamed.iter().find(|(name, _)| name == column) {
                *column = old.clone();
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
}

/// One `AlterColumn` per kept column that changed or must move, in draft
/// order (they run in this order).
///
/// Moves are computed on the kept columns only (drops run before, adds
/// after), each against the order the earlier moves leave: walking the
/// draft, a column whose predecessor at that point is not its draft
/// predecessor is moved right after it (`First` when it has none). Replaying
/// the moves therefore gives the draft order.
fn alter_columns(
    original: &Table,
    draft: &Table,
    draft_columns: &HashMap<&ElementId, &Column>,
) -> Vec<TableChange> {
    let original_columns = by_id(&original.columns, |c| &c.id);
    let mut current: Vec<&ElementId> = original
        .columns
        .iter()
        .filter(|c| draft_columns.contains_key(&c.id))
        .map(|c| &c.id)
        .collect();
    let target: Vec<&Column> = draft
        .columns
        .iter()
        .filter(|c| original_columns.contains_key(&c.id))
        .collect();
    let mut changes = Vec::new();
    for (i, to) in target.iter().enumerate() {
        let want = i.checked_sub(1).map(|p| &target[p].id);
        let at = current
            .iter()
            .position(|id| *id == &to.id)
            .expect("every kept column is in the current order");
        let now = at.checked_sub(1).map(|p| current[p]);
        let position = (now != want).then(|| {
            // The first `i` places already hold the first `i` draft columns.
            let id = current.remove(at);
            current.insert(i, id);
            match i.checked_sub(1) {
                None => ColumnPosition::First,
                Some(p) => ColumnPosition::After {
                    column: target[p].name.clone(),
                },
            }
        });
        // Renames run first, so the column already has its new name.
        let from = Column {
            name: to.name.clone(),
            ..original_columns[&to.id].clone()
        };
        if from != **to || position.is_some() {
            changes.push(TableChange::AlterColumn {
                from,
                to: (*to).clone(),
                position,
            });
        }
    }
    changes
}

/// Whether `a` and `b` have the same charset and collation of their own.
pub(crate) fn same_collation(a: &Column, b: &Column) -> bool {
    a.charset == b.charset && a.collation == b.collation
}

/// Under a conversion, the charset or collation an `AlterColumn` gives a
/// column is set by an `AlterColumn` of its own, returned to run after the
/// `ConvertCharset` (which would reset it, M1). The rest of the change stays
/// in `altered` and runs before the conversion, as it does without one: a
/// later `MODIFY` of the whole definition would narrow again a TEXT type
/// that `CONVERT TO` widened, and the moves count on the order of `altered`.
fn split_recollations(altered: &mut Vec<TableChange>) -> Vec<TableChange> {
    let mut after = Vec::new();
    for change in altered.iter_mut() {
        let TableChange::AlterColumn { from, to, .. } = change else {
            continue;
        };
        if same_collation(from, to) {
            continue;
        }
        let kept = Column {
            charset: from.charset.clone(),
            collation: from.collation.clone(),
            ..to.clone()
        };
        // After the conversion the column follows the table's new default.
        let converted = Column {
            charset: None,
            collation: None,
            ..kept.clone()
        };
        let to = std::mem::replace(to, kept);
        if converted != to {
            after.push(TableChange::AlterColumn {
                from: converted,
                to,
                position: None,
            });
        }
    }
    altered.retain(
        |c| !matches!(c, TableChange::AlterColumn { from, to, position: None } if from == to),
    );
    after
}

/// One `SetOption` per changed option the draft sets. `auto_increment` only
/// when the draft value differs; the partition clause is read-only.
fn set_options(original: &Table, draft: &Table) -> Vec<TableChange> {
    let (o, d) = (&original.options, &draft.options);
    let mut options = Vec::new();
    if let Some(engine) = d.engine.as_ref().filter(|_| d.engine != o.engine) {
        options.push(TableOption::Engine {
            engine: engine.clone(),
        });
    }
    let charset_changed = (&d.charset, &d.collation) != (&o.charset, &o.collation);
    if let Some(charset) = d.charset.as_ref().filter(|_| charset_changed) {
        options.push(TableOption::DefaultCharset {
            charset: charset.clone(),
            collation: d.collation.clone(),
        });
    }
    if d.comment != o.comment {
        options.push(TableOption::Comment {
            comment: d.comment.clone(),
        });
    }
    if let Some(value) = d
        .auto_increment
        .filter(|_| d.auto_increment != o.auto_increment)
    {
        options.push(TableOption::AutoIncrement { value });
    }
    if let Some(tablespace) = d
        .tablespace
        .as_ref()
        .filter(|_| d.tablespace != o.tablespace)
    {
        options.push(TableOption::Tablespace {
            tablespace: tablespace.clone(),
        });
    }
    options
        .into_iter()
        .map(|option| TableChange::SetOption { option })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::*;
    use nc_core::ddl::CharsetChoice;
    use nc_core::model::*;

    fn changes(original: Option<&Table>, draft: &Table) -> Vec<SchemaChange> {
        diff_table(original, draft, None).changes
    }

    #[test]
    fn rename_is_rename_not_drop_add() {
        let (orig, mut draft) = orders();
        draft.columns[1].name = "customer".into();
        let diff = diff_table(Some(&orig), &draft, None);
        assert_eq!(kinds(&diff.changes), ["RenameColumn"]);
        let TableChange::RenameColumn { from, column } = table_changes(&diff.changes)[0] else {
            unreachable!()
        };
        assert_eq!(from, "customer_id");
        assert_eq!(column, &draft.columns[1]);
        match &diff.changes[0] {
            SchemaChange::AlterTable {
                table, has_rows, ..
            } => {
                assert_eq!(table, &orig.table);
                assert_eq!(*has_rows, Some(true));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn diff_carries_the_original_table() {
        let (orig, mut draft) = orders();
        assert_eq!(diff_table(Some(&orig), &draft, None), SchemaDiff::default());
        draft.columns[2].comment = Some("x".into());
        assert_eq!(
            diff_table(Some(&orig), &draft, None).tables,
            std::slice::from_ref(&orig)
        );
        assert_eq!(diff_table(None, &draft, None).tables, vec![]);
    }

    #[test]
    fn rename_keeps_index_fk_and_pk_unchanged() {
        let (orig, mut draft) = orders_with_keys();
        // The designer renames the column everywhere it is used.
        draft.columns[1].name = "customer".into();
        draft.indexes[0].parts[0].column = Some("customer".into());
        draft.foreign_keys[0].columns = vec!["customer".into()];
        assert_eq!(kinds(&changes(Some(&orig), &draft)), ["RenameColumn"]);

        draft.columns[0].name = "order_id".into();
        draft.primary_key.as_mut().unwrap().columns = vec!["order_id".into()];
        assert_eq!(
            kinds(&changes(Some(&orig), &draft)),
            ["RenameColumn", "RenameColumn"]
        );
    }

    #[test]
    fn rename_of_a_referenced_column_maps_a_self_referencing_fk() {
        let (mut orig, _) = orders();
        let mut parent = foreign_key("fk_parent", "note", "orders");
        parent.ref_columns = vec!["id".into()];
        orig.foreign_keys.push(parent);
        let mut draft = orig.clone();
        draft.columns[0].name = "order_id".into();
        draft.primary_key.as_mut().unwrap().columns = vec!["order_id".into()];
        draft.foreign_keys[0].ref_columns = vec!["order_id".into()];
        assert_eq!(kinds(&changes(Some(&orig), &draft)), ["RenameColumn"]);
    }

    #[test]
    fn rename_and_retype_is_rename_then_alter() {
        let (orig, mut draft) = orders();
        draft.columns[2].name = "remark".into();
        draft.columns[2].data_type = "varchar(40)".into();
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["RenameColumn", "AlterColumn"]);
        let tc = table_changes(&diff);
        // The rename keeps the old definition (MySQL 5.7 `CHANGE COLUMN`).
        let TableChange::RenameColumn { from, column } = tc[0] else {
            unreachable!()
        };
        assert_eq!(from, "note");
        assert_eq!(column.name, "remark");
        assert_eq!(column.data_type, "varchar(20)");
        // The alter runs after it, so both sides carry the new name.
        let TableChange::AlterColumn { from, to, position } = tc[1] else {
            unreachable!()
        };
        assert_eq!(from.name, "remark");
        assert_eq!(from.data_type, "varchar(20)");
        assert_eq!(to, &draft.columns[2]);
        assert_eq!(*position, None);
    }

    #[test]
    fn drop_and_add_with_same_name_are_two_changes() {
        let (orig, mut draft) = orders();
        draft.columns.remove(2);
        draft.columns.push(column("note", "varchar(20)"));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["DropColumn", "AddColumn"]);
        let tc = table_changes(&diff);
        assert_eq!(
            tc[0],
            &TableChange::DropColumn {
                column: orig.columns[2].clone()
            }
        );
        assert_eq!(
            tc[1],
            &TableChange::AddColumn {
                column: draft.columns[2].clone(),
                position: ColumnPosition::Last,
            }
        );
    }

    #[test]
    fn added_columns_are_placed_in_draft_order() {
        let (orig, mut draft) = orders();
        draft.columns.insert(0, column("a", "int"));
        draft.columns.insert(2, column("b", "int"));
        draft.columns.insert(3, column("c", "int"));
        draft.columns.push(column("z", "int"));
        let diff = changes(Some(&orig), &draft);
        let positions: Vec<_> = table_changes(&diff)
            .into_iter()
            .map(|c| match c {
                TableChange::AddColumn { column, position } => (column.name.as_str(), position),
                other => panic!("{other:?}"),
            })
            .collect();
        let after = |c: &str| ColumnPosition::After { column: c.into() };
        assert_eq!(
            positions,
            [
                ("a", &ColumnPosition::First),
                ("b", &after("id")),
                ("c", &after("b")),
                ("z", &ColumnPosition::Last),
            ]
        );
    }

    #[test]
    fn changed_column_is_one_alter() {
        let (orig, mut draft) = orders();
        draft.columns[2].nullable = false;
        draft.columns[2].comment = Some("why".into());
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            table_changes(&diff),
            [&TableChange::AlterColumn {
                from: orig.columns[2].clone(),
                to: draft.columns[2].clone(),
                position: None,
            }]
        );
    }

    #[test]
    fn changed_index_is_drop_then_add() {
        let (orig, mut draft) = orders_with_keys();
        draft.indexes[0].unique = true;
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["DropIndex", "AddIndex"]);
        let tc = table_changes(&diff);
        assert_eq!(
            tc[0],
            &TableChange::DropIndex {
                index: orig.indexes[0].clone()
            }
        );
        assert_eq!(
            tc[1],
            &TableChange::AddIndex {
                index: draft.indexes[0].clone()
            }
        );

        // Renamed and changed: drop the old, add the new.
        draft.indexes[0].name = "ux_customer".into();
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["DropIndex", "AddIndex"]);
        let TableChange::AddIndex { index } = table_changes(&diff)[1] else {
            unreachable!()
        };
        assert_eq!(index.name, "ux_customer");

        // Renamed only: a rename.
        let (orig, mut draft) = orders_with_keys();
        draft.indexes[0].name = "ix_buyer".into();
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            table_changes(&diff),
            [&TableChange::RenameIndex {
                from: "ix_customer".into(),
                index: draft.indexes[0].clone(),
            }]
        );
    }

    #[test]
    fn dropped_and_added_index_fk_and_check() {
        let (orig, mut draft) = orders_with_keys();
        draft.indexes.clear();
        draft.foreign_keys.clear();
        draft.indexes.push(index("ix_note", "note"));
        draft
            .foreign_keys
            .push(foreign_key("fk_note", "note", "notes"));
        draft.checks.push(check("ck_id", "id > 0"));
        assert_eq!(
            kinds(&changes(Some(&orig), &draft)),
            [
                "DropForeignKey",
                "DropIndex",
                "AddIndex",
                "AddCheck",
                "AddForeignKey"
            ]
        );
        let mut later = draft.clone();
        later.checks.clear();
        assert_eq!(kinds(&changes(Some(&draft), &later)), ["DropCheck"]);
    }

    #[test]
    fn changed_fk_and_check_are_drop_then_add() {
        let (mut orig, _) = orders_with_keys();
        orig.checks.push(check("ck_id", "id > 0"));
        let mut draft = orig.clone();
        draft.foreign_keys[0].on_delete = FkAction::SetNull;
        draft.checks[0].expression = "id >= 0".into();
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            kinds(&diff),
            ["DropForeignKey", "DropCheck", "AddCheck", "AddForeignKey"]
        );
        let tc = table_changes(&diff);
        assert_eq!(
            tc[0],
            &TableChange::DropForeignKey {
                fk: orig.foreign_keys[0].clone()
            }
        );
        assert_eq!(
            tc[3],
            &TableChange::AddForeignKey {
                fk: draft.foreign_keys[0].clone()
            }
        );

        // A foreign key or check cannot be renamed in place: drop + add.
        let mut renamed = orig.clone();
        renamed.foreign_keys[0].name = "fk_buyer".into();
        renamed.checks[0].name = "ck_positive".into();
        assert_eq!(
            kinds(&changes(Some(&orig), &renamed)),
            ["DropForeignKey", "DropCheck", "AddCheck", "AddForeignKey"]
        );
    }

    #[test]
    fn check_expression_is_compared_as_written() {
        // A check is opaque SQL: renaming a column it names changes nothing in
        // the check (the server rewrites or refuses it; validation decides).
        let (mut orig, _) = orders();
        orig.checks.push(check("ck_note", "note <> ''"));
        let mut draft = orig.clone();
        draft.columns[2].name = "remark".into();
        assert_eq!(kinds(&changes(Some(&orig), &draft)), ["RenameColumn"]);
    }

    #[test]
    fn pk_change_is_replace() {
        let (orig, mut draft) = orders();
        draft.primary_key.as_mut().unwrap().columns = vec!["id".into(), "customer_id".into()];
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            table_changes(&diff),
            [&TableChange::ReplacePrimaryKey {
                from: orig.primary_key.clone().unwrap(),
                to: draft.primary_key.clone().unwrap(),
            }]
        );

        // A new id with the same key is no change.
        let mut same = orig.clone();
        same.primary_key = Some(primary_key(&["id"]));
        assert!(diff_table(Some(&orig), &same, None).is_empty());

        let mut none = orig.clone();
        none.primary_key = None;
        assert_eq!(kinds(&changes(Some(&orig), &none)), ["DropPrimaryKey"]);
        assert_eq!(kinds(&changes(Some(&none), &orig)), ["AddPrimaryKey"]);
    }

    #[test]
    fn replaced_pk_names_its_columns_as_they_are_when_it_runs() {
        // ReplacePrimaryKey runs after the renames: its `from` uses new names.
        let (orig, mut draft) = orders();
        draft.columns[0].name = "order_id".into();
        draft.primary_key.as_mut().unwrap().columns = vec!["order_id".into(), "customer_id".into()];
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["RenameColumn", "ReplacePrimaryKey"]);
        let TableChange::ReplacePrimaryKey { from, .. } = table_changes(&diff)[1] else {
            unreachable!()
        };
        assert_eq!(from.columns, ["order_id"]);
        assert_eq!(from.id, orig.primary_key.as_ref().unwrap().id);
    }

    #[test]
    fn reorder_sets_position_after_and_first() {
        let (orig, mut draft) = orders();
        // Move note before customer_id.
        draft.columns.swap(1, 2);
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            table_changes(&diff),
            [&TableChange::AlterColumn {
                from: orig.columns[2].clone(),
                to: orig.columns[2].clone(),
                position: Some(ColumnPosition::After {
                    column: "id".into()
                }),
            }]
        );

        // Move note first.
        let (orig, mut draft) = orders();
        let note = draft.columns.remove(2);
        draft.columns.insert(0, note);
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            table_changes(&diff),
            [&TableChange::AlterColumn {
                from: orig.columns[2].clone(),
                to: orig.columns[2].clone(),
                position: Some(ColumnPosition::First),
            }]
        );
    }

    #[test]
    fn reorder_positions_reproduce_the_draft_order() {
        // [x, a, b, c] -> [b, c, x, a]: each move is computed against the
        // order the earlier moves leave, so replaying them gives the draft.
        let mut orig = orders().0;
        orig.columns = ["x", "a", "b", "c"]
            .iter()
            .map(|n| column(n, "int"))
            .collect();
        orig.primary_key = None;
        orig.indexes.clear();
        orig.foreign_keys.clear();
        let mut draft = orig.clone();
        draft.columns = [2, 3, 0, 1]
            .iter()
            .map(|&i| orig.columns[i].clone())
            .collect();
        let diff = changes(Some(&orig), &draft);
        let mut order: Vec<String> = orig.columns.iter().map(|c| c.name.clone()).collect();
        for change in table_changes(&diff) {
            let TableChange::AlterColumn {
                to,
                position: Some(position),
                ..
            } = change
            else {
                panic!("{change:?}")
            };
            order.retain(|n| n != &to.name);
            let at = match position {
                ColumnPosition::First => 0,
                ColumnPosition::After { column } => {
                    order.iter().position(|n| n == column).unwrap() + 1
                }
                ColumnPosition::Last => order.len(),
            };
            order.insert(at, to.name.clone());
        }
        assert_eq!(order, ["b", "c", "x", "a"]);
        assert_eq!(kinds(&diff), ["AlterColumn", "AlterColumn"]);
    }

    #[test]
    fn reorder_ignores_dropped_and_added_columns() {
        // Dropping customer_id and adding a column after id moves nothing.
        let (orig, mut draft) = orders();
        draft.columns.remove(1);
        draft.columns.insert(1, column("total", "int"));
        assert_eq!(
            kinds(&changes(Some(&orig), &draft)),
            ["DropColumn", "AddColumn"]
        );
    }

    #[test]
    fn new_table_creates_then_indexes_then_fks() {
        let (_, draft) = orders_with_keys();
        let diff = changes(None, &draft);
        assert_eq!(kinds(&diff), ["CreateTable", "AddIndex", "AddForeignKey"]);
        let SchemaChange::CreateTable { table } = &diff[0] else {
            unreachable!()
        };
        assert!(table.foreign_keys.is_empty());
        assert!(table.indexes.is_empty());
        assert_eq!(table.columns, draft.columns);
        assert_eq!(table.primary_key, draft.primary_key);
        assert_eq!(table.has_rows, Some(false));
        for change in &diff[1..] {
            let SchemaChange::AlterTable {
                table, has_rows, ..
            } = change
            else {
                unreachable!()
            };
            assert_eq!(table, &draft.table);
            assert_eq!(*has_rows, Some(false));
        }
        assert_eq!(
            table_changes(&diff),
            [
                &TableChange::AddIndex {
                    index: draft.indexes[0].clone()
                },
                &TableChange::AddForeignKey {
                    fk: draft.foreign_keys[0].clone()
                },
            ]
        );
    }

    #[test]
    fn new_table_keeps_its_checks() {
        let (_, mut draft) = orders();
        draft.checks.push(check("ck_id", "id > 0"));
        let diff = changes(None, &draft);
        let SchemaChange::CreateTable { table } = &diff[0] else {
            unreachable!()
        };
        assert_eq!(table.checks, draft.checks);
    }

    #[test]
    fn auto_increment_only_when_draft_changed() {
        let (orig, mut draft) = orders();
        assert!(diff_table(Some(&orig), &draft, None).is_empty());
        draft.options.auto_increment = None;
        assert!(diff_table(Some(&orig), &draft, None).is_empty());
        draft.options.auto_increment = Some(500);
        assert_eq!(
            table_changes(&changes(Some(&orig), &draft)),
            [&TableChange::SetOption {
                option: TableOption::AutoIncrement { value: 500 }
            }]
        );
    }

    #[test]
    fn each_changed_option_is_one_set_option() {
        let (orig, mut draft) = orders();
        draft.options.engine = Some("MyISAM".into());
        draft.options.charset = Some("utf8mb4".into());
        draft.options.collation = Some("utf8mb4_bin".into());
        draft.options.comment = Some("orders".into());
        draft.options.tablespace = Some("fast".into());
        draft.options.partition = Some("PARTITION BY HASH(id)".into());
        assert_eq!(
            table_changes(&changes(Some(&orig), &draft)),
            [
                &TableChange::SetOption {
                    option: TableOption::Engine {
                        engine: "MyISAM".into()
                    }
                },
                &TableChange::SetOption {
                    option: TableOption::DefaultCharset {
                        charset: "utf8mb4".into(),
                        collation: Some("utf8mb4_bin".into()),
                    }
                },
                &TableChange::SetOption {
                    option: TableOption::Comment {
                        comment: Some("orders".into())
                    }
                },
                &TableChange::SetOption {
                    option: TableOption::Tablespace {
                        tablespace: "fast".into()
                    }
                },
            ]
        );

        // Clearing a comment is a change; clearing the engine is not
        // expressible and gives none.
        let mut cleared = draft.clone();
        cleared.options.comment = None;
        cleared.options.engine = None;
        cleared.options.tablespace = None;
        cleared.options.charset = None;
        assert_eq!(
            table_changes(&changes(Some(&draft), &cleared)),
            [&TableChange::SetOption {
                option: TableOption::Comment { comment: None }
            }]
        );
    }

    /// (Final review M1) A collation the draft edits is set after the
    /// conversion, so `CONVERT TO` does not reset it; the rest of the column
    /// changes and an edited table default run before it, as they did.
    #[test]
    fn convert_runs_before_the_collation_edits_it_would_reset() {
        let (mut orig, _) = orders();
        let own = |name: &str, collation: &str| {
            let mut c = column(name, "varchar(50)");
            c.charset = Some(collation.split('_').next().unwrap().into());
            c.collation = Some(collation.into());
            c
        };
        orig.columns.push(own("name", "utf8mb4_bin"));
        orig.columns.push(own("code", "ascii_bin"));
        let mut draft = orig.clone();
        // note: no collation of its own -> latin1_bin, and NOT NULL.
        let note = own("note", "latin1_bin");
        draft.columns[2] = Column {
            id: orig.columns[2].id.clone(),
            data_type: "varchar(20)".into(),
            nullable: false,
            ..note
        };
        // name: only its collation; code: only NOT NULL (keeps ascii_bin).
        draft.columns[3].charset = Some("utf8mb4".into());
        draft.columns[3].collation = Some("utf8mb4_unicode_ci".into());
        draft.columns[4].nullable = false;
        draft.options.charset = Some("utf8mb3".into());
        let convert = CharsetChoice {
            charset: "utf8mb4".into(),
            collation: None,
        };
        let diff = diff_table(Some(&orig), &draft, Some(&convert));
        let mut note_null = draft.columns[2].clone();
        note_null.charset = None;
        note_null.collation = None;
        let mut name_converted = draft.columns[3].clone();
        name_converted.charset = None;
        name_converted.collation = None;
        assert_eq!(
            table_changes(&diff.changes),
            [
                &TableChange::AlterColumn {
                    from: orig.columns[2].clone(),
                    to: note_null.clone(),
                    position: None,
                },
                &TableChange::AlterColumn {
                    from: orig.columns[4].clone(),
                    to: draft.columns[4].clone(),
                    position: None,
                },
                &TableChange::SetOption {
                    option: TableOption::DefaultCharset {
                        charset: "utf8mb3".into(),
                        collation: None,
                    }
                },
                &TableChange::ConvertCharset {
                    charset: "utf8mb4".into(),
                    collation: None,
                    affected_columns: vec!["code".into()],
                },
                &TableChange::AlterColumn {
                    from: note_null,
                    to: draft.columns[2].clone(),
                    position: None,
                },
                &TableChange::AlterColumn {
                    from: name_converted,
                    to: draft.columns[3].clone(),
                    position: None,
                },
            ]
        );

        // Without a conversion the column changes stay whole.
        let plain = diff_table(Some(&orig), &draft, None);
        assert_eq!(
            kinds(&plain.changes),
            ["AlterColumn", "AlterColumn", "AlterColumn", "SetOption"]
        );
        // A cleared collation needs nothing after the conversion.
        let mut cleared = orig.clone();
        cleared.columns[3].charset = None;
        cleared.columns[3].collation = None;
        let diff = diff_table(Some(&orig), &cleared, Some(&convert));
        assert_eq!(kinds(&diff.changes), ["ConvertCharset"]);
    }

    #[test]
    fn convert_lists_columns_with_own_collation() {
        let (mut orig, _) = orders();
        let mut name = column("name", "varchar(50)");
        name.collation = Some("utf8mb4_bin".into());
        orig.columns.push(name);
        let mut draft = orig.clone();
        // A column added in the same diff is created after the conversion.
        let mut added = column("code", "varchar(5)");
        added.collation = Some("ascii_bin".into());
        draft.columns.push(added);
        let convert = CharsetChoice {
            charset: "utf8mb4".into(),
            collation: Some("utf8mb4_0900_ai_ci".into()),
        };
        let diff = diff_table(Some(&orig), &draft, Some(&convert));
        assert_eq!(kinds(&diff.changes), ["ConvertCharset", "AddColumn"]);
        assert_eq!(
            table_changes(&diff.changes)[0],
            &TableChange::ConvertCharset {
                charset: "utf8mb4".into(),
                collation: Some("utf8mb4_0900_ai_ci".into()),
                affected_columns: vec!["name".into()],
            }
        );
    }

    #[test]
    fn identical_tables_have_empty_diff() {
        let (mut orig, _) = orders_with_keys();
        orig.checks.push(check("ck_id", "id > 0"));
        let draft = orig.clone();
        assert!(diff_table(Some(&orig), &draft, None).is_empty());
        assert!(diff_table(Some(&orig), &orig, None).is_empty());
    }

    /// Replays the renames of `diff` on `names` (one namespace), failing
    /// when a rename takes a name that is still in use.
    fn replay_renames(mut names: Vec<String>, steps: &[(String, String)]) -> Vec<String> {
        for (from, to) in steps {
            assert!(!names.contains(to), "{from} -> {to}: {to} is taken");
            let at = names.iter().position(|n| n == from).expect("source exists");
            names[at] = to.clone();
        }
        names
    }

    fn column_renames(diff: &[SchemaChange]) -> Vec<(String, String)> {
        table_changes(diff)
            .into_iter()
            .filter_map(|c| match c {
                TableChange::RenameColumn { from, column } => {
                    Some((from.clone(), column.name.clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn names(columns: &[Column]) -> Vec<String> {
        columns.iter().map(|c| c.name.clone()).collect()
    }

    fn pair(from: &str, to: &str) -> (String, String) {
        (from.into(), to.into())
    }

    /// Task-2-review I1.
    #[test]
    fn rename_chain_runs_in_dependency_order() {
        let (orig, mut draft) = orders();
        draft.columns[1].name = "note".into();
        draft.columns[2].name = "remark".into();
        let diff = changes(Some(&orig), &draft);
        let steps = column_renames(&diff);
        assert_eq!(steps, [pair("note", "remark"), pair("customer_id", "note")]);
        assert_eq!(
            replay_renames(names(&orig.columns), &steps),
            names(&draft.columns)
        );
        // Each rename keeps the old definition under its new name.
        let TableChange::RenameColumn { column, .. } = table_changes(&diff)[1] else {
            unreachable!()
        };
        assert_eq!(column, &draft.columns[1]);
    }

    /// Task-2-review I1.
    #[test]
    fn rename_swap_goes_through_a_temp_name() {
        let (orig, mut draft) = orders();
        draft.columns[1].name = "note".into();
        draft.columns[2].name = "customer_id".into();
        let diff = changes(Some(&orig), &draft);
        let steps = column_renames(&diff);
        assert_eq!(
            steps,
            [
                pair("customer_id", "__nc_tmp_1"),
                pair("note", "customer_id"),
                pair("__nc_tmp_1", "note"),
            ]
        );
        assert_eq!(
            replay_renames(names(&orig.columns), &steps),
            names(&draft.columns)
        );
        let tc = table_changes(&diff);
        let TableChange::RenameColumn { column, .. } = tc[2] else {
            unreachable!()
        };
        assert_eq!(column, &draft.columns[1]);
        // Deterministic.
        assert_eq!(diff, changes(Some(&orig), &draft));
    }

    /// Task-2-review I1.
    #[test]
    fn rename_three_cycle_goes_through_one_temp_name() {
        let (mut orig, _) = orders();
        orig.primary_key = None;
        let mut draft = orig.clone();
        draft.columns[0].name = "customer_id".into();
        draft.columns[1].name = "note".into();
        draft.columns[2].name = "id".into();
        let steps = column_renames(&changes(Some(&orig), &draft));
        assert_eq!(
            steps,
            [
                pair("id", "__nc_tmp_1"),
                pair("note", "id"),
                pair("customer_id", "note"),
                pair("__nc_tmp_1", "customer_id"),
            ]
        );
        assert_eq!(
            replay_renames(names(&orig.columns), &steps),
            names(&draft.columns)
        );
    }

    /// Task-2-review I1: the temp name collides with no current or draft name.
    #[test]
    fn rename_temp_name_avoids_existing_names() {
        let (mut orig, _) = orders();
        orig.columns.push(column("__nc_tmp_1", "int"));
        let mut draft = orig.clone();
        draft.columns[1].name = "note".into();
        draft.columns[2].name = "customer_id".into();
        draft.columns[0].name = "__nc_tmp_2".into();
        draft.primary_key.as_mut().unwrap().columns = vec!["__nc_tmp_2".into()];
        let steps = column_renames(&changes(Some(&orig), &draft));
        assert_eq!(
            steps,
            [
                pair("id", "__nc_tmp_2"),
                pair("customer_id", "__nc_tmp_3"),
                pair("note", "customer_id"),
                pair("__nc_tmp_3", "note"),
            ]
        );
        assert_eq!(
            replay_renames(names(&orig.columns), &steps),
            names(&draft.columns)
        );
    }

    /// Task-2-review I1.
    #[test]
    fn index_swap_goes_through_a_temp_name() {
        let (mut orig, _) = orders();
        orig.indexes = vec![index("ix_a", "customer_id"), index("ix_b", "note")];
        let mut draft = orig.clone();
        draft.indexes[0].name = "ix_b".into();
        draft.indexes[1].name = "ix_a".into();
        let diff = changes(Some(&orig), &draft);
        let tc = table_changes(&diff);
        let steps: Vec<_> = tc
            .iter()
            .map(|c| match c {
                TableChange::RenameIndex { from, index } => (from.clone(), index.name.clone()),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            steps,
            [
                pair("ix_a", "__nc_tmp_1"),
                pair("ix_b", "ix_a"),
                pair("__nc_tmp_1", "ix_b"),
            ]
        );
        let original_names = vec!["ix_a".to_string(), "ix_b".to_string()];
        assert_eq!(replay_renames(original_names, &steps), ["ix_b", "ix_a"]);
        assert_eq!(
            tc[2],
            &TableChange::RenameIndex {
                from: "__nc_tmp_1".into(),
                index: draft.indexes[0].clone(),
            }
        );
    }

    /// Task-2-review I2: the key goes before its column, the new key comes
    /// after the column it needs, never a `ReplacePrimaryKey`.
    #[test]
    fn dropping_a_pk_column_with_a_new_pk_drops_then_adds_the_key() {
        let (orig, mut draft) = orders();
        draft.columns.remove(0);
        draft.columns.push(column("uuid", "char(36)"));
        draft.primary_key = Some(primary_key(&["uuid"]));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            kinds(&diff),
            ["DropPrimaryKey", "DropColumn", "AddColumn", "AddPrimaryKey"]
        );
        let tc = table_changes(&diff);
        assert_eq!(
            tc[0],
            &TableChange::DropPrimaryKey {
                key: orig.primary_key.clone().unwrap()
            }
        );
        assert_eq!(
            tc[3],
            &TableChange::AddPrimaryKey {
                key: draft.primary_key.clone().unwrap()
            }
        );
    }

    /// Task-2-review I2: an AUTO_INCREMENT key column loses it before its key
    /// is dropped (MySQL 1075).
    #[test]
    fn dropping_an_auto_increment_pk_column_turns_it_off_first() {
        let (mut orig, _) = orders();
        orig.columns[0].auto_increment = true;
        let mut draft = orig.clone();
        draft.columns.remove(0);
        draft.primary_key = None;
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            kinds(&diff),
            ["AlterColumn", "DropPrimaryKey", "DropColumn"]
        );
        let mut off = orig.columns[0].clone();
        off.auto_increment = false;
        assert_eq!(
            table_changes(&diff)[0],
            &TableChange::AlterColumn {
                from: orig.columns[0].clone(),
                to: off,
                position: None,
            }
        );

        // Also with a new key, and when the column is not the key's first part.
        let (mut orig, _) = orders();
        orig.columns[1].auto_increment = true;
        orig.primary_key = Some(primary_key(&["id", "customer_id"]));
        let mut draft = orig.clone();
        draft.columns.remove(1);
        draft.primary_key = Some(primary_key(&["id"]));
        assert_eq!(
            kinds(&changes(Some(&orig), &draft)),
            [
                "AlterColumn",
                "DropPrimaryKey",
                "DropColumn",
                "AddPrimaryKey"
            ]
        );
    }

    /// Task-2-review I2.
    #[test]
    fn dropping_one_column_of_a_two_column_pk() {
        let (mut orig, _) = orders();
        orig.primary_key = Some(primary_key(&["id", "customer_id"]));
        let mut draft = orig.clone();
        draft.columns.remove(1);
        draft.primary_key = Some(primary_key(&["id"]));
        assert_eq!(
            kinds(&changes(Some(&orig), &draft)),
            ["DropPrimaryKey", "DropColumn", "AddPrimaryKey"]
        );
    }

    /// Task-2-review I3: an AUTO_INCREMENT column and the key that must exist
    /// with it form one group, next to each other.
    #[test]
    fn new_auto_increment_column_is_grouped_with_its_new_key() {
        let (mut orig, _) = orders();
        orig.columns.remove(0);
        orig.primary_key = None;
        let mut draft = orig.clone();
        let mut id = column("id", "int");
        id.nullable = false;
        id.auto_increment = true;
        draft.columns.insert(0, id);
        draft.columns.insert(1, column("code", "int"));
        draft.primary_key = Some(primary_key(&["id"]));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["AddColumn", "AddColumn", "AddPrimaryKey"]);
        assert_eq!(groups(&diff), [None, Some(1), Some(1)]);
        let tc = table_changes(&diff);
        // `code` was to go after `id`, which now comes later: it takes
        // `id`'s place, and `id` goes in front of it.
        assert_eq!(
            tc[0],
            &TableChange::AddColumn {
                column: draft.columns[1].clone(),
                position: ColumnPosition::First,
            }
        );
        assert_eq!(
            tc[1],
            &TableChange::AddColumn {
                column: draft.columns[0].clone(),
                position: ColumnPosition::First,
            }
        );

        // Keyed by a new secondary index instead.
        let mut by_index = orig.clone();
        let mut seq = column("seq", "int");
        seq.auto_increment = true;
        by_index.columns.push(seq);
        by_index.indexes.push(index("ix_seq", "seq"));
        by_index.checks.push(check("ck_seq", "seq > 0"));
        let diff = changes(Some(&orig), &by_index);
        assert_eq!(kinds(&diff), ["AddColumn", "AddIndex", "AddCheck"]);
        assert_eq!(groups(&diff), [Some(1), Some(1), None]);
    }

    /// Task-2-review I3.
    #[test]
    fn create_table_keeps_the_index_that_keys_an_auto_increment_column() {
        let (_, mut draft) = orders();
        draft.columns[0].auto_increment = true;
        draft.primary_key = Some(primary_key(&["customer_id", "id"]));
        draft.indexes = vec![index("ix_note", "note"), index("ix_id", "id")];
        let diff = changes(None, &draft);
        assert_eq!(kinds(&diff), ["CreateTable", "AddIndex"]);
        let SchemaChange::CreateTable { table } = &diff[0] else {
            unreachable!()
        };
        assert_eq!(table.indexes, [draft.indexes[1].clone()]);
        assert_eq!(
            table_changes(&diff),
            [&TableChange::AddIndex {
                index: draft.indexes[0].clone()
            }]
        );

        // Keyed by the primary key's first part: nothing stays inline.
        draft.primary_key = Some(primary_key(&["id"]));
        let SchemaChange::CreateTable { table } = &changes(None, &draft)[0] else {
            unreachable!()
        };
        assert!(table.indexes.is_empty());
    }

    /// Task-2-review I3: the drop and add of a changed index that keys an
    /// AUTO_INCREMENT column form one group, where the add would run.
    #[test]
    fn changed_index_keying_an_auto_increment_column_is_one_group() {
        let (mut orig, _) = orders();
        orig.primary_key = None;
        orig.columns[0].auto_increment = true;
        orig.indexes = vec![index("ix_id", "id"), index("ix_note", "note")];
        let mut draft = orig.clone();
        draft.indexes[0].unique = true;
        draft.indexes[1].unique = true;
        draft.columns.push(column("total", "int"));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            kinds(&diff),
            [
                "DropIndex",
                "AddColumn",
                "AddIndex",
                "DropIndex",
                "AddIndex"
            ]
        );
        assert_eq!(groups(&diff), [None, None, None, Some(1), Some(1)]);
        let tc = table_changes(&diff);
        assert_eq!(
            tc[3],
            &TableChange::DropIndex {
                index: orig.indexes[0].clone()
            }
        );
        assert_eq!(
            tc[4],
            &TableChange::AddIndex {
                index: draft.indexes[0].clone()
            }
        );
    }

    /// MySQL error 1553: a foreign key the draft keeps is never left without
    /// an index. The drop of its last one runs with the add of the next.
    #[test]
    fn last_index_of_a_kept_foreign_key_is_replaced_in_one_group() {
        // The index that backs it gets another column.
        let (orig, mut draft) = orders_with_keys();
        draft.indexes[0].parts.push(IndexPart {
            column: Some("note".into()),
            expression: None,
            length: None,
            descending: false,
        });
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["DropIndex", "AddIndex"]);
        assert_eq!(groups(&diff), [Some(1), Some(1)]);

        // Dropped, and another one added.
        let (orig, mut draft) = orders_with_keys();
        draft.indexes = vec![index("ix_note", "note"), index("ix_buyer", "customer_id")];
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["AddIndex", "DropIndex", "AddIndex"]);
        assert_eq!(groups(&diff), [None, Some(1), Some(1)]);
        let tc = table_changes(&diff);
        assert!(matches!(tc[2], TableChange::AddIndex { index } if index.name == "ix_buyer"));

        // Backed by the primary key, which is replaced, and a new index.
        let (mut orig, _) = orders_with_keys();
        orig.indexes.clear();
        orig.primary_key = Some(primary_key(&["customer_id", "id"]));
        let mut draft = orig.clone();
        draft.primary_key = Some(primary_key(&["id"]));
        draft.indexes = vec![index("ix_customer", "customer_id")];
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["ReplacePrimaryKey", "AddIndex"]);
        assert_eq!(groups(&diff), [Some(1), Some(1)]);
    }

    #[test]
    fn foreign_key_index_changes_stand_alone_when_it_stays_backed() {
        // Another index backs it all along.
        let (mut orig, _) = orders_with_keys();
        let mut both = index("ix_both", "customer_id");
        both.parts.push(index("x", "note").parts.remove(0));
        orig.indexes.push(both);
        let mut draft = orig.clone();
        draft.indexes[0].unique = true;
        let diff = changes(Some(&orig), &draft);
        assert_eq!(groups(&diff), [None, None]);

        // The new primary key backs it too: one statement already.
        let (mut orig, _) = orders_with_keys();
        orig.indexes.clear();
        orig.primary_key = Some(primary_key(&["customer_id", "id"]));
        let mut draft = orig.clone();
        draft.primary_key = Some(primary_key(&["customer_id", "note"]));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["ReplacePrimaryKey"]);
        assert_eq!(groups(&diff), [None]);

        // A changed foreign key is dropped before and added after.
        let (orig, mut draft) = orders_with_keys();
        draft.foreign_keys[0].on_delete = FkAction::Restrict;
        draft.indexes[0].unique = true;
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            kinds(&diff),
            ["DropForeignKey", "DropIndex", "AddIndex", "AddForeignKey"]
        );
        assert_eq!(groups(&diff), [None; 4]);

        // A prefix or a full-text index backs nothing. The changed index
        // keeps its name, which the drop frees: it joins the group too
        // (N3; standalone it would run first, 1061).
        let (orig, mut draft) = orders_with_keys();
        draft.indexes[0].parts[0].length = Some(4);
        draft.indexes.push(index("ix_customer_2", "customer_id"));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["DropIndex", "AddIndex", "AddIndex"]);
        assert_eq!(groups(&diff), [Some(1), Some(1), Some(1)]);
    }

    /// One change already grouped for an AUTO_INCREMENT column keeps a single
    /// group with the foreign key's.
    #[test]
    fn foreign_key_bridge_joins_an_auto_increment_group() {
        let (mut orig, _) = orders_with_keys();
        orig.primary_key = None;
        orig.columns[1].auto_increment = true;
        orig.columns[1].nullable = false;
        let mut draft = orig.clone();
        draft.indexes[0].unique = true;
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["DropIndex", "AddIndex"]);
        assert_eq!(groups(&diff), [Some(1), Some(1)]);
    }

    /// `orders_with_keys` whose primary key `(customer_id, code)` backs the
    /// foreign key, `code` a column of its own.
    fn keyed_by_customer() -> Table {
        let (mut orig, _) = orders_with_keys();
        orig.indexes.clear();
        let mut code = column("code", "int");
        code.nullable = false;
        orig.columns[1].nullable = false;
        orig.columns.push(code);
        orig.primary_key = Some(primary_key(&["customer_id", "code"]));
        orig
    }

    /// The kinds of the one group of `diff`, which must be contiguous and
    /// hold every change but `outside`.
    fn one_group(diff: &[SchemaChange], outside: &[&str]) -> Vec<&'static str> {
        let g = groups(diff);
        let kinds = kinds(diff);
        let members: Vec<usize> = (0..diff.len()).filter(|&i| g[i].is_some()).collect();
        assert!(!members.is_empty(), "{kinds:?} {g:?}");
        let first = members[0];
        assert!(members.iter().all(|&i| g[i] == g[first]), "{kinds:?} {g:?}");
        assert_eq!(
            members,
            (first..first + members.len()).collect::<Vec<_>>(),
            "{kinds:?}"
        );
        let rest: Vec<&str> = (0..diff.len())
            .filter(|i| !members.contains(i))
            .map(|i| kinds[i])
            .collect();
        assert_eq!(rest, outside, "{kinds:?}");
        members.into_iter().map(|i| kinds[i]).collect()
    }

    /// Task-6 re-review ruling: replacing a foreign key's backing that
    /// touches the primary key is one statement, with the drop of the old
    /// key, the columns it loses, the new key (and its AUTO_INCREMENT
    /// column) and the new index.
    #[test]
    fn a_primary_key_change_that_backs_a_foreign_key_is_one_group() {
        let orig = keyed_by_customer();
        let drop_code = |t: &mut Table| t.columns.retain(|c| c.name != "code");
        // The review's draft: a new key on a column that stays, a new index.
        let mut draft = orig.clone();
        drop_code(&mut draft);
        draft.primary_key = Some(primary_key(&["id"]));
        draft.indexes = vec![index("ix_c", "customer_id")];
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            one_group(&diff, &[]),
            ["DropPrimaryKey", "DropColumn", "AddPrimaryKey", "AddIndex"]
        );

        // A new AUTO_INCREMENT surrogate key.
        let mut draft = orig.clone();
        drop_code(&mut draft);
        let mut sid = column("sid", "int");
        sid.nullable = false;
        sid.auto_increment = true;
        draft.columns.insert(0, sid);
        draft.primary_key = Some(primary_key(&["sid"]));
        draft.indexes = vec![index("ix_c", "customer_id")];
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            one_group(&diff, &[]),
            [
                "DropPrimaryKey",
                "DropColumn",
                "AddColumn",
                "AddPrimaryKey",
                "AddIndex"
            ]
        );

        // N2: the key keeps backing the foreign key, without `code`.
        let mut draft = orig.clone();
        drop_code(&mut draft);
        draft.primary_key = Some(primary_key(&["customer_id"]));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            one_group(&diff, &[]),
            ["DropPrimaryKey", "DropColumn", "AddPrimaryKey"]
        );

        // (a, b) -> (a, id), b dropped.
        let mut draft = orig.clone();
        drop_code(&mut draft);
        draft.primary_key = Some(primary_key(&["customer_id", "id"]));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            one_group(&diff, &[]),
            ["DropPrimaryKey", "DropColumn", "AddPrimaryKey"]
        );

        // The key dropped with its column, a new index.
        let mut draft = orig.clone();
        drop_code(&mut draft);
        draft.primary_key = None;
        draft.indexes = vec![index("ix_c", "customer_id")];
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            one_group(&diff, &[]),
            ["DropPrimaryKey", "DropColumn", "AddIndex"]
        );

        // N1: the old key `(note, code)` backs nothing, `ix_customer` backs the
        // foreign key and is replaced by the new key `(customer_id, id)`.
        let (mut orig, _) = orders_with_keys();
        let mut code = column("code", "int");
        code.nullable = false;
        orig.columns[2].nullable = false;
        orig.columns.push(code);
        orig.primary_key = Some(primary_key(&["note", "code"]));
        let mut draft = orig.clone();
        drop_code(&mut draft);
        draft.indexes.clear();
        draft.primary_key = Some(primary_key(&["customer_id", "id"]));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            one_group(&diff, &[]),
            ["DropIndex", "DropPrimaryKey", "DropColumn", "AddPrimaryKey"]
        );
    }

    /// Without a foreign key to back, Task 2's order stays: the key is
    /// dropped before its column, the new one added after.
    #[test]
    fn a_primary_key_losing_a_column_without_a_foreign_key_keeps_its_order() {
        let mut orig = keyed_by_customer();
        orig.foreign_keys.clear();
        let mut draft = orig.clone();
        draft.columns.retain(|c| c.name != "code");
        draft.primary_key = Some(primary_key(&["id"]));
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            kinds(&diff),
            ["DropPrimaryKey", "DropColumn", "AddPrimaryKey"]
        );
        assert_eq!(groups(&diff), [None, None, None]);
    }

    /// A primary key that backs a foreign key and is dropped without a
    /// replacement goes with the new index.
    #[test]
    fn dropped_primary_key_of_a_foreign_key_goes_with_the_new_index() {
        let (mut orig, _) = orders_with_keys();
        orig.indexes.clear();
        orig.primary_key = Some(primary_key(&["customer_id", "id"]));
        let mut draft = orig.clone();
        draft.primary_key = None;
        draft.indexes = vec![index("ix_c", "customer_id")];
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["DropPrimaryKey", "AddIndex"]);
        assert_eq!(groups(&diff), [Some(1), Some(1)]);
    }

    /// Fix round 4, the deferred Task 2 case: a column the old key holds and
    /// the new one does not, made nullable, runs in the statement of the
    /// `ReplacePrimaryKey` (alone it gives 1171); its move stays in place.
    /// Without a foreign key there is no other group.
    #[test]
    fn a_column_made_nullable_as_it_leaves_the_key_joins_the_key_change() {
        let (mut orig, _) = orders();
        let mut code = column("code", "int");
        code.nullable = false;
        orig.columns.push(code);
        orig.primary_key = Some(primary_key(&["id", "code"]));
        let nullable = |t: &mut Table| {
            for c in t.columns.iter_mut().filter(|c| c.name == "code") {
                c.nullable = true;
            }
        };
        let mut draft = orig.clone();
        draft.primary_key = Some(primary_key(&["id"]));
        nullable(&mut draft);
        let diff = changes(Some(&orig), &draft);
        assert_eq!(kinds(&diff), ["AlterColumn", "ReplacePrimaryKey"]);
        assert_eq!(groups(&diff), [Some(1), Some(1)]);
        assert_eq!(first_refused(&orig, &draft, &diff), None);

        // Also moved first: the move stays among the column changes.
        let c = draft.columns.pop().unwrap();
        draft.columns.insert(0, c);
        let diff = changes(Some(&orig), &draft);
        assert_eq!(
            kinds(&diff),
            ["AlterColumn", "AlterColumn", "ReplacePrimaryKey"]
        );
        assert_eq!(groups(&diff), [None, Some(1), Some(1)]);
        assert_eq!(first_refused(&orig, &draft, &diff), None);

        // An AUTO_INCREMENT column that loses it on the way out.
        let mut ai = orig.clone();
        ai.columns[3].auto_increment = true;
        ai.primary_key = Some(primary_key(&["code", "id"]));
        let mut draft = ai.clone();
        draft.columns[3].auto_increment = false;
        draft.primary_key = Some(primary_key(&["id"]));
        nullable(&mut draft);
        let diff = changes(Some(&ai), &draft);
        assert_eq!(kinds(&diff), ["AlterColumn", "ReplacePrimaryKey"]);
        assert_eq!(groups(&diff), [Some(1), Some(1)]);
        assert_eq!(first_refused(&ai, &draft, &diff), None);

        // Kept in the new key: the draft is wrong, nothing is grouped.
        let mut draft = orig.clone();
        draft.primary_key = Some(primary_key(&["code"]));
        nullable(&mut draft);
        let diff = changes(Some(&orig), &draft);
        assert_eq!(groups(&diff), [None, None]);
        assert!(first_refused(&orig, &draft, &diff).is_some_and(|f| f.contains("1171")));
    }

    /// What MySQL checks, on names and nullability only: runs `diff` from
    /// `original` statement by statement and returns the first statement it
    /// would refuse, then checks the final column order.
    ///
    /// A group is one statement (Task-6 fix round 4). Its members are
    /// followed in order for the names, as the renderer folds them into one
    /// clause per column and index, each naming it as it was before the
    /// statement: so a column or index the statement adds cannot be changed
    /// in it (1054, 1176), and one it drops is gone for the rest of it. Positions
    /// and key columns name columns as the statement leaves them. The
    /// constraints are checked on the statement's result only: a second
    /// primary key (1068), a nullable primary key column (1171), a foreign
    /// key without an index (1553), and InnoDB's refusal to rename a foreign
    /// key's column in the statement that drops what backs it (1553 too).
    fn first_refused(original: &Table, draft: &Table, diff: &[SchemaChange]) -> Option<String> {
        let mut t = original.clone();
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let has_column = |t: &Table, n: &str| t.columns.iter().any(|c| same(&c.name, n));
        let has_index = |t: &Table, n: &str| t.indexes.iter().any(|i| same(&i.name, n));
        let backed = |t: &Table| {
            t.foreign_keys.iter().all(|fk| {
                t.primary_key
                    .as_ref()
                    .is_some_and(|pk| key_backs(pk, &fk.columns))
                    || t.indexes.iter().any(|i| index_backs(i, &fk.columns))
            })
        };
        let place = |t: &mut Table, c: Column, p: &ColumnPosition| {
            let at = match p {
                ColumnPosition::First => 0,
                ColumnPosition::Last => t.columns.len(),
                ColumnPosition::After { column } => {
                    match t.columns.iter().position(|x| same(&x.name, column)) {
                        Some(i) => i + 1,
                        None => return Err(format!("1054 after unknown {column}")),
                    }
                }
            };
            t.columns.insert(at, c);
            Ok(())
        };
        let groups = groups(diff);
        // The columns and indexes the current statement adds, the table
        // before it, the columns it renames and the keys it drops.
        let mut added: Vec<String> = Vec::new();
        let mut before = t.clone();
        let mut renamed: Vec<String> = Vec::new();
        let mut dropped: Vec<String> = Vec::new();
        for (i, change) in diff.iter().enumerate() {
            let SchemaChange::AlterTable { change, .. } = change else {
                continue;
            };
            let starts = i == 0 || groups[i].is_none() || groups[i - 1] != groups[i];
            if starts {
                added.clear();
                before = t.clone();
                renamed.clear();
                dropped.clear();
            }
            let refused = |why: String| Some(format!("{i}: {why}"));
            // A clause acts on a column or index as it was before the
            // statement.
            let fresh = |name: &str| {
                added
                    .contains(&name.to_lowercase())
                    .then(|| refused(format!("1054 {name} is added by this statement")))
                    .flatten()
            };
            match change {
                TableChange::AddColumn { column, position } => {
                    if has_column(&t, &column.name) {
                        return refused(format!("1060 {}", column.name));
                    }
                    if let Err(e) = place(&mut t, column.clone(), position) {
                        return refused(e);
                    }
                    added.push(column.name.to_lowercase());
                }
                TableChange::DropColumn { column } => {
                    if let Some(r) = fresh(&column.name) {
                        return Some(r);
                    }
                    if !has_column(&t, &column.name) {
                        return refused(format!("1091 {}", column.name));
                    }
                    t.columns.retain(|c| !same(&c.name, &column.name));
                    for ix in &mut t.indexes {
                        ix.parts.retain(|p| {
                            !p.column.as_deref().is_some_and(|n| same(n, &column.name))
                        });
                    }
                    t.indexes.retain(|ix| !ix.parts.is_empty());
                    if let Some(pk) = &mut t.primary_key {
                        pk.columns.retain(|c| !same(c, &column.name));
                    }
                }
                TableChange::RenameColumn { from, column } => {
                    if let Some(r) = fresh(from) {
                        return Some(r);
                    }
                    if !has_column(&t, from) || has_column(&t, &column.name) {
                        return refused(format!("rename {from} -> {}", column.name));
                    }
                    renamed.push(from.to_lowercase());
                    for c in t.columns.iter_mut().filter(|c| same(&c.name, from)) {
                        c.name = column.name.clone();
                    }
                    for p in t.indexes.iter_mut().flat_map(|i| &mut i.parts) {
                        if p.column.as_deref().is_some_and(|n| same(n, from)) {
                            p.column = Some(column.name.clone());
                        }
                    }
                    for fk in &mut t.foreign_keys {
                        for c in fk.columns.iter_mut().filter(|c| same(c, from)) {
                            *c = column.name.clone();
                        }
                    }
                    for c in t.primary_key.iter_mut().flat_map(|pk| &mut pk.columns) {
                        if same(c, from) {
                            *c = column.name.clone();
                        }
                    }
                }
                TableChange::AlterColumn { to, position, .. } => {
                    if let Some(r) = fresh(&to.name) {
                        return Some(r);
                    }
                    if !has_column(&t, &to.name) {
                        return refused(format!("1054 alter unknown {}", to.name));
                    }
                    let at = t
                        .columns
                        .iter()
                        .position(|c| same(&c.name, &to.name))
                        .unwrap();
                    let c = t.columns.remove(at);
                    let c = Column {
                        nullable: to.nullable,
                        ..c
                    };
                    match position {
                        Some(p) => {
                            if let Err(e) = place(&mut t, c, p) {
                                return refused(e);
                            }
                        }
                        None => t.columns.insert(at, c),
                    }
                }
                TableChange::AddPrimaryKey { key } => {
                    if t.primary_key.is_some() {
                        return refused("1068".into());
                    }
                    t.primary_key = Some(key.clone());
                }
                TableChange::DropPrimaryKey { .. } => {
                    if t.primary_key.take().is_none() {
                        return refused("1091 PRIMARY".into());
                    }
                    dropped.push("primary".into());
                }
                TableChange::ReplacePrimaryKey { to, .. } => {
                    if t.primary_key.is_none() {
                        return refused("1091 PRIMARY".into());
                    }
                    t.primary_key = Some(to.clone());
                    dropped.push("primary".into());
                }
                TableChange::AddIndex { index } => {
                    if has_index(&t, &index.name) {
                        return refused(format!("1061 {}", index.name));
                    }
                    t.indexes.push(index.clone());
                    added.push(index.name.to_lowercase());
                }
                TableChange::DropIndex { index } => {
                    if let Some(r) = fresh(&index.name) {
                        return Some(r);
                    }
                    if !has_index(&t, &index.name) {
                        return refused(format!("1091 {}", index.name));
                    }
                    t.indexes.retain(|i| !same(&i.name, &index.name));
                    dropped.push(index.name.to_lowercase());
                }
                TableChange::RenameIndex { from, index } => {
                    if let Some(r) = fresh(from) {
                        return Some(r);
                    }
                    if !has_index(&t, from) || has_index(&t, &index.name) {
                        return refused(format!("rename index {from}"));
                    }
                    for ix in t.indexes.iter_mut().filter(|ix| same(&ix.name, from)) {
                        ix.name = index.name.clone();
                    }
                }
                TableChange::AddForeignKey { fk } => t.foreign_keys.push(fk.clone()),
                TableChange::DropForeignKey { fk } => {
                    t.foreign_keys.retain(|f| f.name != fk.name);
                }
                _ => {}
            }
            let ends = groups[i].is_none() || groups.get(i + 1) != Some(&groups[i]);
            if !ends {
                continue;
            }
            // The result of the statement.
            let key = t
                .primary_key
                .iter()
                .flat_map(|pk| pk.columns.iter().map(String::as_str));
            let parts = t.indexes.iter().flat_map(|ix| &ix.parts);
            let parts = parts.filter_map(|p| p.column.as_deref());
            if let Some(p) = key.clone().chain(parts).find(|p| !has_column(&t, p)) {
                return refused(format!("1072 {p}"));
            }
            let nullable = |n: &str| t.columns.iter().any(|c| same(&c.name, n) && c.nullable);
            if let Some(c) = key.clone().find(|n| nullable(n)) {
                return refused(format!("1171 {c}"));
            }
            if !backed(&t) {
                return refused("1553".into());
            }
            for fk in &before.foreign_keys {
                let by_key = before
                    .primary_key
                    .as_ref()
                    .is_some_and(|pk| key_backs(pk, &fk.columns));
                let by_index = before
                    .indexes
                    .iter()
                    .filter(|i| index_backs(i, &fk.columns));
                let mut backing = by_index.map(|i| i.name.to_lowercase());
                let lost = by_key && dropped.iter().any(|d| d == "primary")
                    || backing.any(|b| dropped.contains(&b));
                let column = fk
                    .columns
                    .iter()
                    .find(|c| renamed.contains(&c.to_lowercase()));
                if let (true, Some(c)) = (lost, column) {
                    return refused(format!("1553 {c} renamed as its index goes"));
                }
            }
        }
        let names = |t: &Table| {
            t.columns
                .iter()
                .map(|c| c.name.to_lowercase())
                .collect::<Vec<_>>()
        };
        (names(&t) != names(draft)).then(|| format!("order {:?} != {:?}", names(&t), names(draft)))
    }

    /// The rows of Task-6 re-review 2: a primary key or index that backs a
    /// foreign key replaced in seven ways, each alone and with five more
    /// edits, plus those of fix round 4: two key replacements that drop no
    /// column (`ReplacePrimaryKey` in the group), the deferred Task 2 case
    /// (`task2`, no group for the foreign key), and four edits that rename
    /// key columns. `(name, original, draft)`.
    pub(crate) fn backing_rows() -> Vec<(String, Table, Table)> {
        fn col(name: &str, data_type: &str, nullable: bool) -> Column {
            let mut c = column(name, data_type);
            c.nullable = nullable;
            c
        }
        fn base(pk: &[&str], with_index: bool) -> Table {
            let (mut t, _) = orders();
            t.columns = vec![
                col("customer_id", "int", false),
                col("note", "varchar(10)", false),
                col("code", "int", false),
                col("id", "int", false),
                col("alt", "int", true),
                col("extra", "int", true),
            ];
            t.primary_key = Some(primary_key(pk));
            t.indexes = if with_index {
                vec![index("ix_customer", "customer_id")]
            } else {
                vec![]
            };
            t.foreign_keys = vec![foreign_key("fk_customer", "customer_id", "customers")];
            t
        }
        fn drop_code(t: &mut Table) {
            t.columns.retain(|c| c.name != "code");
        }
        /// Renames a column everywhere the draft names it.
        fn rename(t: &mut Table, from: &str, to: &str) {
            let names = t.columns.iter_mut().map(|c| &mut c.name);
            let names = names.chain(t.primary_key.iter_mut().flat_map(|pk| &mut pk.columns));
            let names = names.chain(t.foreign_keys.iter_mut().flat_map(|fk| &mut fk.columns));
            let parts = t.indexes.iter_mut().flat_map(|i| &mut i.parts);
            let names = names.chain(parts.filter_map(|p| p.column.as_mut()));
            for name in names.filter(|n| *n == from) {
                *name = to.into();
            }
        }
        /// The column of the old key each edit works on.
        fn key_column(shape: &str) -> &'static str {
            match shape {
                "n1" | "replace" | "replace bridge" => "note",
                "bridge" => "id",
                "task2" => "code",
                _ => "customer_id",
            }
        }
        type Shape = (&'static str, Table, fn(&mut Table));
        let shapes: Vec<Shape> = vec![
            ("i2", base(&["customer_id", "code"], false), |t| {
                drop_code(t);
                t.primary_key = Some(primary_key(&["id"]));
                t.indexes.push(index("ix_c", "customer_id"));
            }),
            ("surrogate", base(&["customer_id", "code"], false), |t| {
                drop_code(t);
                let mut sid = column("sid", "int");
                sid.nullable = false;
                sid.auto_increment = true;
                t.columns.insert(0, sid);
                t.primary_key = Some(primary_key(&["sid"]));
                t.indexes.push(index("ix_c", "customer_id"));
            }),
            ("n2", base(&["customer_id", "code"], false), |t| {
                drop_code(t);
                t.primary_key = Some(primary_key(&["customer_id"]));
            }),
            ("ab", base(&["customer_id", "code"], false), |t| {
                drop_code(t);
                t.primary_key = Some(primary_key(&["customer_id", "id"]));
            }),
            ("dropped", base(&["customer_id", "code"], false), |t| {
                drop_code(t);
                t.primary_key = None;
                t.indexes.push(index("ix_c", "customer_id"));
            }),
            ("n1", base(&["note", "code"], true), |t| {
                drop_code(t);
                t.indexes.retain(|i| i.name != "ix_customer");
                t.primary_key = Some(primary_key(&["customer_id", "id"]));
            }),
            ("bridge", base(&["id"], true), |t| {
                t.indexes.retain(|i| i.name != "ix_customer");
                let mut ix = index("ix_c2", "customer_id");
                ix.parts.push(index("x", "alt").parts.remove(0));
                t.indexes.push(ix);
            }),
            // Re-review 3, P4b: the key backs the foreign key and is replaced
            // without dropping a column; a new index backs it next.
            ("replace", base(&["customer_id", "note"], false), |t| {
                t.primary_key = Some(primary_key(&["id"]));
                t.indexes.push(index("ix_c", "customer_id"));
            }),
            // Re-review 3, P5: the index backs it and the new key next.
            ("replace bridge", base(&["note", "id"], true), |t| {
                t.indexes.retain(|i| i.name != "ix_customer");
                t.primary_key = Some(primary_key(&["customer_id", "id"]));
            }),
            // No foreign key backing changes: a plain `ReplacePrimaryKey`.
            ("task2", base(&["id", "code"], true), |t| {
                t.primary_key = Some(primary_key(&["id"]));
            }),
        ];
        type Edit = fn(&str, &mut Table);
        let edits: Vec<(&str, Edit)> = vec![
            ("plain", |_, _| {}),
            ("re-added", |_, t| {
                t.columns.push(column("code", "varchar(5)"))
            }),
            ("renamed into", |_, t| {
                for c in t.columns.iter_mut().filter(|c| c.name == "alt") {
                    c.name = "code".into();
                }
                for p in t.indexes.iter_mut().flat_map(|i| &mut i.parts) {
                    if p.column.as_deref() == Some("alt") {
                        p.column = Some("code".into());
                    }
                }
            }),
            // A column of the old key: `note` for n1, `id` (kept key) for
            // bridge, `customer_id` for the others.
            ("key column nullable", |shape, t| {
                let name = key_column(shape);
                for c in t.columns.iter_mut().filter(|c| c.name == name) {
                    c.nullable = true;
                }
            }),
            ("index name reused", |_, t| {
                t.indexes.push(index("ix_customer", "alt"));
            }),
            ("unrelated", |_, t| {
                for c in t.columns.iter_mut().filter(|c| c.name == "extra") {
                    c.comment = Some("x".into());
                }
                t.indexes.push(index("ix_extra", "extra"));
            }),
            // Re-review 3, N3 remainder (a).
            ("renamed into, retyped", |_, t| {
                rename(t, "alt", "code");
                for c in t.columns.iter_mut().filter(|c| c.name == "code") {
                    c.data_type = "bigint".into();
                }
            }),
            // Re-review 3, I-1.
            ("key column renamed, commented", |shape, t| {
                let name = key_column(shape);
                rename(t, name, "memo");
                for c in t.columns.iter_mut().filter(|c| c.name == "memo") {
                    c.comment = Some("m".into());
                }
            }),
            ("key column swapped", |shape, t| {
                let name = key_column(shape);
                rename(t, name, "swap");
                rename(t, "extra", name);
                rename(t, "swap", "extra");
            }),
            ("key column renamed, moved", |shape, t| {
                let name = key_column(shape);
                rename(t, name, "memo");
                let at = t.columns.iter().position(|c| c.name == "memo").unwrap();
                let c = t.columns.remove(at);
                t.columns.insert(0, c);
            }),
            // Into the name the group frees: the foreign key's column cannot
            // be renamed in the statement that drops its index (1553).
            ("key column renamed into", |shape, t| {
                rename(t, key_column(shape), "code");
            }),
        ];
        let mut rows = Vec::new();
        for (shape, original, change) in &shapes {
            for (edit, apply) in &edits {
                let mut draft = original.clone();
                change(&mut draft);
                apply(shape, &mut draft);
                // A shape that keeps `code` (or `ix_customer`) has no room
                // for a second one: no valid draft.
                let unique = |mut names: Vec<String>| {
                    let n = names.len();
                    names.sort();
                    names.dedup();
                    names.len() == n
                };
                let columns = draft.columns.iter().map(|c| c.name.to_lowercase());
                let indexes = draft.indexes.iter().map(|i| i.name.to_lowercase());
                if unique(columns.collect()) && unique(indexes.collect()) {
                    rows.push((format!("{shape} + {edit}"), original.clone(), draft));
                }
            }
        }
        rows
    }

    /// Every row runs statement by statement without a refusal MySQL would
    /// give part-way, and ends in the draft's column order. Left out: a
    /// column of the new key made nullable (n2, ab: `primary_key_nullable`
    /// in validation) and the kept key `id` made nullable (bridge: 1171,
    /// which the MySQL renderer's order check refuses). The simulator finds
    /// the bridge row, as the renderer does, and the foreign key's column
    /// renamed into the freed name (1553, `ddl.change_order`).
    #[test]
    fn backing_key_rows_run_in_order() {
        let refused = [
            "n2 + key column nullable",
            "ab + key column nullable",
            "bridge + key column nullable",
            "i2 + key column renamed into",
            "surrogate + key column renamed into",
            "n2 + key column renamed into",
            "ab + key column renamed into",
            "dropped + key column renamed into",
        ];
        let rows = backing_rows();
        let mut failed = Vec::new();
        for (name, original, draft) in &rows {
            let diff = changes(Some(original), draft);
            let found = first_refused(original, draft, &diff);
            if refused.contains(&name.as_str()) {
                let error = if name.ends_with("renamed into") {
                    "1553"
                } else {
                    "1171"
                };
                if name.starts_with("bridge") || name.ends_with("renamed into") {
                    assert!(
                        found.as_deref().is_some_and(|f| f.contains(error)),
                        "{name}: {found:?}"
                    );
                }
                continue;
            }
            if let Some(found) = found {
                failed.push(format!(
                    "{name}: {found} in {:?} {:?}",
                    kinds(&diff),
                    groups(&diff)
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
        assert_eq!(rows.len(), 94);
    }
}
