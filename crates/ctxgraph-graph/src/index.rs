//! Keeping the graph in step with the project's files.
//!
//! A file is extracted again only when its content hash or its extractor's
//! version differs from what the graph recorded, so re-indexing an
//! unchanged tree writes nothing.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use ctxgraph_core::graph::FileRecord;
use ctxgraph_core::traits::{Extractor, GraphStore};
use ctxgraph_core::{Error, Result};

use crate::lock::{LockFiles, Progress};

/// Progress is recorded after this many files.
const PROGRESS_EVERY: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexOptions {
    /// Larger files are not indexed.
    pub max_file_bytes: u64,
    /// Files with longer lines on average are not indexed; 0 means no
    /// limit.
    pub max_mean_line_bytes: u64,
}

/// What happened to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOutcome {
    Extracted,
    Unchanged,
    /// The file is gone (or no longer indexable) and left the graph.
    Removed,
    TooLarge,
    Binary,
    /// Minified code or embedded data, judged by the length of its lines.
    LongLines,
    /// No enabled extractor handles the file, or it is outside the root.
    NotIndexed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexReport {
    pub scanned: u64,
    pub extracted: u64,
    pub unchanged: u64,
    pub removed: u64,
    pub skipped: u64,
    /// Files that could not be read or extracted, with the reason.
    pub errors: Vec<(PathBuf, String)>,
}

impl IndexReport {
    fn count(&mut self, outcome: FileOutcome) {
        match outcome {
            FileOutcome::Extracted => self.extracted += 1,
            FileOutcome::Unchanged => self.unchanged += 1,
            FileOutcome::Removed => self.removed += 1,
            FileOutcome::TooLarge | FileOutcome::Binary | FileOutcome::LongLines => {
                self.skipped += 1;
            }
            FileOutcome::NotIndexed => {}
        }
    }
}

/// Tells the files a tool wrote from those written by hand.
pub trait GeneratedFiles: Send + Sync {
    /// `relative` is the path as the graph stores it.
    fn is_generated(&self, relative: &Path, source: &[u8]) -> bool;
}

/// Indexes the files under one project root into a graph store.
pub struct Indexer<'a> {
    root: PathBuf,
    store: &'a dyn GraphStore,
    extractors: Vec<Box<dyn Extractor>>,
    by_extension: HashMap<String, Vec<usize>>,
    options: IndexOptions,
    generated: Option<Box<dyn GeneratedFiles>>,
}

