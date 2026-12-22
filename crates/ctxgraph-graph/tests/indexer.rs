//! The indexer on a copy of `fixtures/projects/`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ctxgraph_core::Result;
use ctxgraph_core::graph::{
    AmbiguousReference, Direction, Edge, EdgeKind, FileGraph, FileLinks, FileRecord, GraphOverview,
    GraphStats, Node, NodeId, NodeKind, Receiver, UnlinkedReference,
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
    fn unlinked_references(&self, id: &NodeId) -> Result<Vec<UnlinkedReference>> {
        self.inner.unlinked_references(id)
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
    fn fanout_neighbors(&self, id: &NodeId, max: usize) -> Result<Vec<(Edge, Node)>> {
        self.inner.fanout_neighbors(id, max)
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

/// Qualified names of the definitions, and the references as `kind name`.
fn extracted(language: &str, path: &str, source: &str) -> (Vec<String>, Vec<String>) {
    let extractor = builtin(language).unwrap().unwrap();
    let graph = extractor
        .extract(Path::new(path), source.as_bytes())
        .unwrap();
    (
        graph
            .nodes
            .iter()
            .filter(|n| n.kind != NodeKind::File)
            .map(|n| format!("{} {}", n.kind, n.qualified_name))
            .collect(),
        graph
            .references
            .iter()
            .map(|r| format!("{} {}", r.kind, r.name))
            .collect(),
    )
}

#[test]
fn cpp_members_are_named_by_their_class_wherever_they_are_defined() {
    let source = "\
namespace app {
class Base {
    Base();
    virtual ~Base() = default;
    bool operator==(const Base& other) const;
    Base& operator=(const Base&) { return *this; }
};
using Alias = Box<int>;
}
app::Base::~Base() {}
bool app::Base::operator==(const Base& other) const { return true; }
template <typename T> T app::Box<T>::get() { return T(); }
int* app::Base::raw() { return nullptr; }
void one::two::Three::four() {}
";
    assert_eq!(
        extracted("cpp", "a.cpp", source).0,
        [
            "module app",
            "type app::Base",
            "method app::Base::Base",
            "method app::Base::~Base",
            "method app::Base::operator==",
            "method app::Base::operator=",
            "type app::Alias",
            "method app::Base::~Base",
            "method app::Base::operator==",
            "method app::Box::get",
            "method app::Base::raw",
            "method one::two::Three::four",
        ]
    );
}

#[test]
fn cpp_calls_are_seen_through_qualifiers_templates_and_new() {
    let source = "\
struct Box : detail::Holder<int>, Plain<int>, std::exception {};
void f() {
    make<int>(); b->cast<int>(); util::pick<int>(); a::b::deep(); a::b::c::deepest();
    new Widget(1); new ui::Panel(); new ui::Grid<int>();
    std::chrono::now(); std::make_unique<int>(); new std::string(); static_cast<int>(x);
}
";
    assert_eq!(
        extracted("cpp", "a.cpp", source).1,
        [
            "inherits Holder",
            "inherits Plain",
            "calls make",
            "calls cast",
            "calls pick",
            "calls deep",
            "calls deepest",
            "calls Widget",
            "calls Panel",
            "calls Grid",
            "uses x",
        ]
    );
}

#[test]
fn typescript_types_are_seen_wherever_they_are_written() {
    let source = "\
type Kind = First | Second[];
enum Level { Low }
interface Shape extends Other, Wide<Item> { pair: [Left, Right]; map: Map<string, Entry>; }
class Lexer implements Iface<Arg> {
  tokens: Token[] = [];
  handler = () => { go(); };
  run(a: ns.Qual): Promise<Out[]> { return x as Cast; }
}
";
    let (definitions, references) = extracted("typescript", "a.ts", source);
    assert_eq!(
        definitions,
        [
            "type Kind",
            "type Level",
            "type Shape",
            "type Lexer",
            "method Lexer.handler",
            "method Lexer.run",
        ]
    );
    assert_eq!(
        references,
        [
            "references First",
            "references Second",
            "inherits Other",
            "inherits Wide",
            "references Item",
            "references Left",
            "references Right",
            "references Map",
            "references Entry",
            "inherits Iface",
            "references Arg",
            "references Token",
            "calls go",
            "references Qual",
            "references Promise",
            "references Out",
            "references Cast",
        ]
    );
}

#[test]
fn a_function_in_a_javascript_class_field_is_a_method() {
    let source = "class Panel {\n  onClick = () => { go(); };\n  size = 3;\n}\n";
    assert_eq!(
        extracted("javascript", "a.js", source).0,
        ["type Panel", "method Panel.onClick"]
    );
}

#[test]
fn a_call_records_what_it_is_made_on() {
    let receivers = |language: &str, path: &str, source: &str| -> Vec<(String, Receiver)> {
        let extractor = builtin(language).unwrap().unwrap();
        extractor
            .extract(Path::new(path), source.as_bytes())
            .unwrap()
            .references
            .into_iter()
            .filter(|r| r.kind == EdgeKind::Calls)
            .map(|r| (r.name, r.receiver))
            .collect()
    };
    let expected = |language: &str, on_value: Receiver| {
        let alone = if ["c", "cpp"].contains(&language) {
            Receiver::NameOrMember
        } else {
            Receiver::Name
        };
        [
            ("bare".to_owned(), alone),
            ("own".to_owned(), Receiver::Enclosing),
            ("field".to_owned(), on_value),
            ("value".to_owned(), on_value),
        ]
    };
    for (language, path, source, on_value) in [
        (
            "rust",
            "a.rs",
            "fn f() { bare(); self.own(); self.x.field(); v.value(); }",
            Receiver::Value,
        ),
        (
            "cpp",
            "a.cpp",
            "void f() { bare(); this->own(); this->x.field(); v->value<int>(); }",
            Receiver::Value,
        ),
        (
            "c",
            "a.c",
            "void f() { bare(); this->own(); x.y.field(); v->value(); }",
            Receiver::Value,
        ),
        (
            "python",
            "a.py",
            "def f(self):\n    bare()\n    self.own()\n    self.x.field()\n    v.value()\n",
            Receiver::ValueOrModule,
        ),
        (
            "typescript",
            "a.ts",
            "function f() { bare(); this.own(); this.x.field(); v.value(); }",
            Receiver::ValueOrModule,
        ),
    ] {
        assert_eq!(
            receivers(language, path, source),
            expected(language, on_value),
            "{language}"
        );
    }
}

#[test]
fn a_qualified_name_records_its_innermost_qualifier() {
    let references = |language: &str, path: &str, source: &str| -> Vec<String> {
        let graph = builtin(language)
            .unwrap()
            .unwrap()
            .extract(Path::new(path), source.as_bytes())
            .unwrap();
        let mut found: Vec<String> = graph
            .references
            .into_iter()
            .filter(|r| r.receiver != Receiver::Macro)
            .map(|r| {
                let qualifier = r.qualifier.as_deref().unwrap_or("-");
                format!("{} {qualifier} {}", r.name, r.receiver.name())
            })
            .collect();
        found.sort();
        found
    };
    assert_eq!(
        references(
            "cpp",
            "a.cpp",
            "void f() { fs::path(p); app::index::open(); Box<int>::make<char>(); ::global(); alone(); std::move(x); }
             void g(json::Value &v, std::string s);"
        ),
        [
            "Box - name_or_member",
            "Value json none",
            "alone - name_or_member",
            "global - name",
            "make Box none",
            "open index none",
            "p - name_or_member",
            "path fs none",
            "x - name_or_member",
        ]
    );
    assert_eq!(
        references(
            "rust",
            "a.rs",
            "impl Parser { fn f() {
                Vec::<u8>::new(); crate::graph::open(); super::up(); Self::own(); <T as Tr>::cast();
                vec![Lexer::make(), self::near(), Self::listed()];
            } }"
        ),
        [
            "cast - none",
            "listed - enclosing",
            "make Lexer none",
            "near - none",
            "new Vec none",
            "open graph none",
            "own - enclosing",
            "up - none",
        ]
    );
}

