//! Regex-driven signal classifiers and the chain that runs them.
//!
//! Every built-in classifier is a table of patterns, so built-ins and
//! `[[classifier]]` entries from configuration share one implementation.

use ctxgraph_core::config::ClassifierRule;
use ctxgraph_core::signal::{ClassifyContext, LineSignal, Severity, Signal, SignalKind};
use ctxgraph_core::traits::SignalClassifier;
use regex::{Regex, RegexSet};

/// One pattern and the signal it produces. The pattern is compiled, and
/// checked, by [`RegexClassifier::new`].
#[derive(Debug, Clone)]
pub struct PatternRule {
    pattern: String,
    kind: SignalKind,
    severity: Severity,
}

impl PatternRule {
    pub fn new(pattern: &str, kind: SignalKind, severity: Severity) -> Self {
        Self {
            pattern: pattern.to_owned(),
            kind,
            severity,
        }
    }
}

/// A classifier made of pattern rules. Every matching rule adds a signal.
/// The patterns form one `RegexSet`, so a line costs one scan however many
/// rules there are, and most lines, which match nothing, are rejected at
/// once.
#[derive(Debug, Clone)]
pub struct RegexClassifier {
    name: String,
    rules: Vec<PatternRule>,
    set: RegexSet,
    /// Tool names this classifier applies to; `*` matches any.
    tools: Vec<String>,
    command: Option<Regex>,
    fallback: bool,
}

impl RegexClassifier {
    pub fn new(name: impl Into<String>, rules: Vec<PatternRule>) -> Result<Self, regex::Error> {
        let set = RegexSet::new(rules.iter().map(|r| r.pattern.as_str()))?;
        Ok(Self {
            name: name.into(),
            rules,
            set,
            tools: vec!["*".to_owned()],
            command: None,
            fallback: false,
        })
    }

    #[must_use]
    pub fn with_tools(mut self, tools: Vec<String>) -> Self {
        self.tools = tools;
        self
    }

    #[must_use]
    pub fn with_command(mut self, command: Regex) -> Self {
        self.command = Some(command);
        self
    }

    #[must_use]
    pub fn as_fallback(mut self) -> Self {
        self.fallback = true;
        self
    }

    /// Builds a classifier from a `[[classifier]]` configuration entry.
    pub fn from_rule(rule: &ClassifierRule) -> Result<Self, regex::Error> {
        let pattern = PatternRule::new(
            &rule.pattern,
            SignalKind::from_name(&rule.kind),
            rule.severity,
        );
        let mut classifier =
            Self::new(rule.name.clone(), vec![pattern])?.with_tools(rule.tools.clone());
        if let Some(command) = &rule.command {
            classifier = classifier.with_command(Regex::new(command)?);
        }
        if rule.fallback {
            classifier = classifier.as_fallback();
        }
        Ok(classifier)
    }

    fn applies_to(&self, context: &ClassifyContext<'_>) -> bool {
        let tool_ok = self
            .tools
            .iter()
            .any(|tool| tool == "*" || tool == context.tool_name);
        let command_ok = match &self.command {
            None => true,
            Some(pattern) => context.command.is_some_and(|c| pattern.is_match(c)),
        };
        tool_ok && command_ok
    }

    fn signals_of(&self, line: &str, signals: &mut Vec<Signal>) {
        // `matches` allocates on every call, and most lines match nothing.
        if !self.set.is_match(line) {
            return;
        }
        for index in &self.set.matches(line) {
            let rule = &self.rules[index];
            signals.push(Signal {
                kind: rule.kind.clone(),
                severity: rule.severity,
            });
        }
    }
}

impl SignalClassifier for RegexClassifier {
    fn name(&self) -> &str {
        &self.name
    }

    fn classify(&self, context: &ClassifyContext<'_>, line: &str, signals: &mut Vec<Signal>) {
        if self.applies_to(context) {
            self.signals_of(line, signals);
        }
    }

