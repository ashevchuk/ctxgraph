//! The indexer on a copy of `fixtures/projects/`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ctxgraph_core::Result;
use ctxgraph_core::graph::{
    AmbiguousReference, Direction, Edge, EdgeKind, FileGraph, FileLinks, FileRecord, GraphOverview,
    GraphStats, Node, NodeId, NodeKind,
};
use ctxgraph_core::traits::{Extractor, GraphStore};
use ctxgraph_graph::index::{
    EditOutcome, FileOutcome, IndexOptions, Indexer, index_project, relative_path, update_or_queue,
};
use ctxgraph_graph::lock::LockFiles;
use ctxgraph_graph::{BUILTIN_LANGUAGES, builtin};
use ctxgraph_store::{SqliteGraphStore, StoreOptions};

const FIXTURE_FILES: u64 = 12;
const OPTIONS: IndexOptions = IndexOptions {
    max_file_bytes: 1024 * 1024,
    max_mean_line_bytes: 500,
};

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        copy_tree(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects"),
            &root,
        );
        let db = dir.path().join("graph.sqlite");
        Self {
            _dir: dir,
            root,
            db,
        }
    }

    fn store(&self) -> CountingStore {
        CountingStore {
            inner: SqliteGraphStore::open(&self.db, &StoreOptions::default()).unwrap(),
            replaced: AtomicU64::new(0),
            removed: AtomicU64::new(0),
        }
    }

    fn locks(&self) -> LockFiles {
        LockFiles::beside(&self.db, Duration::from_secs(60))
    }
}

fn extractors() -> Vec<Box<dyn Extractor>> {
    BUILTIN_LANGUAGES
        .iter()
        .map(|l| Box::new(builtin(l).unwrap().unwrap()) as Box<dyn Extractor>)
        .collect()
}

/// Counts writes so tests can tell that nothing was written.
struct CountingStore {
    inner: SqliteGraphStore,
    replaced: AtomicU64,
    removed: AtomicU64,
}

impl CountingStore {
    fn writes(&self) -> (u64, u64) {
        (
            self.replaced.load(Ordering::SeqCst),
            self.removed.load(Ordering::SeqCst),
        )
    }
}

impl GraphStore for CountingStore {
    fn replace_file(&self, file: &FileRecord, graph: &FileGraph) -> Result<()> {
        self.replaced.fetch_add(1, Ordering::SeqCst);
        self.inner.replace_file(file, graph)
    }
    fn remove_file(&self, path: &Path) -> Result<()> {
        self.removed.fetch_add(1, Ordering::SeqCst);
        self.inner.remove_file(path)
    }
    fn file(&self, path: &Path) -> Result<Option<FileRecord>> {
        self.inner.file(path)
    }
    fn file_paths(&self) -> Result<Vec<PathBuf>> {
        self.inner.file_paths()
    }
    fn node(&self, id: &NodeId) -> Result<Option<Node>> {
        self.inner.node(id)
    }
    fn find_by_name(&self, name: &str, limit: usize) -> Result<Vec<Node>> {
        self.inner.find_by_name(name, limit)
    }
    fn nodes_in_file(&self, path: &Path) -> Result<Vec<Node>> {
        self.inner.nodes_in_file(path)
    }
    fn neighbors(&self, id: &NodeId, d: Direction, k: &[EdgeKind]) -> Result<Vec<(Edge, Node)>> {
        self.inner.neighbors(id, d, k)
    }
    fn ambiguous_references(&self, id: &NodeId) -> Result<Vec<AmbiguousReference>> {
        self.inner.ambiguous_references(id)
    }
    fn stats(&self) -> Result<GraphStats> {
        self.inner.stats()
    }
    fn overview(&self, limit: usize) -> Result<GraphOverview> {
        self.inner.overview(limit)
    }
    fn file_links(&self) -> Result<FileLinks> {
        self.inner.file_links()
    }
    fn node_at(&self, path: &Path, line: u64) -> Result<Option<NodeId>> {
        self.inner.node_at(path, line)
    }
    fn enrichment(&self, enricher: &str) -> Result<Option<(String, String)>> {
        self.inner.enrichment(enricher)
    }
    fn enrichments(&self) -> Result<Vec<String>> {
        self.inner.enrichments()
    }
    fn replace_enrichment(&self, e: &str, v: &str, s: &str, g: &FileGraph) -> Result<()> {
        self.inner.replace_enrichment(e, v, s, g)
    }
    fn remove_enrichment(&self, enricher: &str) -> Result<()> {
        self.inner.remove_enrichment(enricher)
    }
}

