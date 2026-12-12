//! Opening a database file with the required pragmas and permissions.

use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;
use serde::Deserialize;

use crate::migrations::migrate;
use crate::storage_error;

/// Settings for the SQLite store, read from `[components.store.sqlite]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StoreOptions {
    /// How long a writer waits for a lock held by a concurrent hook.
    pub busy_timeout_ms: u64,
    /// Page cache size per connection.
    pub cache_size_kib: u32,
    /// Index outputs for full-text search when they are stored. Off by
    /// default: indexing a large output takes hundreds of milliseconds, so
    /// it is left to the next search.
    pub index_on_write: bool,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            busy_timeout_ms: 1_000,
            cache_size_kib: 8 * 1024,
            index_on_write: false,
        }
    }
}

/// Opens (creating if needed) and migrates the database at `path`.
pub fn open_database(path: &Path, options: &StoreOptions) -> ctxgraph_core::Result<Connection> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_private_dirs(parent)?;
    }
    create_private_file(path)?;

    let mut conn = Connection::open(path).map_err(storage_error)?;
    conn.busy_timeout(Duration::from_millis(options.busy_timeout_ms))
        .map_err(storage_error)?;
    let mode = enable_wal(&conn, Duration::from_millis(options.busy_timeout_ms))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(storage_error(format!(
            "cannot enable WAL, journal mode is {mode}"
        )));
    }
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL; PRAGMA cache_size = -{};",
        options.cache_size_kib
    ))
    .map_err(storage_error)?;
    migrate(&mut conn)?;
    Ok(conn)
}

/// Pause between attempts to switch a busy new database to WAL.
const WAL_RETRY_PAUSE: Duration = Duration::from_millis(5);

/// Switches to WAL unless the file already is in WAL mode (the mode is
/// stored in the file). Switching needs exclusive access and SQLite does not
/// wait for it with the busy handler, so processes opening a new database
/// together retry here within the busy timeout.
fn enable_wal(conn: &Connection, timeout: Duration) -> ctxgraph_core::Result<String> {
    let started = std::time::Instant::now();
    loop {
        let current: rusqlite::Result<String> =
            conn.query_row("PRAGMA journal_mode", [], |row| row.get(0));
        let attempt = match current {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => Ok(mode),
            Ok(_) => conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0)),
            Err(err) => Err(err),
        };
        match attempt {
            Err(err) if is_busy(&err) && started.elapsed() < timeout => {
                std::thread::sleep(WAL_RETRY_PAUSE);
            }
            other => return other.map_err(storage_error),
        }
    }
}

fn is_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Creates missing directories as owner-only. Existing directories keep
/// their permissions: the path may point into a directory the user owns for
/// other reasons.
fn create_private_dirs(dir: &Path) -> ctxgraph_core::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir).map_err(storage_error)
}

/// Creates the database file as owner-only before SQLite opens it; SQLite
/// gives its WAL and shared-memory files the same permissions.
fn create_private_file(path: &Path) -> ctxgraph_core::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(path) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(storage_error(err)),
    }
}
