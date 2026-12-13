//! Table data commands: pages of a table, row count, grid edits (preview
//! and apply). Thin wrappers over [`crate::engine::data`], where the safety
//! gate lives.
//!
//! The grid sends its own shapes ([`PageRequestInput`], [`RowEditInput`]):
//! values the user typed are [`CellInput`] text, cast by the server; the key
//! of an edited row is the original [`IpcValue`]s of its key columns as the
//! grid received them, turned back into [`Value`]s here. A key value the
//! grid only has as a preview cannot name a row (`edit.key_value_truncated`).

use crate::engine::{ApplyOutcome, TablePage};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime};
use nc_core::{
    ColumnFilter, ConnectionId, FilterOp, IpcValue, NcError, NcResult, PageRequest, RowEdit,
    SortSpec, TableRef, Value, codes,
};
use serde::Deserialize;
use specta::Type;
use tauri::State;

/// A value typed in the grid: text the server casts to the column's type,
/// or NULL.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Type)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum CellInput {
    Null,
    Text(String),
}

impl From<CellInput> for Value {
    fn from(c: CellInput) -> Self {
        match c {
            CellInput::Null => Value::Null,
            CellInput::Text(t) => Value::Text(t),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Type)]
pub struct ColumnFilterInput {
    pub column: String,
    pub op: FilterOp,
    /// Ignored by `IsNull` / `IsNotNull`, `In` and `NotIn`.
    pub value: Option<CellInput>,
    /// The list of `In` / `NotIn` (at most 1,000 values); ignored by the
    /// other operators.
    #[serde(default)]
    pub values: Vec<CellInput>,
}

impl From<ColumnFilterInput> for ColumnFilter {
    fn from(f: ColumnFilterInput) -> Self {
        Self {
            column: f.column,
            op: f.op,
            value: f.value.map(Value::from),
            values: f.values.into_iter().map(Value::from).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Type)]
pub struct PageRequestInput {
    pub offset: u64,
    pub limit: u32,
    pub sort: Vec<SortSpec>,
    pub filters: Vec<ColumnFilterInput>,
    /// A `WHERE` body typed by the user (must keep the query a plain read).
    pub raw_where: Option<String>,
}

impl From<PageRequestInput> for PageRequest {
    fn from(r: PageRequestInput) -> Self {
        Self {
            offset: r.offset,
            limit: r.limit,
            sort: r.sort,
            filters: r.filters.into_iter().map(ColumnFilter::from).collect(),
            raw_where: r.raw_where,
        }
    }
}

/// A key column of an edited row and its value as the grid received it.
#[derive(Debug, Clone, PartialEq, Deserialize, Type)]
pub struct KeyValueInput {
    /// The table's column name (the source column, never a display alias).
    pub column: String,
    pub value: IpcValue,
}

/// A column set to a typed value.
#[derive(Debug, Clone, PartialEq, Deserialize, Type)]
pub struct CellChangeInput {
    pub column: String,
    pub value: CellInput,
}

/// One pending grid change.
#[derive(Debug, Clone, PartialEq, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RowEditInput {
    Update {
        key: Vec<KeyValueInput>,
        changes: Vec<CellChangeInput>,
    },
    Insert {
        values: Vec<CellChangeInput>,
    },
    Delete {
        key: Vec<KeyValueInput>,
    },
}

fn changes(cells: Vec<CellChangeInput>) -> Vec<(String, Value)> {
    cells
        .into_iter()
        .map(|c| (c.column, c.value.into()))
        .collect()
}

fn key(cells: Vec<KeyValueInput>) -> NcResult<Vec<(String, Value)>> {
    cells
        .into_iter()
        .map(|c| Ok((c.column, key_value(c.value)?)))
        .collect()
}

impl TryFrom<RowEditInput> for RowEdit {
    type Error = NcError;

