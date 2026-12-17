//! The default line selector.

use std::collections::BTreeMap;

use ctxgraph_core::output::{LineRange, Selection, SelectionInput};
use ctxgraph_core::signal::{LineSignal, SignalKind};
use ctxgraph_core::traits::Selector;
use serde::Deserialize;

/// Settings for [`DefaultSelector`], read from `[components.selector.default]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultSelectorOptions {
    pub head_lines: usize,
    pub tail_lines: usize,
    /// Lines shown before each selected signal line.
    pub context_before: usize,
    /// Lines shown after each selected signal line, e.g. a compiler's
    /// `--> file:line` pointer.
    pub context_after: usize,
    /// Query words shorter than this are ignored.
    pub min_query_word_chars: usize,
    /// Hidden runs up to this many lines are shown instead when the budget
    /// allows; a gap marker would cost about as much as the lines.
    pub fill_gap_lines: usize,
    /// Spend what is left of the budget on more lines from both ends.
    pub fill_budget: bool,
}

impl Default for DefaultSelectorOptions {
    fn default() -> Self {
        Self {
            head_lines: 10,
            tail_lines: 10,
            context_before: 0,
            context_after: 2,
            min_query_word_chars: 4,
            fill_gap_lines: 1,
            fill_budget: true,
        }
    }
}

/// Shows everything when the whole output fits the budget. Otherwise picks
/// lines by priority until the byte budget is spent:
/// 1. the first and last line of every signal kind, most severe kinds
///    first, so each kind is represented whatever the budget; then their
///    context;
/// 2. head and tail;
/// 3. the remaining signal lines, most severe first, with their context;
/// 4. lines containing a word of the query;
/// 5. short hidden runs between shown lines;
/// 6. further lines from both ends inward.
#[derive(Debug, Clone, Default)]
pub struct DefaultSelector {
    options: DefaultSelectorOptions,
}

impl DefaultSelector {
    pub const NAME: &'static str = "default";

    pub fn new(options: DefaultSelectorOptions) -> Self {
        Self { options }
    }
}

impl Selector for DefaultSelector {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn select(&self, input: &SelectionInput<'_>) -> Selection {
        let total = input.lines.len();
        let total_bytes: usize = input.lines.iter().map(|l| l.len() + 1).sum();
        if total > 0 && total_bytes <= input.budget_bytes {
            return Selection {
                shown: vec![LineRange {
                    first: 1,
                    last: total as u64,
                }],
            };
        }
        let mut picker = Picker::new(input.lines, input.budget_bytes);
        let o = &self.options;

        let representatives = first_and_last_per_kind(input.signals);
        for signal in &representatives {
            picker.take_with_context(signal.line, 0, 0);
        }
        for signal in &representatives {
            picker.take_with_context(signal.line, o.context_before, o.context_after);
        }
        for index in (0..total.min(o.head_lines)).chain(total.saturating_sub(o.tail_lines)..total) {
            picker.take(index);
        }
        let mut by_severity: Vec<&LineSignal> = input.signals.iter().collect();
        by_severity.sort_by(|a, b| {
            b.signal
                .severity
                .cmp(&a.signal.severity)
                .then(a.line.cmp(&b.line))
        });
        for signal in by_severity {
            picker.take_with_context(signal.line, o.context_before, o.context_after);
        }
        if let Some(query) = input.query {
            let words: Vec<String> = query
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|w| w.chars().count() >= o.min_query_word_chars)
                .map(str::to_lowercase)
                .collect();
            if !words.is_empty() {
                for (index, line) in input.lines.iter().enumerate() {
                    let line = line.to_lowercase();
                    if words.iter().any(|w| line.contains(w.as_str())) {
                        picker.take(index);
                    }
                }
            }
        }
        picker.fill_gaps(o.fill_gap_lines);
        if o.fill_budget {
            picker.fill_from_ends();
        }
        picker.into_selection()
    }
}

fn first_and_last_per_kind(signals: &[LineSignal]) -> Vec<&LineSignal> {
    let mut bounds: BTreeMap<&SignalKind, (&LineSignal, &LineSignal)> = BTreeMap::new();
    for signal in signals {
        bounds
            .entry(&signal.signal.kind)
            .and_modify(|(first, last)| {
                if signal.line < first.line {
                    *first = signal;
                }
                if signal.line > last.line {
                    *last = signal;
                }
            })
            .or_insert((signal, signal));
    }
    let mut picked: Vec<&LineSignal> = bounds.into_values().flat_map(|(f, l)| [f, l]).collect();
    picked.sort_by(|a, b| {
        b.signal
            .severity
            .cmp(&a.signal.severity)
            .then(a.line.cmp(&b.line))
    });
    picked.dedup_by_key(|s| s.line);
    picked
}