#[test]
fn a_nested_cpp_namespace_is_part_of_the_names_inside_it() {
    let source = "namespace app::index {\nclass Database { void open(); };\n}\n";
    assert_eq!(
        extracted("cpp", "a.hpp", source).0,
        [
            "module app::index",
            "type app::index::Database",
            "method app::index::Database::open",
        ]
    );
}

/// References as `name qualifier receiver`.
fn references_in(language: &str, path: &str, source: &str, kind: &EdgeKind) -> Vec<String> {
    let graph = builtin(language)
        .unwrap()
        .unwrap()
        .extract(Path::new(path), source.as_bytes())
        .unwrap();
    let of_kind = graph.references.into_iter().filter(|r| r.kind == *kind);
    of_kind
        .map(|r| {
            let qualifier = r.qualifier.as_deref().unwrap_or("-");
            format!("{} {qualifier} {}", r.name, r.receiver.name())
        })
        .collect()
}

#[test]
fn an_import_records_the_file_it_names() {
    for (language, path, source, expected) in [
        (
            "cpp",
            "a.cpp",
            "#include <nlohmann/json.hpp>\n#include <string>\n",
            &["json nlohmann/json.hpp file", "string string file"][..],
        ),
        (
            "typescript",
            "a.ts",
            "import a from './lib/tok.js';\nimport b from 'path';\nimport c from '@app/lib/tok';\n",
            &[
                "tok ./lib/tok.* file",
                "path node_modules/path.* file",
                "tok lib/tok.* file",
            ],
        ),
        (
            "python",
            "a.py",
            "import pkg.tok\nfrom lib import x\n",
            &["tok pkg/tok.* file", "lib lib.* file"],
        ),
        (
            "rust",
            "a.rs",
            "use crate::graph::Node;\nuse serde::{Serialize};\nuse super::up;\n",
            &["Node graph none", "Serialize serde none", "up - none"],
        ),
    ] {
        assert_eq!(
            references_in(language, path, source, &EdgeKind::Imports),
            expected,
            "{language}"
        );
    }
}

#[test]
fn javascript_modules_and_aliases_of_their_members_are_followed() {
    let source = "\
window.Common = (function () {
  function base() {}
  return { base: base };
})();
const api = { get() {}, put: function () {} };
(function () {
  var base = Common.base;
  const { el, text: label } = window.Dom;
  function page() { base(); el(); label(); other(); api.get(); window.Dom.row(); }
})();
function outside() { base(); }
";
    assert_eq!(
        extracted("javascript", "a.js", source).0,
        [
            "module Common",
            "function Common.base",
            "module api",
            "function api.get",
            "function api.put",
            "function page",
            "function outside",
        ]
    );
    assert_eq!(
        references_in("javascript", "a.js", source, &EdgeKind::Calls),
        [
            "base Common value_or_module",
            "el Dom value_or_module",
            "text Dom value_or_module",
            "other - name",
            "get api value_or_module",
            "row window.Dom value_or_module",
            "base - name",
        ]
    );
}

#[test]
fn qt_macros_do_not_cut_a_class_short() {
    let source = "\
LIB_BEGIN_NAMESPACE
class Segment : public QObject
{
\tQ_OBJECT

public:
\tstruct Sample { float min; };
\tvoid append();
private Q_SLOTS:
\tvoid on_data();
Q_SIGNALS:
\tvoid changed();
};
void Segment::append() { connect(a, SIGNAL(changed()), this, SLOT(on_data())); }
LIB_END_NAMESPACE
";
    assert_eq!(
        extracted("cpp", "a.cpp", source).0,
        [
            "type Segment",
            "type Segment::Sample",
            "method Segment::append",
            "method Segment::on_data",
            "method Segment::changed",
            "method Segment::append",
        ]
    );
    assert_eq!(
        references_in("cpp", "a.cpp", source, &EdgeKind::Calls),
        [
            "connect - name_or_member",
            "SIGNAL - name_or_member",
            "changed - value",
            "SLOT - name_or_member",
            "on_data - value",
        ]
    );
}

