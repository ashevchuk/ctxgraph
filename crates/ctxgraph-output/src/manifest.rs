//! Hidden-signal accounting and the default manifest renderer.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ctxgraph_core::output::{HiddenSignals, Manifest, Selection};
use ctxgraph_core::signal::{LineSignal, SignalKind};
use ctxgraph_core::traits::ManifestRenderer;
use serde::Deserialize;

/// Signals on lines that `selection` does not show, grouped by kind.
pub fn hidden_signals(
    lines: &[&str],
    signals: &[LineSignal],
    selection: &Selection,
) -> Vec<HiddenSignals> {
    let mut by_kind: BTreeMap<&SignalKind, HiddenSignals> = BTreeMap::new();
    let mut sorted: Vec<&LineSignal> = signals.iter().collect();
    sorted.sort_by_key(|s| s.line);
    for signal in sorted {
        if is_shown(selection, signal.line) {
            continue;
        }
        let text = usize::try_from(signal.line - 1)
            .ok()
            .and_then(|i| lines.get(i))
            .map(|l| l.trim().to_owned());
        by_kind
            .entry(&signal.signal.kind)
            .and_modify(|h| {
                h.count += 1;
                h.last_line = signal.line;
            })
            .or_insert_with(|| HiddenSignals {
                kind: signal.signal.kind.clone(),
                count: 1,
                first_line: signal.line,
                last_line: signal.line,
                first_text: text,
            });
    }
    by_kind.into_values().collect()
}

pub fn is_shown(selection: &Selection, line: u64) -> bool {
    selection
        .shown
        .iter()
        .any(|r| (r.first..=r.last).contains(&line))
}

/// Settings for [`DefaultManifestRenderer`], read from
/// `[components.renderer.default]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultRendererOptions {
    pub max_graph_links: usize,
    /// Longer first-occurrence texts and summaries are cut.
    pub max_text_chars: usize,
}

impl Default for DefaultRendererOptions {
    fn default() -> Self {
        Self {
            max_graph_links: 5,
            max_text_chars: 160,
        }
    }
}

/// Plain-text manifest. When the budget is tight it drops, in order: graph
/// links, first-occurrence texts, the summary line, all retrieval hints but
/// the first. Counts and line numbers are never dropped; if they alone
/// exceed the budget the budget is exceeded.
#[derive(Debug, Clone, Default)]
pub struct DefaultManifestRenderer {
    options: DefaultRendererOptions,
}

/// How much the manifest includes, from everything down to counts only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Detail {
    Full,
    NoGraphLinks,
    NoFirstTexts,
    NoSummary,
    Minimal,
}

const DETAIL_LEVELS: [Detail; 5] = [
    Detail::Full,
    Detail::NoGraphLinks,
    Detail::NoFirstTexts,
    Detail::NoSummary,
    Detail::Minimal,
];

impl DefaultManifestRenderer {
    pub const NAME: &'static str = "default";

    pub fn new(options: DefaultRendererOptions) -> Self {
        Self { options }
    }

    fn render_at(&self, m: &Manifest, detail: Detail) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "[ctxgraph] Output trimmed: showing {} of {} lines ({} of {} bytes). \
             Full output stored as source {}.",
            m.shown_lines, m.total_lines, m.shown_bytes, m.total_bytes, m.source.0
        );
        if m.hidden_signals.is_empty() {
            out.push_str("Hidden signals: none.\n");
        } else {
            out.push_str("Hidden signals:\n");
            for hidden in &m.hidden_signals {
                let _ = write!(
                    out,
                    "  {}: {} (lines {}-{})",
                    hidden.kind, hidden.count, hidden.first_line, hidden.last_line
                );
                if detail < Detail::NoFirstTexts
                    && let Some(text) = &hidden.first_text
                {
                    let _ = write!(out, ", first: {}", self.cut(text));
                }
                out.push('\n');
            }
        }
        if detail < Detail::NoSummary
            && let Some(summary) = &m.exit_summary
        {
            let _ = writeln!(out, "Summary: {}", self.cut(summary));
        }
        if detail < Detail::NoGraphLinks && !m.graph_links.is_empty() {
            out.push_str("Mentioned code:\n");
            for link in m.graph_links.iter().take(self.options.max_graph_links) {
                let _ = writeln!(out, "  {} {}:{}", link.name, link.path.display(), link.line);
            }
        }
        let hints = if detail < Detail::Minimal {
            &m.retrieval[..]
        } else {
            &m.retrieval[..m.retrieval.len().min(1)]
        };
        if !hints.is_empty() {
            out.push_str("Retrieve hidden lines:\n");
            for hint in hints {
                let _ = writeln!(out, "  {}: {}", hint.label, hint.call);
            }
        }
        out
    }

    fn cut(&self, text: &str) -> String {
        let max = self.options.max_text_chars;
        if text.chars().count() <= max {
            text.to_owned()
        } else {
            let mut cut: String = text.chars().take(max).collect();
            cut.push('…');
            cut
        }
    }
}

