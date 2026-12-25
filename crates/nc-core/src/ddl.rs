//! DDL statements rendered from a [`crate::model::SchemaDiff`], with the
//! protection labels of design §4 (level B): every statement carries an
//! [`Impact`], a separate `data_loss` flag and an explanation key.

use crate::driver::ServerInfo;
use crate::error::{NcError, NcResult, codes};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::RangeInclusive;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum SqlProduct {
    MySql,
    MariaDb,
    Postgres,
}

/// The server a statement is rendered for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ServerVersion {
    pub product: SqlProduct,
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

/// MySQL-protocol servers older than 5.5.5 could not report a major version
/// of 10, so MariaDB prefixes its real version with this.
const MARIADB_VERSION_PREFIX: &str = "5.5.5-";

impl ServerVersion {
    /// Reads a driver's [`ServerInfo`] (MySQL `8.0.36-log`, MariaDB
    /// `5.5.5-10.11.6-MariaDB-..`, Postgres `16.4 (Debian ..)`): the leading
    /// `major[.minor[.patch]]`, missing parts being 0. A product other than
    /// MySQL, MariaDB or PostgreSQL, or a version that does not start with a
    /// number, gives `db.server_error` with `params.reason = "version"`.
    pub fn parse(info: &ServerInfo) -> NcResult<ServerVersion> {
        let unreadable = || {
            NcError::new(codes::DB_SERVER_ERROR)
                .with_param("reason", "version")
                .with_detail(format!(
                    "unrecognized server version: {} {}",
                    info.product, info.version
                ))
        };
        let maria = info.version.to_ascii_lowercase().contains("mariadb");
        let product = match info.product.as_str() {
            "MariaDB" => SqlProduct::MariaDb,
            "MySQL" if maria => SqlProduct::MariaDb,
            "MySQL" => SqlProduct::MySql,
            "PostgreSQL" => SqlProduct::Postgres,
            _ => return Err(unreadable()),
        };
        let text = match product {
            SqlProduct::MariaDb => info
                .version
                .strip_prefix(MARIADB_VERSION_PREFIX)
                .unwrap_or(&info.version),
            _ => &info.version,
        };
        let mut parts = [0u16; 3];
        let mut rest = text;
        for (i, part) in parts.iter_mut().enumerate() {
            if i > 0 {
                match rest.strip_prefix('.') {
                    Some(r) if r.starts_with(|c: char| c.is_ascii_digit()) => rest = r,
                    _ => break,
                }
            }
            let digits = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if digits == 0 {
                return Err(unreadable());
            }
            *part = rest[..digits].parse().map_err(|_| unreadable())?;
            rest = &rest[digits..];
        }
        let [major, minor, patch] = parts;
        Ok(ServerVersion {
            product,
            major,
            minor,
            patch,
        })
    }

    /// Whether this version is `major.minor.patch` or later.
    pub fn at_least(&self, major: u16, minor: u16, patch: u16) -> bool {
        (self.major, self.minor, self.patch) >= (major, minor, patch)
    }
}

/// What running a statement does to the table while it runs, from the
/// weakest to the strongest (the order `Ord` uses).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Impact {
    /// Metadata only.
    Instant,
    /// Rebuilt online; reads and writes go on.
    InPlace,
    /// The table is copied or rewritten.
    Rewrite,
    /// Writes (or all access) wait while it runs.
    Locking,
}