/// Wraps a built-in extractor to slow it down or change its version.
struct Wrapped {
    inner: Box<dyn Extractor>,
    delay: Duration,
    version: String,
}

impl Extractor for Wrapped {
    fn language(&self) -> &str {
        self.inner.language()
    }
    fn version(&self) -> &str {
        &self.version
    }
    fn extensions(&self) -> &[&str] {
        self.inner.extensions()
    }
    fn extract(&self, path: &Path, source: &[u8]) -> Result<FileGraph> {
        std::thread::sleep(self.delay);
        self.inner.extract(path, source)
    }
}

fn wrapped(delay: Duration, version_suffix: &str) -> Vec<Box<dyn Extractor>> {
    extractors()
        .into_iter()
        .map(|inner| {
            let version = format!("{}{version_suffix}", inner.version());
            Box::new(Wrapped {
                inner,
                delay,
                version,
            }) as Box<dyn Extractor>
        })
        .collect()
}

fn hash_of(path: &Path) -> String {
    blake3::hash(&std::fs::read(path).unwrap())
        .to_hex()
        .to_string()
}

#[test]
fn reindexing_an_unchanged_tree_writes_nothing() {
    let project = Project::new();
    let store = project.store();
    let indexer = Indexer::new(&project.root, &store, extractors(), OPTIONS);

    let first = indexer.run(&mut |_| {}).unwrap();
    assert_eq!(first.errors, Vec::new());
    assert_eq!(
        (first.scanned, first.extracted),
        (FIXTURE_FILES, FIXTURE_FILES)
    );
    assert_eq!(store.stats().unwrap().files, FIXTURE_FILES);
    let writes_after_first = store.writes();

    let second = indexer.run(&mut |_| {}).unwrap();
    assert_eq!(
        (second.extracted, second.unchanged, second.removed),
        (0, FIXTURE_FILES, 0)
    );
    assert_eq!(store.writes(), writes_after_first);
}

#[test]
fn only_a_changed_file_is_extracted_again() {
    let project = Project::new();
    let store = project.store();
    let indexer = Indexer::new(&project.root, &store, extractors(), OPTIONS);
    indexer.run(&mut |_| {}).unwrap();
    let (replaced, _) = store.writes();

    let tok = project.root.join("python/tok.py");
    std::fs::write(&tok, "def tokenize(source):\n    return source.split()\n").unwrap();
    let report = indexer.run(&mut |_| {}).unwrap();
    assert_eq!((report.extracted, report.unchanged), (1, FIXTURE_FILES - 1));
    assert_eq!(store.writes().0, replaced + 1);
    assert_eq!(
        store
            .file(Path::new("python/tok.py"))
            .unwrap()
            .unwrap()
            .content_hash,
        hash_of(&tok)
    );
    // The Python Token class is gone; other languages keep theirs.
    let tokens: Vec<PathBuf> = store
        .find_by_name("Token", 10)
        .unwrap()
        .into_iter()
        .map(|n| n.path)
        .collect();
    assert!(
        !tokens.contains(&PathBuf::from("python/tok.py")),
        "{tokens:?}"
    );
    assert!(
        tokens.contains(&PathBuf::from("rust/src/tok.rs")),
        "{tokens:?}"
    );
}