#[test]
fn a_type_inside_a_function_spans_only_itself() {
    let source = "\
void App::run() {
  struct Guard {
    ~Guard() { leave(); }
  };
  enter();
}
";
    let graph = builtin("cpp")
        .unwrap()
        .unwrap()
        .extract(Path::new("a.cpp"), source.as_bytes())
        .unwrap();
    let guard = graph.nodes.iter().find(|n| n.name == "Guard").unwrap();
    assert_eq!((guard.span.start_line, guard.span.end_line), (2, 4));
    let callers: Vec<(&str, &str)> = graph
        .references
        .iter()
        .filter(|r| r.kind == EdgeKind::Calls)
        .map(|r| (r.name.as_str(), r.from.0.as_str()))
        .collect();
    assert_eq!(
        callers,
        [
            ("leave", "a.cpp#App::run::Guard::~Guard"),
            ("enter", "a.cpp#App::run"),
        ]
    );
}

#[test]
fn a_qt_translation_is_not_typescript() {
    let project = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let store =
        SqliteGraphStore::open(&data.path().join("g.sqlite"), &StoreOptions::default()).unwrap();
    let indexer = Indexer::new(project.path(), &store, extractors(), OPTIONS);
    let path = project.path().join("de.ts");
    std::fs::write(&path, "export function f() {}\n").unwrap();
    assert_eq!(indexer.update_file(&path).unwrap(), FileOutcome::Extracted);
    std::fs::write(
        &path,
        "<?xml version=\"1.0\"?>\n<!DOCTYPE TS>\n<TS><name>f</name></TS>\n",
    )
    .unwrap();
    assert_eq!(indexer.update_file(&path).unwrap(), FileOutcome::NotIndexed);
    assert_eq!(store.file(Path::new("de.ts")).unwrap(), None);
}

#[test]
fn rust_methods_are_named_by_their_type_however_the_impl_names_it() {
    let source = "\
impl Plain { fn a() {} }
impl Show for Generic<T> { fn b() {} }
impl<T: Show> Show for std::sync::Arc<T> { fn c() {} }
impl Show for crate::Scoped { fn d() {} }
impl Show for &Borrowed { fn e() {} }
impl Show for &mut Wrapper<T> { fn f() {} }
";
    assert_eq!(
        extracted("rust", "a.rs", source).0,
        [
            "method Plain::a",
            "method Generic::b",
            "method Arc::c",
            "method Scoped::d",
            "method Borrowed::e",
            "method Wrapper::f",
        ]
    );
}

