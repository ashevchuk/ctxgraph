//! Built-in extractors on the fixture projects in `fixtures/projects/`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ctxgraph_core::traits::Extractor;
use ctxgraph_graph::{BUILTIN_LANGUAGES, QueryExtractor, builtin};

fn project(language: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/projects")
        .join(language)
}

fn extractor(language: &str) -> QueryExtractor {
    builtin(language)
        .expect("language is built in")
        .expect("query compiles")
}

/// One line per node, containment edge and reference, with the file's own
/// id prefix shortened to `#`.
fn listing(language: &str, relative: &str) -> String {
    let path = Path::new(relative);
    let source = std::fs::read(project(language).join(relative)).unwrap();
    let graph = extractor(language).extract(path, &source).unwrap();
    let short = |id: &str| id.replacen(&format!("{relative}#"), "#", 1);
    let mut out = String::new();
    for node in &graph.nodes {
        writeln!(
            out,
            "node {} {} L{}-{}",
            node.kind, node.qualified_name, node.span.start_line, node.span.end_line
        )
        .unwrap();
    }
    for edge in &graph.edges {
        writeln!(
            out,
            "edge {} {} -> {}",
            edge.kind,
            short(&edge.from.0),
            short(&edge.to.0)
        )
        .unwrap();
    }
    for reference in &graph.references {
        writeln!(
            out,
            "ref {} {} -> {} L{}",
            reference.kind,
            short(&reference.from.0),
            reference.name,
            reference.line
        )
        .unwrap();
    }
    out
}

/// Facts read off the fixture sources by hand: each is a set of fragments
/// that must all occur on one line of the listing.
fn assert_facts(listing: &str, facts: &[&[&str]]) {
    let missing: Vec<String> = facts
        .iter()
        .filter(|parts| {
            !listing
                .lines()
                .any(|line| parts.iter().all(|p| line.contains(p)))
        })
        .map(|parts| parts.join(" … "))
        .collect();
    assert!(
        missing.is_empty(),
        "missing:\n{}\nin:\n{listing}",
        missing.join("\n")
    );
}

#[test]
fn every_builtin_query_compiles_and_has_a_distinct_version() {
    let mut versions = Vec::new();
    for language in BUILTIN_LANGUAGES {
        let extractor = extractor(language);
        extractor.compile().unwrap();
        assert_eq!(extractor.language(), *language);
        assert_ne!(extractor.extensions(), &[] as &[&str]);
        versions.push(extractor.version().to_owned());
    }
    let mut unique = versions.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), versions.len(), "{versions:?}");
}

#[test]
fn rust() {
    let parser = listing("rust", "src/parser.rs");
    assert_facts(
        &parser,
        &[
            &["node type Parser "],
            &["node method Parser::new "],
            &["node method Parser::parse "],
            &["node method Parser::advance "],
            &["node method Parser::visit "],
            &["node type Visit "],
            &["node module helpers "],
            &["node function helpers::helper "],
            &["edge contains #Parser -> #Parser::parse"],
            &["edge contains #helpers -> #helpers::helper"],
            &["ref calls #Parser::parse -> tokenize"],
            &["ref calls #Parser::parse -> advance"],
            &["ref imports # -> tokenize"],
            &["ref inherits #Parser -> Visit"],
        ],
    );
    assert_facts(
        &listing("rust", "src/tok.rs"),
        &[&["node type Token "], &["node function tokenize "]],
    );
    insta::assert_snapshot!("rust-parser", parser);
}

#[test]
fn c() {
    let parser = listing("c", "parser.c");
    assert_facts(
        &parser,
        &[
            &["node type parser "],
            &["node function advance L8-10"],
            &["node function parse L12-17"],
            &["ref calls #parse -> tokenize"],
            &["ref calls #parse -> advance"],
            &["ref calls #parse -> strlen"],
            &["ref imports # -> tok "],
            &["ref imports # -> string "],
        ],
    );
    assert_facts(
        &listing("c", "tok.h"),
        &[&["node type token "], &["node function tokenize "]],
    );
    insta::assert_snapshot!("c-parser", parser);
}