#[test]
fn deleted_files_leave_the_graph() {
    let project = Project::new();
    let store = project.store();
    let indexer = Indexer::new(&project.root, &store, extractors(), OPTIONS);
    indexer.run(&mut |_| {}).unwrap();
    std::fs::remove_file(project.root.join("rust/src/tok.rs")).unwrap();
    let report = indexer.run(&mut |_| {}).unwrap();
    assert_eq!(report.removed, 1);
    assert_eq!(store.file(Path::new("rust/src/tok.rs")).unwrap(), None);
    assert_eq!(store.stats().unwrap().files, FIXTURE_FILES - 1);
}

#[test]
fn ignored_and_hidden_files_are_not_candidates() {
    let project = Project::new();
    std::fs::write(project.root.join(".gitignore"), "generated/\n").unwrap();
    for dir in ["generated", ".hidden"] {
        std::fs::create_dir_all(project.root.join(dir)).unwrap();
        std::fs::write(project.root.join(dir).join("x.rs"), "fn x() {}\n").unwrap();
    }
    std::fs::write(project.root.join("notes.txt"), "not code\n").unwrap();
    let store = project.store();
    let indexer = Indexer::new(&project.root, &store, extractors(), OPTIONS);
    let candidates = indexer.candidates();
    assert_eq!(candidates.len() as u64, FIXTURE_FILES, "{candidates:?}");
    assert!(
        candidates
            .iter()
            .all(|p| !p.starts_with("generated") && !p.starts_with(".hidden"))
    );
    assert!(candidates.contains(&PathBuf::from("rust/src/parser.rs")));
}

#[test]
fn large_and_binary_files_are_skipped_and_leave_the_graph() {
    let project = Project::new();
    let store = project.store();
    let small = IndexOptions {
        max_file_bytes: 400,
        max_mean_line_bytes: 500,
    };
    let indexer = Indexer::new(&project.root, &store, extractors(), small);
    let report = indexer.run(&mut |_| {}).unwrap();
    // parser.rs and parser.ts are over 400 bytes.
    assert!(report.skipped >= 2, "{report:?}");
    assert_eq!(store.file(Path::new("rust/src/parser.rs")).unwrap(), None);

    let big = IndexOptions {
        max_file_bytes: 1024 * 1024,
        max_mean_line_bytes: 500,
    };
    let indexer = Indexer::new(&project.root, &store, extractors(), big);
    indexer.run(&mut |_| {}).unwrap();
    assert!(
        store
            .file(Path::new("rust/src/parser.rs"))
            .unwrap()
            .is_some()
    );

    let binary = project.root.join("rust/src/parser.rs");
    std::fs::write(&binary, b"fn a() {}\0\x01\x02").unwrap();
    assert_eq!(indexer.update_file(&binary).unwrap(), FileOutcome::Binary);
    assert_eq!(store.file(Path::new("rust/src/parser.rs")).unwrap(), None);
}

#[test]
fn a_new_extractor_version_extracts_everything_again() {
    let project = Project::new();
    let store = project.store();
    Indexer::new(&project.root, &store, extractors(), OPTIONS)
        .run(&mut |_| {})
        .unwrap();
    let report = Indexer::new(
        &project.root,
        &store,
        wrapped(Duration::ZERO, "-next"),
        OPTIONS,
    )
    .run(&mut |_| {})
    .unwrap();
    assert_eq!(report.extracted, FIXTURE_FILES);
    assert!(
        store
            .file(Path::new("c/parser.c"))
            .unwrap()
            .unwrap()
            .extractor_version
            .ends_with("-next")
    );
}

#[test]
fn single_files_outside_the_root_or_without_extractor_are_not_indexed() {
    let project = Project::new();
    let store = project.store();
    let indexer = Indexer::new(&project.root, &store, extractors(), OPTIONS);
    assert_eq!(
        indexer.update_file(Path::new("/elsewhere/a.rs")).unwrap(),
        FileOutcome::NotIndexed
    );
    assert_eq!(
        indexer.update_file(Path::new("README.md")).unwrap(),
        FileOutcome::NotIndexed
    );
    assert_eq!(
        indexer.update_file(Path::new("gone.rs")).unwrap(),
        FileOutcome::NotIndexed
    );
    let absolute = project.root.join("c/parser.c");
    assert_eq!(
        indexer.update_file(&absolute).unwrap(),
        FileOutcome::Extracted
    );
    assert_eq!(
        indexer.update_file(Path::new("c/parser.c")).unwrap(),
        FileOutcome::Unchanged
    );
}

