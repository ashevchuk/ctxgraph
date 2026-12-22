use std::path::{Path, PathBuf};

use ctxgraph_core::graph::{
    Confidence, Direction, Edge, EdgeKind, FileGraph, FileRecord, Node, NodeId, NodeKind, Receiver,
    Reference, Span,
};
use ctxgraph_core::output::{Chunk, LineRange, NewSource, PurgeScope, SourceMeta};
use ctxgraph_core::traits::{GraphStore, OutputStore};
use ctxgraph_store::{SqliteGraphStore, SqliteOutputStore, StoreOptions};

fn open(dir: &Path) -> SqliteGraphStore {
    SqliteGraphStore::open(&dir.join("db.sqlite"), &StoreOptions::default()).unwrap()
}

fn node(path: &str, qualified: &str, kind: NodeKind, lines: (u64, u64)) -> Node {
    let name = qualified.rsplit("::").next().unwrap().to_owned();
    Node {
        id: NodeId(format!("{path}#{qualified}")),
        kind,
        name,
        qualified_name: qualified.to_owned(),
        path: PathBuf::from(path),
        span: Span {
            start_byte: 0,
            end_byte: 10,
            start_line: lines.0,
            end_line: lines.1,
        },
    }
}

fn id(text: &str) -> NodeId {
    NodeId(text.to_owned())
}

fn record(path: &str, hash: &str) -> FileRecord {
    FileRecord {
        path: PathBuf::from(path),
        content_hash: hash.to_owned(),
        language: "rust".to_owned(),
        extractor_version: "rust-1".to_owned(),
        generated: false,
    }
}

/// `src/lib.rs`: `Lexer` containing `next`, and `parse`, which calls
/// `tokenize` from another file and references `Lexer`.
fn lib_graph() -> FileGraph {
    FileGraph {
        nodes: vec![
            node("src/lib.rs", "parse", NodeKind::Function, (10, 20)),
            node("src/lib.rs", "Lexer", NodeKind::Type, (1, 8)),
            node("src/lib.rs", "Lexer::next", NodeKind::Method, (3, 6)),
        ],
        edges: vec![Edge {
            from: id("src/lib.rs#Lexer"),
            to: id("src/lib.rs#Lexer::next"),
            kind: EdgeKind::Contains,
            confidence: Confidence::Extracted,
            score: None,
            origin: None,
        }],
        references: vec![
            Reference {
                from: id("src/lib.rs#parse"),
                name: "tokenize".into(),
                kind: EdgeKind::Calls,
                receiver: Receiver::None,
                qualifier: None,
                line: 12,
            },
            Reference {
                from: id("src/lib.rs#parse"),
                name: "tokenize".into(),
                kind: EdgeKind::Calls,
                receiver: Receiver::None,
                qualifier: None,
                line: 15,
            },
            Reference {
                from: id("src/lib.rs#parse"),
                name: "Lexer".into(),
                kind: EdgeKind::References,
                receiver: Receiver::None,
                qualifier: None,
                line: 11,
            },
        ],
        bindings: Vec::new(),
        type_of: Vec::new(),
        file_local: Vec::new(),
        declarations: Vec::new(),
        dynamic_calls: Vec::new(),
        field_slots: Vec::new(),
        registrations: Vec::new(),
        call_arguments: Vec::new(),
    }
}

fn tok_graph(function: &str) -> FileGraph {
    FileGraph {
        nodes: vec![node("src/tok.rs", function, NodeKind::Function, (1, 5))],
        ..FileGraph::default()
    }
}

fn indexed(dir: &Path) -> SqliteGraphStore {
    let store = open(dir);
    store
        .replace_file(&record("src/lib.rs", "h1"), &lib_graph())
        .unwrap();
    store
        .replace_file(&record("src/tok.rs", "h2"), &tok_graph("tokenize"))
        .unwrap();
    store
}

fn neighbor_ids(
    store: &SqliteGraphStore,
    node: &str,
    direction: Direction,
    kinds: &[EdgeKind],
) -> Vec<(String, String, Confidence)> {
    let mut found: Vec<_> = store
        .neighbors(&id(node), direction, kinds)
        .unwrap()
        .into_iter()
        .map(|(edge, other)| (other.id.0, edge.kind.to_string(), edge.confidence))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    found
}

#[test]
fn nodes_are_found_by_id_name_qualified_name_and_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = indexed(dir.path());

    let next = store.node(&id("src/lib.rs#Lexer::next")).unwrap().unwrap();
    assert_eq!(next.kind, NodeKind::Method);
    assert_eq!(next.path, PathBuf::from("src/lib.rs"));
    assert_eq!(store.node(&id("nope")).unwrap(), None);

    assert_eq!(store.find_by_name("next", 10).unwrap().len(), 1);
    assert_eq!(store.find_by_name("Lexer::next", 10).unwrap().len(), 1);
    assert_eq!(store.find_by_name("missing", 10).unwrap(), Vec::new());

    let outline: Vec<String> = store
        .nodes_in_file(Path::new("src/lib.rs"))
        .unwrap()
        .into_iter()
        .map(|n| n.qualified_name)
        .collect();
    assert_eq!(outline, ["Lexer", "Lexer::next", "parse"]);

    let stats = store.stats().unwrap();
    assert_eq!(
        (stats.files, stats.nodes, stats.edges, stats.references),
        (2, 4, 1, 3)
    );
}

