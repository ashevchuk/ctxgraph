//! Graph queries on the indexed fixture projects.

use std::path::{Path, PathBuf};

use ctxgraph_core::config::GraphConfig;
use ctxgraph_core::graph::{Direction, EdgeKind, NodeId, NodeKind, ReferenceRules, ReferenceScope};
use ctxgraph_core::traits::{Extractor, GraphStore};
use ctxgraph_graph::index::{IndexOptions, Indexer};
use ctxgraph_graph::query::{GraphQueries, PathOptions};
use ctxgraph_graph::{BUILTIN_LANGUAGES, builtin};
use ctxgraph_store::{SqliteGraphStore, StoreOptions};

struct Indexed {
    _dir: tempfile::TempDir,
    store: SqliteGraphStore,
}

fn indexed() -> Indexed {
    indexed_with(ReferenceRules::default())
}

fn indexed_with(rules: ReferenceRules) -> Indexed {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteGraphStore::open(&dir.path().join("graph.sqlite"), &StoreOptions::default())
        .unwrap()
        .with_language_families(&GraphConfig::default().language_families)
        .with_reference_rules(rules);
    let extractors: Vec<Box<dyn Extractor>> = BUILTIN_LANGUAGES
        .iter()
        .map(|l| Box::new(builtin(l).unwrap().unwrap()) as Box<dyn Extractor>)
        .collect();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects");
    let report = Indexer::new(
        &root,
        &store,
        extractors,
        IndexOptions {
            max_file_bytes: 1 << 20,
            max_mean_line_bytes: 500,
        },
    )
    .run(&mut |_| {})
    .unwrap();
    assert_eq!(report.errors, Vec::new());
    Indexed { _dir: dir, store }
}

fn id(text: &str) -> NodeId {
    NodeId(text.to_owned())
}

fn ids(nodes: impl IntoIterator<Item = NodeId>) -> Vec<String> {
    let mut ids: Vec<String> = nodes.into_iter().map(|n| n.0).collect();
    ids.sort();
    ids
}

#[test]
fn find_by_name_across_languages() {
    let graph = indexed();
    let queries = GraphQueries::new(&graph.store);
    let parsers = ids(queries
        .find("Parser", 20)
        .unwrap()
        .into_iter()
        .map(|n| n.id));
    assert_eq!(
        parsers,
        [
            "cpp/parser.cpp#text::Parser",
            "javascript/parser.js#Parser",
            "python/parser.py#Parser",
            "rust/src/parser.rs#Parser",
            "typescript/parser.ts#Parser",
        ]
    );
    let qualified = queries.find("text::Parser", 5).unwrap();
    assert_eq!(qualified.len(), 1);
    assert_eq!(qualified[0].path, PathBuf::from("cpp/parser.cpp"));
}

#[test]
fn outline_shows_members_under_their_type() {
    let graph = indexed();
    let outline: Vec<(usize, String, NodeKind)> = GraphQueries::new(&graph.store)
        .outline(Path::new("rust/src/parser.rs"))
        .unwrap()
        .into_iter()
        .map(|e| (e.depth, e.node.qualified_name, e.node.kind))
        .collect();
    assert_eq!(
        outline,
        vec![
            (0, "Parser".into(), NodeKind::Type),
            (1, "Parser::new".into(), NodeKind::Method),
            (1, "Parser::parse".into(), NodeKind::Method),
            (1, "Parser::advance".into(), NodeKind::Method),
            (0, "Visit".into(), NodeKind::Type),
            (1, "Parser::visit".into(), NodeKind::Method),
            (0, "helpers".into(), NodeKind::Module),
            (1, "helpers::helper".into(), NodeKind::Function),
        ]
    );
    let cpp: Vec<usize> = GraphQueries::new(&graph.store)
        .outline(Path::new("cpp/parser.cpp"))
        .unwrap()
        .into_iter()
        .map(|e| e.depth)
        .collect();
    assert_eq!(cpp, [0, 1, 2, 1, 2, 2, 2]);
}

#[test]
fn references_resolve_within_their_language_family() {
    // Project scope only, so that every definition of the name in the
    // family is a candidate and the family alone decides.
    let graph = indexed_with(ReferenceRules {
        scopes: vec![ReferenceScope::Project],
        max_candidates: 10,
        ..ReferenceRules::default()
    });
    let queries = GraphQueries::new(&graph.store);
    let callees = |node: &str| {
        ids(queries
            .neighbors(&id(node), Direction::Outgoing, &[EdgeKind::Calls])
            .unwrap()
            .into_iter()
            .map(|(_, n)| n.id))
    };
    // Python, JavaScript, TypeScript and C also define tokenize.
    assert_eq!(
        callees("rust/src/parser.rs#Parser::parse"),
        [
            "rust/src/parser.rs#Parser::advance",
            "rust/src/tok.rs#tokenize"
        ]
    );
    assert_eq!(
        callees("javascript/parser.js#Parser.parse"),
        // Name-based within the JavaScript family: both advance methods match.
        [
            "javascript/parser.js#Parser.advance",
            "javascript/tok.js#tokenize",
            "typescript/parser.ts#Parser.advance",
            "typescript/tok.ts#tokenize"
        ]
    );
    assert_eq!(
        callees("c/parser.c#parse"),
        // C and C++ form one family, but a name alone is no method of a
        // class that does not enclose the call.
        ["c/parser.c#advance", "c/tok.h#tokenize"]
    );

    let incoming = ids(queries
        .neighbors(
            &id("rust/src/tok.rs#tokenize"),
            Direction::Incoming,
            &[EdgeKind::Calls],
        )
        .unwrap()
        .into_iter()
        .map(|(_, n)| n.id));
    assert_eq!(incoming, ["rust/src/parser.rs#Parser::parse"]);
}

