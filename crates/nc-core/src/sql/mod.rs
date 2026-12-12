//! SQL text handling shared by every SQL driver (statement splitting and
//! classification are added by later tasks).

/// The SQL grammar family a dialect follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlFlavor {
    MySql,
    Postgres,
}