#[test]
fn references_resolve_across_files_as_inferred_edges() {
    let dir = tempfile::tempdir().unwrap();
    let store = indexed(dir.path());

    assert_eq!(
        neighbor_ids(&store, "src/lib.rs#parse", Direction::Outgoing, &[]),
        vec![
            (
                "src/lib.rs#Lexer".into(),
                "references".into(),
                Confidence::Inferred
            ),
            (
                "src/tok.rs#tokenize".into(),
                "calls".into(),
                Confidence::Inferred
            ),
        ]
    );
    assert_eq!(
        neighbor_ids(&store, "src/tok.rs#tokenize", Direction::Incoming, &[]),
        vec![(
            "src/lib.rs#parse".into(),
            "calls".into(),
            Confidence::Inferred
        )]
    );
    assert_eq!(
        neighbor_ids(
            &store,
            "src/lib.rs#Lexer",
            Direction::Both,
            &[EdgeKind::Contains]
        ),
        vec![(
            "src/lib.rs#Lexer::next".into(),
            "contains".into(),
            Confidence::Extracted
        )]
    );
    assert_eq!(
        neighbor_ids(
            &store,
            "src/lib.rs#parse",
            Direction::Outgoing,
            &[EdgeKind::Calls]
        ),
        vec![(
            "src/tok.rs#tokenize".into(),
            "calls".into(),
            Confidence::Inferred
        )]
    );
}

#[test]
fn replacing_a_file_changes_only_its_rows_and_reresolves_references() {
    let dir = tempfile::tempdir().unwrap();
    let store = indexed(dir.path());

    store
        .replace_file(&record("src/tok.rs", "h3"), &tok_graph("lex"))
        .unwrap();
    assert_eq!(store.node(&id("src/tok.rs#tokenize")).unwrap(), None);
    assert!(store.node(&id("src/tok.rs#lex")).unwrap().is_some());
    assert_eq!(
        store
            .file(Path::new("src/tok.rs"))
            .unwrap()
            .unwrap()
            .content_hash,
        "h3"
    );
    // parse still calls `tokenize`, which no longer exists anywhere.
    assert_eq!(
        neighbor_ids(
            &store,
            "src/lib.rs#parse",
            Direction::Outgoing,
            &[EdgeKind::Calls]
        ),
        Vec::new()
    );
    // lib.rs was not touched.
    assert_eq!(store.stats().unwrap().references, 3);
}

#[test]
fn removing_a_file_removes_everything_it_produced() {
    let dir = tempfile::tempdir().unwrap();
    let store = indexed(dir.path());
    store.remove_file(Path::new("src/lib.rs")).unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(
        (stats.files, stats.nodes, stats.edges, stats.references),
        (1, 1, 0, 0)
    );
    assert_eq!(store.file(Path::new("src/lib.rs")).unwrap(), None);
    assert_eq!(
        store.file_paths().unwrap(),
        vec![PathBuf::from("src/tok.rs")]
    );
    assert_eq!(
        neighbor_ids(&store, "src/tok.rs#tokenize", Direction::Incoming, &[]),
        Vec::new()
    );
}

#[test]
fn file_records_keep_hash_language_and_extractor_version() {
    let dir = tempfile::tempdir().unwrap();
    let store = indexed(dir.path());
    assert_eq!(
        store.file(Path::new("src/lib.rs")).unwrap(),
        Some(record("src/lib.rs", "h1"))
    );
    assert_eq!(
        store.file_paths().unwrap(),
        vec![PathBuf::from("src/lib.rs"), PathBuf::from("src/tok.rs")]
    );
}

#[test]
fn duplicate_node_ids_fail_without_partial_writes() {
    let dir = tempfile::tempdir().unwrap();
    let store = indexed(dir.path());
    let mut broken = tok_graph("dup");
    broken.nodes.push(broken.nodes[0].clone());
    assert!(
        store
            .replace_file(&record("src/tok.rs", "h9"), &broken)
            .is_err()
    );
    // The earlier version of the file is still there.
    assert!(store.node(&id("src/tok.rs#tokenize")).unwrap().is_some());
    assert_eq!(
        store
            .file(Path::new("src/tok.rs"))
            .unwrap()
            .unwrap()
            .content_hash,
        "h2"
    );
}

