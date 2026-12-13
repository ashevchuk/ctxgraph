//! Anti-goal A1: whatever the budgets, every signal is either shown or
//! counted in the rendered manifest.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use ctxgraph_core::event::Budget;
use ctxgraph_core::output::{RetrievalHint, SourceId};
use ctxgraph_core::signal::ClassifyContext;
use ctxgraph_core::traits::SignalClassifier;
use ctxgraph_output::classify::{BUILTIN_NAMES, ClassifierChain, builtin};
use ctxgraph_output::manifest::{DefaultManifestRenderer, is_shown};
use ctxgraph_output::select::DefaultSelector;
use ctxgraph_output::trim::{TrimInput, trim};
use proptest::prelude::*;

static CHAIN: LazyLock<ClassifierChain> = LazyLock::new(|| {
    ClassifierChain::new(
        BUILTIN_NAMES
            .iter()
            .map(|n| Box::new(builtin(n).unwrap()) as Box<dyn SignalClassifier>)
            .collect(),
    )
});

fn line() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[a-z ]{0,60}",
        1 => "[a-z]{1,8}".prop_map(|w| format!("error: {w} failed")),
        1 => "[a-z]{1,8}".prop_map(|w| format!("warning: unused {w}")),
        1 => "[a-z]{1,8}".prop_map(|w| format!("test {w} ... FAILED")),
        1 => "[0-9]{1,3}".prop_map(|n| format!("thread 'main' panicked at src/lib.rs:{n}:1:")),
        1 => Just("test result: FAILED. 1 passed; 2 failed".to_owned()),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn every_signal_is_shown_or_counted(
        lines in prop::collection::vec(line(), 0..200),
        selection_bytes in 0usize..3000,
        manifest_bytes in 0usize..1500,
    ) {
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let context = ClassifyContext { tool_name: "Bash", command: Some("cargo test") };
        let signals = CHAIN.classify(&context, &lines);
        let trimmed = trim(
            &TrimInput {
                lines: &lines,
                total_bytes: lines.iter().map(|l| l.len() as u64 + 1).sum(),
                signals: &signals,
                budget: Budget { selection_bytes, manifest_bytes },
                query: None,
                source: SourceId("1".into()),
                retrieval: vec![RetrievalHint {
                    label: "CLI".into(),
                    call: "ctxgraph show 1 --lines A-B".into(),
                }],
                graph_links: Vec::new(),
                link_finder: None,
                max_mention_lines: 0,
            },
            &DefaultSelector::default(),
            &DefaultManifestRenderer::default(),
        );

        let mut hidden: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
        for s in signals.iter().filter(|s| !is_shown(&trimmed.selection, s.line)) {
            let entry = hidden.entry(s.signal.kind.to_string()).or_insert((0, s.line, s.line));
            entry.0 += 1;
            entry.1 = entry.1.min(s.line);
            entry.2 = entry.2.max(s.line);
        }
        for (kind, (count, first, last)) in &hidden {
            let expected = format!("  {kind}: {count} (lines {first}-{last})");
            prop_assert!(
                trimmed.text.contains(&expected),
                "missing {expected:?} in:\n{}", trimmed.text
            );
        }
        prop_assert_eq!(trimmed.manifest.hidden_signals.len(), hidden.len());
        prop_assert!(trimmed.text.contains("ctxgraph show 1"));
    }
}