#[test]
fn references_resolve_to_the_nearest_definitions() {
    let graph = indexed();
    let queries = GraphQueries::new(&graph.store);
    let callees = |node: &str| {
        ids(queries
            .neighbors(&id(node), Direction::Outgoing, &[EdgeKind::Calls])
            .unwrap()
            .into_iter()
            .map(|(_, n)| n.id))
    };
    // advance is defined in the same file, tokenize in the same directory;
    // the TypeScript and C++ definitions of the same family are farther.
    assert_eq!(
        callees("javascript/parser.js#Parser.parse"),
        [
            "javascript/parser.js#Parser.advance",
            "javascript/tok.js#tokenize"
        ]
    );
    assert_eq!(
        callees("c/parser.c#parse"),
        ["c/parser.c#advance", "c/tok.h#tokenize"]
    );
    let ts_tokenize_users = ids(queries
        .neighbors(
            &id("typescript/tok.ts#tokenize"),
            Direction::Incoming,
            &[EdgeKind::Calls],
        )
        .unwrap()
        .into_iter()
        .map(|(_, n)| n.id));
    assert_eq!(ts_tokenize_users, ["typescript/parser.ts#Parser.parse"]);
}

#[test]
fn a_name_with_too_many_definitions_is_reported_not_linked() {
    // With one candidate allowed, a project-wide name in the JavaScript
    // family (two tokenize definitions) is ambiguous.
    let graph = indexed_with(ReferenceRules {
        scopes: vec![ReferenceScope::Project],
        max_candidates: 1,
        ..ReferenceRules::default()
    });
    let queries = GraphQueries::new(&graph.store);
    let parse = id("javascript/parser.js#Parser.parse");
    let callees = ids(queries
        .neighbors(&parse, Direction::Outgoing, &[EdgeKind::Calls])
        .unwrap()
        .into_iter()
        .map(|(_, n)| n.id));
    assert_eq!(callees, Vec::<String>::new());
    let ambiguous: Vec<(String, usize)> = graph
        .store
        .ambiguous_references(&parse)
        .unwrap()
        .into_iter()
        .filter(|r| r.kind == EdgeKind::Calls)
        .map(|r| (r.name, r.candidates))
        .collect();
    assert_eq!(
        ambiguous,
        [("advance".to_owned(), 2), ("tokenize".to_owned(), 2)]
    );
    // Neither tokenize counts as referenced.
    let overview = graph.store.overview(50).unwrap();
    assert!(
        !overview
            .most_referenced
            .iter()
            .any(|(n, _)| n.name == "tokenize" && n.path.starts_with("javascript")),
        "{:?}",
        overview.most_referenced
    );
}

#[test]
fn shortest_paths_follow_the_requested_edges() {
    let graph = indexed();
    let queries = GraphQueries::new(&graph.store);
    let from = id("rust/src/parser.rs#");
    let to = id("rust/src/tok.rs#tokenize");

    let any = queries
        .path(&from, &to, &PathOptions::default())
        .unwrap()
        .unwrap();
    let route: Vec<(String, Option<String>)> = any
        .iter()
        .map(|s| {
            (
                s.node.qualified_name.clone(),
                s.via.as_ref().map(|e| e.kind.to_string()),
            )
        })
        .collect();
    // The file imports tokenize directly.
    assert_eq!(
        route,
        vec![
            ("rust/src/parser.rs".into(), None),
            ("tokenize".into(), Some("imports".into())),
        ]
    );

    let structural = PathOptions {
        kinds: vec![EdgeKind::Contains, EdgeKind::Calls],
        ..PathOptions::default()
    };
    let via_calls: Vec<String> = queries
        .path(&from, &to, &structural)
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|s| s.node.qualified_name)
        .collect();
    assert_eq!(
        via_calls,
        ["rust/src/parser.rs", "Parser", "Parser::parse", "tokenize"]
    );

    let too_short = PathOptions {
        max_depth: 2,
        ..structural.clone()
    };
    assert_eq!(queries.path(&from, &to, &too_short).unwrap(), None);
    // Calls point one way.
    assert_eq!(queries.path(&to, &from, &structural).unwrap(), None);
    assert_eq!(queries.path(&id("nope"), &to, &structural).unwrap(), None);
}

#[test]
fn overview_summarizes_the_project() {
    let graph = indexed();
    let overview = GraphQueries::new(&graph.store).overview(5).unwrap();
    assert_eq!(overview.stats.files, 12);
    assert_eq!(overview.languages.len(), 5);
    assert!(
        overview.languages.iter().all(|(_, files)| *files == 2),
        "{:?}",
        overview.languages
    );
    assert!(overview.kinds.iter().any(|(k, _)| *k == NodeKind::Method));
    assert_eq!(overview.largest_files.len(), 5);
    assert!(overview.largest_files.windows(2).all(|w| w[0].1 >= w[1].1));
    let uses: Vec<u64> = overview.most_referenced.iter().map(|(_, n)| *n).collect();
    assert!(
        !uses.is_empty() && uses.windows(2).all(|w| w[0] >= w[1]),
        "{uses:?}"
    );
}