#[test]
fn rust_macros_are_not_functions_and_calls_in_their_arguments_are_seen() {
    let source = "\
fn f() {
    matches!(a, B);
    assert_eq!(bare(1), self.own(), \"{}\", self.x.field());
    assert!(deep(v.value(Some(2))), format!(\"{}\", Type::named()));
    vec![list, (tuple, 1)];
}
";
    let extractor = builtin("rust").unwrap().unwrap();
    let calls: Vec<String> = extractor
        .extract(Path::new("a.rs"), source.as_bytes())
        .unwrap()
        .references
        .into_iter()
        .map(|r| format!("{} {}", r.name, r.receiver.name()))
        .collect();
    assert_eq!(
        calls,
        [
            "matches macro",
            "assert_eq macro",
            "bare name",
            "own enclosing",
            "field value",
            "assert macro",
            "deep name",
            "value value",
            "Some name",
            "format macro",
            "named none",
            "vec macro",
        ]
    );
}

#[test]
fn cpp_type_uses_are_references_and_bodiless_declarations_are_not_definitions() {
    let source = "\
class Forward;
enum class Color : int;
namespace app {
class Widget : public Base {
    Item item;
    std::vector<Entry> entries;
    ui::Panel* panel;
    template <typename T> T* as(Key key);
};
}
Result run(const Forward& f, struct Plain* p) { Local l; return static_cast<Other>(l); }
";
    let (definitions, references) = extracted("cpp", "a.cpp", source);
    assert_eq!(
        definitions,
        [
            "module app",
            "type app::Widget",
            "method app::Widget::as",
            "function run"
        ]
    );
    assert_eq!(
        references,
        [
            "inherits Base",
            "references Item",
            "references Entry",
            "references Panel",
            "references Key",
            "references Result",
            "references Forward",
            "references Plain",
            "references Local",
            "references Other",
        ]
    );
}

#[test]
fn cpp_conversion_operators_and_macros_are_definitions() {
    let source = "\
#define SQUARE(x) ((x) * (x))
struct Flag {
    operator bool() const { return SQUARE(on); }
    explicit operator Text() const;
};
app::Flag::operator int() const { return 1; }
";
    let (definitions, references) = extracted("cpp", "a.cpp", source);
    assert_eq!(
        definitions,
        [
            "macro SQUARE",
            "type Flag",
            "method Flag::operator bool",
            "method Flag::operator Text",
            "method app::Flag::operator int",
        ]
    );
    assert_eq!(references, ["calls SQUARE", "uses on", "references Text"]);
}

#[test]
fn a_c_function_with_an_attribute_macro_before_its_name_is_a_definition() {
    let source = "\
void init(void)
{
}

uint32_t LV_ATTRIBUTE_TIMER_HANDLER lv_timer_handler(void)
{
    trace(\"begin\");
    FOREACH(item) { visit(item); }
}
";
    let (definitions, references) = extracted("c", "a.c", source);
    assert_eq!(definitions, ["function init", "function lv_timer_handler"]);
    // A macro opening a block parses as a nested definition and is not one.
    assert_eq!(
        references,
        [
            "calls trace",
            "references FOREACH",
            "calls visit",
            "uses item"
        ]
    );
}

#[test]
fn c_types_and_macros() {
    let source = "\
#define MAX(a, b) ((a) > (b) ? (a) : (b))
struct node;
typedef struct node { struct node *next; enum kind kind; } node_t;
node_t *push(struct list *l, item_t i) { return MAX(l, i); }
";
    let (definitions, references) = extracted("c", "a.c", source);
    assert_eq!(
        definitions,
        [
            "macro MAX",
            "type node_t",
            "type node_t::node",
            "function push"
        ]
    );
    assert_eq!(
        references,
        [
            "references node",
            "references kind",
            "references node_t",
            "references list",
            "references item_t",
            "calls MAX",
        ]
    );
}

#[test]
fn a_cpp_variable_with_arguments_is_not_a_function() {
    let source = "\
int declared(int x);
void f() {
    Database db(path);
    Widget *panel(parent);
}
TEST_CASE(\"x\") {
    Database other(path);
}
";
    assert_eq!(
        extracted("cpp", "a.cpp", source).0,
        ["function declared", "function f"]
    );
}

#[test]
fn a_type_reference_prefers_the_type_to_its_constructor() {
    let project = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let store =
        SqliteGraphStore::open(&data.path().join("g.sqlite"), &StoreOptions::default()).unwrap();
    for (name, text) in [
        ("signal.hpp", "class Signal {\n  Signal();\n};\n"),
        (
            "signal.cpp",
            "Signal::Signal() {}\nvoid reset(Signal *s) {}\n",
        ),
    ] {
        std::fs::write(project.path().join(name), text).unwrap();
    }
    Indexer::new(project.path(), &store, extractors(), OPTIONS)
        .run(&mut |_| {})
        .unwrap();
    let found = store
        .neighbors(
            &NodeId("signal.cpp#reset".into()),
            Direction::Outgoing,
            &[EdgeKind::References],
        )
        .unwrap();
    let ids: Vec<&str> = found.iter().map(|(_, node)| node.id.0.as_str()).collect();
    assert_eq!(ids, ["signal.hpp#Signal"]);
}

fn bindings_in(language: &str, path: &str, source: &str) -> Vec<String> {
    let graph = builtin(language)
        .unwrap()
        .unwrap()
        .extract(Path::new(path), source.as_bytes())
        .unwrap();
    graph
        .bindings
        .iter()
        .map(|b| {
            let place = if b.is_field { "field of" } else { "in" };
            let how = if b.inferred { " (inferred)" } else { "" };
            format!(
                "{} {place} {:?}: {}{how}",
                b.name,
                b.scope,
                b.types.join(" ")
            )
        })
        .collect()
}

#[test]
fn declarations_record_the_types_of_their_names() {
    let cpp = "\
class Holder {
  std::unique_ptr<app::Store> store_;
  int count;
  void flush(const Log& log);
};
Config global;
template <typename T>
void apply(T& visitor, std::vector<T> all, Log& log) {}
void Holder::flush(const Log& log) {
  app::Store* local = nullptr;
  Database db(path);
  auto made = std::make_unique<Cache>();
  auto copy = makeCopy();
  for (auto& item : items) { item.go(); }
}
";
    assert_eq!(
        bindings_in("cpp", "a.cpp", cpp),
        [
            "store_ field of \"Holder\": app::Store",
            "count field of \"Holder\": int",
            "log in \"Holder::flush\": Log",
            "global in \"\": Config",
            "all in \"apply\": std::vector",
            "log in \"apply\": Log",
            "log in \"Holder::flush\": Log",
            "local in \"Holder::flush\": app::Store",
            "db in \"Holder::flush\": Database",
            "made in \"Holder::flush\": Cache (inferred)",
            "copy in \"Holder::flush\": makeCopy (inferred)",
            "item in \"Holder::flush\": items.[] (inferred)",
        ]
    );
    let python = "\
class Suite:
    store: Store
    def __init__(self, log: Optional[Log] = None):
        self.client = api.Client()
        self.count: Counter = Counter()
    def run(self):
        found = find()
";
    assert_eq!(
        bindings_in("python", "a.py", python),
        [
            "store field of \"Suite\": Store",
            "log in \"Suite.__init__\": Log",
            "client field of \"Suite\": api.Client() (inferred)",
            "count field of \"Suite\": Counter",
            "found in \"Suite.run\": find (inferred)",
        ]
    );
    let rust = "\
struct Holder { store: Arc<Store>, me: Box<Self>, items: Vec<Item> }
impl Holder {
    fn run(&self, log: &mut Log) {
        let cache: Cache = todo!();
        let made = Builder::new();
        let point = Point { x: 1 };
    }
}
";
    assert_eq!(
        bindings_in("rust", "a.rs", rust),
        [
            "store field of \"Holder\": Store",
            "items field of \"Holder\": Vec []Item",
            "log in \"Holder::run\": Log",
            "cache in \"Holder::run\": Cache",
            "made in \"Holder::run\": Builder (inferred)",
            "point in \"Holder::run\": Point (inferred)",
        ]
    );
    let typescript = "\
class Page {
  private view: View;
  constructor(private api: Api, name: string) {
    this.cache = new Cache();
  }
  run(store: Store<Item>) {
    const local: Local = make();
    const made = new ns.Made();
  }
}
";
    assert_eq!(
        bindings_in("typescript", "a.ts", typescript),
        [
            "view field of \"Page\": View",
            "api in \"Page.constructor\": Api",
            "api field of \"Page\": Api",
            "name in \"Page.constructor\": string",
            "cache field of \"Page\": Cache (inferred)",
            "store in \"Page.run\": Store",
            "local in \"Page.run\": Local",
            "made in \"Page.run\": ns.Made (inferred)",
        ]
    );
}

#[test]
fn a_call_on_a_value_records_the_names_of_its_object() {
    let cpp = "\
void Holder::flush() {
  store_.save();
  this->log_->write();
  a.b.c();
  make().run();
}
";
    assert_eq!(
        references_in("cpp", "a.cpp", cpp, &EdgeKind::Calls),
        [
            "save store_ value",
            "write self.log_ value",
            "c a.b value",
            "make - name_or_member",
            "run make() value",
        ]
    );
    let python = "\
def run(self):
    self.client.upload()
    os.path.join()
";
    assert_eq!(
        references_in("python", "a.py", python, &EdgeKind::Calls),
        [
            "upload self.client value_or_module",
            "join os.path value_or_module",
        ]
    );
}

