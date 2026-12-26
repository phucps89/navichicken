//! `order_changes`: the order in which changes can run one by one.

use nc_core::model::{Column, ColumnPosition, ElementId, SchemaChange, TableChange};
use nc_core::schema::TableRef;

/// Sorts changes into the safe order (design §8: drop foreign keys, alter
/// and drop, create, add foreign keys), stable within a phase:
///
/// 0. `CreateTable`, `RenameTable`, `DropTable` (Phase 3a sends the last two
///    alone)
/// 1. `DropForeignKey`
/// 2. `DropCheck`, `DropIndex`, `DropPrimaryKey`
/// 3. `DropColumn`
/// 4. `RenameColumn`, `RenameIndex`
/// 5. `AlterColumn`, `SetOption`, `ConvertCharset` (in `diff_table`'s order:
///    the column changes, the options, the conversion, then the charset or
///    collation edits it would reset)
/// 6. `AddColumn`
/// 7. `ReplacePrimaryKey`, `AddPrimaryKey`, `AddIndex`, `AddCheck`
/// 8. `AddForeignKey`
///
/// **Groups.** Changes of one table with the same `AlterTable.group` must
/// take effect together: they are placed next to each other, where the
/// group's last member would run, and MySQL renders them as one `ALTER
/// TABLE` (Postgres may render them one by one). On output, groups are
/// numbered from 1 in order of appearance. `diff_table` groups the drop and
/// add of a changed index that keys an `AUTO_INCREMENT` column, a foreign
/// key's backing, and a column made nullable with the key change that
/// releases it; this function groups a new `AUTO_INCREMENT` column with the
/// key added for it.
///
/// **`AUTO_INCREMENT` (MySQL error 1075: such a column must be the first part
/// of a key at the end of every statement):**
/// - An `AlterColumn` that turns it on runs right after the `AddPrimaryKey`
///   / `ReplacePrimaryKey` / `AddIndex` of the same table whose first part
///   is that column (after its whole group); one that turns it off runs
///   right before the `DropPrimaryKey` / `ReplacePrimaryKey` / `DropIndex`
///   whose first part was that column (before its whole group), or, for a
///   column the diff drops, any key drop that contains it. Such an
///   `AlterColumn` that also moves the column leaves the move in phase 5
///   (the other moves count on it) as an `AlterColumn` with `from == to`.
///   One that runs before the column's renames uses the name the column has
///   then, and those renames carry the altered definition. One that
///   `diff_table` already put in a group stays there: the group is one
///   statement, and MySQL checks only its result.
/// - An `AddColumn` of an `AUTO_INCREMENT` column runs right before the
///   `AddPrimaryKey` / `ReplacePrimaryKey` / `AddIndex` whose first part is
///   that column, in the key's group. An `AddColumn` that was to go `After`
///   it takes its position instead, so the final column order holds.
pub fn order_changes(mut changes: Vec<SchemaChange>) -> Vec<SchemaChange> {
    changes.sort_by_key(phase);
    gather_groups(&mut changes);
    let toggles: Vec<(TableRef, ElementId)> = changes
        .iter()
        .filter_map(auto_increment_toggle)
        .map(|(table, column)| (table.clone(), column.id.clone()))
        .collect();
    for (table, column) in toggles {
        place_auto_increment_change(&mut changes, &table, &column);
    }
    let new_auto_increment: Vec<(TableRef, ElementId)> = changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::AlterTable {
                table,
                change: TableChange::AddColumn { column, .. },
                ..
            } if column.auto_increment => Some((table.clone(), column.id.clone())),
            _ => None,
        })
        .collect();
    for (table, column) in new_auto_increment {
        group_new_auto_increment_column(&mut changes, &table, &column);
    }
    renumber_groups(&mut changes);
    changes
}

fn phase(change: &SchemaChange) -> u8 {
    let SchemaChange::AlterTable { change, .. } = change else {
        return 0;
    };
    match change {
        TableChange::DropForeignKey { .. } => 1,
        TableChange::DropCheck { .. }
        | TableChange::DropIndex { .. }
        | TableChange::DropPrimaryKey { .. } => 2,
        TableChange::DropColumn { .. } => 3,
        TableChange::RenameColumn { .. } | TableChange::RenameIndex { .. } => 4,
        TableChange::AlterColumn { .. }
        | TableChange::SetOption { .. }
        | TableChange::ConvertCharset { .. } => 5,
        TableChange::AddColumn { .. } => 6,
        TableChange::ReplacePrimaryKey { .. }
        | TableChange::AddPrimaryKey { .. }
        | TableChange::AddIndex { .. }
        | TableChange::AddCheck { .. } => 7,
        TableChange::AddForeignKey { .. } => 8,
    }
}