impl std::fmt::Debug for Indexer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Indexer")
            .field("root", &self.root)
            .field(
                "languages",
                &self
                    .extractors
                    .iter()
                    .map(|e| e.language())
                    .collect::<Vec<_>>(),
            )
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<'a> Indexer<'a> {
    /// When several extractors claim an extension, the first one that
    /// recognizes a file's content takes it, else the first one listed.
    pub fn new(
        root: impl Into<PathBuf>,
        store: &'a dyn GraphStore,
        extractors: Vec<Box<dyn Extractor>>,
        options: IndexOptions,
    ) -> Self {
        let mut by_extension: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, extractor) in extractors.iter().enumerate() {
            for extension in extractor.extensions() {
                by_extension
                    .entry(extension.to_ascii_lowercase())
                    .or_default()
                    .push(index);
            }
        }
        Self {
            root: root.into(),
            store,
            extractors,
            by_extension,
            options,
            generated: None,
        }
    }

    /// Marks the files `generated` says a tool wrote; without it no file is
    /// generated.
    #[must_use]
    pub fn with_generated(mut self, generated: Box<dyn GeneratedFiles>) -> Self {
        self.generated = Some(generated);
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `path` relative to the root with `/` separators, as the graph stores
    /// it; `None` for a path outside the root.
    pub fn relative(&self, path: &Path) -> Option<PathBuf> {
        relative_path(&self.root, path)
    }

    /// Extractors claiming the file's extension, in the order listed.
    fn claimants(&self, relative: &Path) -> &[usize] {
        relative
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .and_then(|extension| self.by_extension.get(&extension))
            .map_or(&[], Vec::as_slice)
    }

    fn extractor_for(&self, relative: &Path, source: &[u8]) -> Option<&dyn Extractor> {
        let claimants = self.claimants(relative);
        let chosen = match claimants {
            [] | [_] => claimants.first(),
            several => several
                .iter()
                .find(|&&i| self.extractors[i].recognizes(source))
                .or(several.first()),
        }
        .filter(|&&i| !self.extractors[i].rejects(source));
        chosen.map(|&i| self.extractors[i].as_ref())
    }

    /// Files an extractor handles, relative to the root, in name order.
    /// `.gitignore` and `.ignore` files apply even outside a git checkout;
    /// hidden files and directories are skipped.
    pub fn candidates(&self) -> Vec<PathBuf> {
        let walker = ignore::WalkBuilder::new(&self.root)
            .require_git(false)
            .sort_by_file_name(std::cmp::Ord::cmp)
            .build();
        walker
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_type().is_some_and(|t| t.is_file()))
            .filter_map(|entry| self.relative(entry.path()))
            .filter(|relative| !self.claimants(relative).is_empty())
            .collect()
    }

    /// Brings one file's graph up to date.
    pub fn update_file(&self, path: &Path) -> Result<FileOutcome> {
        let Some(relative) = self.relative(path) else {
            return Ok(FileOutcome::NotIndexed);
        };
        if self.claimants(&relative).is_empty() {
            return Ok(FileOutcome::NotIndexed);
        }
        let absolute = self.root.join(&relative);
        let unindexable = |outcome: FileOutcome| -> Result<FileOutcome> {
            // A file that was indexed before but no longer qualifies leaves.
            if self.store.file(&relative)?.is_some() {
                self.store.remove_file(&relative)?;
            }
            Ok(outcome)
        };
        let metadata = match std::fs::metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return if self.store.file(&relative)?.is_some() {
                    self.store.remove_file(&relative)?;
                    Ok(FileOutcome::Removed)
                } else {
                    Ok(FileOutcome::NotIndexed)
                };
            }
            Err(err) => return Err(io_error(&absolute, &err)),
        };
        if metadata.len() > self.options.max_file_bytes {
            return unindexable(FileOutcome::TooLarge);
        }
        let source = std::fs::read(&absolute).map_err(|e| io_error(&absolute, &e))?;
        if source.contains(&0) {
            return unindexable(FileOutcome::Binary);
        }
        let limit = self.options.max_mean_line_bytes;
        if limit > 0 && mean_line_bytes(&source) > limit {
            return unindexable(FileOutcome::LongLines);
        }
        let Some(extractor) = self.extractor_for(&relative, &source) else {
            return unindexable(FileOutcome::NotIndexed);
        };
        let hash = content_hash(&source);
        let generated = self
            .generated
            .as_ref()
            .is_some_and(|g| g.is_generated(&relative, &source));
        if let Some(recorded) = self.store.file(&relative)?
            && recorded.content_hash == hash
            && recorded.extractor_version == extractor.version()
            && recorded.generated == generated
        {
            return Ok(FileOutcome::Unchanged);
        }
        let graph = extractor.extract(&relative, &source)?;
        self.store.replace_file(
            &FileRecord {
                path: relative,
                content_hash: hash,
                language: extractor.language().to_owned(),
                extractor_version: extractor.version().to_owned(),
                generated,
            },
            &graph,
        )?;
        Ok(FileOutcome::Extracted)
    }

    /// Indexes every candidate file and removes files the walk no longer
    /// finds. A file that fails is reported and does not stop the run.
    pub fn run(&self, progress: &mut dyn FnMut(Progress)) -> Result<IndexReport> {
        let candidates = self.candidates();
        let total = candidates.len() as u64;
        let mut report = IndexReport::default();
        progress(Progress { done: 0, total });
        for (done, relative) in (1u64..).zip(&candidates) {
            report.scanned += 1;
            match self.update_file(relative) {
                Ok(outcome) => report.count(outcome),
                Err(err) => report.errors.push((relative.clone(), err.to_string())),
            }
            if done % PROGRESS_EVERY == 0 {
                progress(Progress { done, total });
            }
        }
        let found: HashSet<&PathBuf> = candidates.iter().collect();
        for recorded in self.store.file_paths()? {
            if !found.contains(&recorded) {
                self.store.remove_file(&recorded)?;
                report.removed += 1;
            }
        }
        progress(Progress { done: total, total });
        Ok(report)
    }
}