    fn try_from(e: RowEditInput) -> NcResult<Self> {
        Ok(match e {
            RowEditInput::Update { key: k, changes: c } => RowEdit::Update {
                key: key(k)?,
                changes: changes(c),
            },
            RowEditInput::Insert { values } => RowEdit::Insert {
                values: changes(values),
            },
            RowEditInput::Delete { key: k } => RowEdit::Delete { key: key(k)? },
        })
    }
}

fn row_edits(edits: Vec<RowEditInput>) -> NcResult<Vec<RowEdit>> {
    edits.into_iter().map(RowEdit::try_from).collect()
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || !hex.is_ascii() {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

/// A key value back as the [`Value`] it was sent from, so its literal
/// matches the stored value. Previews are refused
/// (`edit.key_value_truncated`); text that does not parse back stays text
/// (an untyped literal the server compares as the column's type).
pub fn key_value(v: IpcValue) -> NcResult<Value> {
    Ok(match v {
        IpcValue::Null => Value::Null,
        IpcValue::Bool(b) => Value::Bool(b),
        IpcValue::Int(i) => Value::Int(i),
        IpcValue::BigInt(s) | IpcValue::Decimal(s) => Value::Decimal(s),
        IpcValue::Float(f) => Value::Float(f),
        IpcValue::Text(s) | IpcValue::Json(s) | IpcValue::Uuid(s) => Value::Text(s),
        IpcValue::TextPreview { .. } | IpcValue::BytesPreview { .. } => {
            return Err(NcError::new(codes::EDIT_KEY_VALUE_TRUNCATED));
        }
        IpcValue::Bytes { hex } => match decode_hex(&hex) {
            Some(bytes) => Value::Bytes(bytes),
            None => {
                return Err(NcError::new(codes::APP_INTERNAL).with_detail("invalid hex key value"));
            }
        },
        IpcValue::Date(s) => {
            NaiveDate::parse_from_str(&s, "%Y-%m-%d").map_or(Value::Text(s), Value::Date)
        }
        IpcValue::Time(s) => {
            NaiveTime::parse_from_str(&s, "%H:%M:%S%.f").map_or(Value::Text(s), Value::Time)
        }
        IpcValue::DateTime(s) => NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f")
            .map_or(Value::Text(s), Value::DateTime),
        IpcValue::Timestamp(s) => {
            DateTime::parse_from_rfc3339(&s).map_or(Value::Text(s), Value::Timestamp)
        }
        IpcValue::Array(items) => {
            Value::Array(items.into_iter().map(key_value).collect::<NcResult<_>>()?)
        }
        IpcValue::Other { type_name, text } => Value::Other { type_name, text },
    })
}

/// One page of a table (`limit` rows from `offset`, sorted and filtered on
/// the server) on the connection's data session.
#[tauri::command]
pub async fn open_table_page(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    table: TableRef,
    req: PageRequestInput,
) -> Result<TablePage, IpcError> {
    Ok(state
        .engine
        .open_table_page(conn_id, &table, req.into())
        .await?)
}

/// The number of rows the filters select (only when the user asks).
#[tauri::command]
pub async fn count_rows(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    table: TableRef,
    filters: Vec<ColumnFilterInput>,
    raw_where: Option<String>,
) -> Result<u64, IpcError> {
    let filters: Vec<ColumnFilter> = filters.into_iter().map(ColumnFilter::from).collect();
    Ok(state
        .engine
        .count_rows(conn_id, &table, &filters, raw_where.as_deref())
        .await?)
}

/// The statements applying `edits` would run. `only`: the rows were read
/// with Postgres `FROM ONLY` (the result's `from_only`).
#[tauri::command]
pub async fn preview_edits(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    table: TableRef,
    edits: Vec<RowEditInput>,
    only: bool,
) -> Result<Vec<String>, IpcError> {
    let edits = row_edits(edits)?;
    Ok(state
        .engine
        .preview_edits(conn_id, &table, &edits, only)
        .await?)
}

/// Applies `edits` in one transaction, through the safety gate (`only` as
/// for [`preview_edits`]).
#[tauri::command]
pub async fn apply_edits(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    table: TableRef,
    edits: Vec<RowEditInput>,
    only: bool,
    confirm_token: Option<String>,
) -> Result<ApplyOutcome, IpcError> {
    let edits = row_edits(edits)?;
    Ok(state
        .engine
        .apply_edits(conn_id, &table, &edits, only, confirm_token)
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_arrive_as_the_grid_sends_them() {
        let input: Vec<RowEditInput> = serde_json::from_value(serde_json::json!([
            {"kind": "update",
             "key": [{"column": "id", "value": {"t": "int", "v": 7}}],
             "changes": [{"column": "id", "value": {"t": "text", "v": "8"}},
                         {"column": "note", "value": {"t": "null"}}]},
            {"kind": "insert", "values": []},
            {"kind": "delete", "key": [{"column": "k", "value": {"t": "big_int", "v": "9007199254740993"}}]},
        ]))
        .unwrap();
        assert_eq!(
            row_edits(input).unwrap(),
            vec![
                RowEdit::Update {
                    key: vec![("id".into(), Value::Int(7))],
                    changes: vec![
                        ("id".into(), Value::Text("8".into())),
                        ("note".into(), Value::Null),
                    ],
                },
                RowEdit::Insert { values: vec![] },
                RowEdit::Delete {
                    key: vec![("k".into(), Value::Decimal("9007199254740993".into()))],
                },
            ]
        );
        let req: PageRequestInput = serde_json::from_value(serde_json::json!({
            "offset": 0, "limit": 500, "sort": [{"column": "a", "desc": true}],
            "filters": [{"column": "b", "op": "IsNull", "value": null},
                        {"column": "c", "op": "Like", "value": {"t": "text", "v": "x%"}}],
            "raw_where": null,
        }))
        .unwrap();
        let req = PageRequest::from(req);
        assert_eq!(req.filters[1].value, Some(Value::Text("x%".into())));
        assert_eq!(req.filters[0].value, None);
    }

    #[test]
    fn key_values_round_trip_from_ipc() {
        use chrono::{NaiveDate, NaiveTime};
        let samples = [
            Value::Null,
            Value::Bool(true),
            Value::Int(-3),
            Value::Decimal("12.50".into()),
            Value::Float(0.25),
            Value::Bytes(vec![0, 0xff, 0x10]),
            Value::Date(NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()),
            Value::Time(NaiveTime::from_hms_micro_opt(1, 2, 3, 500).unwrap()),
            Value::Time(NaiveTime::from_hms_opt(23, 0, 0).unwrap()),
            Value::DateTime(
                NaiveDate::from_ymd_opt(2026, 1, 2)
                    .unwrap()
                    .and_hms_milli_opt(3, 4, 5, 600)
                    .unwrap(),
            ),
            Value::Timestamp(DateTime::parse_from_rfc3339("2026-12-12T01:02:03.5+07:00").unwrap()),
            Value::Array(vec![Value::Int(1), Value::Null]),
            Value::Other {
                type_name: "inet".into(),
                text: "10.0.0.1".into(),
            },
        ];
        for v in samples {
            assert_eq!(key_value(v.to_ipc()).unwrap(), v);
        }
        // Big integers keep every digit (as a decimal literal).
        assert_eq!(
            key_value(Value::UInt(u64::MAX).to_ipc()).unwrap(),
            Value::Decimal(u64::MAX.to_string())
        );
        // JSON and UUID keys are compared as text literals.
        assert_eq!(
            key_value(IpcValue::Uuid(
                "00000000-0000-0000-0000-000000000000".into()
            ))
            .unwrap(),
            Value::Text("00000000-0000-0000-0000-000000000000".into())
        );
    }

    #[test]
    fn truncated_key_values_are_refused() {
        for v in [
            Value::Text("k".repeat(70_000)).to_ipc(),
            Value::Bytes(vec![1; 2000]).to_ipc(),
            IpcValue::Array(vec![Value::Text("k".repeat(70_000)).to_ipc()]),
        ] {
            assert_eq!(
                key_value(v).unwrap_err().code,
                codes::EDIT_KEY_VALUE_TRUNCATED
            );
        }
        let edit = RowEditInput::Delete {
            key: vec![KeyValueInput {
                column: "id".into(),
                value: Value::Text("k".repeat(70_000)).to_ipc(),
            }],
        };
        assert_eq!(
            RowEdit::try_from(edit).unwrap_err().code,
            codes::EDIT_KEY_VALUE_TRUNCATED
        );
        assert_eq!(
            key_value(IpcValue::Bytes { hex: "zz".into() })
                .unwrap_err()
                .code,
            codes::APP_INTERNAL
        );
    }
}