#[test]
fn a_qualified_call_reaches_an_inherited_member_in_every_query() {
    let project = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let files = [
        (
            "shape.hpp",
            "class Shape { public: static int area() { return 1; } };\n",
        ),
        (
            "field.hpp",
            "class Field { public: static int area() { return 2; } };\n",
        ),
        (
            "square.hpp",
            "class Square : public Shape { public: int side; };\n",
        ),
        (
            "use/main.cpp",
            "int run() { return Square::area() + fs::area(); }\n",
        ),
        ("use/other.cpp", "int lib() { return fs::area(); }\n"),
    ];
    std::fs::create_dir(project.path().join("use")).unwrap();
    for (path, text) in files {
        std::fs::write(project.path().join(path), text).unwrap();
    }
    let store =
        SqliteGraphStore::open(&data.path().join("g.sqlite"), &StoreOptions::default()).unwrap();
    Indexer::new(
        project.path(),
        &store,
        vec![Box::new(builtin("cpp").unwrap().unwrap()) as Box<dyn Extractor>],
        IndexOptions {
            max_file_bytes: 1 << 20,
            max_mean_line_bytes: 500,
        },
    )
    .run(&mut |_| {})
    .unwrap();

    let neighbors = |node: &str, direction| {
        let found = store.neighbors(&id(node), direction, &[EdgeKind::Calls]);
        ids(found.unwrap().into_iter().map(|(_, n)| n.id))
    };
    let area = "shape.hpp#Shape::area";
    assert_eq!(neighbors("use/main.cpp#run", Direction::Outgoing), [area]);
    assert_eq!(neighbors("use/other.cpp#lib", Direction::Outgoing), [""; 0]);
    assert_eq!(neighbors(area, Direction::Incoming), ["use/main.cpp#run"]);
    assert_eq!(
        neighbors("field.hpp#Field::area", Direction::Incoming),
        [""; 0]
    );
    let most_referenced = store.overview(10).unwrap().most_referenced;
    let uses: Vec<(&str, u64)> = most_referenced
        .iter()
        .map(|(node, count)| (node.id.0.as_str(), *count))
        .collect();
    assert!(uses.contains(&(area, 1)), "{uses:?}");
    assert!(
        !uses.iter().any(|(node, _)| node.starts_with("field.hpp")),
        "{uses:?}"
    );
}

/// Indexes `files` with the extractor of `language`.
fn indexed_project(language: &str, files: &[(&str, &str)]) -> Indexed {
    let project = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = project.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let store =
        SqliteGraphStore::open(&dir.path().join("g.sqlite"), &StoreOptions::default()).unwrap();
    let report = Indexer::new(
        project.path(),
        &store,
        vec![Box::new(builtin(language).unwrap().unwrap()) as Box<dyn Extractor>],
        IndexOptions {
            max_file_bytes: 1 << 20,
            max_mean_line_bytes: 500,
        },
    )
    .run(&mut |_| {})
    .unwrap();
    assert_eq!(report.errors, Vec::new());
    Indexed { _dir: dir, store }
}

#[test]
fn a_call_on_a_typed_value_links_to_its_types_member_in_every_query() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "src/store.h",
                "namespace app { class Store { public: void record(); }; }\n",
            ),
            (
                "src/store.cpp",
                "namespace app { void Store::record() {} }\n",
            ),
            (
                "use/log.h",
                "class CallbackLog { public: void record(); };\n",
            ),
            (
                "use/holder.h",
                "class Holder {\n  std::unique_ptr<app::Store> store_;\n  void flush();\n};\n",
            ),
            (
                "use/main.cpp",
                "\
void run() { app::Store local; local.record(); }
void viaParameter(app::Store* given) { given->record(); }
void Holder::flush() { store_->record(); }
void library() { std::string text; text.record(); }
",
            ),
        ],
    );
    let store = &graph.store;
    let calls = |node: &str, direction| {
        let found = store.neighbors(&id(node), direction, &[EdgeKind::Calls]);
        ids(found.unwrap().into_iter().map(|(_, n)| n.id))
    };
    let record = ["src/store.cpp#app::Store::record"];
    for caller in ["run", "viaParameter", "Holder::flush"] {
        let caller = format!("use/main.cpp#{caller}");
        assert_eq!(calls(&caller, Direction::Outgoing), record, "{caller}");
    }
    assert_eq!(calls("use/main.cpp#library", Direction::Outgoing), [""; 0]);
    assert_eq!(
        calls("use/log.h#CallbackLog::record", Direction::Incoming),
        [""; 0]
    );
    assert_eq!(
        calls("src/store.cpp#app::Store::record", Direction::Incoming),
        [
            "use/main.cpp#Holder::flush",
            "use/main.cpp#run",
            "use/main.cpp#viaParameter"
        ]
    );
    let most_referenced = store.overview(10).unwrap().most_referenced;
    assert!(
        !most_referenced
            .iter()
            .any(|(node, _)| node.id.0.starts_with("use/log.h")),
        "{most_referenced:?}"
    );
}

