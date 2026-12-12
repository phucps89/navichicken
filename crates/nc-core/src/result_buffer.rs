//! Bounded in-memory buffer of query results, paged out to the frontend.
//!
//! Both caps apply to the whole buffer (all results of one statement). Once a cap
//! is hit the buffer is full: the current result is marked `truncated`, and every
//! later event is ignored and answered with `Break`.

use crate::exec::{ColumnMeta, ExecEvent, ExecSink};
use crate::value::Value;
use std::ops::ControlFlow;

/// Default row cap of one buffer.
pub const DEFAULT_MAX_ROWS: usize = 100_000;
/// Default byte cap of one buffer (approximate, see [`Value::approx_size`]).
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BufferedResult {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<Value>>,
    pub affected: Option<u64>,
    pub last_insert_id: Option<u64>,
    /// Rows were dropped because a cap was hit.
    pub truncated: bool,
    /// `ResultEnd` was received for this result.
    pub complete: bool,
}

#[derive(Debug)]
pub struct ResultBuffer {
    max_rows: usize,
    max_bytes: usize,
    rows: usize,
    bytes: usize,
    full: bool,
    /// Whether the last result is still receiving rows.
    open: bool,
    results: Vec<BufferedResult>,
}

impl ResultBuffer {
    pub fn new(max_rows: usize, max_bytes: usize) -> Self {
        Self {
            max_rows,
            max_bytes,
            rows: 0,
            bytes: 0,
            full: false,
            open: false,
            results: Vec::new(),
        }
    }

    pub fn results(&self) -> &[BufferedResult] {
        &self.results
    }

    pub fn into_results(self) -> Vec<BufferedResult> {
        self.results
    }

    /// Up to `limit` rows of result `result_index` starting at `offset`; empty when
    /// out of range.
    pub fn page(&self, result_index: usize, offset: usize, limit: usize) -> &[Vec<Value>] {
        let Some(rows) = self.results.get(result_index).map(|r| r.rows.as_slice()) else {
            return &[];
        };
        let start = offset.min(rows.len());
        let end = start.saturating_add(limit).min(rows.len());
        &rows[start..end]
    }

    fn open_result(&mut self) -> &mut BufferedResult {
        if !self.open {
            self.results.push(BufferedResult::default());
            self.open = true;
        }
        self.results.last_mut().expect("a result was just opened")
    }