struct Picker<'a> {
    lines: &'a [&'a str],
    chosen: Vec<bool>,
    remaining: usize,
}

impl<'a> Picker<'a> {
    fn new(lines: &'a [&'a str], budget: usize) -> Self {
        Self {
            lines,
            chosen: vec![false; lines.len()],
            remaining: budget,
        }
    }

    /// Takes a 0-based line if it fits; a line costs its bytes plus newline.
    fn take(&mut self, index: usize) {
        let Some(line) = self.lines.get(index) else {
            return;
        };
        let cost = line.len() + 1;
        if !self.chosen[index] && cost <= self.remaining {
            self.chosen[index] = true;
            self.remaining -= cost;
        }
    }

    /// Takes a 1-based signal line, then its context.
    fn take_with_context(&mut self, line: u64, before: usize, after: usize) {
        let Ok(index) = usize::try_from(line.saturating_sub(1)) else {
            return;
        };
        self.take(index);
        for offset in 1..=before {
            if let Some(i) = index.checked_sub(offset) {
                self.take(i);
            }
        }
        for offset in 1..=after {
            self.take(index + offset);
        }
    }

    /// Takes hidden runs of at most `max_lines` that lie between chosen lines.
    fn fill_gaps(&mut self, max_lines: usize) {
        if max_lines == 0 {
            return;
        }
        let Some(first) = self.chosen.iter().position(|c| *c) else {
            return;
        };
        let last = self.chosen.iter().rposition(|c| *c).unwrap_or(first);
        let mut index = first;
        while index < last {
            if self.chosen[index] {
                index += 1;
                continue;
            }
            let end = (index..last).find(|&i| self.chosen[i]).unwrap_or(last);
            if end - index <= max_lines {
                for i in index..end {
                    self.take(i);
                }
            }
            index = end;
        }
    }

    /// Extends the start and the end inward by about the same number of
    /// bytes. An end stops at a line that does not fit, so what is shown
    /// there has no holes.
    fn fill_from_ends(&mut self) {
        let mut ends = [(0..self.lines.len()), (0..self.lines.len())];
        let mut spent = [0, 0];
        let mut open = [true, true];
        while open.contains(&true) {
            let end = usize::from(!open[0] || (open[1] && spent[1] < spent[0]));
            let next = if end == 0 {
                ends[0].find(|&i| !self.chosen[i])
            } else {
                ends[1].rfind(|&i| !self.chosen[i])
            };
            let before = self.remaining;
            if let Some(index) = next {
                self.take(index);
            }
            spent[end] += before - self.remaining;
            open[end] = self.remaining < before;
        }
    }

    fn into_selection(self) -> Selection {
        let mut shown: Vec<LineRange> = Vec::new();
        for (number, _) in (1u64..).zip(&self.chosen).filter(|(_, chosen)| **chosen) {
            match shown.last_mut() {
                Some(range) if range.last + 1 == number => range.last = number,
                _ => shown.push(LineRange {
                    first: number,
                    last: number,
                }),
            }
        }
        Selection { shown }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ctxgraph_core::signal::{Severity, Signal};

    fn signal(line: u64, kind: SignalKind, severity: Severity) -> LineSignal {
        LineSignal {
            line,
            signal: Signal { kind, severity },
        }
    }

    fn shown_lines(selection: &Selection) -> Vec<u64> {
        selection
            .shown
            .iter()
            .flat_map(|r| r.first..=r.last)
            .collect()
    }

    fn numbered(count: usize) -> Vec<String> {
        (1..=count).map(|i| format!("line {i:03}")).collect()
    }

    #[test]
    fn everything_fits_when_the_budget_is_large() {
        let owned = numbered(30);
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        // No signals, no query: only the fit check can show the middle.
        let selection = DefaultSelector::default().select(&SelectionInput {
            lines: &lines,
            signals: &[],
            budget_bytes: 30 * 9,
            query: None,
        });
        assert_eq!(selection.shown, vec![LineRange { first: 1, last: 30 }]);
        let one_short = DefaultSelector::default().select(&SelectionInput {
            lines: &lines,
            signals: &[],
            budget_bytes: 30 * 9 - 1,
            query: None,
        });
        assert_ne!(one_short.shown, vec![LineRange { first: 1, last: 30 }]);
    }

    #[test]
    fn tiny_budget_still_prefers_first_and_last_of_each_kind() {
        let owned = numbered(100);
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let signals = [
            signal(40, SignalKind::Error, Severity::Error),
            signal(50, SignalKind::Error, Severity::Error),
            signal(60, SignalKind::Error, Severity::Error),
            signal(70, SignalKind::Warning, Severity::Warning),
        ];
        let options = DefaultSelectorOptions {
            context_after: 0,
            fill_gap_lines: 0,
            ..DefaultSelectorOptions::default()
        };
        // Each line costs 9 bytes: room for exactly three lines.
        let selection = DefaultSelector::new(options).select(&SelectionInput {
            lines: &lines,
            signals: &signals,
            budget_bytes: 27,
            query: None,
        });
        assert_eq!(shown_lines(&selection), vec![40, 60, 70]);
    }

    #[test]
    fn head_tail_signals_context_and_query_in_that_order() {
        let mut owned = numbered(60);
        owned[29] = "needle here".to_owned();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let signals = [signal(20, SignalKind::Error, Severity::Error)];
        let options = DefaultSelectorOptions {
            head_lines: 2,
            tail_lines: 2,
            context_before: 1,
            context_after: 1,
            min_query_word_chars: 4,
            fill_gap_lines: 0,
            fill_budget: false,
        };
        // Below the output's 543 bytes, so lines are picked, but enough for
        // every pick.
        let selection = DefaultSelector::new(options).select(&SelectionInput {
            lines: &lines,
            signals: &signals,
            budget_bytes: 100,
            query: Some("find the needle"),
        });
        assert_eq!(shown_lines(&selection), vec![1, 2, 19, 20, 21, 30, 59, 60]);
        assert_eq!(selection.shown.len(), 4);
    }

    #[test]
    fn what_is_left_of_the_budget_extends_both_ends() {
        let owned = numbered(100);
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let signals = [signal(50, SignalKind::Error, Severity::Error)];
        // Room for 41 lines of 9 bytes: the error with two lines after it,
        // and 38 more from the ends.
        let selection = DefaultSelector::default().select(&SelectionInput {
            lines: &lines,
            signals: &signals,
            budget_bytes: 41 * 9,
            query: None,
        });
        let range = |first, last| LineRange { first, last };
        assert_eq!(
            selection.shown,
            vec![range(1, 19), range(50, 52), range(82, 100)]
        );
    }

    #[test]
    fn a_long_line_stops_one_end_and_leaves_no_hole() {
        let mut owned = numbered(60);
        owned[11] = "x".repeat(1000);
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let selection = DefaultSelector::default().select(&SelectionInput {
            lines: &lines,
            signals: &[],
            budget_bytes: 30 * 9,
            query: None,
        });
        let range = |first, last| LineRange { first, last };
        assert_eq!(selection.shown, vec![range(1, 11), range(42, 60)]);
    }

    #[test]
    fn representatives_come_before_any_context() {
        let mut owned = numbered(40);
        owned[1] = "w".repeat(50);
        owned[2] = "context after the warning that is long".to_owned();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let signals = [
            signal(2, SignalKind::Warning, Severity::Warning),
            signal(30, SignalKind::Panic, Severity::Fatal),
        ];
        let options = DefaultSelectorOptions {
            head_lines: 0,
            tail_lines: 0,
            fill_gap_lines: 0,
            fill_budget: false,
            ..DefaultSelectorOptions::default()
        };
        // 99 bytes: the warning (51) and its two context lines (39 + 9)
        // would use it all, starving the panic. Representatives come first
        // (2, 30), then context by severity: the panic's (31, 32), then what
        // still fits of the warning's (4, not the long line 3).
        let selection = DefaultSelector::new(options).select(&SelectionInput {
            lines: &lines,
            signals: &signals,
            budget_bytes: 99,
            query: None,
        });
        assert_eq!(shown_lines(&selection), vec![2, 4, 30, 31, 32]);
    }

    #[test]
    fn single_line_gaps_are_filled_when_affordable() {
        let owned = numbered(20);
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let options = DefaultSelectorOptions {
            head_lines: 3,
            tail_lines: 0,
            context_after: 0,
            fill_budget: false,
            ..DefaultSelectorOptions::default()
        };
        let selection = DefaultSelector::new(options).select(&SelectionInput {
            lines: &lines,
            signals: &[
                signal(5, SignalKind::Error, Severity::Error),
                signal(9, SignalKind::Error, Severity::Error),
            ],
            // Below the output's 180 bytes, enough for every pick.
            budget_bytes: 100,
            query: None,
        });
        // Line 4 (one-line gap) is filled; lines 6-8 stay hidden.
        assert_eq!(shown_lines(&selection), vec![1, 2, 3, 4, 5, 9]);
    }

    #[test]
    fn zero_budget_selects_nothing() {
        let owned = numbered(5);
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let selection = DefaultSelector::default().select(&SelectionInput {
            lines: &lines,
            signals: &[signal(1, SignalKind::Error, Severity::Error)],
            budget_bytes: 0,
            query: None,
        });
        assert_eq!(selection.shown, Vec::new());
    }
}