fn group_of(change: &SchemaChange) -> Option<u32> {
    match change {
        SchemaChange::AlterTable { group, .. } => *group,
        _ => None,
    }
}

fn set_group(change: &mut SchemaChange, value: Option<u32>) {
    if let SchemaChange::AlterTable { group, .. } = change {
        *group = value;
    }
}

/// The first and last index of the group the change at `i` belongs to
/// (`(i, i)` when it stands alone). Members are adjacent.
fn group_bounds(changes: &[SchemaChange], i: usize) -> (usize, usize) {
    let Some(g) = group_of(&changes[i]) else {
        return (i, i);
    };
    let mut start = i;
    while start > 0 && group_of(&changes[start - 1]) == Some(g) {
        start -= 1;
    }
    let mut end = i;
    while end + 1 < changes.len() && group_of(&changes[end + 1]) == Some(g) {
        end += 1;
    }
    (start, end)
}

/// Moves the members of each group next to its last member, in their order.
fn gather_groups(changes: &mut Vec<SchemaChange>) {
    let mut seen = Vec::new();
    for g in changes.iter().filter_map(group_of) {
        if !seen.contains(&g) {
            seen.push(g);
        }
    }
    for g in seen {
        let members: Vec<usize> = (0..changes.len())
            .filter(|&i| group_of(&changes[i]) == Some(g))
            .collect();
        let last = *members.last().expect("a seen group has members");
        let moved: Vec<SchemaChange> = members.iter().rev().map(|&i| changes.remove(i)).collect();
        let at = last + 1 - members.len();
        for change in moved {
            changes.insert(at, change);
        }
    }
}

fn renumber_groups(changes: &mut [SchemaChange]) {
    let mut seen: Vec<u32> = Vec::new();
    for change in changes.iter_mut() {
        if let Some(g) = group_of(change) {
            let n = match seen.iter().position(|&s| s == g) {
                Some(p) => p + 1,
                None => {
                    seen.push(g);
                    seen.len()
                }
            };
            set_group(change, Some(n as u32));
        }
    }
}

/// The table and target column of an `AlterColumn` that turns
/// `auto_increment` on or off.
fn auto_increment_toggle(change: &SchemaChange) -> Option<(&TableRef, &Column)> {
    match change {
        SchemaChange::AlterTable {
            table,
            change: TableChange::AlterColumn { from, to, .. },
            ..
        } if from.auto_increment != to.auto_increment => Some((table, to)),
        _ => None,
    }
}

/// The parts of the key `change` adds (`adding`) or drops on `table`, as
/// column names (`None` for an expression part).
fn key_parts<'a>(
    change: &'a SchemaChange,
    table: &TableRef,
    adding: bool,
) -> Option<Vec<Option<&'a str>>> {
    let SchemaChange::AlterTable {
        table: t, change, ..
    } = change
    else {
        return None;
    };
    if t != table {
        return None;
    }
    match (adding, change) {
        (true, TableChange::AddPrimaryKey { key })
        | (true, TableChange::ReplacePrimaryKey { to: key, .. })
        | (false, TableChange::DropPrimaryKey { key })
        | (false, TableChange::ReplacePrimaryKey { from: key, .. }) => {
            Some(key.columns.iter().map(|c| Some(c.as_str())).collect())
        }
        (true, TableChange::AddIndex { index }) | (false, TableChange::DropIndex { index }) => {
            Some(index.parts.iter().map(|p| p.column.as_deref()).collect())
        }
        _ => None,
    }
}

fn starts_with(parts: &[Option<&str>], column: &str) -> bool {
    parts.first() == Some(&Some(column))
}

