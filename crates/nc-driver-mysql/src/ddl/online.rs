//! How a change runs on a given server and table: its `ALGORITHM` clause and
//! its [`Impact`].
//!
//! MySQL does one of five kinds of work for a change, each with limits of its
//! own ([`Online`]). They were probed on 5.7.44, 8.0.28 and 8.0.46 servers,
//! for plain, `FULLTEXT`, `SPATIAL`, compressed, virtual-column,
//! expression-index, partitioned and non-InnoDB tables. Three
//! things no definition shows make a server refuse a clause against the
//! prediction. A full-text index that was dropped some time ago, and the 64
//! column changes a table can take instantly (error 4092), rule out `INSTANT`:
//! the table is then rebuilt in place. Without strict mode, making a nullable
//! column NOT NULL in place is refused (1846), and the table is copied.

use nc_core::ddl::{Impact, ServerVersion, SqlProduct, explain};

use super::table::TableState;

type Version = (u16, u16, u16);

pub(super) const RENAME_COLUMN: Version = (8, 0, 0);
/// `ALGORITHM=INSTANT`: a column added last, defaults, appended labels.
pub(super) const INSTANT: Version = (8, 0, 12);
pub(super) const INSTANT_RENAME: Version = (8, 0, 28);
/// A column added anywhere or dropped.
pub(super) const INSTANT_ANY_COLUMN: Version = (8, 0, 29);
/// `utf8mb3` is shown under that name.
pub(super) const UTF8MB3_NAMES: Version = (8, 0, 30);
/// What 5.7 copies the table for and 8.0 does not: the comment of a stored
/// generated column, the definition of a table that is not InnoDB, a virtual
/// column of a partitioned one. Seen on 8.0.28; earlier 8.0 was not tried.
pub(super) const IN_PLACE_8_0: Version = (8, 0, 28);
/// `CHECK` constraints are enforced, and dropped instantly.
pub(super) const CHECKS: Version = (8, 0, 16);

/// Whether the server has a feature MySQL got in `since`. MariaDB has all of
/// them from 10.6 on.
pub(super) fn supports(server: &ServerVersion, since: Version) -> bool {
    match server.product {
        SqlProduct::MySql => server.at_least(since.0, since.1, since.2),
        SqlProduct::MariaDb => server.at_least(10, 6, 0),
        SqlProduct::Postgres => false,
    }
}

/// Whether descending key parts are stored as such (MySQL 8.0, MariaDB
/// 10.8); earlier servers parse `DESC` and build an ascending part.
pub(super) fn has_descending_keys(server: &ServerVersion) -> bool {
    match server.product {
        SqlProduct::MySql => server.at_least(8, 0, 0),
        SqlProduct::MariaDb => server.at_least(10, 8, 0),
        SqlProduct::Postgres => false,
    }
}

/// How an `ALTER TABLE` is told to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Clause {
    Instant,
    InPlace,
    /// `ALGORITHM=COPY` in both lock modes: adding a foreign key, which the
    /// server refuses in place while it checks the rows (F18).
    Copy,
}

/// The prediction for one change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Prediction {
    pub(super) clause: Clause,
    pub(super) impact: Impact,
    /// The explanation when it is the table that keeps the change from
    /// running online.
    pub(super) blocked: Option<&'static str>,
}

impl Prediction {
    fn new(clause: Clause, impact: Impact) -> Self {
        Self {
            clause,
            impact,
            blocked: None,
        }
    }

    /// Refused by the server, which is why it still asks for `INPLACE`.
    fn blocked(explain_key: &'static str) -> Self {
        Self {
            blocked: Some(explain_key),
            ..Self::copy()
        }
    }

    /// Every server and table copies the rows, under a lock.
    pub(super) fn copy() -> Self {
        Self::new(Clause::InPlace, Impact::Locking)
    }

    /// Asks for `ALGORITHM=COPY`, which takes `impact`.
    pub(super) fn copy_algorithm(impact: Impact) -> Self {
        Self::new(Clause::Copy, impact)
    }
}

/// Predicts for one `ALTER TABLE`.
#[derive(Clone, Copy)]
pub(super) struct Online<'a> {
    pub(super) server: &'a ServerVersion,
    /// The table before the statement; `None` when nothing is known of it, so
    /// that every change is taken to lock it.
    pub(super) table: Option<&'a TableState>,
    /// Off when another member of the statement needs `INPLACE`, which then
    /// is how all of it runs.
    pub(super) allow_instant: bool,
    /// `SchemaChange::AlterTable::has_rows`: `None` (unknown) counts as rows.
    pub(super) has_rows: Option<bool>,
    /// The statement also adds a primary key: dropping the old one is then
    /// part of a rebuild in place, not a copy.
    pub(super) adds_primary_key: bool,
}