/// One statement of a preview, with its labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct DdlStatement {
    pub sql: String,
    pub impact: Impact,
    /// Data may be lost (drop, narrowing type change): confirmed in every
    /// environment.
    pub data_loss: bool,
    /// A constant of [`explain`], translated as `ddl.explain.<key>`.
    pub explain_key: String,
    /// Parameters of the explanation text.
    pub params: BTreeMap<String, String>,
    /// Runs inside the apply transaction (Postgres); `false` for statements
    /// that cannot (`CREATE INDEX CONCURRENTLY`, `VALIDATE CONSTRAINT`).
    pub transactional: bool,
    /// Refused unless the user picked [`LockMode::AllowLocking`].
    pub requires_lock: bool,
    /// Best-effort SQL the executor runs when this statement fails (e.g. drop
    /// the invalid index a failed Postgres concurrent build leaves).
    pub cleanup_on_failure: Option<String>,
    /// Its lock blocks neither reads nor writes, but it may wait long for
    /// it (Postgres `CREATE` / `DROP INDEX CONCURRENTLY` and `VALIDATE
    /// CONSTRAINT` wait for every older transaction in the database): the
    /// executor runs it with `lock_timeout = 0`, bounded by the query
    /// timeout only.
    #[serde(default)]
    pub no_lock_timeout: bool,
    /// The changes this statement carries out, as indices into the rendered
    /// `SchemaDiff::changes`: one, or every member of a MySQL change group.
    /// A change may give several statements, and a Postgres one may have
    /// statements both in and after the transaction. Set by the renderer so
    /// that the apply engine maps the statements that ran back to changes.
    /// A change no statement names is a no-op (a Postgres `AlterColumn` that
    /// changes nothing it renders) and counts as applied. Empty for a
    /// statement not rendered from a diff.
    #[serde(default)]
    pub changes: Vec<u32>,
}

impl DdlStatement {
    /// A transactional statement without data loss, lock opt-in or cleanup.
    pub fn new(sql: impl Into<String>, impact: Impact, explain_key: &str) -> Self {
        Self {
            sql: sql.into(),
            impact,
            data_loss: false,
            explain_key: explain_key.to_owned(),
            params: BTreeMap::new(),
            transactional: true,
            requires_lock: false,
            cleanup_on_failure: None,
            no_lock_timeout: false,
            changes: Vec::new(),
        }
    }

    #[must_use]
    pub fn data_loss(mut self) -> Self {
        self.data_loss = true;
        self
    }

    #[must_use]
    pub fn non_transactional(mut self) -> Self {
        self.transactional = false;
        self
    }

    #[must_use]
    pub fn requires_lock(mut self) -> Self {
        self.requires_lock = true;
        self
    }

    #[must_use]
    pub fn param(mut self, k: &str, v: impl ToString) -> Self {
        self.params.insert(k.to_owned(), v.to_string());
        self
    }

    #[must_use]
    pub fn no_lock_timeout(mut self) -> Self {
        self.no_lock_timeout = true;
        self
    }

    #[must_use]
    pub fn cleanup(mut self, sql: impl Into<String>) -> Self {
        self.cleanup_on_failure = Some(sql.into());
        self
    }
}

/// Whether statements that lock the table may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
    /// Online forms only; statements with `requires_lock` are refused.
    #[default]
    Safe,
    /// The user picked "Run with lock".
    AllowLocking,
}

/// How to render and run one apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct DdlOptions {
    pub server: ServerVersion,
    pub lock_mode: LockMode,
    /// How long a statement waits for a table lock; in [`LOCK_TIMEOUT_RANGE`].
    pub lock_timeout_secs: u32,
    /// The connection's query timeout (Postgres `statement_timeout`); `None`
    /// when it has none.
    pub statement_timeout_secs: Option<u32>,
}

/// The default of the `ddl.lock_timeout_secs` setting.
pub const DEFAULT_LOCK_TIMEOUT_SECS: u32 = 5;
/// The values `ddl.lock_timeout_secs` accepts.
pub const LOCK_TIMEOUT_RANGE: RangeInclusive<u32> = 1..=600;

/// Why a DDL statement failed, as far as the apply flow cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum DdlFailure {
    /// MySQL refused the `ALGORITHM` / `LOCK` clause.
    AlgorithmUnsupported,
    /// The lock wait timed out (the table is busy).
    LockTimeout,
    Other,
}