fn mean_line_bytes(source: &[u8]) -> u64 {
    let lines = source.split(|&b| b == b'\n').count().max(1);
    (source.len() / lines) as u64
}

/// `path` relative to `root` with `/` separators, as the graph stores it;
/// `None` for a path outside the root. A relative `path` is taken as
/// relative to the root already. `.` and `..` are resolved by name.
pub fn relative_path(root: &Path, path: &Path) -> Option<PathBuf> {
    let canonical;
    let relative = if path.is_absolute() {
        if let Ok(relative) = path.strip_prefix(root) {
            relative
        } else {
            // Named through a symlink or a non-canonical form (macOS
            // `/var`, Windows without `\\?\`): compare canonical paths.
            canonical = canonical_path(path)?;
            canonical.strip_prefix(root).ok()?
        }
    } else {
        path
    };
    let mut parts: Vec<String> = Vec::new();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    (!parts.is_empty()).then(|| PathBuf::from(parts.join("/")))
}

/// The hash recorded for a file's content (`FileRecord::content_hash`).
pub fn content_hash(source: &[u8]) -> String {
    blake3::hash(source).to_hex().to_string()
}

/// Applies every queued path until the queue stays empty.
fn drain(indexer: &Indexer<'_>, files: &LockFiles, report: &mut IndexReport) -> Result<()> {
    loop {
        let queued = files.take_queued()?;
        if queued.is_empty() {
            return Ok(());
        }
        for path in queued {
            match indexer.update_file(&path) {
                Ok(outcome) => report.count(outcome),
                Err(err) => report.errors.push((path, err.to_string())),
            }
        }
    }
}

/// After the lock is released a path may have been queued by a hook that
/// saw the lock still held; apply it if no other indexer took over.
fn drain_after_release(
    indexer: &Indexer<'_>,
    files: &LockFiles,
    report: &mut IndexReport,
) -> Result<()> {
    while files.has_queued() {
        let Some(lock) = files.try_acquire()? else {
            return Ok(());
        };
        drain(indexer, files, report)?;
        drop(lock);
    }
    Ok(())
}

/// Indexes the whole project under the lock, then the paths queued while it
/// ran. `None` when another live indexer holds the lock.
pub fn index_project(indexer: &Indexer<'_>, files: &LockFiles) -> Result<Option<IndexReport>> {
    let Some(lock) = files.try_acquire()? else {
        return Ok(None);
    };
    // A failed progress write only makes the lock look stale sooner.
    let mut report = indexer.run(&mut |progress| {
        let _ = lock.update(progress);
    })?;
    drain(indexer, files, &mut report)?;
    drop(lock);
    drain_after_release(indexer, files, &mut report)?;
    Ok(Some(report))
}

/// What [`update_or_queue`] did with an edited file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditOutcome {
    Applied(FileOutcome),
    /// An indexer holds the lock and will apply the file before it exits.
    Queued,
}

/// Updates an edited file now, or queues it for the indexer holding the
/// lock. After queueing it looks at the lock again: an indexer that
/// released the lock meanwhile may have missed the queued path.
pub fn update_or_queue(
    indexer: &Indexer<'_>,
    files: &LockFiles,
    path: &Path,
) -> Result<EditOutcome> {
    let mut report = IndexReport::default();
    if let Some(lock) = files.try_acquire()? {
        let outcome = indexer.update_file(path)?;
        drain(indexer, files, &mut report)?;
        drop(lock);
        drain_after_release(indexer, files, &mut report)?;
        return Ok(EditOutcome::Applied(outcome));
    }
    let queued = indexer.relative(path).ok_or_else(|| {
        Error::Other(format!("{} is outside {}", path.display(), indexer.root().display()).into())
    })?;
    files.queue(&queued)?;
    drain_after_release(indexer, files, &mut report)?;
    Ok(EditOutcome::Queued)
}

/// The canonical form of `path`; for a file that no longer exists, its
/// canonical directory joined with its name.
fn canonical_path(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok().or_else(|| {
        let parent = std::fs::canonicalize(path.parent()?).ok()?;
        Some(parent.join(path.file_name()?))
    })
}

fn io_error(path: &Path, err: &std::io::Error) -> Error {
    Error::Other(format!("{}: {err}", path.display()).into())
}