    fn classify_all(&self, context: &ClassifyContext<'_>, lines: &[&str]) -> Vec<LineSignal> {
        let mut found = Vec::new();
        if !self.applies_to(context) {
            return found;
        }
        let mut signals = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            self.signals_of(line, &mut signals);
            found.extend(signals.drain(..).map(|signal| LineSignal {
                line: index as u64 + 1,
                signal,
            }));
        }
        found
    }

    fn is_fallback(&self) -> bool {
        self.fallback
    }
}

/// Runs classifiers in order over every line of an output.
pub struct ClassifierChain {
    classifiers: Vec<Box<dyn SignalClassifier>>,
    parallelism: Parallelism,
}

/// When and how widely classification runs on several threads. Lines are
/// independent, so large outputs are split into contiguous parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parallelism {
    /// Outputs with fewer lines run on the calling thread; starting threads
    /// costs more than it saves on small outputs.
    pub min_lines: usize,
    /// Upper limit on threads; 0 means one per available CPU.
    pub max_threads: usize,
}

impl Default for Parallelism {
    fn default() -> Self {
        Self {
            min_lines: 4096,
            max_threads: 0,
        }
    }
}

impl std::fmt::Debug for ClassifierChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.classifiers.iter().map(|c| c.name()))
            .finish()
    }
}

impl ClassifierChain {
    pub fn new(classifiers: Vec<Box<dyn SignalClassifier>>) -> Self {
        Self {
            classifiers,
            parallelism: Parallelism::default(),
        }
    }

    #[must_use]
    pub fn with_parallelism(mut self, parallelism: Parallelism) -> Self {
        self.parallelism = parallelism;
        self
    }

    fn threads_for(&self, lines: usize) -> usize {
        if lines < self.parallelism.min_lines {
            return 1;
        }
        let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        let limit = match self.parallelism.max_threads {
            0 => cpus,
            n => n.min(cpus),
        };
        limit.max(1)
    }

    /// Signals for each line, numbered from 1. A line gets at most one signal
    /// per kind, with the highest severity reported for it. Fallback
    /// classifiers run only when no other classifier recognized any line:
    /// their loose patterns would otherwise flag prose such as "for more
    /// information about this error" in output a specific classifier knows.
    pub fn classify(&self, context: &ClassifyContext<'_>, lines: &[&str]) -> Vec<LineSignal> {
        let specific = self.run(context, lines, false);
        if specific.is_empty() {
            self.run(context, lines, true)
        } else {
            specific
        }
    }

