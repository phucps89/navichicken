//! Paged `SELECT` generation for the table data viewer.
//!
//! `ColumnFilter` and `PageRequest` hold [`Value`], which is not `Serialize`, so they
//! carry no serde derives; the IPC layer maps its own DTOs onto them. `SortSpec` and
//! `FilterOp` hold no `Value` and can cross IPC directly.

use crate::driver::SqlDialect;
use crate::error::{NcError, NcResult, codes};
use crate::schema::TableRef;
use crate::value::Value;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct SortSpec {
    pub column: String,
    pub desc: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub enum FilterOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Like,
    IsNull,
    IsNotNull,
    /// `col IN (..)` over [`ColumnFilter::values`].
    In,
    /// `col NOT IN (..)` over [`ColumnFilter::values`].
    NotIn,
}

/// Most values an `IN` / `NOT IN` filter may list.
pub const MAX_FILTER_VALUES: usize = 1000;

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnFilter {
    pub column: String,
    pub op: FilterOp,
    /// Ignored by `IsNull` / `IsNotNull`, `In` and `NotIn`.
    pub value: Option<Value>,
    /// The list of `In` / `NotIn` (at most [`MAX_FILTER_VALUES`]); ignored by
    /// the other operators.
    pub values: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PageRequest {
    pub offset: u64,
    pub limit: u32,
    pub sort: Vec<SortSpec>,
    pub filters: Vec<ColumnFilter>,
    /// User-typed WHERE body; wrapped in parentheses. Blank is ignored.
    pub raw_where: Option<String>,
}

/// `col IN (..)` / `col NOT IN (..)`, every value a dialect literal. An empty
/// list never matches (`paging.filter_value_required`); NULL in a `NOT IN`
/// list makes it match nothing (`paging.not_in_null`), while in an `IN` list
/// it matches nothing itself and is dropped.
fn list_sql(d: &dyn SqlDialect, f: &ColumnFilter, not: bool) -> NcResult<String> {
    let err = |code: &str| NcError::new(code).with_param("column", &f.column);
    if f.values.len() > MAX_FILTER_VALUES {
        return Err(err(codes::PAGING_FILTER_TOO_MANY_VALUES).with_param("max", MAX_FILTER_VALUES));
    }
    if not && f.values.iter().any(|v| matches!(v, Value::Null)) {
        return Err(err(codes::PAGING_NOT_IN_NULL));
    }
    let literals: Vec<String> = f
        .values
        .iter()
        .filter(|v| !matches!(v, Value::Null))
        .map(|v| d.render_literal(v))
        .collect();
    if literals.is_empty() {
        return Err(err(codes::PAGING_FILTER_VALUE_REQUIRED));
    }
    let op = if not { "NOT IN" } else { "IN" };
    Ok(format!(
        "{} {op} ({})",
        d.quote_ident(&f.column),
        literals.join(", ")
    ))
}

fn filter_sql(d: &dyn SqlDialect, f: &ColumnFilter) -> NcResult<String> {
    match f.op {
        FilterOp::In => return list_sql(d, f, false),
        FilterOp::NotIn => return list_sql(d, f, true),
        _ => {}
    }
    let col = d.quote_ident(&f.column);
    let null = Value::Null;
    let value = f.value.as_ref().unwrap_or(&null);
    // `= NULL` / `<> NULL` never match; treat them as the null tests the user meant.
    let is_null = matches!(value, Value::Null);
    let cmp = |op: &str| {
        if is_null {
            // `col < NULL` is never true: the filter needs a value.
            return Err(
                NcError::new(codes::PAGING_FILTER_VALUE_REQUIRED).with_param("column", &f.column)
            );
        }
        Ok(format!("{col} {op} {}", d.render_literal(value)))
    };
    match f.op {
        FilterOp::IsNull => Ok(format!("{col} IS NULL")),
        FilterOp::IsNotNull => Ok(format!("{col} IS NOT NULL")),
        FilterOp::Eq if is_null => Ok(format!("{col} IS NULL")),
        FilterOp::Ne if is_null => Ok(format!("{col} IS NOT NULL")),
        FilterOp::Eq => cmp("="),
        FilterOp::Ne => cmp("<>"),
        FilterOp::Lt => cmp("<"),
        FilterOp::Le => cmp("<="),
        FilterOp::Gt => cmp(">"),
        FilterOp::Ge => cmp(">="),
        FilterOp::Like => cmp("LIKE"),
        FilterOp::In | FilterOp::NotIn => unreachable!("handled by list_sql"),
    }
}

/// ` WHERE ..` for the filters and the raw `WHERE` body (empty when there is
/// neither).
fn where_sql(
    d: &dyn SqlDialect,
    filters: &[ColumnFilter],
    raw_where: Option<&str>,
) -> NcResult<String> {
    let mut conds = filters
        .iter()
        .map(|f| filter_sql(d, f))
        .collect::<NcResult<Vec<_>>>()?;
    if let Some(raw) = raw_where.map(str::trim)
        && !raw.is_empty()
    {
        // A line comment (`--`, MySQL `#`) must not swallow the closing
        // parenthesis, ORDER BY and LIMIT: end the body on its own line.
        let close = if raw.contains("--") || raw.contains('#') {
            "\n)"
        } else {
            ")"
        };
        conds.push(format!("({raw}{close}"));
    }
    Ok(if conds.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conds.join(" AND "))
    })
}

