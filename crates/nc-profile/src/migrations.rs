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

pub(crate) fn migrations() -> Migrations<'static> {
    Migrations::new(vec![M::up(V1), M::up(V2)])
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
}