#[test]
fn a_call_on_a_field_set_in_a_method_links_to_its_types_member() {
    let graph = indexed_project(
        "python",
        &[
            (
                "lib/api.py",
                "class Client:\n    def upload(self):\n        pass\n",
            ),
            (
                "tests/other.py",
                "class Recorder:\n    def upload(self):\n        pass\n",
            ),
            (
                "tests/suite.py",
                "\
from api import Client

class Suite:
    def __init__(self):
        self.client = Client()

    def run(self):
        self.client.upload()

def check(given: Client):
    given.upload()
",
            ),
        ],
    );
    let calls = |node: &str| {
        let found = graph
            .store
            .neighbors(&id(node), Direction::Outgoing, &[EdgeKind::Calls]);
        ids(found.unwrap().into_iter().map(|(_, n)| n.id))
    };
    let upload = ["lib/api.py#Client.upload"];
    assert_eq!(calls("tests/suite.py#Suite.run"), upload);
    assert_eq!(calls("tests/suite.py#check"), upload);
}

#[test]
fn a_value_typed_by_an_alias_or_a_factory_links_to_its_types_member() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "src/store.h",
                "\
namespace app {
class Store { public: void record(); };
using StorePtr = std::shared_ptr<Store>;
using Handle = StorePtr;
StorePtr makeStore();
}
",
            ),
            (
                "use/log.h",
                "class CallbackLog { public: void record(); };\n",
            ),
            (
                "use/main.cpp",
                "\
void viaAlias(app::Handle store) { store->record(); }
void viaFactory() { auto store = app::makeStore(); store->record(); }
void viaUnknown() { auto store = unknownFactory(); store->record(); }
",
            ),
        ],
    );
    let calls = |node: &str| {
        let found = graph
            .store
            .neighbors(&id(node), Direction::Outgoing, &[EdgeKind::Calls]);
        ids(found.unwrap().into_iter().map(|(_, n)| n.id))
    };
    let record = ["src/store.h#app::Store::record"];
    assert_eq!(calls("use/main.cpp#viaAlias"), record);
    let factory = calls("use/main.cpp#viaFactory");
    assert!(factory.contains(&record[0].to_owned()), "{factory:?}");
    assert!(
        !factory.iter().any(|t| t.starts_with("use/log.h")),
        "{factory:?}"
    );
    // Without a known return type the rules for a value decide.
    assert!(calls("use/main.cpp#viaUnknown").contains(&"use/log.h#CallbackLog::record".to_owned()));
}

fn calls_of(graph: &Indexed, node: &str) -> Vec<String> {
    let found = graph
        .store
        .neighbors(&id(node), Direction::Outgoing, &[EdgeKind::Calls]);
    ids(found.unwrap().into_iter().map(|(_, n)| n.id))
}

#[test]
fn calls_on_fields_and_results_of_calls_link_by_their_types() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "src/model.h",
                "\
class Engine { public: void start(); };
class Car { public: Engine engine; Engine* motor(); };
class Garage { public: Car car; Car* find(int slot); };
Garage* openGarage();
",
            ),
            ("use/pump.h", "class Pump { public: void start(); };\n"),
            (
                "use/main.cpp",
                "\
void fields(Garage& g) { g.car.engine.start(); }
void results(Garage& g) { g.find(1)->motor()->start(); }
void factory() { openGarage()->car.engine.start(); }
void method(Garage& g) { auto car = g.find(2); car->motor()->start(); }
",
            ),
        ],
    );
    let start = ["src/model.h#Engine::start"];
    for caller in ["fields", "results", "factory", "method"] {
        let found = calls_of(&graph, &format!("use/main.cpp#{caller}"));
        let starts: Vec<&String> = found.iter().filter(|t| t.ends_with("start")).collect();
        assert_eq!(
            starts,
            start.iter().collect::<Vec<_>>(),
            "{caller}: {found:?}"
        );
    }
}

#[test]
fn a_rust_chain_through_self_returning_constructors_links_by_type() {
    let graph = indexed_project(
        "rust",
        &[
            (
                "src/store.rs",
                "\
pub struct Store;
pub struct Conn;
impl Store {
    pub fn new() -> Self { Store }
    pub fn conn(&self) -> Conn { Conn }
}
impl Conn {
    pub fn exec(&self) {}
}
",
            ),
            (
                "src/pool.rs",
                "pub struct Pool;\nimpl Pool {\n    pub fn exec(&self) {}\n}\n",
            ),
            (
                "src/main.rs",
                "\
fn chain() { Store::new().conn().exec(); }
struct App { store: Store }
impl App {
    fn run(&self) { let c = self.store.conn(); c.exec(); }
    fn cloned(&self) { let store = self.store.clone(); store.conn().exec(); }
}
",
            ),
        ],
    );
    for caller in [
        "src/main.rs#chain",
        "src/main.rs#App::run",
        "src/main.rs#App::cloned",
    ] {
        let found = calls_of(&graph, caller);
        let execs: Vec<&String> = found.iter().filter(|t| t.ends_with("exec")).collect();
        assert_eq!(execs, ["src/store.rs#Conn::exec"], "{caller}: {found:?}");
    }
}

