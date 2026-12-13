//! Turns grid edits into UPDATE / INSERT / DELETE statements.

use crate::driver::SqlDialect;
use crate::error::{NcError, NcResult, codes};
use crate::schema::TableRef;
use crate::sql::SqlFlavor;
use crate::value::Value;

/// One pending change from the grid. Holds [`Value`] (not `Serialize`), so the IPC
/// layer maps its own DTO onto this type.
#[derive(Debug, Clone, PartialEq)]
pub enum RowEdit {
    Update {
        key: Vec<(String, Value)>,
        changes: Vec<(String, Value)>,
    },
    Insert {
        values: Vec<(String, Value)>,
    },
    Delete {
        key: Vec<(String, Value)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedStatement {
    pub sql: String,
    /// Rows the statement must affect; a different count means the edit is rolled back.
    pub expect_affected: Option<u64>,
}

fn where_clause(d: &dyn SqlDialect, key: &[(String, Value)]) -> NcResult<String> {
    if key.is_empty() {
        return Err(NcError::new(codes::EDIT_MISSING_KEY));
    }
    let parts: Vec<String> = key
        .iter()
        .map(|(col, v)| match v {
            Value::Null => format!("{} IS NULL", d.quote_ident(col)),
            v => format!("{} = {}", d.quote_ident(col), d.render_literal(v)),
        })
        .collect();
    Ok(parts.join(" AND "))
}

fn plan_one(
    d: &dyn SqlDialect,
    t: &TableRef,
    edit: &RowEdit,
    only: bool,
) -> NcResult<PlannedStatement> {
    let table = d.qualified(t);
    // Postgres `UPDATE ONLY` / `DELETE FROM ONLY`: the table's own rows,
    // never those of its inheritance children.
    let target = if only && d.flavor() == SqlFlavor::Postgres {
        format!("ONLY {table}")
    } else {
        table.clone()
    };
    let (sql, expect_affected) = match edit {
        RowEdit::Update { key, changes } => {
            let wh = where_clause(d, key)?;
            if changes.is_empty() {
                return Err(NcError::new(codes::EDIT_NO_CHANGES));
            }
            let set: Vec<String> = changes
                .iter()
                .map(|(c, v)| format!("{} = {}", d.quote_ident(c), d.render_literal(v)))
                .collect();
            (
                format!("UPDATE {target} SET {} WHERE {wh}", set.join(", ")),
                Some(1),
            )
        }
        RowEdit::Insert { values } if values.is_empty() => {
            let sql = match d.flavor() {
                SqlFlavor::MySql => format!("INSERT INTO {table} () VALUES ()"),
                SqlFlavor::Postgres => format!("INSERT INTO {table} DEFAULT VALUES"),
            };
            (sql, None)
        }
        RowEdit::Insert { values } => {
            let cols: Vec<String> = values.iter().map(|(c, _)| d.quote_ident(c)).collect();
            let vals: Vec<String> = values.iter().map(|(_, v)| d.render_literal(v)).collect();
            (
                format!(
                    "INSERT INTO {table} ({}) VALUES ({})",
                    cols.join(", "),
                    vals.join(", ")
                ),
                None,
            )
        }
        RowEdit::Delete { key } => (
            format!("DELETE FROM {target} WHERE {}", where_clause(d, key)?),
            Some(1),
        ),
    };
    Ok(PlannedStatement {
        sql,
        expect_affected,
    })
}

pub fn plan_edits(
    d: &dyn SqlDialect,
    t: &TableRef,
    edits: &[RowEdit],
) -> NcResult<Vec<PlannedStatement>> {
    plan_edits_only(d, t, edits, false)
}

/// Like [`plan_edits`]; with `only`, Postgres `UPDATE` / `DELETE` touch
/// only the table's own rows (`ONLY t`), as a result read `FROM ONLY t`
/// shows them. No effect on MySQL.
pub fn plan_edits_only(
    d: &dyn SqlDialect,
    t: &TableRef,
    edits: &[RowEdit],
    only: bool,
) -> NcResult<Vec<PlannedStatement>> {
    edits.iter().map(|e| plan_one(d, t, e, only)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TestDialect;

    fn table(name: &str) -> TableRef {
        TableRef {
            database: "shop".into(),
            schema: Some("public".into()),
            name: name.into(),
        }
    }

    fn kv(k: &str, v: Value) -> (String, Value) {
        (k.into(), v)
    }

    #[test]
    fn plan_edits_update_uses_key_where_and_expects_one() {
        let plan = plan_edits(
            &TestDialect(SqlFlavor::MySql),
            &table("users"),
            &[
                RowEdit::Update {
                    key: vec![
                        kv("id", Value::Int(7)),
                        kv("tenant", Value::Text("x".into())),
                    ],
                    changes: vec![
                        kv("name", Value::Text("Bob".into())),
                        kv("age", Value::Int(3)),
                    ],
                },
                RowEdit::Insert {
                    values: vec![kv("id", Value::Int(8)), kv("name", Value::Null)],
                },
                RowEdit::Delete {
                    key: vec![kv("id", Value::Int(9))],
                },
            ],
        )
        .unwrap();
        assert_eq!(
            plan,
            vec![
                PlannedStatement {
                    sql: "UPDATE `shop`.`users` SET `name` = 'Bob', `age` = 3 \
                          WHERE `id` = 7 AND `tenant` = 'x'"
                        .into(),
                    expect_affected: Some(1),
                },
                PlannedStatement {
                    sql: "INSERT INTO `shop`.`users` (`id`, `name`) VALUES (8, NULL)".into(),
                    expect_affected: None,
                },
                PlannedStatement {
                    sql: "DELETE FROM `shop`.`users` WHERE `id` = 9".into(),
                    expect_affected: Some(1),
                },
            ]
        );
    }

    #[test]
    fn plan_edits_null_key_uses_is_null() {
        let plan = plan_edits(
            &TestDialect(SqlFlavor::Postgres),
            &table("t"),
            &[
                RowEdit::Update {
                    key: vec![kv("a", Value::Null), kv("b", Value::Int(1))],
                    changes: vec![kv("c", Value::Int(2))],
                },
                RowEdit::Delete {
                    key: vec![kv("a", Value::Null)],
                },
            ],
        )
        .unwrap();
        assert_eq!(
            plan[0].sql,
            "UPDATE \"public\".\"t\" SET \"c\" = 2 WHERE \"a\" IS NULL AND \"b\" = 1"
        );
        assert_eq!(
            plan[1].sql,
            "DELETE FROM \"public\".\"t\" WHERE \"a\" IS NULL"
        );
    }

    #[test]
    fn plan_edits_missing_key_errors() {
        let d = TestDialect(SqlFlavor::MySql);
        for edit in [
            RowEdit::Update {
                key: vec![],
                changes: vec![kv("a", Value::Int(1))],
            },
            RowEdit::Delete { key: vec![] },
        ] {
            let err = plan_edits(&d, &table("t"), &[edit]).unwrap_err();
            assert_eq!(err.code, codes::EDIT_MISSING_KEY);
        }
    }

    #[test]
    fn plan_edits_update_without_changes_errors() {
        let err = plan_edits(
            &TestDialect(SqlFlavor::MySql),
            &table("t"),
            &[RowEdit::Update {
                key: vec![kv("id", Value::Int(1))],
                changes: vec![],
            }],
        )
        .unwrap_err();
        assert_eq!(err.code, codes::EDIT_NO_CHANGES);
    }

    #[test]
    fn plan_edits_insert_without_values_uses_defaults() {
        let edit = [RowEdit::Insert { values: vec![] }];
        let my = plan_edits(&TestDialect(SqlFlavor::MySql), &table("t"), &edit).unwrap();
        assert_eq!(my[0].sql, "INSERT INTO `shop`.`t` () VALUES ()");
        let pg = plan_edits(&TestDialect(SqlFlavor::Postgres), &table("t"), &edit).unwrap();
        assert_eq!(pg[0].sql, "INSERT INTO \"public\".\"t\" DEFAULT VALUES");
    }

    #[test]
    fn plan_edits_quotes_weird_identifiers() {
        let edits = [RowEdit::Update {
            key: vec![kv("my-col", Value::Int(1))],
            changes: vec![
                kv("tên khách", Value::Text("An".into())),
                kv("a`b", Value::Int(1)),
                kv("a\"b", Value::Int(2)),
            ],
        }];
        let my = plan_edits(&TestDialect(SqlFlavor::MySql), &table("order"), &edits).unwrap();
        assert_eq!(
            my[0].sql,
            "UPDATE `shop`.`order` SET `tên khách` = 'An', `a``b` = 1, `a\"b` = 2 \
             WHERE `my-col` = 1"
        );
        let pg = plan_edits(&TestDialect(SqlFlavor::Postgres), &table("order"), &edits).unwrap();
        assert_eq!(
            pg[0].sql,
            "UPDATE \"public\".\"order\" SET \"tên khách\" = 'An', \"a`b\" = 1, \"a\"\"b\" = 2 \
             WHERE \"my-col\" = 1"
        );
        let ins = [RowEdit::Insert {
            values: vec![kv("a`b", Value::Int(1)), kv("a\"b", Value::Int(2))],
        }];
        let my = plan_edits(&TestDialect(SqlFlavor::MySql), &table("order"), &ins).unwrap();
        assert_eq!(
            my[0].sql,
            "INSERT INTO `shop`.`order` (`a``b`, `a\"b`) VALUES (1, 2)"
        );
    }

    #[test]
    fn plan_edits_literal_escaping() {
        let edits = [RowEdit::Update {
            key: vec![kv("id", Value::Int(1))],
            changes: vec![kv("name", Value::Text("O'Reilly\\".into()))],
        }];
        let my = plan_edits(&TestDialect(SqlFlavor::MySql), &table("t"), &edits).unwrap();
        assert!(my[0].sql.contains(r"SET `name` = 'O\'Reilly\\' WHERE"));
        let pg = plan_edits(&TestDialect(SqlFlavor::Postgres), &table("t"), &edits).unwrap();
        assert!(pg[0].sql.contains(r#"SET "name" = 'O''Reilly\' WHERE"#));
    }

    #[test]
    fn plan_edits_only_uses_only_on_postgres() {
        let edits = [
            RowEdit::Update {
                key: vec![kv("id", Value::Int(1))],
                changes: vec![kv("a", Value::Int(2))],
            },
            RowEdit::Delete {
                key: vec![kv("id", Value::Int(1))],
            },
            RowEdit::Insert {
                values: vec![kv("a", Value::Int(3))],
            },
        ];
        let pg =
            plan_edits_only(&TestDialect(SqlFlavor::Postgres), &table("t"), &edits, true).unwrap();
        assert_eq!(
            pg[0].sql,
            "UPDATE ONLY \"public\".\"t\" SET \"a\" = 2 WHERE \"id\" = 1"
        );
        assert_eq!(
            pg[1].sql,
            "DELETE FROM ONLY \"public\".\"t\" WHERE \"id\" = 1"
        );
        assert_eq!(pg[2].sql, "INSERT INTO \"public\".\"t\" (\"a\") VALUES (3)");
        let my =
            plan_edits_only(&TestDialect(SqlFlavor::MySql), &table("t"), &edits, true).unwrap();
        assert_eq!(my[1].sql, "DELETE FROM `shop`.`t` WHERE `id` = 1");
    }

    #[test]
    fn plan_edits_empty_input_is_empty_plan() {
        assert!(
            plan_edits(&TestDialect(SqlFlavor::MySql), &table("t"), &[])
                .unwrap()
                .is_empty()
        );
    }
}