impl Online<'_> {
    /// `INSTANT` when the server got it for this operation in `since`.
    fn clause(&self, since: Version) -> Clause {
        if self.allow_instant && supports(self.server, since) {
            Clause::Instant
        } else {
            Clause::InPlace
        }
    }

    /// The table, when InnoDB runs the change.
    fn innodb(&self) -> Result<&TableState, Prediction> {
        match self.table {
            None => Err(Prediction::blocked(explain::MYSQL_UNKNOWN_TABLE)),
            Some(t) if !t.is_innodb() => Err(Prediction::blocked(explain::MYSQL_OTHER_ENGINE)),
            Some(t) => Ok(t),
        }
    }

    /// Only the table definition changes, which 8.0 does for every engine.
    /// `instant` is the version that takes `INSTANT` for it, `None` to ask for
    /// `INPLACE`.
    pub(super) fn definition(&self, instant: Option<Version>, impact: Impact) -> Prediction {
        match self.innodb() {
            Err(blocked) if self.table.is_none() || !supports(self.server, IN_PLACE_8_0) => blocked,
            _ => {
                let clause = instant.map_or(Clause::InPlace, |since| self.clause(since));
                Prediction::new(clause, impact)
            }
        }
    }

    /// InnoDB drops a constraint it keeps in the table definition only:
    /// `INSTANT` from `since`. Another engine copies the table for it (8.0.46
    /// refuses both `INSTANT` and `INPLACE` on MyISAM, 1845).
    pub(super) fn innodb_definition(&self, since: Version, impact: Impact) -> Prediction {
        match self.innodb() {
            Err(blocked) => blocked,
            Ok(_) => Prediction::new(self.clause(since), impact),
        }
    }

    /// InnoDB changes what it keeps about the table, or builds or drops a
    /// secondary index, and leaves the rows alone.
    pub(super) fn metadata(&self, impact: Impact) -> Prediction {
        match self.innodb() {
            Err(blocked) => blocked,
            Ok(_) => Prediction::new(Clause::InPlace, impact),
        }
    }

    /// The table is built again in place. With a full-text index that takes a
    /// copy, with a spatial one a lock. `shifts_virtual`
    /// ([`TableState::shifts_virtual_column`]) takes a copy as well.
    pub(super) fn rebuild(&self, shifts_virtual: bool) -> Prediction {
        match self.innodb() {
            Err(blocked) => blocked,
            Ok(t) if t.has_fulltext_index() => Prediction::blocked(explain::MYSQL_FULLTEXT_TABLE),
            Ok(_) if shifts_virtual => Prediction::blocked(explain::MYSQL_VIRTUAL_COLUMN_TABLE),
            Ok(t) if t.has_spatial_index() => Prediction::blocked(explain::MYSQL_SPATIAL_TABLE),
            Ok(_) => Prediction::new(Clause::InPlace, Impact::Rewrite),
        }
    }

    /// A column that takes room in the rows is added or dropped: `INSTANT`
    /// since `since`, else a rebuild.
    pub(super) fn column(&self, since: Version, shifts_virtual: bool) -> Prediction {
        match self.innodb() {
            Ok(t) if t.has_instant_columns() && self.clause(since) == Clause::Instant => {
                Prediction::new(Clause::Instant, Impact::Instant)
            }
            _ => self.rebuild(shifts_virtual),
        }
    }

    /// A virtual column is added or dropped: the rows do not have it.
    fn virtual_column(&self, clause: Clause) -> Prediction {
        match self.innodb() {
            Err(blocked) => blocked,
            Ok(t) if t.is_partitioned() && !supports(self.server, IN_PLACE_8_0) => {
                Prediction::blocked(explain::MYSQL_PARTITIONED_TABLE)
            }
            Ok(_) => Prediction::new(clause, Impact::Instant),
        }
    }

    pub(super) fn add_virtual_column(&self, shifts_virtual: bool) -> Prediction {
        match self.virtual_column(self.clause(INSTANT)) {
            allowed if allowed.blocked.is_none() && shifts_virtual => {
                Prediction::blocked(explain::MYSQL_VIRTUAL_COLUMN_TABLE)
            }
            prediction => prediction,
        }
    }

    /// Asks for `INPLACE`: `INSTANT` is refused when there are others.
    pub(super) fn drop_virtual_column(&self) -> Prediction {
        self.virtual_column(Clause::InPlace)
    }
}
