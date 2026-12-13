//! Turning a large output into shown lines plus a manifest.

use std::fmt::Write as _;

use ctxgraph_core::event::Budget;
use ctxgraph_core::output::{
    GraphLink, LineRange, Manifest, RetrievalHint, Selection, SelectionInput, SourceId,
};
use ctxgraph_core::signal::{LineSignal, SignalKind};
use ctxgraph_core::traits::{ManifestRenderer, Selector};

use crate::manifest::hidden_signals;

/// Lines after a hidden signal line that are searched for code mentions:
/// compilers print the location on the next line (rustc `-->`) or a few
/// lines on (a Python traceback's frames).
const MENTION_CONTEXT_LINES: usize = 3;

/// Resolves code mentions in output lines to graph nodes.
pub type LinkFinder<'a> = &'a dyn Fn(&[&str]) -> Vec<GraphLink>;

/// Everything needed to trim one stored output.
#[derive(Clone)]
pub struct TrimInput<'a> {
    pub lines: &'a [&'a str],
    pub total_bytes: u64,
    pub signals: &'a [LineSignal],
    pub budget: Budget,
    pub query: Option<&'a str>,
    pub source: SourceId,
    pub retrieval: Vec<RetrievalHint>,
    pub graph_links: Vec<GraphLink>,
    /// Called with the hidden signal lines and the lines after them; what it
    /// returns joins `graph_links`.
    pub link_finder: Option<LinkFinder<'a>>,
    /// Most lines passed to `link_finder`, taken from the most severe
    /// signals first.
    pub max_mention_lines: usize,
}

impl std::fmt::Debug for TrimInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrimInput")
            .field("lines", &self.lines.len())
            .field("signals", &self.signals.len())
            .field("budget", &self.budget)
            .field("source", &self.source)
            .field("link_finder", &self.link_finder.is_some())
            .finish_non_exhaustive()
    }
}

/// Hidden signal lines and the lines that follow them, in output order: at
/// most `max` lines, from the most severe signals first, so that the errors
/// of a long log are searched even when they come last.
fn mention_lines<'a>(
    lines: &[&'a str],
    signals: &[LineSignal],
    selection: &Selection,
    max: usize,
) -> Vec<&'a str> {
    let mut hidden: Vec<&LineSignal> = signals
        .iter()
        .filter(|s| !crate::manifest::is_shown(selection, s.line))
        .collect();
    hidden.sort_by_key(|s| (std::cmp::Reverse(s.signal.severity), s.line));
    let mut wanted = std::collections::BTreeSet::new();
    for signal in hidden {
        let Ok(first) = usize::try_from(signal.line - 1) else {
            continue;
        };
        for i in (first..=first + MENTION_CONTEXT_LINES).filter(|&i| i < lines.len()) {
            if wanted.len() == max {
                break;
            }
            wanted.insert(i);
        }
        if wanted.len() == max {
            break;
        }
    }
    wanted.into_iter().map(|i| lines[i]).collect()
}

#[derive(Debug, Clone)]
pub struct Trimmed {
    /// Shown lines with gap markers, followed by the manifest.
    pub text: String,
    pub selection: Selection,
    pub manifest: Manifest,
}

impl Trimmed {
    /// True when every line is shown, so trimming saved nothing and the
    /// original output can pass through instead.
    pub fn is_complete(&self) -> bool {
        self.manifest.shown_lines == self.manifest.total_lines
    }
}

pub fn trim(
    input: &TrimInput<'_>,
    selector: &dyn Selector,
    renderer: &dyn ManifestRenderer,
) -> Trimmed {
    let selection = selector.select(&SelectionInput {
        lines: input.lines,
        signals: input.signals,
        budget_bytes: input.budget.selection_bytes,
        query: input.query,
    });
    let shown_lines: u64 = selection.shown.iter().map(LineRange::len).sum();
    let shown_bytes: u64 = shown_line_texts(input.lines, &selection)
        .map(|line| line.len() as u64 + 1)
        .sum();

    let manifest = Manifest {
        source: input.source.clone(),
        retrieval: input.retrieval.clone(),
        total_lines: input.lines.len() as u64,
        total_bytes: input.total_bytes,
        shown_lines,
        shown_bytes,
        hidden_signals: hidden_signals(input.lines, input.signals, &selection),
        exit_summary: last_summary(input.lines, input.signals),
        graph_links: {
            let mut links = input.graph_links.clone();
            if let Some(find) = input.link_finder {
                links.extend(find(&mention_lines(
                    input.lines,
                    input.signals,
                    &selection,
                    input.max_mention_lines,
                )));
            }
            links
        },
    };
    let manifest_text = renderer.render(&manifest, input.budget.manifest_bytes);

    let mut text = render_selection(input.lines, &selection);
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&manifest_text);
    Trimmed {
        text,
        selection,
        manifest,
    }
}

/// Shown lines in order, with a marker naming each hidden line range.
pub fn render_selection(lines: &[&str], selection: &Selection) -> String {
    let total = lines.len() as u64;
    let mut out = String::new();
    let mut next = 1u64;
    for range in &selection.shown {
        if range.first > next {
            gap(&mut out, next, range.first - 1);
        }
        for number in range.first..=range.last.min(total) {
            if let Some(line) = usize::try_from(number - 1).ok().and_then(|i| lines.get(i)) {
                out.push_str(line);
                out.push('\n');
            }
        }
        next = range.last + 1;
    }
    if next <= total && !selection.shown.is_empty() {
        gap(&mut out, next, total);
    }
    out
}

fn gap(out: &mut String, first: u64, last: u64) {
    if first == last {
        let _ = writeln!(out, "… [line {first} hidden] …");
    } else {
        let count = last - first + 1;
        let _ = writeln!(out, "… [{count} lines hidden: {first}-{last}] …");
    }
}

fn shown_line_texts<'a>(
    lines: &'a [&'a str],
    selection: &'a Selection,
) -> impl Iterator<Item = &'a str> + 'a {
    selection.shown.iter().flat_map(move |range| {
        (range.first..=range.last).filter_map(move |number| {
            usize::try_from(number - 1)
                .ok()
                .and_then(|i| lines.get(i))
                .copied()
        })
    })
}

/// Text of the last summary-like line, used as the output's exit summary.
fn last_summary(lines: &[&str], signals: &[LineSignal]) -> Option<String> {
    signals
        .iter()
        .filter(|s| matches!(s.signal.kind, SignalKind::TestSummary | SignalKind::Summary))
        .max_by_key(|s| s.line)
        .and_then(|s| usize::try_from(s.line - 1).ok())
        .and_then(|i| lines.get(i))
        .map(|line| line.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_name_hidden_ranges() {
        let lines = ["a", "b", "c", "d", "e"];
        let selection = Selection {
            shown: vec![
                LineRange { first: 2, last: 2 },
                LineRange { first: 4, last: 4 },
            ],
        };
        assert_eq!(
            render_selection(&lines, &selection),
            "… [line 1 hidden] …\nb\n… [line 3 hidden] …\nd\n… [line 5 hidden] …\n"
        );
    }

    #[test]
    fn empty_selection_renders_nothing() {
        assert_eq!(render_selection(&["a"], &Selection::default()), "");
    }
}