/// A character set with an optional collation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct CharsetChoice {
    pub charset: String,
    pub collation: Option<String>,
}

/// What the designer offers on a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct DesignCapabilities {
    /// Column order can change (MySQL `FIRST` / `AFTER`).
    pub reorder_columns: bool,
    /// `CHECK` constraints are enforced (MySQL 8.0.16+, MariaDB, Postgres).
    pub checks: bool,
    /// Engine, charset and `AUTO_INCREMENT` options (MySQL, MariaDB).
    pub mysql_table_options: bool,
    /// Tablespace option (Postgres).
    pub tablespace: bool,
}

impl DesignCapabilities {
    pub fn for_server(v: &ServerVersion) -> Self {
        let mysql_like = matches!(v.product, SqlProduct::MySql | SqlProduct::MariaDb);
        Self {
            reorder_columns: mysql_like,
            checks: match v.product {
                SqlProduct::MySql => v.at_least(8, 0, 16),
                SqlProduct::MariaDb | SqlProduct::Postgres => true,
            },
            mysql_table_options: mysql_like,
            tablespace: v.product == SqlProduct::Postgres,
        }
    }
}

/// Counts shown above a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ChangeSummary {
    pub statements: u32,
    pub rewrite: u32,
    pub locking: u32,
    pub data_loss: u32,
    pub requires_lock: u32,
}

impl ChangeSummary {
    pub fn of(s: &[DdlStatement]) -> Self {
        let count = |f: fn(&DdlStatement) -> bool| s.iter().filter(|x| f(x)).count() as u32;
        Self {
            statements: s.len() as u32,
            rewrite: count(|x| x.impact == Impact::Rewrite),
            locking: count(|x| x.impact == Impact::Locking),
            data_loss: count(|x| x.data_loss),
            requires_lock: count(|x| x.requires_lock),
        }
    }
}

