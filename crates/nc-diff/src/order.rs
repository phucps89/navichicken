//! `order_changes`: the order in which changes can run one by one.

use nc_core::model::{Column, ElementId, SchemaChange, TableChange};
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
/// 5. `AlterColumn`, `SetOption`, `ConvertCharset`
/// 6. `AddColumn`
/// 7. `ReplacePrimaryKey`, `AddPrimaryKey`, `AddIndex`, `AddCheck`
/// 8. `AddForeignKey`
///
/// One exception (MySQL error 1075: an `AUTO_INCREMENT` column must be the
/// first part of a key): an `AlterColumn` that turns `auto_increment` on
/// runs right after the `AddPrimaryKey` / `ReplacePrimaryKey` / `AddIndex`
/// of the same table whose first part is that column, and one that turns it
/// off right before the `DropPrimaryKey` / `ReplacePrimaryKey` /
/// `DropIndex` whose first part was that column. Such an `AlterColumn` that
/// also moves the column leaves the move in phase 5 (the other moves count
/// on it) as an `AlterColumn` with `from == to`. One that runs before the
/// column's `RenameColumn` uses the old name, and the rename then carries
/// the altered definition.
pub fn order_changes(mut changes: Vec<SchemaChange>) -> Vec<SchemaChange> {
    changes.sort_by_key(phase);
    let toggles: Vec<(TableRef, ElementId)> = changes
        .iter()
        .filter_map(auto_increment_toggle)
        .map(|(table, column)| (table.clone(), column.id.clone()))
        .collect();
    for (table, column) in toggles {
        place_auto_increment_change(&mut changes, &table, &column);
    }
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

/// Whether `change` adds (`adding`) or drops a key of `table` whose first
/// part is `column`.
fn key_starts_with(change: &SchemaChange, table: &TableRef, adding: bool, column: &str) -> bool {
    let SchemaChange::AlterTable {
        table: t, change, ..
    } = change
    else {
        return false;
    };
    let first = match (adding, change) {
        (true, TableChange::AddPrimaryKey { key })
        | (true, TableChange::ReplacePrimaryKey { to: key, .. })
        | (false, TableChange::DropPrimaryKey { key })
        | (false, TableChange::ReplacePrimaryKey { from: key, .. }) => {
            key.columns.first().map(String::as_str)
        }
        (true, TableChange::AddIndex { index }) | (false, TableChange::DropIndex { index }) => {
            index.parts.first().and_then(|p| p.column.as_deref())
        }
        _ => None,
    };
    t == table && first == Some(column)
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
    let SchemaChange::AlterTable {
        has_rows,
        change: TableChange::AlterColumn { from, to, position },
        ..
    } = changes[at].clone()
    else {
        unreachable!("auto_increment_toggle matched an AlterColumn")
    };
    let rename = changes.iter().enumerate().find_map(|(i, c)| match c {
        SchemaChange::AlterTable {
            table: t,
            change: TableChange::RenameColumn { from, column: c },
            ..
        } if t == table && &c.id == column => Some((i, from.clone())),
        _ => None,
    });
    // The column's name when the change at `i` runs.
    let name_at = |i: usize| match &rename {
        Some((r, old)) if i < *r => old.as_str(),
        _ => to.name.as_str(),
    };
    let turning_on = to.auto_increment;
    let Some(mut anchor) =
        (0..changes.len()).find(|&i| key_starts_with(&changes[i], table, turning_on, name_at(i)))
    else {
        return;
    };
    let alter = |from: Column, to: Column, position| SchemaChange::AlterTable {
        table: table.clone(),
        has_rows,
        change: TableChange::AlterColumn { from, to, position },
    };

    let moved = match &rename {
        // Runs before the rename: old name, and the rename restates `to`.
        Some((r, old)) if anchor < *r => {
            if let SchemaChange::AlterTable {
                change: TableChange::RenameColumn { column, .. },
                ..
            } = &mut changes[*r]
            {
                *column = to.clone();
            }
            let old = |c: &Column| Column {
                name: old.clone(),
                ..c.clone()
            };
            alter(old(&from), old(&to), None)
        }
        _ => alter(from.clone(), to.clone(), None),
    };
    match position {
        // The move stays among the moves, as the column is when it runs.
        Some(position) => {
            let stays = if turning_on { from } else { to };
            changes[at] = alter(stays.clone(), stays, Some(position));
        }
        None => {
            changes.remove(at);
            if anchor > at {
                anchor -= 1;
            }
        }
    }
    changes.insert(if turning_on { anchor + 1 } else { anchor }, moved);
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
}