#[test]
fn a_python_method_result_on_a_field_links_by_its_return_type() {
    let graph = indexed_project(
        "python",
        &[
            (
                "app/store.py",
                "\
class Conn:
    def execute(self):
        pass

class Store:
    def connect(self) -> Conn:
        return Conn()
",
            ),
            (
                "app/cursor.py",
                "class Cursor:\n    def execute(self):\n        pass\n",
            ),
            (
                "app/main.py",
                "\
from app.store import Store

class Service:
    def __init__(self):
        self.store = Store()

    def run(self):
        conn = self.store.connect()
        conn.execute()
",
            ),
        ],
    );
    let found = calls_of(&graph, "app/main.py#Service.run");
    let executes: Vec<&String> = found.iter().filter(|t| t.ends_with("execute")).collect();
    assert_eq!(executes, ["app/store.py#Conn.execute"], "{found:?}");
}

#[test]
fn a_factory_means_the_function_its_call_resolves_to() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "model/types.h",
                "\
class Alpha { public: void run(); };
class Beta { public: void run(); };
",
            ),
            ("a/one.h", "Alpha make();\n"),
            ("b/two.h", "Beta make();\n"),
            (
                "a/main.cpp",
                "\
#include \"a/one.h\"
void useAlpha() { auto x = make(); x.run(); }
",
            ),
        ],
    );
    let found = calls_of(&graph, "a/main.cpp#useAlpha");
    let runs: Vec<&String> = found.iter().filter(|t| t.ends_with("run")).collect();
    assert_eq!(runs, ["model/types.h#Alpha::run"], "{found:?}");
}

#[test]
fn a_typescript_method_result_on_a_field_links_by_its_return_type() {
    let graph = indexed_project(
        "typescript",
        &[
            (
                "src/repo.ts",
                "\
export class Row { save(): void {} }
export class Repo { find(id: number): Row { return new Row(); } }
",
            ),
            ("src/draft.ts", "export class Draft { save(): void {} }\n"),
            (
                "src/service.ts",
                "\
import { Repo } from './repo';
export class Service {
  private repo: Repo = new Repo();
  run(): void {
    const row = this.repo.find(1);
    row.save();
    this.repo.find(2).save();
  }
}
",
            ),
        ],
    );
    let found = calls_of(&graph, "src/service.ts#Service.run");
    let saves: Vec<&String> = found.iter().filter(|t| t.ends_with("save")).collect();
    assert_eq!(saves, ["src/repo.ts#Row.save"], "{found:?}");
}

#[test]
fn a_name_means_the_definitions_in_the_files_included() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "model/types.h",
                "\
class Alpha { public: void run(); };
class Beta { public: void run(); };
",
            ),
            ("a/one.h", "Alpha make();\n"),
            (
                "a/one.cpp",
                "#include \"one.h\"\nAlpha make() { return Alpha(); }\n",
            ),
            ("b/two.h", "Beta make();\n"),
            (
                "b/two.cpp",
                "#include \"two.h\"\nBeta make() { return Beta(); }\n",
            ),
            ("app/app.h", "#include \"a/one.h\"\n"),
            ("a/api.h", "Alpha build();\n"),
            (
                "a/impl.cpp",
                "#include \"api.h\"\nAlpha build() { return Alpha(); }\n",
            ),
            ("b/two_build.h", "Beta build();\n"),
            ("b/two_build.cpp", "Beta build() { return Beta(); }\n"),
            (
                "use/apart.cpp",
                "#include \"a/api.h\"\nvoid apart() { build(); }\n",
            ),
            (
                "use/direct.cpp",
                "#include \"a/one.h\"\nvoid direct() { auto x = make(); x.run(); }\n",
            ),
            (
                "use/through.cpp",
                "#include \"app/app.h\"\nvoid through() { make(); }\n",
            ),
            ("use/none.cpp", "void none() { make(); }\n"),
        ],
    );
    let makes = |caller: &str| -> Vec<String> {
        let found = calls_of(&graph, caller);
        found.into_iter().filter(|t| t.ends_with("make")).collect()
    };
    let one = ["a/one.cpp#make"];
    assert_eq!(makes("use/direct.cpp#direct"), one);
    assert_eq!(makes("use/through.cpp#through"), one);
    // No definition in what the file includes: every one still counts,
    // and each declaration stands for its definition, so two remain.
    assert_eq!(
        makes("use/none.cpp#none"),
        ["a/one.cpp#make", "b/two.cpp#make"]
    );
    // A definition in a file of another name stays, unless a file of its
    // own name declares it.
    let builds: Vec<String> = calls_of(&graph, "use/apart.cpp#apart")
        .into_iter()
        .filter(|t| t.ends_with("build"))
        .collect();
    assert_eq!(builds, ["a/impl.cpp#build"]);
    let found = calls_of(&graph, "use/direct.cpp#direct");
    let runs: Vec<&String> = found.iter().filter(|t| t.ends_with("run")).collect();
    assert_eq!(runs, ["model/types.h#Alpha::run"], "{found:?}");
}