#[test]
fn an_edit_while_indexing_is_queued_applied_and_progress_is_visible() {
    let project = Project::new();
    let locks = project.locks();
    let edited = project.root.join("javascript/tok.js");

    std::thread::scope(|scope| {
        let background = scope.spawn(|| {
            // Its own connection, as a separate indexer process would have.
            let store = project.store();
            let indexer = Indexer::new(
                &project.root,
                &store,
                wrapped(Duration::from_millis(150), ""),
                OPTIONS,
            );
            index_project(&indexer, &locks).unwrap()
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        let progress = loop {
            if let Some(progress) = locks.status().unwrap()
                && progress.total > 0
            {
                break progress;
            }
            assert!(Instant::now() < deadline, "indexer never reported progress");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(progress.total, FIXTURE_FILES);

        std::fs::write(&edited, "export function tokenize(s) { return [s]; }\n").unwrap();
        let store = project.store();
        let indexer = Indexer::new(&project.root, &store, extractors(), OPTIONS);
        assert_eq!(
            update_or_queue(&indexer, &locks, &edited).unwrap(),
            EditOutcome::Queued
        );

        let report = background.join().unwrap().expect("the lock was free");
        assert_eq!(report.errors, Vec::new());
    });

    let store = project.store();
    assert_eq!(
        store
            .file(Path::new("javascript/tok.js"))
            .unwrap()
            .unwrap()
            .content_hash,
        hash_of(&edited)
    );
    assert_eq!(locks.status().unwrap(), None);
    assert!(!locks.has_queued());
}

#[test]
fn edits_apply_directly_when_no_indexer_runs_and_a_held_lock_blocks_indexing() {
    let project = Project::new();
    let locks = project.locks();
    let store = project.store();
    let indexer = Indexer::new(&project.root, &store, extractors(), OPTIONS);
    let file = project.root.join("python/parser.py");
    assert_eq!(
        update_or_queue(&indexer, &locks, &file).unwrap(),
        EditOutcome::Applied(FileOutcome::Extracted)
    );

    let held = locks.try_acquire().unwrap().unwrap();
    assert_eq!(index_project(&indexer, &locks).unwrap(), None);
    drop(held);
    let report = index_project(&indexer, &locks).unwrap().unwrap();
    assert_eq!(report.extracted, FIXTURE_FILES - 1);
}

/// Agents name files the way the user sees them, which may go through a
/// symlink (macOS temporary directories) while the root is canonical.
#[cfg(unix)]
#[test]
fn paths_through_a_symlink_to_the_root_are_inside_it() {
    let project = Project::new();
    let root = std::fs::canonicalize(&project.root).unwrap();
    let link = project.root.with_file_name("link");
    std::os::unix::fs::symlink(&root, &link).unwrap();
    let store = project.store();
    let indexer = Indexer::new(&root, &store, extractors(), OPTIONS);
    assert_eq!(
        indexer.update_file(&link.join("c/parser.c")).unwrap(),
        FileOutcome::Extracted
    );
    assert!(store.file(Path::new("c/parser.c")).unwrap().is_some());
    std::fs::remove_file(root.join("c/parser.c")).unwrap();
    assert_eq!(
        indexer.update_file(&link.join("c/parser.c")).unwrap(),
        FileOutcome::Removed
    );
}

#[test]
fn dot_segments_never_lead_out_of_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let relative = |path: &str| relative_path(&root, Path::new(path));
    assert_eq!(relative("./src/../lib.rs"), Some(PathBuf::from("lib.rs")));
    assert_eq!(relative("../outside.rs"), None);
    assert_eq!(relative("src/../../outside.rs"), None);
    assert_eq!(relative_path(&root, &root.join("../outside.rs")), None);
    assert_eq!(
        relative_path(&root, &root.join("src/../lib.rs")),
        Some(PathBuf::from("lib.rs"))
    );
}

#[test]
fn a_header_is_read_as_the_language_of_its_content() {
    let project = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let store =
        SqliteGraphStore::open(&data.path().join("g.sqlite"), &StoreOptions::default()).unwrap();
    let path = project.path().join("shape.h");
    let indexer = |languages: &[&str]| {
        let extractors = languages
            .iter()
            .map(|l| Box::new(builtin(l).unwrap().unwrap()) as Box<dyn Extractor>)
            .collect();
        let options = IndexOptions {
            max_file_bytes: 1 << 20,
            max_mean_line_bytes: 500,
        };
        Indexer::new(project.path(), &store, extractors, options)
    };
    let language = || store.file(Path::new("shape.h")).unwrap().unwrap().language;
    let both = indexer(&["c", "cpp"]);

    std::fs::write(&path, "struct shape { int area; };\n").unwrap();
    both.update_file(&path).unwrap();
    assert_eq!(language(), "c");

    let class = "class Shape {\n public:\n  int area() { return 1; }\n};\n";
    std::fs::write(&path, class).unwrap();
    both.update_file(&path).unwrap();
    assert_eq!(language(), "cpp");
    let names: Vec<String> = store
        .nodes_in_file(Path::new("shape.h"))
        .unwrap()
        .into_iter()
        .filter(|n| n.kind != NodeKind::File)
        .map(|n| format!("{} {}", n.kind, n.qualified_name))
        .collect();
    assert_eq!(names, ["type Shape", "method Shape::area"]);

    // An unchanged file moves to the other language with the configuration.
    let only_c = indexer(&["c"]);
    assert_eq!(only_c.update_file(&path).unwrap(), FileOutcome::Extracted);
    assert_eq!(language(), "c");
    assert_eq!(both.update_file(&path).unwrap(), FileOutcome::Extracted);
    assert_eq!(both.update_file(&path).unwrap(), FileOutcome::Unchanged);
    assert_eq!(language(), "cpp");
}

#[test]
fn files_with_very_long_lines_stay_out_of_the_graph() {
    let project = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let store =
        SqliteGraphStore::open(&data.path().join("g.sqlite"), &StoreOptions::default()).unwrap();
    let path = project.path().join("lib.js");
    let indexer = Indexer::new(project.path(), &store, extractors(), OPTIONS);

    let readable = "function push(a) {\n  return a;\n}\n".repeat(50);
    std::fs::write(&path, &readable).unwrap();
    assert_eq!(indexer.update_file(&path).unwrap(), FileOutcome::Extracted);
    std::fs::write(&path, readable.replace('\n', " ")).unwrap();
    assert_eq!(indexer.update_file(&path).unwrap(), FileOutcome::LongLines);
    assert_eq!(store.file(Path::new("lib.js")).unwrap(), None);
}

#[test]
fn calls_into_the_standard_library_are_not_calls_of_the_project() {
    let calls = |language: &str, path: &str, source: &str| -> Vec<String> {
        let extractor = builtin(language).unwrap().unwrap();
        extractor
            .extract(Path::new(path), source.as_bytes())
            .unwrap()
            .references
            .into_iter()
            .filter(|r| r.kind == EdgeKind::Calls)
            .map(|r| r.name)
            .collect()
    };
    assert_eq!(
        calls(
            "cpp",
            "a.cpp",
            "void f() { std::move(a); vault::copy(b); ::swap(c); sort(d); }"
        ),
        ["copy", "swap", "sort"]
    );
    assert_eq!(
        calls(
            "rust",
            "a.rs",
            "fn f() { std::mem::take(a); core::swap(b); vault::copy(c); stdio::read(d); }"
        ),
        ["copy", "read"]
    );
}