fn type_of_in(language: &str, path: &str, source: &str) -> Vec<String> {
    let graph = builtin(language)
        .unwrap()
        .unwrap()
        .extract(Path::new(path), source.as_bytes())
        .unwrap();
    graph
        .type_of
        .iter()
        .map(|t| {
            format!(
                "{} {} {}",
                t.kind.name(),
                t.qualified_name,
                t.types.join(" ")
            )
        })
        .collect()
}

#[test]
fn aliases_and_return_types_are_recorded() {
    let cpp = "\
namespace app {
using Ptr = std::shared_ptr<Store>;
typedef struct Node *NodeRef;
Ptr makeStore();
class Factory {
  static Store* create(int size);
  void reset();
};
Store& Factory::instance() { static Store s; return s; }
void run() { Database db(path); }
}
";
    assert_eq!(
        type_of_in("cpp", "a.cpp", cpp),
        [
            "alias app::Ptr Store",
            "alias NodeRef Node",
            "returns app::makeStore Ptr",
            "returns app::Factory::create Store",
            "returns app::Factory::instance Store",
        ]
    );
    let rust = "\
type Shared = Arc<Store>;
fn open(path: &Path) -> Result<Store, Error> { todo!() }
impl Store { fn new() -> Self { todo!() } }
fn run() { let store = open(p)?; let other = make(); }
";
    assert_eq!(
        type_of_in("rust", "a.rs", rust),
        [
            "alias Shared Store",
            "returns open Store",
            "returns Store::new Self"
        ]
    );
    assert_eq!(
        bindings_in("rust", "a.rs", rust),
        [
            "path in \"open\": Path",
            "store in \"run\": open (inferred)",
            "other in \"run\": make (inferred)",
        ]
    );
    let python = "def make() -> Optional[Store]:\n    pass\n";
    assert_eq!(type_of_in("python", "a.py", python), ["returns make Store"]);
    let typescript = "\
type Id = Key;
async function load(): Promise<Store> { return s; }
class Page { view(): View { return v; } }
async function run() { const store = await load(); }
";
    assert_eq!(
        type_of_in("typescript", "a.ts", typescript),
        [
            "alias Id Key",
            "returns load Store",
            "returns Page.view View",
        ]
    );
}

#[test]
fn rust_type_parameters_are_not_types() {
    let rust = "\
pub struct Registry<T> { items: Vec<T> }
impl<T: ?Sized> Registry<T> {
    pub fn build(&self) -> Box<T> { todo!() }
    pub fn first(&self) -> Result<T, Error> { todo!() }
}
fn make<U: Default>(seed: U) -> U { let copy: U = seed; copy }
fn open() -> Store { Store }
";
    assert_eq!(type_of_in("rust", "a.rs", rust), ["returns open Store"]);
    assert_eq!(
        bindings_in("rust", "a.rs", rust),
        ["items field of \"Registry\": Vec"]
    );
}

#[test]
fn internal_linkage_marks_definitions_local_to_their_file() {
    let file_local = |language: &str, path: &str, source: &str| -> Vec<String> {
        let graph = builtin(language)
            .unwrap()
            .unwrap()
            .extract(Path::new(path), source.as_bytes())
            .unwrap();
        let mut found: Vec<String> = graph.file_local.into_iter().map(|id| id.0).collect();
        found.sort();
        found
    };
    let cpp = "\
namespace app {
namespace {
struct Row { void read(); };
void Row::read() {}
}
static void helper() {}
void open() {}
}
static int count(void);
class Pool { static Pool make(); static void reset() {} };
extern \"C\" { static void hook() {} }
";
    assert_eq!(
        file_local("cpp", "a.cpp", cpp),
        [
            "a.cpp#app::Row",
            "a.cpp#app::Row::read",
            "a.cpp#app::Row::read@4",
            "a.cpp#app::helper",
            "a.cpp#count",
            "a.cpp#hook",
        ]
    );
    let c = "static int count(void) { return 0; }\nint total(void) { return count(); }\n";
    assert_eq!(file_local("c", "a.c", c), ["a.c#count"]);
}