    fn push_rows(&mut self, batch: Vec<Vec<Value>>) -> ControlFlow<()> {
        let (max_rows, max_bytes) = (self.max_rows, self.max_bytes);
        let (mut rows, mut bytes) = (self.rows, self.bytes);
        let mut full = false;
        let result = self.open_result();
        for row in batch {
            let size: usize = row.iter().map(Value::approx_size).sum();
            if rows >= max_rows || bytes.saturating_add(size) > max_bytes {
                full = true;
                break;
            }
            rows += 1;
            bytes += size;
            result.rows.push(row);
        }
        if full {
            result.truncated = true;
        }
        self.rows = rows;
        self.bytes = bytes;
        self.full = full;
        if full {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

impl ExecSink for ResultBuffer {
    fn on_event(&mut self, ev: ExecEvent) -> ControlFlow<()> {
        if self.full {
            return ControlFlow::Break(());
        }
        match ev {
            ExecEvent::ResultStart { columns } => {
                self.open = false;
                self.open_result().columns = columns;
                ControlFlow::Continue(())
            }
            ExecEvent::Rows(batch) => self.push_rows(batch),
            ExecEvent::ResultEnd {
                affected,
                last_insert_id,
            } => {
                let result = self.open_result();
                result.affected = affected;
                result.last_insert_id = last_insert_id;
                result.complete = true;
                self.open = false;
                ControlFlow::Continue(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{ColumnMeta, ExecEvent, ExecSink};
    use crate::value::Value;
    use std::ops::ControlFlow;

    fn col(name: &str) -> ColumnMeta {
        ColumnMeta {
            name: name.into(),
            db_type: "INT".into(),
            nullable: Some(false),
            is_primary_key: false,
            source_table: None,
            source_column: None,
        }
    }

    fn int_rows(range: std::ops::Range<i64>) -> Vec<Vec<Value>> {
        range.map(|i| vec![Value::Int(i)]).collect()
    }

    fn start(buf: &mut ResultBuffer) {
        let flow = buf.on_event(ExecEvent::ResultStart {
            columns: vec![col("id")],
        });
        assert_eq!(flow, ControlFlow::Continue(()));
    }

    #[test]
    fn default_limits() {
        assert_eq!(DEFAULT_MAX_ROWS, 100_000);
        assert_eq!(DEFAULT_MAX_BYTES, 256 * 1024 * 1024);
    }

    #[test]
    fn result_buffer_keeps_rows_until_end() {
        let mut buf = ResultBuffer::new(100, usize::MAX);
        start(&mut buf);
        assert_eq!(
            buf.on_event(ExecEvent::Rows(int_rows(0..5))),
            ControlFlow::Continue(())
        );
        assert_eq!(
            buf.on_event(ExecEvent::ResultEnd {
                affected: None,
                last_insert_id: None
            }),
            ControlFlow::Continue(())
        );
        let r = &buf.results()[0];
        assert_eq!(r.columns, vec![col("id")]);
        assert_eq!(r.rows, int_rows(0..5));
        assert!(r.complete);
        assert!(!r.truncated);
    }

    #[test]
    fn result_buffer_truncates_at_row_cap() {
        let mut buf = ResultBuffer::new(10, usize::MAX);
        start(&mut buf);
        let flow = buf.on_event(ExecEvent::Rows(int_rows(0..25)));
        assert_eq!(flow, ControlFlow::Break(()));
        let r = &buf.results()[0];
        assert_eq!(r.rows, int_rows(0..10));
        assert!(r.truncated);
        assert!(!r.complete);
        // Anything after the cap is ignored.
        assert_eq!(
            buf.on_event(ExecEvent::Rows(int_rows(25..30))),
            ControlFlow::Break(())
        );
        assert_eq!(buf.results()[0].rows.len(), 10);
    }

    #[test]
    fn result_buffer_exact_row_cap_is_not_truncated() {
        let mut buf = ResultBuffer::new(10, usize::MAX);
        start(&mut buf);
        assert_eq!(
            buf.on_event(ExecEvent::Rows(int_rows(0..10))),
            ControlFlow::Continue(())
        );
        assert!(
            buf.on_event(ExecEvent::ResultEnd {
                affected: None,
                last_insert_id: None,
            })
            .is_continue()
        );
        let r = &buf.results()[0];
        assert!(!r.truncated);
        assert!(r.complete);
    }

    #[test]
    fn result_buffer_truncates_at_byte_cap() {
        let row = || vec![Value::Text("x".repeat(1000))];
        let row_size: usize = row().iter().map(Value::approx_size).sum();
        let mut buf = ResultBuffer::new(usize::MAX, row_size * 3 + row_size / 2);
        start(&mut buf);
        assert_eq!(
            buf.on_event(ExecEvent::Rows(vec![row(), row()])),
            ControlFlow::Continue(())
        );
        let flow = buf.on_event(ExecEvent::Rows(vec![row(), row(), row()]));
        assert_eq!(flow, ControlFlow::Break(()));
        let r = &buf.results()[0];
        assert_eq!(r.rows.len(), 3);
        assert!(r.truncated);
    }

    #[test]
    fn result_buffer_multiple_results() {
        let mut buf = ResultBuffer::new(100, usize::MAX);
        start(&mut buf);
        assert!(buf.on_event(ExecEvent::Rows(int_rows(0..3))).is_continue());
        assert!(
            buf.on_event(ExecEvent::ResultEnd {
                affected: None,
                last_insert_id: None,
            })
            .is_continue()
        );
        start(&mut buf);
        assert!(buf.on_event(ExecEvent::Rows(int_rows(3..4))).is_continue());
        assert_eq!(buf.results().len(), 2);
        assert_eq!(buf.results()[0].rows.len(), 3);
        assert!(buf.results()[0].complete);
        assert_eq!(buf.results()[1].rows, int_rows(3..4));
        assert!(!buf.results()[1].complete);
    }

    #[test]
    fn result_buffer_end_without_start_records_affected() {
        let mut buf = ResultBuffer::new(100, usize::MAX);
        assert!(
            buf.on_event(ExecEvent::ResultEnd {
                affected: Some(7),
                last_insert_id: Some(42),
            })
            .is_continue()
        );
        let r = &buf.results()[0];
        assert!(r.columns.is_empty());
        assert!(r.rows.is_empty());
        assert_eq!(r.affected, Some(7));
        assert_eq!(r.last_insert_id, Some(42));
        assert!(r.complete);
    }

    #[test]
    fn result_buffer_rows_without_start_open_a_result() {
        let mut buf = ResultBuffer::new(100, usize::MAX);
        assert!(buf.on_event(ExecEvent::Rows(int_rows(0..2))).is_continue());
        assert_eq!(buf.results().len(), 1);
        assert_eq!(buf.results()[0].rows.len(), 2);
    }

    #[test]
    fn result_buffer_page_bounds() {
        let mut buf = ResultBuffer::new(100, usize::MAX);
        start(&mut buf);
        assert!(buf.on_event(ExecEvent::Rows(int_rows(0..10))).is_continue());
        assert_eq!(buf.page(0, 2, 3), int_rows(2..5).as_slice());
        assert_eq!(buf.page(0, 8, 100), int_rows(8..10).as_slice());
        assert!(buf.page(0, 10, 5).is_empty());
        assert!(buf.page(0, 1000, 5).is_empty());
        assert!(buf.page(0, usize::MAX, usize::MAX).is_empty());
        assert_eq!(buf.page(0, 9, usize::MAX), int_rows(9..10).as_slice());
        assert!(buf.page(5, 0, 5).is_empty());
    }

    #[test]
    fn result_buffer_into_results() {
        let mut buf = ResultBuffer::new(100, usize::MAX);
        start(&mut buf);
        let results = buf.into_results();
        assert_eq!(results.len(), 1);
    }
}