#[test]
fn a_name_in_the_global_namespace_is_no_method() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "tests/vault.cpp",
                "\
class Vault { public: void write(int n); void close(int n); };
void Vault::write(int n) {}
void Vault::close(int n) {}
",
            ),
            ("src/posix.h", "int close(int fd);\n"),
            ("src/io.cpp", "void writeAll() { ::write(1); }\n"),
            ("src/other.cpp", "void flush() { ::close(1); }\n"),
        ],
    );
    assert_eq!(
        calls_of(&graph, "src/io.cpp#writeAll"),
        Vec::<String>::new()
    );
    assert_eq!(
        calls_of(&graph, "src/other.cpp#flush"),
        ["src/posix.h#close"]
    );
}

#[test]
fn a_definition_with_internal_linkage_is_seen_only_where_it_is_compiled() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "a/config.cpp",
                "\
namespace app {
namespace {
void run(int db) {}
struct Row { void read(); };
void Row::read() {}
}
static void helper() {}
void load() { run(1); helper(); }
}
",
            ),
            (
                "a/inline.h",
                "static inline int twice(int x) { return 2 * x; }\n",
            ),
            ("a/math.h", "#include \"inline.h\"\n"),
            (
                "b/db.cpp",
                "\
#include \"a/math.h\"
namespace app {
void salvage() { run(1); helper(); twice(2); }
}
",
            ),
        ],
    );
    assert_eq!(
        calls_of(&graph, "a/config.cpp#app::load"),
        ["a/config.cpp#app::helper", "a/config.cpp#app::run"]
    );
    assert_eq!(
        calls_of(&graph, "b/db.cpp#app::salvage"),
        ["a/inline.h#twice"]
    );
}

#[test]
fn a_global_declared_in_an_included_file_has_its_type() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "model/store.h",
                "class Store { public: void save(); };\nextern Store store;\n",
            ),
            ("cache/cache.h", "class Cache { public: void save(); };\n"),
            (
                "app/main.cpp",
                "#include \"model/store.h\"\nvoid run() { store.save(); }\n",
            ),
            (
                "app/own.cpp",
                "\
#include \"model/store.h\"
#include \"cache/cache.h\"
Cache store;
void own() { store.save(); }
",
            ),
        ],
    );
    assert_eq!(
        calls_of(&graph, "app/main.cpp#run"),
        ["model/store.h#Store::save"]
    );
    assert_eq!(
        calls_of(&graph, "app/own.cpp#own"),
        ["cache/cache.h#Cache::save"]
    );
}

#[test]
fn a_local_variable_shadows_a_function_of_its_name() {
    let cpp = indexed_project(
        "cpp",
        &[
            ("lib/run.h", "void run(int n);\nvoid step(int n);\n"),
            (
                "app/main.cpp",
                "\
#include \"lib/run.h\"
void early() { run(1); auto run = [](int n) {}; run(2); }
void later() {
  if (true) { auto step = [](int n) {}; step(1); }
  step(2);
}
void param(void (*cb)(int), int run) { run(3); }
",
            ),
        ],
    );
    assert_eq!(calls_of(&cpp, "app/main.cpp#early"), ["lib/run.h#run"]);
    assert_eq!(calls_of(&cpp, "app/main.cpp#later"), ["lib/run.h#step"]);
    assert_eq!(calls_of(&cpp, "app/main.cpp#param"), Vec::<String>::new());

    let python = indexed_project(
        "python",
        &[
            ("lib.py", "def handler():\n    pass\n"),
            (
                "app.py",
                "\
def apply(handler):
    handler()

def plain():
    handler()
",
            ),
        ],
    );
    assert_eq!(calls_of(&python, "app.py#apply"), Vec::<String>::new());
    assert_eq!(calls_of(&python, "app.py#plain"), ["lib.py#handler"]);

    let javascript = indexed_project(
        "javascript",
        &[
            ("lib.js", "function helper() {}\nfunction made() {}\n"),
            (
                "app.js",
                "\
function own() {
  const helper = () => 1;
  helper();
}
function local() {
  const made = make();
  made();
}
",
            ),
        ],
    );
    assert_eq!(calls_of(&javascript, "app.js#own"), ["app.js#own.helper"]);
    let made: Vec<String> = calls_of(&javascript, "app.js#local")
        .into_iter()
        .filter(|t| t.ends_with("made"))
        .collect();
    assert_eq!(made, Vec::<String>::new());
}