#[test]
fn internal_linkage_holds_inside_preprocessor_conditionals_and_broken_parses() {
    let file_local = |language: &str, path: &str, source: &str| -> Vec<String> {
        let graph = builtin(language)
            .unwrap()
            .unwrap()
            .extract(Path::new(path), source.as_bytes())
            .unwrap();
        let mut found: Vec<String> = graph.file_local.into_iter().map(|id| id.0).collect();
        found.sort();
        found
    };
    let c = "\
#if USE_GIF
static void next(void);
static void next(void) {}
#ifdef DEEP
static int deep(void) { return 1; }
#endif
#else
static void other(void) {}
#endif
void f(void) { static int counter; }
";
    assert_eq!(
        file_local("c", "a.c", c),
        ["a.c#deep", "a.c#next", "a.c#next@3", "a.c#other"]
    );
    let cpp = "\
#if X
namespace app { static void helper() {} }
#endif
class Pool {
#if Y
  static void make() {}
#endif
};
";
    assert_eq!(file_local("cpp", "a.cpp", cpp), ["a.cpp#app::helper"]);
    // Branches that open a block each leave the rest of the file in an
    // error node.
    let broken = "\
#if LV_USE
void f(int d) {
    switch(d) {
#if D == 8
        case 1: {
#elif D == 16
        case 2: {
#endif
            break;
        }
    }
}
static void helper(void)
{
}
#endif
";
    assert_eq!(file_local("c", "a.c", broken), ["a.c#helper"]);
}

/// The names a source refers to as values (`uses` references).
fn uses(language: &str, path: &str, source: &str) -> Vec<String> {
    extracted(language, path, source)
        .1
        .into_iter()
        .filter_map(|r| r.strip_prefix("uses ").map(str::to_owned))
        .collect()
}

/// The calls whose callee no name tells, as `form name key`.
fn dynamic_calls(language: &str, path: &str, source: &str) -> Vec<String> {
    let graph = builtin(language)
        .unwrap()
        .unwrap()
        .extract(Path::new(path), source.as_bytes())
        .unwrap();
    graph
        .dynamic_calls
        .iter()
        .map(|c| {
            let key = c.key.as_deref().unwrap_or("-");
            format!(
                "{} {} {} L{} in {}",
                c.form.name(),
                c.name,
                key,
                c.line,
                c.from.0
            )
        })
        .collect()
}

#[test]
fn calls_no_name_tells_are_kept_apart_from_references() {
    let c = "\
static int (*table[2])(int);
int run(int (*cb)(int), int (*fp)(int), int i) {
    cb(i);
    (*fp)(i);
    return table[i](i);
}
";
    assert_eq!(
        dynamic_calls("c", "a.c", c),
        [
            "variable cb - L3 in a.c#run",
            "variable fp - L4 in a.c#run",
            "member table - L5 in a.c#run",
        ]
    );
    // Neither is also a reference by name.
    assert_eq!(extracted("c", "a.c", c).1, Vec::<String>::new());
    let cpp = "\
void Bus::emit(const std::string &name, Handler h, Log &out) {
    handlers_[name](1);
    handlers_[\"save\"](2);
    h(3);
    // Neither is a call no name tells: an operator of what a call
    // returns, and an operator call the parser misreads as `out(5)`.
    Opt(level)[\"-l\"](4);
    out.operator<<(5);
}
";
    assert_eq!(
        dynamic_calls("cpp", "a.cpp", cpp),
        [
            "member handlers_ - L2 in a.cpp#Bus::emit",
            "member handlers_ save L3 in a.cpp#Bus::emit",
            "variable h - L4 in a.cpp#Bus::emit",
        ]
    );
    let python = "\
def dispatch(self, name, handler, req):
    self.handlers[name](req)
    HANDLERS[\"save\"](req)
    getattr(self, \"on_\" + name)()
    method = getattr(self, \"close\")
    handler(req)
    f\"{name}\"
";
    assert_eq!(
        dynamic_calls("python", "a.py", python),
        [
            "member self.handlers - L2 in a.py#dispatch",
            "member HANDLERS save L3 in a.py#dispatch",
            "getattr self - L4 in a.py#dispatch",
            "getattr self close L5 in a.py#dispatch",
            "variable handler - L6 in a.py#dispatch",
        ]
    );
    let javascript = "\
function route(req, next) {
    this[req.method](req);
    handlers['save'](req);
    handlers[`on${req.kind}`](req);
    next();
}
";
    assert_eq!(
        dynamic_calls("javascript", "a.js", javascript),
        [
            "member this - L2 in a.js#route",
            "member handlers save L3 in a.js#route",
            "member handlers - L4 in a.js#route",
            "variable next - L5 in a.js#route",
        ]
    );
    let typescript = "\
function route(req: Request, next: () => void) {
    handlers[\"save\"](req);
    next();
}
";
    assert_eq!(
        dynamic_calls("typescript", "a.ts", typescript),
        [
            "member handlers save L2 in a.ts#route",
            "variable next - L3 in a.ts#route",
        ]
    );
    let rust = "\
fn run(ops: &[fn(u8)], f: impl Fn(u8), i: usize) {
    ops[i](1);
    f(2);
}
";
    assert_eq!(
        dynamic_calls("rust", "a.rs", rust),
        ["member ops - L2 in a.rs#run", "variable f - L3 in a.rs#run"]
    );
}

/// The field slots and registrations of a source, written out.
fn fields_of(language: &str, path: &str, source: &str) -> (Vec<String>, Vec<String>) {
    use ctxgraph_core::graph::{RegisteredIn, RegisteredValue, Slot};
    let graph = builtin(language)
        .unwrap()
        .unwrap()
        .extract(Path::new(path), source.as_bytes())
        .unwrap();
    let slots = graph
        .field_slots
        .iter()
        .map(|s| {
            let pointer = if s.function_pointer { " fn" } else { "" };
            format!("{}.{}#{}{pointer}", s.owner, s.name, s.index)
        })
        .collect();
    let registrations = graph
        .registrations
        .iter()
        .map(|r| {
            let target = match &r.target {
                RegisteredIn::Initializer {
                    struct_type,
                    slot: Slot::Named(f),
                } => {
                    format!("{struct_type}.{f}")
                }
                RegisteredIn::Initializer {
                    struct_type,
                    slot: Slot::Index(i),
                } => {
                    format!("{struct_type}#{i}")
                }
                RegisteredIn::Assignment { object, field } => format!("({object}).{field}"),
            };
            let value = match &r.value {
                RegisteredValue::Function {
                    name,
                    qualifier: Some(q),
                } => format!("{q}::{name}"),
                RegisteredValue::Function {
                    name,
                    qualifier: None,
                } => name.clone(),
                RegisteredValue::Field { object, field } => format!("({object}).{field}"),
                RegisteredValue::Parameter { index } => format!("parameter {index}"),
            };
            format!("{target} = {value} L{} in {}", r.line, r.from.0)
        })
        .collect();
    (slots, registrations)
}

/// The call arguments of `source` that may name functions.
fn arguments_of(language: &str, path: &str, source: &str) -> Vec<String> {
    use ctxgraph_core::graph::RegisteredValue;
    let graph = builtin(language)
        .unwrap()
        .unwrap()
        .extract(Path::new(path), source.as_bytes())
        .unwrap();
    graph
        .call_arguments
        .iter()
        .map(|a| {
            let value = match &a.value {
                RegisteredValue::Function {
                    name,
                    qualifier: Some(q),
                } => format!("{q}::{name}"),
                RegisteredValue::Function {
                    name,
                    qualifier: None,
                } => name.clone(),
                RegisteredValue::Parameter { index } => format!("parameter {index}"),
                RegisteredValue::Field { object, field } => format!("({object}).{field}"),
            };
            format!(
                "{}#{} = {value} L{} in {}",
                a.call.name, a.index, a.call.line, a.call.from.0
            )
        })
        .collect()
}

#[test]
fn callbacks_passed_on_are_call_arguments_and_parameters_stored_are_registrations() {
    let c = "\
struct timer { void (*cb)(int); int period; };
void timer_create(int period, void (*xcb)(int)) {
    struct timer *t = alloc();
    t->cb = xcb;
}
void every(void (*f)(int)) { timer_create(10, f); }
void tick(int x) {}
void start(void) {
    timer_create(5, tick);
    timer_create(5, &tick);
    every(tick);
    log_value(5 + 1, \"text\");
}
";
    let (_, registrations) = fields_of("c", "t.c", c);
    assert_eq!(
        registrations,
        ["(t).cb = parameter 1 L4 in t.c#timer_create"]
    );
    assert_eq!(
        arguments_of("c", "t.c", c),
        [
            "timer_create#1 = parameter 0 L6 in t.c#every",
            "timer_create#1 = tick L9 in t.c#start",
            "timer_create#1 = tick L10 in t.c#start",
            "every#0 = tick L11 in t.c#start",
        ]
    );
    let cpp = "\
struct View { static void draw(int); };
void schedule(void (*f)(int));
void boot() { schedule(&View::draw); schedule(app::redraw); }
";
    assert_eq!(
        arguments_of("cpp", "v.cpp", cpp),
        [
            "schedule#0 = View::draw L3 in v.cpp#boot",
            "schedule#0 = app::redraw L3 in v.cpp#boot",
        ]
    );
}

#[test]
fn functions_stored_in_fields_are_registrations() {
    let c = "\
typedef int (*handler_fn)(int);
struct cmd { const char *name; int (*run)(int); handler_fn hook, alt; int flags : 2; };
typedef struct { void (*open)(void); } drv_t;
static struct cmd cmds[] = { { \"add\", cmd_add, &cmd_hook }, { .run = cmd_sub, 0 } };
static drv_t drv = { drv_open };
void setup(struct cmd *c, struct cmd *d) {
    c->run = cmd_mul;
    d->hook = c->run;
    c->name = \"x\";
}
";
    assert_eq!(
        fields_of("c", "a.c", c),
        (
            vec![
                "cmd.name#0".to_owned(),
                "cmd.run#1 fn".to_owned(),
                "cmd.hook#2".to_owned(),
                "cmd.alt#3".to_owned(),
                "cmd.flags#4".to_owned(),
                "drv_t.open#0 fn".to_owned(),
            ],
            vec![
                "cmd#1 = cmd_add L4 in a.c#".to_owned(),
                "cmd#2 = cmd_hook L4 in a.c#".to_owned(),
                "cmd.run = cmd_sub L4 in a.c#".to_owned(),
                "drv_t#0 = drv_open L5 in a.c#".to_owned(),
                "(c).run = cmd_mul L7 in a.c#setup".to_owned(),
                "(d).hook = (c).run L8 in a.c#setup".to_owned(),
            ]
        )
    );
    let cpp = "\
struct Ops { void (*start)(); void stop(); static int count; void (*end)(); };
class View { void (*paint)(View *); };
void View::init() {
    Ops ops{ &View::begin, &finish };
    this->paint = &View::draw;
}
";
    assert_eq!(
        fields_of("cpp", "a.cpp", cpp),
        (
            vec![
                "Ops.start#0 fn".to_owned(),
                "Ops.end#1 fn".to_owned(),
                "View.paint#0 fn".to_owned(),
            ],
            vec![
                "Ops#0 = View::begin L4 in a.cpp#View::init".to_owned(),
                "Ops#1 = finish L4 in a.cpp#View::init".to_owned(),
                "(self).paint = View::draw L5 in a.cpp#View::init".to_owned(),
            ]
        )
    );
}

#[test]
fn functions_named_as_values_are_uses_references() {
    let c = "\
struct cmd { int (*run)(int); };
static struct cmd cmds[] = { { on_add }, { .run = on_sub } };
node_t *set(struct list *l, int n) {
    int local = 1; int arr[4];
    register_cb(on_click, &on_key, l, n, local, arr);
    handler_fn h = on_tick;
    l->hook = &on_hook;
    return 0;
}
";
    assert_eq!(
        uses("c", "a.c", c),
        [
            "on_add", "on_sub", "on_click", "on_key", "on_tick", "on_hook"
        ]
    );
    let cpp = "\
void View::start() {
    std::thread t(&View::worker, this);
    sort(items, View::less);
    std::function<void()> f = tick;
}
";
    // `items` is not declared here, so it may be a function.
    assert_eq!(
        uses("cpp", "a.cpp", cpp),
        ["worker", "items", "less", "tick"]
    );
    let python = "\
class Window(Base):
    def wire(self, button, data):
        button.connect(self.on_click)
        run(handler, data, other.attr, key=self.on_key, cb=done)
        self.callback = on_done
        table = {\"save\": save, \"load\": load}
        steps = [first, second]
";
    assert_eq!(
        uses("python", "a.py", python),
        [
            "on_click", "handler", "on_key", "done", "on_done", "save", "load", "first", "second"
        ]
    );
    let javascript = "\
function wire(el, opts) {
    el.addEventListener('click', onClick);
    el.addEventListener('key', this.onKey, opts);
    const api = { open: openPanel, close };
    this.handler = this.onTick;
    const cb = done;
    go([first], this.onBound.bind(this));
    return <Button onClick={handleClick} />;
}
";
    assert_eq!(
        uses("javascript", "a.jsx", javascript),
        [
            "onClick",
            "onKey",
            "openPanel",
            "close",
            "onTick",
            "done",
            "first",
            "onBound",
            "handleClick"
        ]
    );
    let typescript = "\
function wire(el: Element, opts: object) {
    el.addEventListener('click', onClick, opts);
    const api = { open: openPanel };
}
";
    assert_eq!(
        uses("typescript", "a.ts", typescript),
        ["onClick", "openPanel"]
    );
    let rust = "\
fn wire(items: Vec<Item>, limit: usize) {
    let mapped = items.iter().map(Item::key);
    spawn(worker, limit);
    let cb = on_done;
    let table = Table { run: crate::ops::run, close };
    let list = [first, second];
    let pos = std::cmp::max(a, b);
}
";
    assert_eq!(
        uses("rust", "a.rs", rust),
        [
            "key", "worker", "on_done", "run", "first", "second", "a", "b"
        ]
    );
}

#[test]
fn functions_without_a_body_are_marked_as_declarations() {
    let declarations = |language: &str, path: &str, source: &str| -> Vec<String> {
        let graph = builtin(language)
            .unwrap()
            .unwrap()
            .extract(Path::new(path), source.as_bytes())
            .unwrap();
        let mut found: Vec<String> = graph.declarations.into_iter().map(|id| id.0).collect();
        found.sort();
        found
    };
    let cpp = "\
namespace app {
int encode(const char* text);
int* lookup(int key);
class Codec {
public:
    void reset();
    virtual void flush() = 0;
    bool empty() const { return true; }
};
void Codec::reset() {}
}
";
    assert_eq!(
        declarations("cpp", "a.h", cpp),
        [
            "a.h#app::Codec::flush",
            "a.h#app::Codec::reset",
            "a.h#app::encode",
            "a.h#app::lookup"
        ]
    );
    let c = "int total(void);\nint total(void) { return 0; }\n";
    assert_eq!(declarations("c", "a.c", c), ["a.c#total"]);
    let typescript = "\
export function parse(text: string): number;
export function parse(text: any): number { return 0; }
interface Api { get(key: string): string; }
abstract class Base { abstract run(): void; stop(): void {} }
";
    let found = declarations("typescript", "a.ts", typescript);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found.contains(&"a.ts#Api.get".to_owned()), "{found:?}");
    assert!(found.contains(&"a.ts#Base.run".to_owned()), "{found:?}");
}

#[test]
fn calls_of_variables_and_parameters_are_dropped() {
    let rust = "\
fn f(cb: fn()) {
    cb();
    let g = || 1;
    g();
    helper();
    let payload = payload();
    payload();
}
";
    assert_eq!(
        references_in("rust", "a.rs", rust, &EdgeKind::Calls),
        ["helper - name", "payload - name"]
    );
    let typescript = "\
function f(cb: () => void, opt?: () => void) {
  cb();
  opt();
  const made = make();
  made();
  helper();
  [1].map((each) => each());
}
";
    assert_eq!(
        references_in("typescript", "a.ts", typescript, &EdgeKind::Calls),
        ["make - name", "helper - name", "map - value_or_module"]
    );
}

