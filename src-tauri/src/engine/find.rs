//! Find in grid data: the cells of buffered results whose displayed text
//! contains a search text, in the order the grid shows them.
//!
//! The search reads every buffered row (full values, never the grid's
//! previews) through [`Value::to_display_string`], the text copies and
//! exports write, so a cell matches when the text the user sees contains
//! the search text. NULL never matches.

use super::Engine;
use super::run::ResultView;
use super::sessions::blocking;
use nc_core::{NcResult, ResultId, Value};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::borrow::Cow;

/// Most matches one `find_in_results` returns; more are reported as `capped`.
pub const MAX_FIND_MATCHES: usize = 10_000;

/// One buffered result to search, in the display order the grid shows.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Type)]
pub struct FindPart {
    pub result_id: ResultId,
    /// The display order the grid shows (0, or `SortedResult::generation`
    /// of the last sort). A result sorted again since is refused with
    /// `run.result_reordered`.
    pub generation: u64,
}

/// What to look for.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Type)]
pub struct FindQuery {
    /// The text to find; empty finds nothing.
    pub text: String,
    /// Compare case-sensitively (default: Unicode lower-case on both sides).
    pub match_case: bool,
    /// Only this column (index in the result); `None`: every column.
    pub column: Option<u32>,
}

/// One matching cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct FindMatch {
    /// Row position across the parts, in display order: the rows of the
    /// first part, then those of the next, and so on.
    pub row: u64,
    pub col: u32,
}

/// The matching cells, row by row and left to right.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct FindResult {
    /// At most [`MAX_FIND_MATCHES`] (10,000).
    pub matches: Vec<FindMatch>,
    /// More cells match than `matches` holds (the search stopped there).
    pub capped: bool,
}

impl Engine {
    /// The cells of `parts` (buffered results, concatenated in this order)
    /// whose display text contains `query.text`; see the module docs. A
    /// part whose result was sorted again since the order it names:
    /// `run.result_reordered`, nothing searched.
    pub async fn find_in_results(
        &self,
        parts: Vec<FindPart>,
        query: FindQuery,
    ) -> NcResult<FindResult> {
        let views = parts
            .iter()
            .map(|p| self.results.get_at(p.result_id, p.generation))
            .collect::<NcResult<Vec<_>>>()?;
        blocking(move || Ok(find_matches(&views, &query, MAX_FIND_MATCHES))).await
    }
}

/// What a cell shows, as copies write it: text and decimals as they are,
/// any other value through [`Value::to_display_string`].
fn display_text(v: &Value) -> Cow<'_, str> {
    match v {
        Value::Text(s) | Value::Decimal(s) => Cow::Borrowed(s),
        other => Cow::Owned(other.to_display_string()),
    }
}

fn find_matches(views: &[ResultView], query: &FindQuery, cap: usize) -> FindResult {
    let mut found = FindResult {
        matches: Vec::new(),
        capped: false,
    };
    if query.text.is_empty() {
        return found;
    }
    let needle = if query.match_case {
        Cow::Borrowed(query.text.as_str())
    } else {
        Cow::Owned(query.text.to_lowercase())
    };
    let hit = |v: &Value| -> bool {
        if matches!(v, Value::Null) {
            return false;
        }
        let text = display_text(v);
        if query.match_case {
            text.contains(needle.as_ref())
        } else {
            text.to_lowercase().contains(needle.as_ref())
        }
    };
    let column = query.column.map(|c| c as usize);
    let mut row_base = 0u64;
    for view in views {
        for (i, row) in view.rows().enumerate() {
            let cells = row
                .iter()
                .enumerate()
                .filter(|(c, _)| column.is_none_or(|k| k == *c));
            for (c, v) in cells {
                if !hit(v) {
                    continue;
                }
                if found.matches.len() == cap {
                    found.capped = true;
                    return found;
                }
                found.matches.push(FindMatch {
                    row: row_base + i as u64,
                    col: u32::try_from(c).unwrap_or(u32::MAX),
                });
            }
        }
        row_base += view.len() as u64;
    }
    found
}

#[cfg(test)]
mod tests;