/// Explanation keys: one constant per kind of statement, translated as
/// `ddl.explain.<value>` in both UI languages
/// (`src-tauri/tests/explain_keys_translated.rs`). Added by the tasks that
/// render each kind.
pub mod explain {
    pub const MYSQL_CREATE_TABLE: &str = "mysql_create_table";
    pub const MYSQL_DROP_TABLE: &str = "mysql_drop_table";
    /// `params.from`, `params.to`.
    pub const MYSQL_RENAME_TABLE: &str = "mysql_rename_table";
    /// `params.column`, as for every `mysql_*_column_*` and `mysql_column_*` key.
    pub const MYSQL_ADD_COLUMN_INSTANT: &str = "mysql_add_column_instant";
    pub const MYSQL_ADD_COLUMN_REWRITE: &str = "mysql_add_column_rewrite";
    /// An `AUTO_INCREMENT` or stored generated column, or an expression default.
    pub const MYSQL_ADD_COLUMN_LOCKING: &str = "mysql_add_column_locking";
    pub const MYSQL_DROP_COLUMN_INSTANT: &str = "mysql_drop_column_instant";
    pub const MYSQL_DROP_COLUMN_REWRITE: &str = "mysql_drop_column_rewrite";
    /// `params.from`, `params.column` (the new name).
    pub const MYSQL_RENAME_COLUMN: &str = "mysql_rename_column";
    /// A stored generated column on 5.7.
    pub const MYSQL_RENAME_COLUMN_LOCKING: &str = "mysql_rename_column_locking";
    pub const MYSQL_COLUMN_DEFAULT: &str = "mysql_column_default";
    /// `ENUM` / `SET` labels appended.
    pub const MYSQL_COLUMN_LABELS: &str = "mysql_column_labels";
    /// The comment, or a longer `VARCHAR` with the same length prefix.
    pub const MYSQL_COLUMN_METADATA: &str = "mysql_column_metadata";
    pub const MYSQL_COLUMN_NOT_NULL: &str = "mysql_column_not_null";
    pub const MYSQL_COLUMN_NULLABLE: &str = "mysql_column_nullable";
    pub const MYSQL_COLUMN_POSITION: &str = "mysql_column_position";
    /// `params.from`, `params.to`: the types.
    pub const MYSQL_COLUMN_TYPE: &str = "mysql_column_type";
    pub const MYSQL_COLUMN_AUTO_INCREMENT: &str = "mysql_column_auto_increment";
    /// Charset, collation or generated expression.
    pub const MYSQL_COLUMN_DEFINITION: &str = "mysql_column_definition";
    /// `params.charset`.
    pub const MYSQL_DEFAULT_CHARSET: &str = "mysql_default_charset";
    pub const MYSQL_TABLE_COMMENT: &str = "mysql_table_comment";
    /// `params.value`.
    pub const MYSQL_TABLE_AUTO_INCREMENT: &str = "mysql_table_auto_increment";
    /// `params.engine`.
    pub const MYSQL_ENGINE: &str = "mysql_engine";
    // The table keeps a change from running online that others run so:
    // it is not InnoDB,
    pub const MYSQL_OTHER_ENGINE: &str = "mysql_other_engine";
    // has a full-text index,
    pub const MYSQL_FULLTEXT_TABLE: &str = "mysql_fulltext_table";
    // a spatial index,
    pub const MYSQL_SPATIAL_TABLE: &str = "mysql_spatial_table";
    // a virtual column or an index on an expression,
    pub const MYSQL_VIRTUAL_COLUMN_TABLE: &str = "mysql_virtual_column_table";
    // is partitioned,
    pub const MYSQL_PARTITIONED_TABLE: &str = "mysql_partitioned_table";
    // or is not known.
    pub const MYSQL_UNKNOWN_TABLE: &str = "mysql_unknown_table";
    /// `params.charset`, `params.columns` (empty).
    pub const MYSQL_CONVERT_CHARSET: &str = "mysql_convert_charset";
    /// `params.charset`, `params.columns`: those with their own collation.
    pub const MYSQL_CONVERT_CHARSET_COLUMNS: &str = "mysql_convert_charset_columns";
    /// `params.index`, as for every `mysql_*_index*` key.
    pub const MYSQL_ADD_INDEX: &str = "mysql_add_index";
    /// A full-text or spatial index, or one with an expression part.
    pub const MYSQL_ADD_INDEX_LOCKING: &str = "mysql_add_index_locking";
    pub const MYSQL_DROP_INDEX: &str = "mysql_drop_index";
    /// `params.from`, `params.index` (the new name).
    pub const MYSQL_RENAME_INDEX: &str = "mysql_rename_index";
    /// `params.columns`, comma-separated.
    pub const MYSQL_ADD_PRIMARY_KEY: &str = "mysql_add_primary_key";
    /// `params.columns`: those of the new key.
    pub const MYSQL_REPLACE_PRIMARY_KEY: &str = "mysql_replace_primary_key";
    pub const MYSQL_DROP_PRIMARY_KEY: &str = "mysql_drop_primary_key";
    /// `params.foreign_key`, `params.table` (the referenced one): a table
    /// that may have rows.
    pub const MYSQL_ADD_FOREIGN_KEY: &str = "mysql_add_foreign_key";
    /// The same params, on an empty table.
    pub const MYSQL_ADD_FOREIGN_KEY_EMPTY: &str = "mysql_add_foreign_key_empty";
    /// `params.foreign_key`.
    pub const MYSQL_DROP_FOREIGN_KEY: &str = "mysql_drop_foreign_key";
    /// `params.check`, as for `mysql_drop_check`.
    pub const MYSQL_ADD_CHECK: &str = "mysql_add_check";
    pub const MYSQL_DROP_CHECK: &str = "mysql_drop_check";
    /// A change group that locks the table and loses data in another member
    /// than the one that locks it; `params.columns`, comma-separated.
    pub const MYSQL_LOCKING_WITH_DATA_LOSS: &str = "mysql_locking_with_data_loss";