impl ManifestRenderer for DefaultManifestRenderer {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn render(&self, manifest: &Manifest, budget_bytes: usize) -> String {
        let mut rendered = String::new();
        for detail in DETAIL_LEVELS {
            rendered = self.render_at(manifest, detail);
            if rendered.len() <= budget_bytes {
                break;
            }
        }
        rendered
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use ctxgraph_core::graph::NodeId;
    use ctxgraph_core::output::{GraphLink, LineRange, RetrievalHint, SourceId};
    use ctxgraph_core::signal::{Severity, Signal};

    fn manifest() -> Manifest {
        Manifest {
            source: SourceId("42".into()),
            retrieval: vec![
                RetrievalHint {
                    label: "CLI".into(),
                    call: "ctxgraph show 42 --lines A-B".into(),
                },
                RetrievalHint {
                    label: "MCP".into(),
                    call: r#"output_show {"source": "42", "lines": "A-B"}"#.into(),
                },
            ],
            total_lines: 300,
            total_bytes: 9000,
            shown_lines: 20,
            shown_bytes: 600,
            hidden_signals: vec![
                HiddenSignals {
                    kind: SignalKind::Error,
                    count: 7,
                    first_line: 34,
                    last_line: 188,
                    first_text: Some("error[E0308]: mismatched types".into()),
                },
                HiddenSignals {
                    kind: SignalKind::Warning,
                    count: 2,
                    first_line: 12,
                    last_line: 40,
                    first_text: Some("warning: unused variable".into()),
                },
            ],
            exit_summary: Some("test result: FAILED. 2 passed; 2 failed".into()),
            graph_links: vec![GraphLink {
                node: NodeId("n1".into()),
                name: "parse".into(),
                path: PathBuf::from("src/parser.rs"),
                line: 17,
            }],
        }
    }

    #[test]
    fn full_manifest_when_budget_allows() {
        let text = DefaultManifestRenderer::default().render(&manifest(), 10_000);
        insta::assert_snapshot!(text);
    }

    #[test]
    fn tight_budget_drops_texts_before_counts() {
        let renderer = DefaultManifestRenderer::default();
        let full = renderer.render(&manifest(), 10_000);
        let tight = renderer.render(&manifest(), full.len() - 60);
        assert!(!tight.contains("Mentioned code"), "{tight}");
        assert!(tight.contains("error: 7 (lines 34-188)"), "{tight}");
        assert!(tight.contains("warning: 2 (lines 12-40)"), "{tight}");
        assert!(tight.len() <= full.len() - 60);
    }

    #[test]
    fn impossible_budget_keeps_counts_and_one_retrieval_hint() {
        let text = DefaultManifestRenderer::default().render(&manifest(), 1);
        assert!(text.contains("error: 7 (lines 34-188)\n"), "{text}");
        assert!(text.contains("warning: 2 (lines 12-40)\n"), "{text}");
        assert!(!text.contains("first:"), "{text}");
        assert!(!text.contains("Summary:"), "{text}");
        assert!(text.contains("CLI: ctxgraph show 42"), "{text}");
        assert!(!text.contains("MCP:"), "{text}");
    }

    #[test]
    fn hidden_signals_skip_shown_lines_and_group_by_kind() {
        let lines = ["a", "error one", "b", "error two", "warning x"];
        let signals: Vec<LineSignal> = [
            (2, SignalKind::Error),
            (4, SignalKind::Error),
            (5, SignalKind::Warning),
        ]
        .into_iter()
        .map(|(line, kind)| LineSignal {
            line,
            signal: Signal {
                kind,
                severity: Severity::Error,
            },
        })
        .collect();
        let selection = Selection {
            shown: vec![LineRange { first: 1, last: 2 }],
        };
        let hidden = hidden_signals(&lines, &signals, &selection);
        assert_eq!(hidden.len(), 2);
        assert_eq!((hidden[0].count, hidden[0].first_line), (1, 4));
        assert_eq!(hidden[0].first_text.as_deref(), Some("error two"));
        assert_eq!(
            (hidden[1].kind.clone(), hidden[1].count),
            (SignalKind::Warning, 1)
        );
    }
}
