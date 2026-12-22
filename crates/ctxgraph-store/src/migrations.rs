//! Schema migrations. Each entry moves the schema one version up; the
//! version is kept in `PRAGMA user_version`.

use rusqlite::{Connection, TransactionBehavior};

use crate::storage_error;

const MIGRATIONS: &[&str] = &[
    r"
CREATE TABLE sources (
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    session_id TEXT NOT NULL,
    project_root TEXT,
    tool_name TEXT NOT NULL,
    tool_input TEXT NOT NULL,
    created_unix_ms INTEGER NOT NULL,
    total_lines INTEGER NOT NULL,
    total_bytes INTEGER NOT NULL
);
CREATE INDEX sources_session ON sources(session_id);
CREATE INDEX sources_project ON sources(project_root);

CREATE TABLE chunks (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    first_line INTEGER NOT NULL,
    last_line INTEGER NOT NULL,
    text TEXT NOT NULL,
    UNIQUE (source_id, idx)
);
CREATE INDEX chunks_lines ON chunks(source_id, first_line, last_line);

CREATE TABLE signals (
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    line INTEGER NOT NULL,
    kind TEXT NOT NULL,
    severity TEXT NOT NULL
);
CREATE INDEX signals_source ON signals(source_id, kind);

CREATE VIRTUAL TABLE chunks_words USING fts5(
    text, content='chunks', content_rowid='id', tokenize='porter unicode61'
);
CREATE VIRTUAL TABLE chunks_trigram USING fts5(
    text, content='chunks', content_rowid='id', tokenize='trigram'
);

CREATE TRIGGER chunks_after_insert AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_words(rowid, text) VALUES (new.id, new.text);
    INSERT INTO chunks_trigram(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER chunks_after_delete AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_words(chunks_words, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO chunks_trigram(chunks_trigram, rowid, text) VALUES ('delete', old.id, old.text);
END;
",
    // Deferred indexing: chunks are indexed in bulk before a search. A
    // 'delete' for a row the index never received would corrupt its token
    // counts, so the delete trigger skips unindexed rows.
    r"
ALTER TABLE chunks ADD COLUMN indexed INTEGER NOT NULL DEFAULT 1;
CREATE INDEX chunks_pending ON chunks(id) WHERE indexed = 0;
DROP TRIGGER chunks_after_insert;
DROP TRIGGER chunks_after_delete;
CREATE TRIGGER chunks_after_delete AFTER DELETE ON chunks WHEN old.indexed = 1 BEGIN
    INSERT INTO chunks_words(chunks_words, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO chunks_trigram(chunks_trigram, rowid, text) VALUES ('delete', old.id, old.text);
END;
",
    // Signals grouped per output, kind and severity: `lines` holds the line
    // numbers, comma-separated and ascending.
    r"
CREATE TABLE signal_lines (
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    severity TEXT NOT NULL,
    lines TEXT NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (source_id, kind, severity)
) WITHOUT ROWID;
INSERT INTO signal_lines (source_id, kind, severity, lines, count)
    SELECT source_id, kind, severity, group_concat(line, ','), count(*)
    FROM (SELECT * FROM signals ORDER BY source_id, kind, severity, line)
    GROUP BY source_id, kind, severity;
DROP TABLE signals;
",
    // Code graph. Everything a file produced hangs off its `files` row, so
    // replacing or deleting a file is one cascading delete.
    r"
CREATE TABLE files (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    content_hash TEXT NOT NULL,
    language TEXT NOT NULL,
    extractor_version TEXT NOT NULL
);
CREATE TABLE nodes (
    id TEXT PRIMARY KEY,
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    start_byte INTEGER NOT NULL,
    end_byte INTEGER NOT NULL,
    start_line INTEGER NOT NULL,
    end_line INTEGER NOT NULL
);
CREATE INDEX nodes_name ON nodes(name);
CREATE INDEX nodes_qualified_name ON nodes(qualified_name);
CREATE INDEX nodes_file ON nodes(file_id, start_line);
CREATE TABLE edges (
    src TEXT NOT NULL,
    dst TEXT NOT NULL,
    kind TEXT NOT NULL,
    confidence TEXT NOT NULL,
    origin TEXT,
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE
);
CREATE INDEX edges_src ON edges(src);
CREATE INDEX edges_dst ON edges(dst);
CREATE INDEX edges_file ON edges(file_id);
CREATE TABLE refs (
    src TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    line INTEGER NOT NULL,
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE
);
CREATE INDEX refs_src ON refs(src);
CREATE INDEX refs_name ON refs(name);
CREATE INDEX refs_file ON refs(file_id);
",
    // Graph enrichers (design 5.5.2): a contribution is a `files` row of
    // kind `enrichment`; its own nodes may name the file they belong to;
    // edges may carry a score in thousandths.
    r"
ALTER TABLE files ADD COLUMN kind TEXT NOT NULL DEFAULT 'source';
ALTER TABLE nodes ADD COLUMN path TEXT;
ALTER TABLE edges ADD COLUMN score INTEGER;
",
    // What a call is made on (design 5.4); files are extracted again, since
    // their extractor's version changed with it.
    r"
ALTER TABLE refs ADD COLUMN receiver TEXT NOT NULL DEFAULT 'none';
",
    // What a name is qualified with (design 5.4); files are extracted again,
    // as above.
    r"
ALTER TABLE refs ADD COLUMN qualifier TEXT;
",
    // Variables, parameters and fields with the types they were declared
    // with (design 5.4); files are extracted again, as above.
    r"
CREATE TABLE bindings (
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    scope TEXT NOT NULL,
    is_field INTEGER NOT NULL,
    name TEXT NOT NULL,
    types TEXT NOT NULL,
    inferred INTEGER NOT NULL
);
CREATE INDEX bindings_name ON bindings(name);
CREATE INDEX bindings_file ON bindings(file_id);
",
    // What type aliases stand for and functions return (design 5.4);
    // files are extracted again, as above.
    r"
CREATE TABLE type_of (
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    name TEXT NOT NULL,
    types TEXT NOT NULL
);
CREATE INDEX type_of_name ON type_of(name);
CREATE INDEX type_of_file ON type_of(file_id);
",
    // Definitions with C and C++ internal linkage (design 5.4); files are
    // extracted again, as above.
    r"
ALTER TABLE nodes ADD COLUMN file_local INTEGER NOT NULL DEFAULT 0;
",
    // Lines of declarations, so that of two locals of one name the one
    // declared last before a reference counts (design 5.4); files are
    // extracted again, as above.
    r"
ALTER TABLE bindings ADD COLUMN line INTEGER NOT NULL DEFAULT 0;
",
    // Functions declared without a body, which a reference passes over for
    // their definitions (design 5.4); files are extracted again, as above.
    r"
ALTER TABLE nodes ADD COLUMN declaration INTEGER NOT NULL DEFAULT 0;
",
    // Calls whose callee no name tells (design 5.16); files are extracted
    // again, as above.
    r"
CREATE TABLE dynamic_calls (
    src TEXT NOT NULL,
    form TEXT NOT NULL,
    name TEXT NOT NULL,
    key TEXT,
    line INTEGER NOT NULL,
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE
);
CREATE INDEX dynamic_calls_src ON dynamic_calls(src);
CREATE INDEX dynamic_calls_file ON dynamic_calls(file_id);
",
    // Struct fields in order and what is stored in them, for calls through
    // function pointers (design 5.16); files are extracted again, as above.
    r"
CREATE TABLE field_slots (
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    owner TEXT NOT NULL,
    idx INTEGER NOT NULL,
    name TEXT NOT NULL,
    function_pointer INTEGER NOT NULL
);
CREATE INDEX field_slots_owner ON field_slots(owner);
CREATE INDEX field_slots_name ON field_slots(name);
CREATE INDEX field_slots_file ON field_slots(file_id);
CREATE TABLE registrations (
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    src TEXT NOT NULL,
    line INTEGER NOT NULL,
    struct_type TEXT,
    object TEXT,
    field TEXT,
    idx INTEGER,
    value_name TEXT,
    value_qualifier TEXT,
    value_object TEXT,
    value_field TEXT
);
CREATE INDEX registrations_file ON registrations(file_id);
",
    r"
ALTER TABLE files ADD COLUMN generated INTEGER NOT NULL DEFAULT 0;
",
    r"
ALTER TABLE registrations ADD COLUMN value_param INTEGER;
CREATE TABLE call_arguments (
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    src TEXT NOT NULL,
    line INTEGER NOT NULL,
    callee TEXT NOT NULL,
    receiver TEXT NOT NULL,
    qualifier TEXT,
    idx INTEGER NOT NULL,
    value_name TEXT,
    value_qualifier TEXT,
    value_param INTEGER
);
CREATE INDEX call_arguments_callee ON call_arguments(callee, idx);
CREATE INDEX call_arguments_file ON call_arguments(file_id);
CREATE INDEX registrations_field ON registrations(field);
",
];

/// Schema version this build writes.
pub const SCHEMA_VERSION: usize = MIGRATIONS.len();

/// Applies the migrations this database lacks. Several processes may open
/// a new database at once, so each step reads the version inside a write
/// transaction (`BEGIN IMMEDIATE`) and applies only what is still missing.
/// An up-to-date database is recognized without taking the write lock, so
/// readers do not queue behind a busy writer such as the indexer.
pub fn migrate(conn: &mut Connection) -> ctxgraph_core::Result<()> {
    let current: usize = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(storage_error)?;
    if current == SCHEMA_VERSION {
        return Ok(());
    }
    loop {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let current: usize = tx
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(storage_error)?;
        if current > SCHEMA_VERSION {
            return Err(storage_error(format!(
                "database schema version {current} is newer than this build supports \
                 ({SCHEMA_VERSION}); upgrade ctxgraph"
            )));
        }
        let Some(sql) = MIGRATIONS.get(current) else {
            return tx.commit().map_err(storage_error);
        };
        tx.execute_batch(sql).map_err(storage_error)?;
        tx.pragma_update(None, "user_version", current + 1)
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn integrity_ok(conn: &Connection) -> bool {
        ["chunks_words", "chunks_trigram"].iter().all(|table| {
            conn.execute(
                &format!("INSERT INTO {table} ({table}, rank) VALUES ('integrity-check', 1)"),
                [],
            )
            .is_ok()
        })
    }

    #[test]
    fn version_one_data_stays_searchable_and_deletable_after_upgrade() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute_batch(
            "INSERT INTO sources VALUES (1, 'h', 's', NULL, 'Bash', '{}', 0, 1, 12);
             INSERT INTO chunks (source_id, idx, first_line, last_line, text)
             VALUES (1, 0, 1, 1, 'legacy error');",
        )
        .unwrap();

        migrate(&mut conn).unwrap();
        let version: usize = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let indexed: i64 = conn
            .query_row("SELECT indexed FROM chunks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            indexed, 1,
            "rows indexed by the old trigger count as indexed"
        );
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM chunks_words WHERE chunks_words MATCH 'legacy'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);

        conn.execute("DELETE FROM sources", []).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON; DELETE FROM chunks;")
            .unwrap();
        assert!(integrity_ok(&conn));
    }
}

#[cfg(test)]
mod signal_migration_tests {
    use super::*;

    #[test]
    fn version_two_signals_are_grouped_on_upgrade() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch(MIGRATIONS[1]).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute_batch(
            "INSERT INTO sources VALUES (1, 'h', 's', NULL, 'Bash', '{}', 0, 9, 90);
             INSERT INTO signals VALUES (1, 7, 'error', 'error'), (1, 3, 'error', 'error'),
                                        (1, 5, 'warning', 'warning');",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let rows: Vec<(String, String, i64)> = conn
            .prepare("SELECT kind, lines, count FROM signal_lines ORDER BY kind")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            rows,
            vec![
                ("error".into(), "3,7".into(), 2),
                ("warning".into(), "5".into(), 1)
            ]
        );
    }

    #[test]
    fn version_four_graph_rows_become_source_files_on_upgrade() {
        let mut conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..4] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute_batch(
            "INSERT INTO files VALUES (1, 'src/a.rs', 'h', 'rust', '1');
             INSERT INTO nodes VALUES ('src/a.rs#f', 1, 'function', 'f', 'f', 0, 9, 1, 2);
             INSERT INTO edges VALUES ('src/a.rs#', 'src/a.rs#f', 'contains', 'extracted', NULL, 1);",
        )
        .unwrap();

        migrate(&mut conn).unwrap();
        let (kind, node_path, score): (String, Option<String>, Option<i64>) = conn
            .query_row(
                "SELECT f.kind, n.path, e.score FROM files f, nodes n, edges e",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!((kind.as_str(), node_path, score), ("source", None, None));
    }
}