    // PostgreSQL (Task 8). Labels and locks as probed on 12 and 16.
    pub const PG_CREATE_TABLE: &str = "pg_create_table";
    pub const PG_DROP_TABLE: &str = "pg_drop_table";
    /// `params.from`, `params.table` (the new name).
    pub const PG_RENAME_TABLE: &str = "pg_rename_table";
    /// `params.table`.
    pub const PG_TABLE_COMMENT: &str = "pg_table_comment";
    /// `params.tablespace`: a table with storage, rewritten.
    pub const PG_SET_TABLESPACE: &str = "pg_set_tablespace";
    /// `params.tablespace`: a partitioned table, only future partitions.
    pub const PG_SET_TABLESPACE_PARTITIONED: &str = "pg_set_tablespace_partitioned";
    /// `params.column`, as for every `pg_*_column*`, `pg_column_*` and
    /// `pg_drop_identity` key.
    pub const PG_ADD_COLUMN: &str = "pg_add_column";
    /// An identity, a stored generated column, a default that may differ per
    /// row, or a type that may check every row.
    pub const PG_ADD_COLUMN_REWRITE: &str = "pg_add_column_rewrite";
    pub const PG_DROP_COLUMN: &str = "pg_drop_column";
    /// `params.from`, `params.column` (the new name).
    pub const PG_RENAME_COLUMN: &str = "pg_rename_column";
    /// `params.from`, `params.to`: the types. The rows are kept as they are.
    pub const PG_COLUMN_TYPE: &str = "pg_column_type";
    /// The same params: rows kept, but a check or an index is checked or
    /// rebuilt under the lock.
    pub const PG_COLUMN_TYPE_LOCKING: &str = "pg_column_type_locking";
    /// The same params: every row rewritten.
    pub const PG_COLUMN_TYPE_REWRITE: &str = "pg_column_type_rewrite";
    pub const PG_COLUMN_NOT_NULL: &str = "pg_column_not_null";
    pub const PG_COLUMN_NULLABLE: &str = "pg_column_nullable";
    pub const PG_COLUMN_DEFAULT: &str = "pg_column_default";
    /// `SET GENERATED ALWAYS | BY DEFAULT`.
    pub const PG_COLUMN_IDENTITY: &str = "pg_column_identity";
    pub const PG_DROP_IDENTITY: &str = "pg_drop_identity";
    pub const PG_COLUMN_COMMENT: &str = "pg_column_comment";
    /// `params.index`, as for `pg_add_index_*`, `pg_drop_index`,
    /// `pg_drop_unique` and `pg_rename_index` (with `params.from`). An empty
    /// table.
    pub const PG_ADD_INDEX: &str = "pg_add_index";
    /// `CREATE INDEX CONCURRENTLY`; its `params.index` is also what the apply
    /// engine reports when the build fails (`ddl.concurrent_index_failed`).
    pub const PG_ADD_INDEX_CONCURRENTLY: &str = "pg_add_index_concurrently";
    /// A partitioned table with rows: built while writers wait.
    pub const PG_ADD_INDEX_LOCKING: &str = "pg_add_index_locking";
    /// `ADD CONSTRAINT .. UNIQUE USING INDEX`; `params.name` (not `index`:
    /// its failure is not a failed build).
    pub const PG_ATTACH_UNIQUE: &str = "pg_attach_unique";
    pub const PG_DROP_INDEX: &str = "pg_drop_index";
    /// `params.name`, for the same reason as `pg_attach_unique`.
    pub const PG_DROP_INDEX_CONCURRENTLY: &str = "pg_drop_index_concurrently";
    /// A unique constraint.
    pub const PG_DROP_UNIQUE: &str = "pg_drop_unique";
    pub const PG_RENAME_INDEX: &str = "pg_rename_index";
    /// `params.columns`, comma-separated, as for the other primary key keys.
    pub const PG_ADD_PRIMARY_KEY: &str = "pg_add_primary_key";
    pub const PG_ADD_PRIMARY_KEY_EMPTY: &str = "pg_add_primary_key_empty";
    pub const PG_DROP_PRIMARY_KEY: &str = "pg_drop_primary_key";
    /// `params.foreign_key`, `params.table` (the referenced one), as for
    /// every `pg_*_foreign_key*` key but `pg_drop_foreign_key` (no table).
    /// An empty table.
    pub const PG_ADD_FOREIGN_KEY: &str = "pg_add_foreign_key";
    pub const PG_ADD_FOREIGN_KEY_NOT_VALID: &str = "pg_add_foreign_key_not_valid";
    /// A partitioned table, which takes no `NOT VALID` foreign key.
    pub const PG_ADD_FOREIGN_KEY_LOCKING: &str = "pg_add_foreign_key_locking";
    pub const PG_VALIDATE_FOREIGN_KEY: &str = "pg_validate_foreign_key";
    pub const PG_DROP_FOREIGN_KEY: &str = "pg_drop_foreign_key";
    /// `params.check`, as for every `pg_*_check*` key. An empty table.
    pub const PG_ADD_CHECK: &str = "pg_add_check";
    pub const PG_ADD_CHECK_NOT_VALID: &str = "pg_add_check_not_valid";
    pub const PG_VALIDATE_CHECK: &str = "pg_validate_check";
    pub const PG_DROP_CHECK: &str = "pg_drop_check";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ServerInfo;
    use crate::model::ColumnDefault;