fn stored_callbacks(store: &SqliteGraphStore) -> Vec<String> {
    let exec = store.find_by_name("timer_exec", 1).unwrap().remove(0);
    let mut names: Vec<String> = store
        .neighbors(&exec.id, Direction::Outgoing, &[EdgeKind::Calls])
        .unwrap()
        .into_iter()
        .map(|(_, node)| node.name)
        .collect();
    names.sort();
    names
}

#[test]
fn callbacks_stored_through_a_parameter_follow_writes_from_any_connection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("timer.c"),
        "struct timer { void (*cb)(int); };\n\
         void timer_create(void (*xcb)(int)) { struct timer *t = alloc(); t->cb = xcb; }\n\
         void timer_exec(struct timer *t) { t->cb(1); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app.c"),
        "void tick(int x) {}\nvoid start(void) { timer_create(tick); }\n",
    )
    .unwrap();
    let db = dir.path().join("graph.sqlite");
    let writer = SqliteGraphStore::open(&db, &StoreOptions::default()).unwrap();
    let reader = SqliteGraphStore::open(&db, &StoreOptions::default()).unwrap();
    let indexer = Indexer::new(&root, &writer, extractors(), OPTIONS);
    indexer.run(&mut |_| {}).unwrap();
    assert_eq!(stored_callbacks(&reader), ["tick"]);
    assert_eq!(stored_callbacks(&writer), ["tick"]);

    // A new registration changes what the field holds, which each store
    // must see whichever connection wrote it.
    std::fs::write(
        root.join("set.c"),
        "void tock(int x) {}\nvoid set(struct timer *t) { t->cb = tock; }\n",
    )
    .unwrap();
    indexer.run(&mut |_| {}).unwrap();
    assert_eq!(stored_callbacks(&reader), ["tick", "tock"]);
    assert_eq!(stored_callbacks(&writer), ["tick", "tock"]);
}