#[test]
fn cpp() {
    let parser = listing("cpp", "parser.cpp");
    assert_facts(
        &parser,
        &[
            &["node module text "],
            &["node type text::Base "],
            &["node type text::Parser "],
            &["node method text::Parser::advance "],
            &["node method text::Parser::parse L18-22"],
            &["edge contains #text::Parser -> #text::Parser::parse@18"],
            &["ref calls", "Parser::parse", "-> tokenize"],
            &["ref calls", "Parser::parse", "-> advance"],
            &["ref inherits #text::Parser -> Base"],
            &["ref imports # -> tok "],
        ],
    );
    assert_facts(
        &listing("cpp", "tok.hpp"),
        &[
            &["node type text::Token "],
            &["node function text::tokenize "],
        ],
    );
    insta::assert_snapshot!("cpp-parser", parser);
}

#[test]
fn python() {
    let parser = listing("python", "parser.py");
    assert_facts(
        &parser,
        &[
            &["node constant LIMIT "],
            &["node type Parser "],
            &["node method Parser.__init__ "],
            &["node method Parser.parse "],
            &["node method Parser.advance "],
            &["edge contains #Parser -> #Parser.parse"],
            &["ref calls #Parser.parse -> tokenize"],
            &["ref calls #Parser.parse -> advance"],
            &["ref inherits #Parser -> Base"],
            &["ref imports # -> tok "],
            &["ref imports # -> path "],
        ],
    );
    assert_facts(
        &listing("python", "tok.py"),
        &[
            &["node type Token "],
            &["node function tokenize "],
            &["ref calls #tokenize -> Token"],
        ],
    );
    insta::assert_snapshot!("python-parser", parser);
}

#[test]
fn javascript() {
    let parser = listing("javascript", "parser.js");
    assert_facts(
        &parser,
        &[
            &["node type Base "],
            &["node type Parser "],
            &["node method Parser.parse "],
            &["node method Parser.advance "],
            &["node function helper "],
            &["ref calls #Parser.parse -> tokenize"],
            &["ref calls #Parser.parse -> advance"],
            &["ref inherits #Parser -> Base"],
            &["ref imports # -> tok "],
        ],
    );
    insta::assert_snapshot!("javascript-parser", parser);
}

#[test]
fn typescript() {
    let parser = listing("typescript", "parser.ts");
    assert_facts(
        &parser,
        &[
            &["node type Visitor "],
            &["node method Visitor.visit "],
            &["node type Base "],
            &["node method Base.reset "],
            &["node type Parser "],
            &["node method Parser.parse "],
            &["node method Parser.visit "],
            &["node method Parser.reset "],
            &["node method Parser.advance "],
            &["node module Util "],
            &["node function Util.helper "],
            &["ref calls #Parser.parse -> tokenize"],
            &["ref calls #Parser.parse -> advance"],
            &["ref references", "-> Token"],
            &["ref inherits #Parser -> Base"],
            &["ref inherits #Parser -> Visitor"],
            &["ref imports # -> tok "],
        ],
    );
    insta::assert_snapshot!("typescript-parser", parser);
}

#[test]
fn file_node_contains_top_level_definitions_and_owns_stray_references() {
    let listing = listing("python", "parser.py");
    assert!(listing.starts_with("node file parser.py L1-"), "{listing}");
    assert_facts(
        &listing,
        &[
            &["edge contains # -> #Parser"],
            &["edge contains # -> #LIMIT"],
        ],
    );
}

/// Ids of the nodes `language`'s extractor finds in `source`, which must
/// all differ: the store keys nodes by id.
fn unique_ids(language: &str, file: &str, source: &str) -> Vec<String> {
    let graph = extractor(language)
        .extract(Path::new(file), source.as_bytes())
        .unwrap();
    let ids: Vec<String> = graph.nodes.iter().map(|n| n.id.0.clone()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "repeated ids in {ids:?}");
    ids
}

#[test]
fn an_anonymous_definition_does_not_take_the_file_id() {
    let ids = unique_ids(
        "cpp",
        "a.cpp",
        "enum : unsigned char { REQ_A, REQ_B };\nstruct Req { int kind; };\n",
    );
    assert!(ids.contains(&"a.cpp#Req".to_owned()), "{ids:?}");
}

#[test]
fn repeats_of_one_name_on_one_line_get_distinct_ids() {
    let ids = unique_ids(
        "javascript",
        "min.js",
        "var a = {set: function(){}}, b = {set: function(){}}, c = {set: function(){}};\n",
    );
    let sets: Vec<&String> = ids.iter().filter(|id| id.contains("set")).collect();
    assert_eq!(sets.len(), 3, "{ids:?}");
}