    fn info(product: &str, version: &str) -> ServerInfo {
        ServerInfo {
            product: product.into(),
            version: version.into(),
        }
    }

    fn version(product: &str, version: &str) -> ServerVersion {
        ServerVersion::parse(&info(product, version)).unwrap()
    }

    #[test]
    fn server_version_parses_products() {
        let v = version;
        assert_eq!(
            v("MySQL", "8.0.36"),
            ServerVersion {
                product: SqlProduct::MySql,
                major: 8,
                minor: 0,
                patch: 36
            }
        );
        assert_eq!(v("MySQL", "5.7.44-log").minor, 7);
        let maria = v("MariaDB", "5.5.5-10.11.6-MariaDB-1:10.11.6+maria~ubu2204");
        assert_eq!(maria.product, SqlProduct::MariaDb);
        assert_eq!((maria.major, maria.minor, maria.patch), (10, 11, 6));
        assert_eq!(v("MariaDB", "10.6.18-MariaDB").major, 10);
        assert_eq!(
            v("PostgreSQL", "16.4 (Debian 16.4-1.pgdg120+1)"),
            ServerVersion {
                product: SqlProduct::Postgres,
                major: 16,
                minor: 4,
                patch: 0
            }
        );
        assert_eq!(v("PostgreSQL", "17beta1").major, 17);
        assert!(
            v("MySQL", "8.0.12").at_least(8, 0, 12) && !v("MySQL", "8.0.11").at_least(8, 0, 12)
        );
        assert!(v("MySQL", "8.4.0").at_least(8, 0, 16) && !v("MySQL", "5.7.44").at_least(8, 0, 0));
    }

    #[test]
    fn server_version_rejects_unreadable_versions() {
        for (product, ver) in [("MySQL", "unknown"), ("PostgreSQL", ""), ("Redis", "7.2.5")] {
            let e = ServerVersion::parse(&info(product, ver)).unwrap_err();
            assert_eq!(e.code, crate::codes::DB_SERVER_ERROR, "{product} {ver}");
            assert_eq!(e.params["reason"], "version");
        }
    }