    fn run(
        &self,
        context: &ClassifyContext<'_>,
        lines: &[&str],
        fallback: bool,
    ) -> Vec<LineSignal> {
        let active: Vec<&dyn SignalClassifier> = self
            .classifiers
            .iter()
            .filter(|c| c.is_fallback() == fallback)
            .map(AsRef::as_ref)
            .collect();
        let threads = self.threads_for(lines.len()).min(active.len());
        if threads <= 1 {
            return classify_lines(&active, context, lines);
        }
        // Classifiers, not line ranges, are spread over threads: each
        // classifier's automaton then warms its caches once instead of once
        // per thread.
        let per_thread = active.len().div_ceil(threads);
        let mut merged: Vec<LineSignal> = std::thread::scope(|scope| {
            let groups: Vec<_> = active
                .chunks(per_thread)
                .map(|group| scope.spawn(move || classify_lines(group, context, lines)))
                .collect();
            groups
                .into_iter()
                .flat_map(|group| {
                    group
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        });
        sort_and_dedup(&mut merged);
        merged
    }
}

/// Runs `classifiers` over every line, numbered from 1.
fn classify_lines(
    classifiers: &[&dyn SignalClassifier],
    context: &ClassifyContext<'_>,
    lines: &[&str],
) -> Vec<LineSignal> {
    let mut out = Vec::new();
    for classifier in classifiers {
        out.extend(classifier.classify_all(context, lines));
    }
    sort_and_dedup(&mut out);
    out
}

/// Orders by line, then kind, keeping one signal per line and kind: the most
/// severe.
fn sort_and_dedup(signals: &mut Vec<LineSignal>) {
    signals.sort_by(|a, b| {
        a.line
            .cmp(&b.line)
            .then(a.signal.kind.cmp(&b.signal.kind))
            .then(b.signal.severity.cmp(&a.signal.severity))
    });
    signals
        .dedup_by(|later, kept| later.line == kept.line && later.signal.kind == kept.signal.kind);
}

/// Names of the built-in classifiers, in their default order.
pub const BUILTIN_NAMES: &[&str] = &[
    "cargo", "gcc", "cmake", "pytest", "python", "tsc", "eslint", "jest", "node", "generic",
];

const BUILTINS_VALID: &str = "built-in patterns compile; every_builtin_name_resolves checks them";

/// The built-in classifier registered under `name`.
///
/// # Panics
///
/// Only if a built-in pattern is invalid, which a unit test rules out.
pub fn builtin(name: &str) -> Option<RegexClassifier> {
    use Severity::{Error, Fatal, Info, Warning};
    use SignalKind as K;

    let table: &[(&str, SignalKind, Severity)] = match name {
        "cargo" => &[
            (r"^error(\[E\d+\])?: ", K::Error, Error),
            (r"^warning: ", K::Warning, Warning),
            (r"^test \S.* \.\.\. FAILED$", K::Failure, Error),
            (r"^thread '[^']*'( \(\d+\))? panicked at ", K::Panic, Fatal),
            (r"^test result: FAILED\.", K::TestSummary, Error),
            (r"^test result: ok\.", K::TestSummary, Info),
        ],
        "gcc" => &[
            (r"^\S.*:\d+:\d+: (fatal )?error: ", K::Error, Error),
            (r"^\S.*:\d+:\d+: warning: ", K::Warning, Warning),
            (r"undefined reference to ", K::Error, Error),
            (
                r"^(collect2|ld|ld\.lld|clang|gcc|cc1\w*): (fatal )?error: ",
                K::Error,
                Error,
            ),
            (
                r"^\d+ (warnings?|errors?)( and \d+ (warnings?|errors?))? generated\.$",
                K::Summary,
                Warning,
            ),
        ],
        "cmake" => &[
            (r"^CMake Error", K::Error, Error),
            (r"^CMake Warning", K::Warning, Warning),
            (r"^g?make(\[\d+\])?: \*\*\* ", K::Failure, Error),
            (r"^ninja: build stopped", K::Failure, Error),
        ],
        "pytest" => &[
            (r"^FAILED \S", K::Failure, Error),
            (r"^ERROR \S", K::Error, Error),
            (r"^E +\S", K::Error, Error),
            (
                r"^(=+ )?\d+ (failed|passed|error|errors)\b.* in [\d.]+s( \([^)]*\))?( =+)?$",
                K::TestSummary,
                Info,
            ),
        ],
        "python" => &[
            (r"^Traceback \(most recent call last\):", K::Error, Error),
            (
                r"^[A-Za-z_][\w.]*(Error|Exception|Interrupt|Exit)(: .*)?$",
                K::Error,
                Error,
            ),
            (r"^[A-Za-z_][\w.]*Warning: ", K::Warning, Warning),
        ],
        "tsc" => &[
            (r"^\S.*\(\d+,\d+\): error TS\d+: ", K::Error, Error),
            (r"^\S.*:\d+:\d+ - error TS\d+: ", K::Error, Error),
            (r"^Found \d+ errors?\b", K::Summary, Error),
        ],
        "eslint" => &[
            (r"^\s+\d+:\d+\s+error\s", K::Error, Error),
            (r"^\s+\d+:\d+\s+warning\s", K::Warning, Warning),
            (r"^✖ \d+ problems?\b", K::Summary, Error),
        ],
        "jest" => &[
            (r"^\s*●\s.*›", K::Failure, Error),
            (r"^\s*FAIL\s+\S", K::Failure, Error),
            (r"^\s*(×|✕)\s", K::Failure, Error),
            (
                r"^\s*(Tests|Test Suites|Test Files):?\s+\d+.*\bfailed\b",
                K::TestSummary,
                Error,
            ),
            (
                r"^\s*(Tests|Test Suites|Test Files):?\s+\d+ passed",
                K::TestSummary,
                Info,
            ),
            (r"^AssertionError\b", K::Error, Error),
        ],
        "node" => &[
            (r"^(Uncaught )?([A-Z]\w*)?Error(: .*)?$", K::Error, Error),
            (r"^node:internal/.*:\d+$", K::Error, Error),
        ],
        "generic" => {
            return Some(
                RegexClassifier::new(
                    "generic",
                    rules(&[
                        (r"(?i)\b(error|fatal)\b", K::Error, Error),
                        (r"(?i)\bwarn(ing)?\b", K::Warning, Warning),
                        (r"\b(FAIL|FAILED|FAILURE)\b", K::Failure, Error),
                        (r"(?i)\bpanic(ked)?\b", K::Panic, Fatal),
                    ]),
                )
                .expect(BUILTINS_VALID)
                .as_fallback(),
            );
        }
        _ => return None,
    };
    Some(RegexClassifier::new(name, rules(table)).expect(BUILTINS_VALID))
}

fn rules(table: &[(&str, SignalKind, Severity)]) -> Vec<PatternRule> {
    table
        .iter()
        .map(|(pattern, kind, severity)| PatternRule::new(pattern, kind.clone(), *severity))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASH: ClassifyContext<'static> = ClassifyContext {
        tool_name: "Bash",
        command: Some("make"),
    };

    fn chain(names: &[&str]) -> ClassifierChain {
        ClassifierChain::new(
            names
                .iter()
                .map(|n| Box::new(builtin(n).unwrap()) as Box<dyn SignalClassifier>)
                .collect(),
        )
    }

    #[test]
    fn parallel_classification_matches_sequential() {
        // Neighbouring lines belong to different classifiers, so results from
        // different threads interleave and must be merged in line order.
        let lines: Vec<String> = (0..10_000)
            .map(|i| match i % 5 {
                0 => format!("error[E0{i}]: broken"),
                1 => format!("src/a.c:{i}:1: error: bad"),
                2 => "Traceback (most recent call last):".to_owned(),
                3 => format!("FAIL src/t{i}.test.js"),
                _ => format!("   Compiling crate{i}"),
            })
            .collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        // Several specific classifiers, so the parallel path really runs.
        let sequential = chain(&["cargo", "gcc", "python", "node", "jest", "generic"])
            .with_parallelism(Parallelism {
                min_lines: usize::MAX,
                max_threads: 1,
            });
        let parallel = chain(&["cargo", "gcc", "python", "node", "jest", "generic"])
            .with_parallelism(Parallelism {
                min_lines: 100,
                max_threads: 4,
            });
        assert!(
            parallel.threads_for(lines.len()) > 1
                || std::thread::available_parallelism().map_or(1, std::num::NonZero::get) == 1
        );
        let expected = sequential.classify(&BASH, &lines);
        let signal_lines = (0..10_000).filter(|i| i % 5 != 4).count();
        assert_eq!(expected.len(), signal_lines);
        assert_eq!(parallel.classify(&BASH, &lines), expected);
    }

    #[test]
    fn small_outputs_stay_on_one_thread() {
        let chain = chain(&["cargo"]);
        assert_eq!(chain.threads_for(10), 1);
        assert_eq!(chain.threads_for(0), 1);
    }

    #[test]
    fn every_builtin_name_resolves() {
        for name in BUILTIN_NAMES {
            assert!(builtin(name).is_some(), "{name}");
        }
        assert!(builtin("nope").is_none());
    }

    #[test]
    fn a_classifier_for_other_tools_and_commands_finds_nothing() {
        let rule = || PatternRule::new("boom", SignalKind::Error, Severity::Error);
        let lines = ["fine", "boom"];
        let found = |classifier: RegexClassifier, tool_name, command| {
            let context = ClassifyContext { tool_name, command };
            classifier.classify_all(&context, &lines).len()
        };
        let bash = || {
            RegexClassifier::new("t", vec![rule()])
                .unwrap()
                .with_tools(vec!["Bash".to_owned()])
                .with_command(Regex::new("^make").unwrap())
        };
        assert_eq!(found(bash(), "Bash", Some("make all")), 1);
        assert_eq!(found(bash(), "Bash", Some("ls")), 0);
        assert_eq!(found(bash(), "Bash", None), 0);
        assert_eq!(found(bash(), "Read", Some("make all")), 0);
    }

    #[test]
    fn fallback_is_skipped_when_a_specific_classifier_recognized_the_output() {
        let chain = chain(&["cargo", "generic"]);
        let signals = chain.classify(&BASH, &["warning: unused", "about this error", "fine"]);
        let got: Vec<_> = signals
            .iter()
            .map(|s| (s.line, s.signal.kind.clone()))
            .collect();
        assert_eq!(got, vec![(1, SignalKind::Warning)]);
    }

    #[test]
    fn fallback_classifies_output_no_specific_classifier_knows() {
        let chain = chain(&["cargo", "generic"]);
        let signals = chain.classify(&BASH, &["starting", "Error while syncing", "done"]);
        let got: Vec<_> = signals
            .iter()
            .map(|s| (s.line, s.signal.kind.clone()))
            .collect();
        assert_eq!(got, vec![(2, SignalKind::Error)]);
    }

    #[test]
    fn one_signal_per_kind_per_line_with_highest_severity() {
        let low = RegexClassifier::new(
            "low",
            vec![PatternRule::new("x", SignalKind::Error, Severity::Warning)],
        )
        .unwrap();
        let high = RegexClassifier::new(
            "high",
            vec![PatternRule::new("x", SignalKind::Error, Severity::Fatal)],
        )
        .unwrap();
        let chain = ClassifierChain::new(vec![Box::new(low), Box::new(high)]);
        let signals = chain.classify(&BASH, &["x"]);
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].signal.severity, Severity::Fatal);
    }

    #[test]
    fn configured_rule_respects_tool_and_command_filters() {
        let rule = ClassifierRule {
            name: "my-lint".into(),
            pattern: r"^LINT\[".into(),
            tools: vec!["Bash".into()],
            command: Some("^my-lint".into()),
            kind: "lint-finding".into(),
            severity: Severity::Warning,
            fallback: false,
        };
        let classifier = RegexClassifier::from_rule(&rule).unwrap();
        let chain = ClassifierChain::new(vec![Box::new(classifier)]);
        let line = ["LINT[W1] style"];

        let matching = ClassifyContext {
            tool_name: "Bash",
            command: Some("my-lint src"),
        };
        let signals = chain.classify(&matching, &line);
        assert_eq!(
            signals[0].signal.kind,
            SignalKind::Custom("lint-finding".into())
        );

        let other_command = ClassifyContext {
            tool_name: "Bash",
            command: Some("cargo build"),
        };
        assert_eq!(chain.classify(&other_command, &line), Vec::new());
        let other_tool = ClassifyContext {
            tool_name: "Read",
            command: None,
        };
        assert_eq!(chain.classify(&other_tool, &line), Vec::new());
    }

    #[test]
    fn invalid_configured_pattern_is_an_error() {
        let rule = ClassifierRule {
            name: "bad".into(),
            pattern: "(".into(),
            tools: vec!["*".into()],
            command: None,
            kind: "error".into(),
            severity: Severity::Error,
            fallback: false,
        };
        assert!(RegexClassifier::from_rule(&rule).is_err());
    }
}