#[test]
fn graph_and_outputs_share_the_database_independently() {
    let dir = tempfile::tempdir().unwrap();
    let graph = indexed(dir.path());
    let outputs =
        SqliteOutputStore::open(&dir.path().join("db.sqlite"), &StoreOptions::default()).unwrap();
    let text = "error: x\n";
    outputs
        .put(&NewSource {
            meta: SourceMeta {
                host: "h".into(),
                session_id: "s".into(),
                project_root: None,
                tool_name: "Bash".into(),
                tool_input: "{}".into(),
                created_unix_ms: 0,
            },
            text,
            chunks: &[Chunk {
                index: 0,
                lines: LineRange { first: 1, last: 1 },
                bytes: 0..text.len(),
            }],
            signals: &[],
        })
        .unwrap();
    outputs.purge(&PurgeScope::All).unwrap();
    assert_eq!(graph.stats().unwrap().nodes, 4);
}

#[test]
fn file_nodes_sort_after_definitions_of_the_same_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = indexed(dir.path());
    // A file node named like the function, at a path sorting first.
    let file = FileGraph {
        nodes: vec![node("a/tokenize.c", "tokenize", NodeKind::File, (1, 9))],
        ..FileGraph::default()
    };
    store
        .replace_file(&record("a/tokenize.c", "h3"), &file)
        .unwrap();

    let found = store.find_by_name("tokenize", 10).unwrap();
    let kinds: Vec<NodeKind> = found.iter().map(|n| n.kind.clone()).collect();
    assert_eq!(kinds, [NodeKind::Function, NodeKind::File]);
    // With room for one node, the definition is the one returned.
    assert_eq!(
        store.find_by_name("tokenize", 1).unwrap()[0].kind,
        NodeKind::Function
    );
}

#[test]
fn limits_beyond_what_sqlite_holds_mean_no_limit() {
    let dir = tempfile::tempdir().unwrap();
    let store = indexed(dir.path());
    assert_eq!(store.find_by_name("parse", usize::MAX).unwrap().len(), 1);
    assert_eq!(store.overview(usize::MAX).unwrap().largest_files.len(), 2);
}

#[test]
fn file_links_damp_definitions_used_by_many_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let calls = |path: &str, names: &[&str]| FileGraph {
        nodes: vec![node(path, "run", NodeKind::Function, (1, 9))],
        references: names
            .iter()
            .map(|name| Reference {
                from: id(&format!("{path}#run")),
                name: (*name).to_owned(),
                kind: EdgeKind::Calls,
                receiver: Receiver::None,
                qualifier: None,
                line: 2,
            })
            .collect(),
        ..FileGraph::default()
    };
    let defines = |path: &str, names: &[&str]| FileGraph {
        nodes: names
            .iter()
            .map(|name| node(path, name, NodeKind::Function, (1, 9)))
            .collect(),
        ..FileGraph::default()
    };
    for (path, graph) in [
        ("b/user.rs", calls("b/user.rs", &["helper", "missing"])),
        ("a/user.rs", calls("a/user.rs", &["helper", "twice"])),
        ("c/one.rs", defines("c/one.rs", &["helper", "twice"])),
        ("d/two.rs", defines("d/two.rs", &["twice"])),
    ] {
        store.replace_file(&record(path, "h"), &graph).unwrap();
    }

    let found = store.file_links().unwrap();
    let files: Vec<&str> = found.files.iter().map(|f| f.to_str().unwrap()).collect();
    assert_eq!(files, ["a/user.rs", "b/user.rs", "c/one.rs", "d/two.rs"]);
    let links: Vec<(usize, usize, f64)> = found
        .links
        .iter()
        .map(|l| (l.from, l.to, (l.weight * 1000.0).round()))
        .collect();
    // `helper` has two users, `twice` two definitions.
    assert_eq!(links, [(0, 2, 1207.0), (0, 3, 500.0), (1, 2, 707.0)]);
}

#[test]
fn overloads_referenced_as_often_keep_one_order_by_line() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let overload = |line: u64| {
        let mut node = node("src/lib.rs", "Doc::as", NodeKind::Method, (line, line + 1));
        node.id = id(&format!("src/lib.rs#Doc::as@{line}"));
        node
    };
    let caller = node("src/lib.rs", "use_doc", NodeKind::Function, (20, 30));
    let call = |to: &str| Edge {
        from: caller.id.clone(),
        to: id(to),
        kind: EdgeKind::Calls,
        confidence: Confidence::Extracted,
        score: None,
        origin: None,
    };
    let graph = FileGraph {
        nodes: vec![overload(3), overload(9), overload(15), caller.clone()],
        edges: vec![
            call("src/lib.rs#Doc::as@3"),
            call("src/lib.rs#Doc::as@9"),
            call("src/lib.rs#Doc::as@15"),
        ],
        ..FileGraph::default()
    };
    store
        .replace_file(&record("src/lib.rs", "h1"), &graph)
        .unwrap();

    for _ in 0..20 {
        let lines: Vec<u64> = store
            .overview(10)
            .unwrap()
            .most_referenced
            .into_iter()
            .map(|(node, _)| node.span.start_line)
            .collect();
        assert_eq!(lines, [3, 9, 15]);
    }
}
