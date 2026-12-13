//! Built-in classifiers and trimming on real tool output from
//! `fixtures/logs/`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use ctxgraph_core::event::Budget;
use ctxgraph_core::output::{RetrievalHint, SourceId};
use ctxgraph_core::signal::{ClassifyContext, LineSignal, SignalKind};
use ctxgraph_core::traits::SignalClassifier;
use ctxgraph_output::classify::{BUILTIN_NAMES, ClassifierChain, builtin};
use ctxgraph_output::manifest::{DefaultManifestRenderer, is_shown};
use ctxgraph_output::select::DefaultSelector;
use ctxgraph_output::trim::{TrimInput, trim};
use serde::Deserialize;

#[derive(Deserialize)]
struct Index {
    log: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    file: String,
    command: String,
}

fn logs_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/logs")
}

fn index() -> Vec<Entry> {
    let text = std::fs::read_to_string(logs_dir().join("index.toml")).unwrap();
    toml::from_str::<Index>(&text).unwrap().log
}

fn all_builtins() -> ClassifierChain {
    ClassifierChain::new(
        BUILTIN_NAMES
            .iter()
            .map(|name| Box::new(builtin(name).unwrap()) as Box<dyn SignalClassifier>)
            .collect(),
    )
}

fn classify(entry: &Entry) -> (String, Vec<LineSignal>) {
    let text = std::fs::read_to_string(logs_dir().join(&entry.file)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let context = ClassifyContext {
        tool_name: "Bash",
        command: Some(&entry.command),
    };
    let signals = all_builtins().classify(&context, &lines);
    (text, signals)
}

fn counts(signals: &[LineSignal]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for signal in signals {
        *counts.entry(signal.signal.kind.to_string()).or_insert(0) += 1;
    }
    counts
}

/// Expected signal counts, read off each log by hand.
fn expected(file: &str) -> BTreeMap<String, usize> {
    let pairs: &[(&str, usize)] = match file {
        "cargo-build.log" => &[("error", 2), ("warning", 2)],
        "cargo-test.log" => &[
            ("error", 1),
            ("warning", 2),
            ("failure", 2),
            ("panic", 2),
            ("test-summary", 1),
        ],
        "gcc.log" => &[("error", 3), ("warning", 2)],
        "clang.log" => &[("error", 3), ("warning", 2), ("summary", 1)],
        "cmake-configure.log" => &[],
        "cmake-build.log" => &[("error", 1), ("failure", 3)],
        "pytest.log" => &[("error", 4), ("failure", 3), ("test-summary", 1)],
        "python-traceback.log" => &[("error", 2)],
        "node.log" => &[("error", 1)],
        "tsc.log" => &[("error", 3)],
        "eslint.log" => &[("error", 2), ("warning", 1), ("summary", 1)],
        "jest.log" => &[("failure", 3), ("test-summary", 2)],
        "vitest.log" => &[("error", 2), ("failure", 4), ("test-summary", 2)],
        other => panic!("no expectation for {other}"),
    };
    pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
}

#[test]
fn builtin_classifiers_find_the_expected_signals() {
    let mut failures = Vec::new();
    for entry in index() {
        let (_, signals) = classify(&entry);
        let got = counts(&signals);
        let want = expected(&entry.file);
        if got != want {
            failures.push(format!("{}: got {got:?}, want {want:?}", entry.file));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn signal_lines_snapshot() {
    for entry in index() {
        let (text, signals) = classify(&entry);
        let lines: Vec<&str> = text.lines().collect();
        let mut listing = String::new();
        for s in &signals {
            let line = lines[usize::try_from(s.line - 1).unwrap()];
            writeln!(
                listing,
                "{:>3} {:<12} {:?}: {}",
                s.line, s.signal.kind, s.signal.severity, line
            )
            .unwrap();
        }
        insta::assert_snapshot!(format!("signals-{}", entry.file), listing);
    }
}

#[test]
fn trimmed_output_snapshot_and_completeness() {
    let selector = DefaultSelector::default();
    let renderer = DefaultManifestRenderer::default();
    for entry in index() {
        let (text, signals) = classify(&entry);
        let lines: Vec<&str> = text.lines().collect();
        let trimmed = trim(
            &TrimInput {
                lines: &lines,
                total_bytes: text.len() as u64,
                signals: &signals,
                budget: Budget {
                    selection_bytes: 500,
                    manifest_bytes: 700,
                },
                query: None,
                source: SourceId("7".into()),
                retrieval: vec![RetrievalHint {
                    label: "CLI".into(),
                    call: "ctxgraph show 7 --lines A-B".into(),
                }],
                graph_links: Vec::new(),
                link_finder: None,
                max_mention_lines: 0,
            },
            &selector,
            &renderer,
        );

        // Anti-goal A1: every signal is shown or counted.
        for kind in signals
            .iter()
            .map(|s| &s.signal.kind)
            .collect::<std::collections::BTreeSet<&SignalKind>>()
        {
            let hidden = signals
                .iter()
                .filter(|s| &s.signal.kind == kind && !is_shown(&trimmed.selection, s.line))
                .count() as u64;
            let counted = trimmed
                .manifest
                .hidden_signals
                .iter()
                .find(|h| &h.kind == kind)
                .map_or(0, |h| h.count);
            assert_eq!(hidden, counted, "{}: {kind}", entry.file);
        }
        insta::assert_snapshot!(format!("trimmed-{}", entry.file), trimmed.text);
    }
}