    #[test]
    fn ddl_statement_builder() {
        let s = DdlStatement::new("ALTER TABLE t ADD c int", Impact::Instant, "k");
        assert!(s.transactional);
        assert!(!s.data_loss && !s.requires_lock && !s.no_lock_timeout);
        assert_eq!(s.cleanup_on_failure, None);
        assert!(s.params.is_empty() && s.changes.is_empty());
        let s = s
            .data_loss()
            .non_transactional()
            .requires_lock()
            .no_lock_timeout()
            .param("column", "c")
            .cleanup("DROP INDEX IF EXISTS i");
        assert!(s.data_loss && s.requires_lock && !s.transactional && s.no_lock_timeout);
        assert_eq!(s.params["column"], "c");
        assert_eq!(
            s.cleanup_on_failure.as_deref(),
            Some("DROP INDEX IF EXISTS i")
        );
        assert_eq!(s.explain_key, "k");
        assert_eq!(LockMode::default(), LockMode::Safe);
        assert!(LOCK_TIMEOUT_RANGE.contains(&DEFAULT_LOCK_TIMEOUT_SECS));
        assert_eq!(
            (*LOCK_TIMEOUT_RANGE.start(), *LOCK_TIMEOUT_RANGE.end()),
            (1, 600)
        );
    }

    #[test]
    fn ddl_statement_reads_without_newer_fields() {
        let json = serde_json::json!({
            "sql": "a", "impact": "instant", "data_loss": false, "explain_key": "k",
            "params": {}, "transactional": true, "requires_lock": false,
            "cleanup_on_failure": null
        });
        let s: DdlStatement = serde_json::from_value(json).unwrap();
        assert!(!s.no_lock_timeout && s.changes.is_empty());
    }

    #[test]
    fn change_summary_counts() {
        let statements = [
            DdlStatement::new("a", Impact::Instant, "k"),
            DdlStatement::new("b", Impact::Rewrite, "k").data_loss(),
            DdlStatement::new("c", Impact::Locking, "k").requires_lock(),
        ];
        assert_eq!(
            ChangeSummary::of(&statements),
            ChangeSummary {
                statements: 3,
                rewrite: 1,
                locking: 1,
                data_loss: 1,
                requires_lock: 1
            }
        );
        assert_eq!(ChangeSummary::of(&[]), ChangeSummary::default());
    }

    #[test]
    fn design_capabilities_by_version() {
        let caps = |p: &str, s: &str| DesignCapabilities::for_server(&version(p, s));
        assert_eq!(
            caps("MySQL", "5.7.44"),
            DesignCapabilities {
                reorder_columns: true,
                checks: false,
                mysql_table_options: true,
                tablespace: false
            }
        );
        assert!(!caps("MySQL", "8.0.15").checks);
        assert!(caps("MySQL", "8.0.16").checks);
        assert!(caps("MariaDB", "10.6.18-MariaDB").checks);
        assert_eq!(
            caps("PostgreSQL", "12.20"),
            DesignCapabilities {
                reorder_columns: false,
                checks: true,
                mysql_table_options: false,
                tablespace: true
            }
        );
    }

    #[test]
    fn impact_and_column_default_serde() {
        assert_eq!(serde_json::to_value(Impact::InPlace).unwrap(), "in_place");
        assert_eq!(serde_json::to_value(Impact::Instant).unwrap(), "instant");
        assert_eq!(serde_json::to_value(Impact::Rewrite).unwrap(), "rewrite");
        assert_eq!(serde_json::to_value(Impact::Locking).unwrap(), "locking");
        assert_eq!(
            serde_json::to_value(ColumnDefault::Literal { value: "a".into() }).unwrap(),
            serde_json::json!({"kind": "literal", "value": "a"})
        );
        assert_eq!(
            serde_json::to_value(ColumnDefault::Expression {
                sql: "now()".into()
            })
            .unwrap(),
            serde_json::json!({"kind": "expression", "sql": "now()"})
        );
        assert_eq!(
            serde_json::to_value(LockMode::AllowLocking).unwrap(),
            "allow_locking"
        );
    }
}