/// Moves the `auto_increment` change of `column` next to the key change
/// that covers it, when the list has one (see [`order_changes`]).
fn place_auto_increment_change(
    changes: &mut Vec<SchemaChange>,
    table: &TableRef,
    column: &ElementId,
) {
    let Some(at) = changes.iter().position(|c| {
        auto_increment_toggle(c).is_some_and(|(t, to)| t == table && &to.id == column)
    }) else {
        return;
    };
    // In a group it runs in one statement with the key change, and MySQL
    // checks only the statement's result.
    if group_of(&changes[at]).is_some() {
        return;
    }
    let SchemaChange::AlterTable {
        has_rows,
        change: TableChange::AlterColumn { from, to, position },
        ..
    } = changes[at].clone()
    else {
        unreachable!("auto_increment_toggle matched an AlterColumn")
    };
    // (index, name after) of each rename of the column, and its first name.
    let renames: Vec<(usize, String)> = changes
        .iter()
        .enumerate()
        .filter_map(|(i, c)| match c {
            SchemaChange::AlterTable {
                table: t,
                change: TableChange::RenameColumn { column: c, .. },
                ..
            } if t == table && &c.id == column => Some((i, c.name.clone())),
            _ => None,
        })
        .collect();
    let first_name = changes
        .iter()
        .find_map(|c| match c {
            SchemaChange::AlterTable {
                table: t,
                change: TableChange::RenameColumn { from, column: c },
                ..
            } if t == table && &c.id == column => Some(from.clone()),
            _ => None,
        })
        .unwrap_or_else(|| to.name.clone());
    // The column's name when a change placed at `i` runs.
    let name_at = |i: usize| {
        renames
            .iter()
            .rev()
            .find(|(r, _)| *r < i)
            .map_or(first_name.clone(), |(_, name)| name.clone())
    };
    let dropped = changes.iter().any(|c| {
        matches!(c, SchemaChange::AlterTable {
            table: t,
            change: TableChange::DropColumn { column: c },
            ..
        } if t == table && &c.id == column)
    });
    let turning_on = to.auto_increment;
    let Some(anchor) = (0..changes.len()).find(|&i| {
        key_parts(&changes[i], table, turning_on).is_some_and(|parts| {
            let name = name_at(i);
            if dropped && !turning_on {
                parts.contains(&Some(name.as_str()))
            } else {
                starts_with(&parts, &name)
            }
        })
    }) else {
        return;
    };
    let (start, end) = group_bounds(changes, anchor);
    let mut insert_at = if turning_on { end + 1 } else { start };
    let alter = |from: Column, to: Column, position| SchemaChange::AlterTable {
        table: table.clone(),
        has_rows,
        change: TableChange::AlterColumn { from, to, position },
        group: None,
    };

    // Renames that run after the moved alter restate its result.
    let name = name_at(insert_at);
    for (r, renamed) in renames.iter().filter(|(r, _)| *r >= insert_at) {
        if let SchemaChange::AlterTable {
            change: TableChange::RenameColumn { column, .. },
            ..
        } = &mut changes[*r]
        {
            *column = Column {
                name: renamed.clone(),
                ..to.clone()
            };
        }
    }
    let moved = alter(
        Column {
            name: name.clone(),
            ..from.clone()
        },
        Column { name, ..to.clone() },
        None,
    );
    match position {
        // The move stays among the moves, as the column is when it runs.
        Some(position) => {
            let stays = if turning_on { from } else { to };
            changes[at] = alter(stays.clone(), stays, Some(position));
        }
        None => {
            changes.remove(at);
            if insert_at > at {
                insert_at -= 1;
            }
        }
    }
    changes.insert(insert_at, moved);
}