fn callees_of(store: &SqliteGraphStore, name: &str) -> Vec<String> {
    let node = store.find_by_name(name, 1).unwrap().remove(0);
    let mut names: Vec<String> = store
        .neighbors(&node.id, Direction::Outgoing, &[EdgeKind::Calls])
        .unwrap()
        .into_iter()
        .map(|(_, node)| node.name)
        .collect();
    names.sort();
    names
}

#[test]
fn what_resolving_kept_follows_writes_from_any_connection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("app.rs"),
        "pub struct Lexer;\nimpl Lexer {\n    pub fn parse(&self) {}\n}\n\
         pub fn start(p: Parser) {\n    p.parse();\n}\n",
    )
    .unwrap();
    let db = dir.path().join("graph.sqlite");
    let writer = SqliteGraphStore::open(&db, &StoreOptions::default()).unwrap();
    let reader = SqliteGraphStore::open(&db, &StoreOptions::default()).unwrap();
    let indexer = Indexer::new(&root, &writer, extractors(), OPTIONS);
    indexer.run(&mut |_| {}).unwrap();
    assert_eq!(callees_of(&reader, "start"), Vec::<String>::new());
    assert_eq!(callees_of(&writer, "start"), Vec::<String>::new());

    // Both stores last resolved `start` when no `Parser` type existed, so
    // its `parse` was a library method, not `Lexer::parse`.
    std::fs::write(
        root.join("parser.rs"),
        "pub struct Parser;\nimpl Parser {\n    pub fn parse(&self) {}\n}\n",
    )
    .unwrap();
    indexer.run(&mut |_| {}).unwrap();
    assert_eq!(callees_of(&reader, "start"), ["parse"]);
    assert_eq!(callees_of(&writer, "start"), ["parse"]);
}
