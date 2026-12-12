//! SQL text handling shared by every SQL driver.
//!
//! - [`lexer`]: one-pass tokenizer that knows each flavor's strings, quoted
//!   identifiers, comments and (MySQL) `DELIMITER` directives. Other code that
//!   needs to look at keywords while skipping strings/comments builds on it.
//! - [`split`] / [`statement_at`]: cut a script into statements and pick the
//!   one under the cursor ("run at cursor").
//! - [`utf16_to_byte`] / [`byte_to_utf16`]: offsets crossing IPC are UTF-16
//!   code units (JavaScript), Rust works in UTF-8 bytes.
//! - [`classify`]: what a statement does (read, write, DDL, dangerous), the
//!   input of the production safety gate in [`crate::safety`].

mod classify;
pub mod lexer;
mod offset;
mod split;

pub use classify::{DangerReason, StatementKind, classify};
pub use offset::{byte_to_utf16, utf16_to_byte};
pub use split::{StatementSpan, split, statement_at};

/// The SQL grammar family a dialect follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlFlavor {
    MySql,
    Postgres,
}