/// Moves the `AddColumn` of the new `AUTO_INCREMENT` column `column` right
/// before the key added for it, in one group (see [`order_changes`]).
fn group_new_auto_increment_column(
    changes: &mut Vec<SchemaChange>,
    table: &TableRef,
    column: &ElementId,
) {
    let is_add = |c: &SchemaChange| {
        matches!(c, SchemaChange::AlterTable {
            table: t,
            change: TableChange::AddColumn { column: c, .. },
            ..
        } if t == table && &c.id == column)
    };
    let Some(at) = changes.iter().position(is_add) else {
        return;
    };
    let SchemaChange::AlterTable {
        change: TableChange::AddColumn {
            column: added,
            position,
        },
        ..
    } = changes[at].clone()
    else {
        unreachable!("is_add matched an AddColumn")
    };
    let Some(anchor) = (0..changes.len()).find(|&i| {
        key_parts(&changes[i], table, true).is_some_and(|parts| starts_with(&parts, &added.name))
    }) else {
        return;
    };
    let group = group_of(&changes[anchor])
        .unwrap_or_else(|| changes.iter().filter_map(group_of).max().unwrap_or(0) + 1);
    // A column that was to follow it takes its place.
    for change in changes.iter_mut() {
        if let SchemaChange::AlterTable {
            table: t,
            change: TableChange::AddColumn { position: p, .. },
            ..
        } = change
            && t == table
            && matches!(p, ColumnPosition::After { column } if *column == added.name)
        {
            *p = position.clone();
        }
    }
    let mut moved = changes.remove(at);
    let anchor = if at < anchor { anchor - 1 } else { anchor };
    set_group(&mut moved, Some(group));
    set_group(&mut changes[anchor], Some(group));
    changes.insert(anchor, moved);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff_table;
    use crate::fixtures::*;
    use nc_core::model::*;

    fn alter(change: TableChange) -> SchemaChange {
        SchemaChange::AlterTable {
            table: tref("orders"),
            has_rows: Some(true),
            change,
            group: None,
        }
    }

    #[test]
    fn order_puts_fk_drops_first_and_fk_adds_last() {
        let (t, _) = orders_with_keys();
        let col = t.columns[2].clone();
        let pk = t.primary_key.clone().unwrap();
        let ix = t.indexes[0].clone();
        let fk = t.foreign_keys[0].clone();
        let ck = check("ck_id", "id > 0");
        let first_add = column("a", "int");
        let second_add = column("b", "int");
        let shuffled = vec![
            alter(TableChange::AddForeignKey { fk: fk.clone() }),
            alter(TableChange::AddColumn {
                column: first_add.clone(),
                position: ColumnPosition::Last,
            }),
            alter(TableChange::AddCheck { check: ck.clone() }),
            alter(TableChange::SetOption {
                option: TableOption::AutoIncrement { value: 9 },
            }),
            alter(TableChange::DropColumn {
                column: col.clone(),
            }),
            alter(TableChange::RenameIndex {
                from: "ix_old".into(),
                index: ix.clone(),
            }),
            alter(TableChange::AddIndex { index: ix.clone() }),
            alter(TableChange::DropPrimaryKey { key: pk.clone() }),
            alter(TableChange::ConvertCharset {
                charset: "utf8mb4".into(),
                collation: None,
                affected_columns: vec![],
            }),
            alter(TableChange::ReplacePrimaryKey {
                from: pk.clone(),
                to: pk.clone(),
            }),
            alter(TableChange::AlterColumn {
                from: col.clone(),
                to: col.clone(),
                position: Some(ColumnPosition::First),
            }),
            alter(TableChange::DropIndex { index: ix.clone() }),
            alter(TableChange::AddColumn {
                column: second_add.clone(),
                position: ColumnPosition::Last,
            }),
            alter(TableChange::RenameColumn {
                from: "old".into(),
                column: col.clone(),
            }),
            alter(TableChange::AddPrimaryKey { key: pk.clone() }),
            alter(TableChange::DropCheck { check: ck.clone() }),
            SchemaChange::CreateTable { table: t.clone() },
            alter(TableChange::DropForeignKey { fk: fk.clone() }),
        ];
        let ordered = order_changes(shuffled);
        assert_eq!(
            kinds(&ordered),
            [
                "CreateTable",
                "DropForeignKey",
                "DropPrimaryKey",
                "DropIndex",
                "DropCheck",
                "DropColumn",
                "RenameIndex",
                "RenameColumn",
                "SetOption",
                "ConvertCharset",
                "AlterColumn",
                "AddColumn",
                "AddColumn",
                "AddCheck",
                "AddIndex",
                "ReplacePrimaryKey",
                "AddPrimaryKey",
                "AddForeignKey",
            ]
        );
        // Stable within a phase: the added columns keep their input order.
        let added: Vec<_> = table_changes(&ordered)
            .into_iter()
            .filter_map(|c| match c {
                TableChange::AddColumn { column, .. } => Some(column.name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(added, ["a", "b"]);
    }

    #[test]
    fn order_keeps_table_level_changes_first_in_input_order() {
        let changes = vec![
            alter(TableChange::DropForeignKey {
                fk: foreign_key("fk", "a", "b"),
            }),
            SchemaChange::DropTable { table: tref("old") },
            SchemaChange::RenameTable {
                from: tref("x"),
                to: "y".into(),
            },
        ];
        assert_eq!(
            kinds(&order_changes(changes)),
            ["DropTable", "RenameTable", "DropForeignKey"]
        );
    }

    #[test]
    fn order_auto_increment_on_after_its_new_key() {
        let (mut orig, _) = orders();
        orig.primary_key = None;
        let mut draft = orig.clone();
        draft.columns[0].auto_increment = true;
        draft.primary_key = Some(primary_key(&["id"]));
        let diff = diff_table(Some(&orig), &draft, None);
        assert_eq!(kinds(&diff.changes), ["AddPrimaryKey", "AlterColumn"]);
    }

    #[test]
    fn order_auto_increment_off_before_its_key_drop() {
        let (mut orig, _) = orders();
        orig.columns[0].auto_increment = true;
        let mut draft = orig.clone();
        draft.columns[0].auto_increment = false;
        draft.primary_key = None;
        let diff = diff_table(Some(&orig), &draft, None);
        assert_eq!(kinds(&diff.changes), ["AlterColumn", "DropPrimaryKey"]);
    }

    #[test]
    fn order_auto_increment_on_follows_an_index_or_replaced_key() {
        // A new index whose first part is the column.
        let (mut orig, _) = orders();
        orig.indexes.clear();
        orig.foreign_keys.clear();
        let mut draft = orig.clone();
        draft.columns[1].auto_increment = true;
        draft.indexes.push(index("ix_customer", "customer_id"));
        draft.checks.push(check("ck_id", "id > 0"));
        assert_eq!(
            kinds(&diff_table(Some(&orig), &draft, None).changes),
            ["AddIndex", "AlterColumn", "AddCheck"]
        );

        // A replaced primary key that now starts with the column.
        let mut draft = orig.clone();
        draft.columns[1].auto_increment = true;
        draft.primary_key = Some(primary_key(&["customer_id", "id"]));
        assert_eq!(
            kinds(&diff_table(Some(&orig), &draft, None).changes),
            ["ReplacePrimaryKey", "AlterColumn"]
        );

        // A key on another first column does not count: the phase order holds.
        let mut draft = orig.clone();
        draft.columns[1].auto_increment = true;
        draft.indexes.push(index("ix_note", "note"));
        assert_eq!(
            kinds(&diff_table(Some(&orig), &draft, None).changes),
            ["AlterColumn", "AddIndex"]
        );
    }

    #[test]
    fn order_auto_increment_off_precedes_an_index_or_replaced_key() {
        let (mut orig, _) = orders_with_keys();
        orig.columns[1].auto_increment = true;
        let mut draft = orig.clone();
        draft.columns[1].auto_increment = false;
        draft.indexes.clear();
        assert_eq!(
            kinds(&diff_table(Some(&orig), &draft, None).changes),
            ["AlterColumn", "DropIndex"]
        );

        let (mut orig, _) = orders();
        orig.columns[0].auto_increment = true;
        let mut draft = orig.clone();
        draft.columns[0].auto_increment = false;
        draft.primary_key = Some(primary_key(&["note"]));
        draft.indexes.push(index("ix_note", "note"));
        assert_eq!(
            kinds(&diff_table(Some(&orig), &draft, None).changes),
            ["AlterColumn", "ReplacePrimaryKey", "AddIndex"]
        );
    }

    #[test]
    fn relocated_auto_increment_change_leaves_its_move_in_place() {
        // [customer_id, note, id] -> [id, note, customer_id], id becomes
        // auto_increment + PK: the move stays with the other moves, the
        // auto_increment change follows the new key.
        let (mut orig, _) = orders();
        orig.primary_key = None;
        orig.columns.rotate_left(1);
        let mut draft = orig.clone();
        draft.columns = vec![
            orig.columns[2].clone(),
            orig.columns[1].clone(),
            orig.columns[0].clone(),
        ];
        draft.columns[0].auto_increment = true;
        draft.primary_key = Some(primary_key(&["id"]));
        let diff = diff_table(Some(&orig), &draft, None);
        assert_eq!(
            kinds(&diff.changes),
            ["AlterColumn", "AlterColumn", "AddPrimaryKey", "AlterColumn"]
        );
        let tc = table_changes(&diff.changes);
        let old_id = orig.columns[2].clone();
        assert_eq!(
            tc[0],
            &TableChange::AlterColumn {
                from: old_id.clone(),
                to: old_id.clone(),
                position: Some(ColumnPosition::First),
            }
        );
        assert_eq!(
            tc[1],
            &TableChange::AlterColumn {
                from: orig.columns[1].clone(),
                to: orig.columns[1].clone(),
                position: Some(ColumnPosition::After {
                    column: "id".into()
                }),
            }
        );
        assert_eq!(
            tc[3],
            &TableChange::AlterColumn {
                from: old_id,
                to: draft.columns[0].clone(),
                position: None,
            }
        );
    }

    #[test]
    fn auto_increment_off_before_a_drop_runs_under_the_old_name() {
        // [customer_id, note, id] -> [legacy_id, customer_id, note]: id is
        // renamed, loses auto_increment, its PK is dropped, and it moves
        // first. The alter runs before the drop (phase 2), so before the
        // rename: it uses the old name, and the rename then carries the new
        // definition. The move stays with the column moves.
        let (mut orig, _) = orders();
        orig.columns[0].auto_increment = true;
        orig.columns.rotate_left(1);
        let mut draft = orig.clone();
        draft.columns[2].auto_increment = false;
        draft.columns[2].name = "legacy_id".into();
        draft.primary_key = None;
        draft.columns.rotate_right(1);
        let diff = diff_table(Some(&orig), &draft, None);
        assert_eq!(
            kinds(&diff.changes),
            [
                "AlterColumn",
                "DropPrimaryKey",
                "RenameColumn",
                "AlterColumn"
            ]
        );
        let tc = table_changes(&diff.changes);
        let mut off = orig.columns[2].clone();
        off.auto_increment = false;
        assert_eq!(
            tc[0],
            &TableChange::AlterColumn {
                from: orig.columns[2].clone(),
                to: off,
                position: None,
            }
        );
        assert_eq!(
            tc[2],
            &TableChange::RenameColumn {
                from: "id".into(),
                column: draft.columns[0].clone(),
            }
        );
        assert_eq!(
            tc[3],
            &TableChange::AlterColumn {
                from: draft.columns[0].clone(),
                to: draft.columns[0].clone(),
                position: Some(ColumnPosition::First),
            }
        );
    }

    #[test]
    fn auto_increment_anchor_must_be_on_the_same_table() {
        let mut on = orders().0.columns[0].clone();
        let from = on.clone();
        on.auto_increment = true;
        let other = SchemaChange::AlterTable {
            table: tref("invoices"),
            has_rows: Some(true),
            change: TableChange::AddPrimaryKey {
                key: primary_key(&["id"]),
            },
            group: None,
        };
        let changes = vec![
            other,
            alter(TableChange::AlterColumn {
                from,
                to: on,
                position: None,
            }),
        ];
        assert_eq!(
            kinds(&order_changes(changes)),
            ["AlterColumn", "AddPrimaryKey"]
        );
    }

    /// Task-2-review I3: members of a group end up next to each other where
    /// the last one runs, numbered from 1, and an `auto_increment` change
    /// keyed by a grouped index runs after the whole group.
    #[test]
    fn groups_are_gathered_renumbered_and_kept_whole() {
        let (t, _) = orders();
        let mut on = t.columns[1].clone();
        let off = on.clone();
        on.auto_increment = true;
        let old = index("ix_customer", "customer_id");
        let mut new = old.clone();
        new.unique = true;
        let grouped = |change, group| SchemaChange::AlterTable {
            table: tref("orders"),
            has_rows: Some(true),
            change,
            group: Some(group),
        };
        let changes = vec![
            grouped(TableChange::DropIndex { index: old.clone() }, 7),
            alter(TableChange::DropColumn {
                column: t.columns[2].clone(),
            }),
            alter(TableChange::AlterColumn {
                from: off,
                to: on.clone(),
                position: None,
            }),
            grouped(TableChange::AddIndex { index: new.clone() }, 7),
            alter(TableChange::AddCheck {
                check: check("ck", "id > 0"),
            }),
        ];
        let ordered = order_changes(changes);
        assert_eq!(
            kinds(&ordered),
            [
                "DropColumn",
                "DropIndex",
                "AddIndex",
                "AlterColumn",
                "AddCheck"
            ]
        );
        assert_eq!(groups(&ordered), [None, Some(1), Some(1), None, None]);
    }
}
