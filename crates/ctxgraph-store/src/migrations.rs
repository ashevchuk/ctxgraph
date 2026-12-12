//! Schema migrations. Each entry moves the schema one version up; the
//! version is kept in `PRAGMA user_version`.

use rusqlite::Connection;

use crate::storage_error;

const MIGRATIONS: &[&str] = &[r"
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
"];

/// Schema version this build writes.
pub const SCHEMA_VERSION: usize = MIGRATIONS.len();

pub fn migrate(conn: &mut Connection) -> ctxgraph_core::Result<()> {
    let current: usize = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(storage_error)?;
    if current > SCHEMA_VERSION {
        return Err(storage_error(format!(
            "database schema version {current} is newer than this build supports \
             ({SCHEMA_VERSION}); upgrade ctxgraph"
        )));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction().map_err(storage_error)?;
        tx.execute_batch(sql).map_err(storage_error)?;
        tx.pragma_update(None, "user_version", index + 1)
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
    }
    Ok(())
}
