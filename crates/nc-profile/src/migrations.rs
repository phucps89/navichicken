use rusqlite_migration::{M, Migrations};

const V1: &str = "
CREATE TABLE connections (
    id TEXT PRIMARY KEY,
    data TEXT NOT NULL,
    updated_at TEXT
);
CREATE TABLE groups (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    parent_id TEXT,
    sort INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE secrets (
    connection_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    value BLOB NOT NULL,
    PRIMARY KEY (connection_id, kind)
);
CREATE TABLE known_hosts (
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    key_type TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    public_key TEXT NOT NULL,
    PRIMARY KEY (host, port, key_type)
);
CREATE TABLE saved_queries (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    connection_id TEXT,
    database TEXT,
    sql TEXT NOT NULL,
    updated_at TEXT
);
CREATE TABLE query_history (
    id INTEGER PRIMARY KEY,
    connection_id TEXT,
    database TEXT,
    sql TEXT NOT NULL,
    executed_at TEXT NOT NULL,
    duration_ms INTEGER,
    ok INTEGER NOT NULL,
    rows INTEGER
);
CREATE TABLE editor_tabs (
    id TEXT PRIMARY KEY,
    position INTEGER NOT NULL,
    title TEXT NOT NULL,
    connection_id TEXT,
    database TEXT,
    content TEXT NOT NULL DEFAULT '',
    cursor INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT
);
";

/// Editor tabs remember the saved query they were saved as.
const V2: &str = "ALTER TABLE editor_tabs ADD COLUMN saved_query_id TEXT;";

/// Editor tabs remember the saved query's database found missing when the
/// tab opened (it runs on the default instead), and whether that warning was
/// dismissed. Tabs stored before: none missing, nothing dismissed.
const V3: &str = "ALTER TABLE editor_tabs ADD COLUMN missing_database TEXT;
ALTER TABLE editor_tabs ADD COLUMN missing_dismissed INTEGER NOT NULL DEFAULT 0;";

/// History entries and editor tabs carry what they are (Phase 2 adds Redis
/// and MongoDB): a history entry's language (`sql` / `redis` / `mongo`) and
/// a tab's kind (`sql` / `mongo_query` / `mongo_collection`). Rows stored
/// before are SQL.
const V4: &str = "ALTER TABLE query_history ADD COLUMN language TEXT NOT NULL DEFAULT 'sql';
ALTER TABLE editor_tabs ADD COLUMN kind TEXT NOT NULL DEFAULT 'sql';";

pub(crate) fn migrations() -> Migrations<'static> {
    Migrations::new(vec![M::up(V1), M::up(V2), M::up(V3), M::up(V4)])
}

#[cfg(test)]
mod tests {
    #[test]
    fn migrations_are_valid() {
        super::migrations().validate().unwrap();
    }

    #[test]
    fn v2_adds_saved_query_id_to_existing_tabs() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        super::migrations().to_version(&mut conn, 1).unwrap();
        conn.execute(
            "INSERT INTO editor_tabs (id, position, title) VALUES ('a', 0, 'Query 1')",
            [],
        )
        .unwrap();
        super::migrations().to_latest(&mut conn).unwrap();
        let saved: Option<String> = conn
            .query_row(
                "SELECT saved_query_id FROM editor_tabs WHERE id = 'a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(saved, None);
    }

    #[test]
    fn v3_adds_the_missing_database_to_existing_tabs() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        super::migrations().to_version(&mut conn, 2).unwrap();
        conn.execute(
            "INSERT INTO editor_tabs (id, position, title, database, saved_query_id)
             VALUES ('a', 0, 'Query 1', 'shop', 'q-1')",
            [],
        )
        .unwrap();
        super::migrations().to_latest(&mut conn).unwrap();
        let (missing, dismissed): (Option<String>, bool) = conn
            .query_row(
                "SELECT missing_database, missing_dismissed FROM editor_tabs WHERE id = 'a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((missing, dismissed), (None, false));
    }

    /// A real (SQLCipher-encrypted) V3 profile database, opened by this
    /// build: every row and column survives, and existing history entries
    /// and tabs become SQL ones.
    #[test]
    fn v4_defaults_existing_rows_to_sql() {
        use crate::{EditorTab, EditorTabKind, HistoryLanguage, HistoryRepo, ProfileDb, TabRepo};
        use nc_secrets::ProfileKey;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.db");
        let key = ProfileKey::generate();
        let cid = nc_core::ConnectionId::new();
        {
            let mut conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(&format!("PRAGMA key = \"{}\";", *key.sqlcipher_pragma()))
                .unwrap();
            super::migrations().to_version(&mut conn, 3).unwrap();
            conn.execute(
                "INSERT INTO query_history
                   (connection_id, database, sql, executed_at, duration_ms, ok, rows)
                 VALUES (?1, 'shop', 'SELECT 1', '2026-12-12T10:00:00.000000Z', 12, 1, 3)",
                [cid.to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO editor_tabs
                   (id, position, title, connection_id, database, content, cursor,
                    saved_query_id, missing_database, missing_dismissed)
                 VALUES ('a', 0, 'Query 1', ?1, 'shop', 'SELECT ''phở''', 7, 'q-1', 'gone', 1)",
                [cid.to_string()],
            )
            .unwrap();
            let v: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(v, 3);
        }

        let db = ProfileDb::open(&path, &key).unwrap();
        let v: i64 = db
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 4);

        let history = HistoryRepo::search(&db, "", 10, None).unwrap();
        assert_eq!(history.len(), 1);
        let h = &history[0];
        assert_eq!(h.connection_id, Some(cid));
        assert_eq!(h.database.as_deref(), Some("shop"));
        assert_eq!(h.sql, "SELECT 1");
        assert_eq!(h.executed_at.to_rfc3339(), "2026-12-12T10:00:00+00:00");
        assert_eq!((h.duration_ms, h.ok, h.rows), (12, true, Some(3)));
        assert_eq!(h.language, HistoryLanguage::Sql);
        assert_eq!(
            HistoryRepo::search(&db, "", 10, Some(HistoryLanguage::Sql))
                .unwrap()
                .len(),
            1
        );

        assert_eq!(
            TabRepo::load_all(&db).unwrap(),
            vec![EditorTab {
                id: "a".into(),
                position: 0,
                title: "Query 1".into(),
                connection_id: Some(cid),
                database: Some("shop".into()),
                content: "SELECT 'phở'".into(),
                cursor: 7,
                saved_query_id: Some("q-1".into()),
                missing_database: Some("gone".into()),
                missing_dismissed: true,
                kind: EditorTabKind::Sql,
            }]
        );
    }
}