#[test]
fn a_value_of_a_primitive_type_has_no_methods_of_the_project() {
    let rust = indexed_project(
        "rust",
        &[(
            "src/lib.rs",
            "\
struct Rule;
impl Rule { fn matches(&self) -> bool { true } }
fn depth(q: &str) -> usize { q.matches(\"::\").count() }
fn count() -> usize { 0 }
fn made() { let n = count(); n.matches(); }
fn own(rule: &Rule) { rule.matches(); }
",
        )],
    );
    assert_eq!(calls_of(&rust, "src/lib.rs#depth"), Vec::<String>::new());
    assert_eq!(calls_of(&rust, "src/lib.rs#made"), ["src/lib.rs#count"]);
    assert_eq!(
        calls_of(&rust, "src/lib.rs#own"),
        ["src/lib.rs#Rule::matches"]
    );

    let typescript = indexed_project(
        "typescript",
        &[(
            "a.ts",
            "\
class Text { split(): void {} }
function cut(s: string) { s.split(); }
",
        )],
    );
    assert_eq!(calls_of(&typescript, "a.ts#cut"), Vec::<String>::new());
}

#[test]
fn a_module_imported_under_another_name_is_found_by_its_own() {
    let python = indexed_project(
        "python",
        &[
            (
                "tests/security_e2e.py",
                "def wait_for_healthz():\n    pass\n",
            ),
            (
                "tests/_stress_common.py",
                "def wait_for_healthz():\n    pass\n",
            ),
            (
                "tests/pkg/helpers.py",
                "def wait_for_healthz():\n    pass\n",
            ),
            (
                "tests/demo.py",
                "\
import security_e2e as e2e
from pkg import helpers as h

def plain():
    e2e.wait_for_healthz()

def nested():
    h.wait_for_healthz()
",
            ),
        ],
    );
    assert_eq!(
        calls_of(&python, "tests/demo.py#plain"),
        ["tests/security_e2e.py#wait_for_healthz"]
    );
    assert_eq!(
        calls_of(&python, "tests/demo.py#nested"),
        ["tests/pkg/helpers.py#wait_for_healthz"]
    );
}

#[test]
fn the_variable_of_a_loop_has_the_type_of_what_the_collection_holds() {
    let rust = indexed_project(
        "rust",
        &[(
            "src/lib.rs",
            "\
struct Item;
impl Item { fn run(&self) {} }
struct Other;
impl Other { fn run(&self) {} }
struct Bag { items: Vec<Item> }
impl Bag {
    fn each(&self) { for item in &self.items { item.run(); } }
    fn each_iter(&self) { for item in self.items.iter() { item.run(); } }
}
fn slice(items: &[Item]) { for item in items { item.run(); } }
fn library(files: &Vec<std::path::PathBuf>) { for file in files { file.run(); } }
fn whole(items: Vec<Item>) { items.run(); }
",
        )],
    );
    for function in ["Bag::each", "Bag::each_iter", "slice"] {
        assert_eq!(
            calls_of(&rust, &format!("src/lib.rs#{function}")),
            ["src/lib.rs#Item::run"],
            "{function}"
        );
    }
    assert_eq!(calls_of(&rust, "src/lib.rs#library"), Vec::<String>::new());
    assert_eq!(calls_of(&rust, "src/lib.rs#whole"), Vec::<String>::new());

    let python = indexed_project(
        "python",
        &[(
            "a.py",
            "\
class Item:
    def run(self):
        pass

class Other:
    def run(self):
        pass

def each(items: list[Item]):
    for item in items:
        item.run()
",
        )],
    );
    assert_eq!(calls_of(&python, "a.py#each"), ["a.py#Item.run"]);

    let typescript = indexed_project(
        "typescript",
        &[(
            "a.ts",
            "\
class Item { run() {} }
class Other { run() {} }
function each(items: Item[]) { for (const item of items) { item.run(); } }
function whole(items: Item[]) { items.run(); }
",
        )],
    );
    assert_eq!(calls_of(&typescript, "a.ts#each"), ["a.ts#Item.run"]);
    assert_eq!(calls_of(&typescript, "a.ts#whole"), Vec::<String>::new());

    let cpp = indexed_project(
        "cpp",
        &[(
            "a.cpp",
            "\
#include <vector>
struct Item { void run() {} };
struct Other { void run() {} };
void each(std::vector<Item>& items) { for (auto& item : items) item.run(); }
",
        )],
    );
    assert_eq!(calls_of(&cpp, "a.cpp#each"), ["a.cpp#Item::run"]);
}

#[test]
fn of_two_locals_of_one_name_the_last_declared_before_the_call_counts() {
    let cpp = indexed_project(
        "cpp",
        &[(
            "a.cpp",
            "\
#include <vector>
struct Device { void open() {} };
struct Other { void open() {} };
void scan(std::vector<Other>& others) {
  auto first = [&](Device device) { device.open(); };
  for (Other device : others) device.open();
}
void later() {
  Device item;
  item.open();
  Other item2;
}
",
        )],
    );
    assert_eq!(
        calls_of(&cpp, "a.cpp#scan"),
        ["a.cpp#Device::open", "a.cpp#Other::open"]
    );
}

#[test]
fn a_function_imported_under_another_name_is_called_by_it() {
    let python = indexed_project(
        "python",
        &[
            ("pkg/tools.py", "def check():\n    pass\n"),
            ("other.py", "def check():\n    pass\n"),
            (
                "app.py",
                "\
from pkg.tools import check as verify

def run():
    verify()
",
            ),
        ],
    );
    assert_eq!(calls_of(&python, "app.py#run"), ["pkg/tools.py#check"]);
}

#[test]
fn a_constructor_is_a_method_of_its_class() {
    for (language, path) in [("typescript", "a.ts"), ("javascript", "a.js")] {
        let project = indexed_project(
            language,
            &[(
                path,
                "\
class Cache { load() {} }
function setup() {}
class Page {
  constructor(name) {
    setup();
    this.cache = new Cache();
  }
  run() { this.cache.load(); }
}
",
            )],
        );
        let id = |name: &str| format!("{path}#{name}");
        assert_eq!(
            calls_of(&project, &id("Page.constructor")),
            [id("setup")],
            "{language}"
        );
        assert_eq!(
            calls_of(&project, &id("Page.run")),
            [id("Cache.load")],
            "{language}"
        );
    }
}

#[test]
fn the_variables_of_a_loop_over_a_map_or_an_enumeration_have_their_types() {
    let rust = indexed_project(
        "rust",
        &[(
            "src/lib.rs",
            "\
use std::collections::HashMap;
struct Key;
impl Key { fn run(&self) {} }
struct Item;
impl Item { fn run(&self) {} }
struct Other;
impl Other { fn run(&self) {} }
fn pairs(map: &HashMap<Key, Item>) { for (k, v) in map { v.run(); } }
fn keys(map: &HashMap<Key, Item>) { for (k, v) in map.iter() { k.run(); } }
fn values(map: &HashMap<Key, Item>) { for v in map.values() { v.run(); } }
fn counted(items: &[Item]) { for (i, item) in items.iter().enumerate() { item.run(); } }
",
        )],
    );
    for (function, target) in [
        ("pairs", "Item::run"),
        ("keys", "Key::run"),
        ("values", "Item::run"),
        ("counted", "Item::run"),
    ] {
        assert_eq!(
            calls_of(&rust, &format!("src/lib.rs#{function}")),
            [format!("src/lib.rs#{target}")],
            "rust {function}"
        );
    }

    let python = indexed_project(
        "python",
        &[(
            "a.py",
            "\
class Item:
    def run(self):
        pass

class Other:
    def run(self):
        pass

def pairs(table: dict[str, Item]):
    for name, item in table.items():
        item.run()

def values(table: dict[str, Item]):
    for item in table.values():
        item.run()

def counted(items: list[Item]):
    for i, item in enumerate(items):
        item.run()
",
        )],
    );
    for function in ["pairs", "values", "counted"] {
        assert_eq!(
            calls_of(&python, &format!("a.py#{function}")),
            ["a.py#Item.run"],
            "python {function}"
        );
    }

    let typescript = indexed_project(
        "typescript",
        &[(
            "a.ts",
            "\
class Item { run() {} }
class Other { run() {} }
function pairs(map: Map<string, Item>) { for (const [k, v] of map) { v.run(); } }
function values(map: Map<string, Item>) { for (const v of map.values()) { v.run(); } }
",
        )],
    );
    for function in ["pairs", "values"] {
        assert_eq!(
            calls_of(&typescript, &format!("a.ts#{function}")),
            ["a.ts#Item.run"],
            "typescript {function}"
        );
    }

    let cpp = indexed_project(
        "cpp",
        &[(
            "a.cpp",
            "\
#include <map>
#include <string>
struct Item { void run() {} };
struct Other { void run() {} };
void pairs(std::map<std::string, Item>& table) { for (auto& [name, item] : table) item.run(); }
",
        )],
    );
    assert_eq!(calls_of(&cpp, "a.cpp#pairs"), ["a.cpp#Item::run"]);
}

#[test]
fn a_project_method_named_like_a_library_iteration_keeps_its_return_type() {
    let rust = indexed_project(
        "rust",
        &[(
            "src/lib.rs",
            "\
struct Item;
impl Item { fn run(&self) {} }
struct Other;
impl Other { fn run(&self) {} }
struct Repo;
impl Repo { fn values(&self) -> Vec<Other> { Vec::new() } }
fn each(repo: &Repo) { for value in repo.values() { value.run(); } }
",
        )],
    );
    assert_eq!(
        calls_of(&rust, "src/lib.rs#each"),
        ["src/lib.rs#Other::run", "src/lib.rs#Repo::values"]
    );
}

#[test]
fn a_call_links_to_the_definition_not_to_its_declaration() {
    let graph = indexed_project(
        "cpp",
        &[
            (
                "src/codec.h",
                "\
namespace util {
int encode(const char* text);
class Codec { public: void reset(); virtual void flush() = 0; };
}
",
            ),
            (
                "src/codec.cpp",
                "\
#include \"codec.h\"
namespace util {
int encode(const char* text) { return 0; }
void Codec::reset() {}
}
",
            ),
            (
                "use/main.cpp",
                "\
#include \"../src/codec.h\"
void run(util::Codec& codec) { util::encode(\"x\"); codec.reset(); codec.flush(); }
",
            ),
        ],
    );
    // flush has no body anywhere, so its declaration stays the target.
    assert_eq!(
        calls_of(&graph, "use/main.cpp#run"),
        [
            "src/codec.cpp#util::Codec::reset",
            "src/codec.cpp#util::encode",
            "src/codec.h#util::Codec::flush",
        ]
    );
}

#[test]
fn a_call_of_an_overloaded_typescript_function_links_to_its_implementation() {
    let graph = indexed_project(
        "typescript",
        &[
            (
                "src/parse.ts",
                "\
export function parse(text: string): number;
export function parse(text: number): number;
export function parse(text: any): number { return 0; }
",
            ),
            (
                "src/use.ts",
                "import { parse } from \"./parse\";\nexport function run() { return parse(\"1\"); }\n",
            ),
        ],
    );
    let calls = calls_of(&graph, "src/use.ts#run");
    assert_eq!(calls.len(), 1, "{calls:?}");
    let target = graph.store.node(&id(&calls[0])).unwrap().unwrap();
    assert_eq!(target.span.start_line, 3, "{calls:?}");
}
