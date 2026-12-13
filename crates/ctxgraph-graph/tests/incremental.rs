//! An extractor that keeps parse trees (as the daemon's do) must produce
//! the same graph for an edited file as a fresh full parse.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use ctxgraph_core::traits::Extractor;
use ctxgraph_graph::builtin;
use ctxgraph_graph::extract::QueryExtractor;
use proptest::prelude::*;

fn fixture(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/projects")
        .join(relative);
    std::fs::read_to_string(path).unwrap()
}

/// Text fragments that change structure: new definitions, unbalanced
/// braces, comments, strings.
const FRAGMENTS: &[&str] = &[
    "",
    "\n",
    "}",
    "{",
    "fn extra() { helper(); }\n",
    "def extra():\n    return helper()\n",
    "function extra() { return helper(); }\n",
    "class Extra:\n    pass\n",
    "/* comment */",
    "\"text\"",
    "x",
    "    ",
    "é",
];

/// Applies `(position, deleted, fragment)` edits in turn; the position is
/// in thousandths of the current text, moved to a char boundary.
fn apply(text: &str, edit: (usize, usize, usize)) -> String {
    let (permille, deleted, fragment) = edit;
    let mut start = text.len() * permille / 1000;
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + deleted).min(text.len());
    while !text.is_char_boundary(end) {
        end += 1;
    }
    format!("{}{}{}", &text[..start], FRAGMENTS[fragment], &text[end..])
}

/// Compiled extractors per language, one keeping trees and one not;
/// compiling a tags query takes up to 85 ms.
fn extractors(language: &str) -> &'static (QueryExtractor, QueryExtractor) {
    static CACHE: LazyLock<Mutex<HashMap<String, &'static (QueryExtractor, QueryExtractor)>>> =
        LazyLock::new(Mutex::default);
    let mut cache = CACHE.lock().unwrap();
    cache.entry(language.to_owned()).or_insert_with(|| {
        Box::leak(Box::new((
            builtin(language).unwrap().unwrap(),
            builtin(language).unwrap().unwrap(),
        )))
    })
}

fn check(language: &str, file: &str, edits: &[(usize, usize, usize)]) -> Result<(), TestCaseError> {
    let (kept, fresh) = extractors(language);
    // Dropping what earlier cases kept.
    kept.retain_trees(0);
    kept.retain_trees(4);
    let path = Path::new(file);
    let mut text = fixture(file);
    kept.extract(path, text.as_bytes()).unwrap();
    for &edit in edits {
        text = apply(&text, edit);
        prop_assert_eq!(
            kept.extract(path, text.as_bytes()).unwrap(),
            fresh.extract(path, text.as_bytes()).unwrap(),
            "after editing to:\n{}",
            text
        );
    }
    Ok(())
}

fn edits() -> impl Strategy<Value = Vec<(usize, usize, usize)>> {
    prop::collection::vec((0usize..1000, 0usize..40, 0..FRAGMENTS.len()), 1..8)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn rust_edits(edits in edits()) {
        check("rust", "rust/src/parser.rs", &edits)?;
    }

    #[test]
    fn python_edits(edits in edits()) {
        check("python", "python/parser.py", &edits)?;
    }

    #[test]
    fn typescript_edits(edits in edits()) {
        check("typescript", "typescript/parser.ts", &edits)?;
    }

    #[test]
    fn cpp_edits(edits in edits()) {
        check("cpp", "cpp/parser.cpp", &edits)?;
    }
}

#[test]
fn files_beyond_the_capacity_are_parsed_in_full() {
    let kept = builtin("rust").unwrap().unwrap();
    kept.retain_trees(1);
    let a = fixture("rust/src/parser.rs");
    let b = fixture("rust/src/tok.rs");
    kept.extract(Path::new("a.rs"), a.as_bytes()).unwrap();
    kept.extract(Path::new("b.rs"), b.as_bytes()).unwrap();
    // a.rs was evicted; a stale tree for it would be applied to new text.
    let edited = a.replace("fn ", "fn  ");
    let fresh = builtin("rust").unwrap().unwrap();
    assert_eq!(
        kept.extract(Path::new("a.rs"), edited.as_bytes()).unwrap(),
        fresh.extract(Path::new("a.rs"), edited.as_bytes()).unwrap()
    );
}

/// Valid edits that move later definitions to other lines: reused nodes
/// must report the new lines.
#[test]
fn definitions_after_an_edit_report_their_new_lines() {
    let (kept, fresh) = extractors("rust");
    kept.retain_trees(0);
    kept.retain_trees(4);
    let path = Path::new("lines.rs");
    let mut text = fixture("rust/src/parser.rs");
    kept.extract(path, text.as_bytes()).unwrap();
    for insert in ["\n\n", "// one\n// two\n// three\n", "fn added() {}\n"] {
        let at = text.find("pub struct").unwrap();
        text.insert_str(at, insert);
        assert_eq!(
            kept.extract(path, text.as_bytes()).unwrap(),
            fresh.extract(path, text.as_bytes()).unwrap(),
            "after inserting {insert:?}"
        );
    }
    // Lines removed again.
    text = text.replacen("// one\n// two\n// three\n", "", 1);
    assert_eq!(
        kept.extract(path, text.as_bytes()).unwrap(),
        fresh.extract(path, text.as_bytes()).unwrap()
    );
}

/// An edit sequence, found by the property tests, after which an
/// incremental parse recovers from the syntax error differently from a full
/// parse; the extractor must then parse in full.
#[test]
fn a_tree_with_errors_is_parsed_again_in_full() {
    let edits = [(736, 6, 4), (0, 7, 0), (65, 26, 0)];
    for (language, file) in [
        ("rust", "rust/src/parser.rs"),
        ("python", "python/parser.py"),
        ("typescript", "typescript/parser.ts"),
        ("cpp", "cpp/parser.cpp"),
    ] {
        check(language, file, &edits).unwrap();
    }
}