/// The `SELECT` for one page. Fails with `paging.filter_value_required` when a
/// comparison filter (`<`, `<=`, `>`, `>=`, `LIKE`) has no value or a NULL one.
pub fn build_paged_select(d: &dyn SqlDialect, t: &TableRef, req: &PageRequest) -> NcResult<String> {
    let mut sql = format!("SELECT * FROM {}", d.qualified(t));
    sql.push_str(&where_sql(d, &req.filters, req.raw_where.as_deref())?);

    if !req.sort.is_empty() {
        let parts: Vec<String> = req
            .sort
            .iter()
            .map(|s| {
                format!(
                    "{} {}",
                    d.quote_ident(&s.column),
                    if s.desc { "DESC" } else { "ASC" }
                )
            })
            .collect();
        sql.push_str(" ORDER BY ");
        sql.push_str(&parts.join(", "));
    }

    sql.push_str(&format!(" LIMIT {} OFFSET {}", req.limit, req.offset));
    Ok(sql)
}

/// `SELECT COUNT(*)` over the rows the same filters select (same errors as
/// [`build_paged_select`]).
pub fn build_count_select(
    d: &dyn SqlDialect,
    t: &TableRef,
    filters: &[ColumnFilter],
    raw_where: Option<&str>,
) -> NcResult<String> {
    Ok(format!(
        "SELECT COUNT(*) FROM {}{}",
        d.qualified(t),
        where_sql(d, filters, raw_where)?
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::SqlFlavor;
    use crate::testutil::TestDialect;

    fn table() -> TableRef {
        TableRef {
            database: "shop".into(),
            schema: Some("public".into()),
            name: "order".into(),
        }
    }

    fn filter(column: &str, op: FilterOp, value: Option<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            value,
            values: Vec::new(),
        }
    }

    fn list(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            value: None,
            values,
        }
    }

    #[test]
    fn paged_select_with_sort_filters_and_raw_where() {
        let req = PageRequest {
            offset: 1000,
            limit: 500,
            sort: vec![
                SortSpec {
                    column: "name".into(),
                    desc: false,
                },
                SortSpec {
                    column: "id".into(),
                    desc: true,
                },
            ],
            filters: vec![
                filter("age", FilterOp::Ge, Some(Value::Int(18))),
                filter("name", FilterOp::Like, Some(Value::Text("A%".into()))),
                filter("deleted_at", FilterOp::IsNull, None),
                filter("x", FilterOp::IsNotNull, Some(Value::Int(1))),
            ],
            raw_where: Some("a = 1 OR b = 2".into()),
        };
        assert_eq!(
            build_paged_select(&TestDialect(SqlFlavor::MySql), &table(), &req).unwrap(),
            "SELECT * FROM `shop`.`order` WHERE `age` >= 18 AND `name` LIKE 'A%' \
             AND `deleted_at` IS NULL AND `x` IS NOT NULL AND (a = 1 OR b = 2) \
             ORDER BY `name` ASC, `id` DESC LIMIT 500 OFFSET 1000"
        );
        assert_eq!(
            build_paged_select(&TestDialect(SqlFlavor::Postgres), &table(), &req).unwrap(),
            "SELECT * FROM \"public\".\"order\" WHERE \"age\" >= 18 AND \"name\" LIKE 'A%' \
             AND \"deleted_at\" IS NULL AND \"x\" IS NOT NULL AND (a = 1 OR b = 2) \
             ORDER BY \"name\" ASC, \"id\" DESC LIMIT 500 OFFSET 1000"
        );
    }

    #[test]
    fn count_select_uses_the_same_where() {
        let d = TestDialect(SqlFlavor::MySql);
        assert_eq!(
            build_count_select(
                &d,
                &table(),
                &[filter("tên", FilterOp::Eq, Some(Value::Text("A".into())))],
                Some("a = 1"),
            )
            .unwrap(),
            "SELECT COUNT(*) FROM `shop`.`order` WHERE `tên` = 'A' AND (a = 1)"
        );
        assert_eq!(
            build_count_select(&d, &table(), &[], Some("  ")).unwrap(),
            "SELECT COUNT(*) FROM `shop`.`order`"
        );
    }

    #[test]
    fn raw_where_line_comment_cannot_swallow_the_limit() {
        let req = PageRequest {
            offset: 0,
            limit: 5,
            sort: vec![],
            filters: vec![],
            raw_where: Some("a = 1 -- note".into()),
        };
        assert_eq!(
            build_paged_select(&TestDialect(SqlFlavor::MySql), &table(), &req).unwrap(),
            "SELECT * FROM `shop`.`order` WHERE (a = 1 -- note\n) LIMIT 5 OFFSET 0"
        );
    }

    #[test]
    fn paged_select_plain_and_blank_raw_where() {
        let req = PageRequest {
            offset: 0,
            limit: 10,
            sort: vec![],
            filters: vec![],
            raw_where: Some("   ".into()),
        };
        assert_eq!(
            build_paged_select(&TestDialect(SqlFlavor::Postgres), &table(), &req).unwrap(),
            "SELECT * FROM \"public\".\"order\" LIMIT 10 OFFSET 0"
        );
    }

    #[test]
    fn paged_select_quotes_weird_columns_and_null_comparisons() {
        let req = PageRequest {
            offset: 0,
            limit: 5,
            sort: vec![SortSpec {
                column: "a`b".into(),
                desc: false,
            }],
            filters: vec![
                filter("tên khách", FilterOp::Eq, Some(Value::Null)),
                filter("my-col", FilterOp::Ne, Some(Value::Null)),
                filter("c", FilterOp::Lt, Some(Value::Int(1))),
                filter("c", FilterOp::Le, Some(Value::Int(1))),
                filter("c", FilterOp::Gt, Some(Value::Int(1))),
                filter("c", FilterOp::Ne, None),
            ],
            raw_where: None,
        };
        assert_eq!(
            build_paged_select(&TestDialect(SqlFlavor::MySql), &table(), &req).unwrap(),
            "SELECT * FROM `shop`.`order` WHERE `tên khách` IS NULL AND `my-col` IS NOT NULL \
             AND `c` < 1 AND `c` <= 1 AND `c` > 1 AND `c` IS NOT NULL \
             ORDER BY `a``b` ASC LIMIT 5 OFFSET 0"
        );
    }

    #[test]
    fn comparison_filter_without_value_is_an_error() {
        let d = TestDialect(SqlFlavor::Postgres);
        for op in [
            FilterOp::Lt,
            FilterOp::Le,
            FilterOp::Gt,
            FilterOp::Ge,
            FilterOp::Like,
        ] {
            for value in [None, Some(Value::Null)] {
                let req = PageRequest {
                    offset: 0,
                    limit: 5,
                    sort: vec![],
                    filters: vec![filter("tên", op, value.clone())],
                    raw_where: None,
                };
                let err = build_paged_select(&d, &table(), &req).unwrap_err();
                assert_eq!(err.code, codes::PAGING_FILTER_VALUE_REQUIRED, "{op:?}");
                assert_eq!(err.params["column"], "tên");
                let err = build_count_select(&d, &table(), &req.filters, None).unwrap_err();
                assert_eq!(err.code, codes::PAGING_FILTER_VALUE_REQUIRED, "{op:?}");
            }
        }
    }

    #[test]
    fn in_and_not_in_render_dialect_literals() {
        let nasty = Value::Text("O'Reilly\\".into());
        let filters = vec![
            list(
                "tên",
                FilterOp::In,
                vec![nasty.clone(), Value::Int(3), Value::Null],
            ),
            list("a`b\"c", FilterOp::NotIn, vec![Value::Text("x".into())]),
        ];
        let d = TestDialect(SqlFlavor::MySql);
        assert_eq!(
            build_count_select(&d, &table(), &filters, None).unwrap(),
            format!(
                "SELECT COUNT(*) FROM `shop`.`order` WHERE `tên` IN ({}, 3) AND `a``b\"c` NOT IN ('x')",
                d.render_literal(&nasty)
            )
        );
        let d = TestDialect(SqlFlavor::Postgres);
        let req = PageRequest {
            offset: 0,
            limit: 5,
            sort: vec![],
            filters,
            raw_where: None,
        };
        assert_eq!(
            build_paged_select(&d, &table(), &req).unwrap(),
            format!(
                "SELECT * FROM \"public\".\"order\" WHERE \"tên\" IN ({}, 3) \
                 AND \"a`b\"\"c\" NOT IN ('x') LIMIT 5 OFFSET 0",
                d.render_literal(&nasty)
            )
        );
    }

    #[test]
    fn in_list_errors() {
        let d = TestDialect(SqlFlavor::MySql);
        let code = |f: ColumnFilter| {
            build_count_select(&d, &table(), &[f], None)
                .unwrap_err()
                .code
        };
        for op in [FilterOp::In, FilterOp::NotIn] {
            assert_eq!(
                code(list("c", op, vec![])),
                codes::PAGING_FILTER_VALUE_REQUIRED
            );
            let too_many = vec![Value::Int(1); MAX_FILTER_VALUES + 1];
            assert_eq!(
                code(list("c", op, too_many)),
                codes::PAGING_FILTER_TOO_MANY_VALUES
            );
            let max = vec![Value::Int(1); MAX_FILTER_VALUES];
            assert!(build_count_select(&d, &table(), &[list("c", op, max)], None).is_ok());
        }
        // NULL never matches in an IN list: dropped; a list of only NULLs is empty.
        assert_eq!(
            code(list("c", FilterOp::In, vec![Value::Null])),
            codes::PAGING_FILTER_VALUE_REQUIRED
        );
        // NOT IN with a NULL matches no row at all.
        let e = build_count_select(
            &d,
            &table(),
            &[list("c", FilterOp::NotIn, vec![Value::Int(1), Value::Null])],
            None,
        )
        .unwrap_err();
        assert_eq!(e.code, codes::PAGING_NOT_IN_NULL);
        assert_eq!(e.params["column"], "c");
    }
}
