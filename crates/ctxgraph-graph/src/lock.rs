//! The per-project index lock, its progress record and the queue of paths
//! edited while an indexer holds the lock.
//!
//! The lock file holds `<unix-ms of last update> <done> <total>` and is
//! rewritten as indexing goes. A lock not rewritten for the stale period
//! belongs to a crashed indexer and is taken over.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ctxgraph_core::{Error, Result};

/// Progress of a running index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// The lock and queue files of one project database.
#[derive(Debug, Clone)]
pub struct LockFiles {
    pub lock: PathBuf,
    pub pending: PathBuf,
    pub stale_after: Duration,
}

impl LockFiles {
    /// Lock and queue files next to `database`.
    pub fn beside(database: &Path, stale_after: Duration) -> Self {
        Self {
            lock: database.with_extension("index-lock"),
            pending: database.with_extension("index-pending"),
            stale_after,
        }
    }

    /// Takes the lock unless a live indexer holds it.
    pub fn try_acquire(&self) -> Result<Option<IndexLock>> {
        for _ in 0..2 {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.lock)
            {
                Ok(mut file) => {
                    file.write_all(record(Progress { done: 0, total: 0 }).as_bytes())
                        .map_err(|e| io_error(&self.lock, &e))?;
                    return Ok(Some(IndexLock {
                        path: self.lock.clone(),
                    }));
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    if self.status()?.is_some() {
                        return Ok(None);
                    }
                    // Stale: the holder stopped updating it.
                    match std::fs::remove_file(&self.lock) {
                        Ok(()) => {}
                        Err(err) if err.kind() == ErrorKind::NotFound => {}
                        Err(err) => return Err(io_error(&self.lock, &err)),
                    }
                }
                Err(err) => return Err(io_error(&self.lock, &err)),
            }
        }
        Ok(None)
    }

    /// Progress of the indexer holding the lock, or `None` when no live
    /// indexer holds it.
    pub fn status(&self) -> Result<Option<Progress>> {
        let text = match std::fs::read_to_string(&self.lock) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(io_error(&self.lock, &err)),
        };
        let mut fields = text.split_whitespace().map(str::parse::<u64>);
        let (Some(Ok(updated)), Some(Ok(done)), Some(Ok(total))) =
            (fields.next(), fields.next(), fields.next())
        else {
            // Half-written by a holder that is starting up: treat as live.
            return Ok(Some(Progress { done: 0, total: 0 }));
        };
        let age = now_ms().saturating_sub(updated);
        if u128::from(age) > self.stale_after.as_millis() {
            return Ok(None);
        }
        Ok(Some(Progress { done, total }))
    }

    /// Queues `path` for the indexer holding the lock.
    pub fn queue(&self, path: &Path) -> Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.pending)
            .map_err(|e| io_error(&self.pending, &e))?;
        writeln!(file, "{}", path.to_string_lossy()).map_err(|e| io_error(&self.pending, &e))
    }

    pub fn has_queued(&self) -> bool {
        self.pending.exists()
    }

    /// Takes every queued path, emptying the queue. Paths queued while this
    /// runs land in a fresh queue file and are taken next time.
    pub fn take_queued(&self) -> Result<Vec<PathBuf>> {
        let taken = self.pending.with_extension("index-pending-taken");
        match std::fs::rename(&self.pending, &taken) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_error(&self.pending, &err)),
        }
        let text = std::fs::read_to_string(&taken).map_err(|e| io_error(&taken, &e))?;
        std::fs::remove_file(&taken).map_err(|e| io_error(&taken, &e))?;
        let mut paths: Vec<PathBuf> = text
            .lines()
            .filter(|l| !l.is_empty())
            .map(PathBuf::from)
            .collect();
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// The held lock; dropping it releases the lock.
#[derive(Debug)]
pub struct IndexLock {
    path: PathBuf,
}

impl IndexLock {
    /// Records progress, which also shows the holder is alive.
    pub fn update(&self, progress: Progress) -> Result<()> {
        std::fs::write(&self.path, record(progress)).map_err(|e| io_error(&self.path, &e))
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        // Nothing useful can be done if this fails: the lock goes stale and
        // the next indexer takes it over.
        let _ = std::fs::remove_file(&self.path);
    }
}

fn record(progress: Progress) -> String {
    format!("{} {} {}\n", now_ms(), progress.done, progress.total)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn io_error(path: &Path, err: &std::io::Error) -> Error {
    Error::Other(format!("{}: {err}", path.display()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path, stale_after: Duration) -> LockFiles {
        LockFiles::beside(&dir.join("db.sqlite"), stale_after)
    }

    #[test]
    fn one_holder_at_a_time_and_release_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path(), Duration::from_secs(60));
        let lock = files.try_acquire().unwrap().expect("free");
        assert!(files.try_acquire().unwrap().is_none());
        lock.update(Progress { done: 3, total: 10 }).unwrap();
        assert_eq!(
            files.status().unwrap(),
            Some(Progress { done: 3, total: 10 })
        );
        drop(lock);
        assert_eq!(files.status().unwrap(), None);
        assert!(files.try_acquire().unwrap().is_some());
    }

    #[test]
    fn stale_lock_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path(), Duration::from_secs(60));
        std::fs::write(&files.lock, "1000 5 9\n").unwrap();
        assert_eq!(files.status().unwrap(), None);
        let lock = files.try_acquire().unwrap().expect("stale lock taken over");
        assert_eq!(
            files.status().unwrap(),
            Some(Progress { done: 0, total: 0 })
        );
        drop(lock);
    }

    #[test]
    fn queue_keeps_paths_until_taken() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path(), Duration::from_secs(60));
        assert_eq!(files.take_queued().unwrap(), Vec::<PathBuf>::new());
        files.queue(Path::new("src/b.rs")).unwrap();
        files.queue(Path::new("src/a.rs")).unwrap();
        files.queue(Path::new("src/b.rs")).unwrap();
        assert_eq!(
            files.take_queued().unwrap(),
            vec![PathBuf::from("src/a.rs"), PathBuf::from("src/b.rs")]
        );
        assert_eq!(files.take_queued().unwrap(), Vec::<PathBuf>::new());
    }
}
