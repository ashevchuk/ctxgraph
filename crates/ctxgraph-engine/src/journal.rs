//! The journal an agent gets back after its conversation was compacted
//! (design 5.12): what it edited, what still fails, what it ran, stored and
//! read.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ctxgraph_core::config::JournalConfig;
use ctxgraph_core::journal::{CallOutcome, CallWork, JournalInput, SessionLog};
use ctxgraph_core::output::{RetrievalHint, StoredOutput};
use ctxgraph_core::traits::Journal;
use ctxgraph_graph::index::relative_path;
use serde::Deserialize;

const HEADER: &str = "[ctxgraph] What was done in this session so far, from its transcript. \
                      Newest first in each part.\n";
const DEFAULT_MAX_LINE_CHARS: usize = 160;

/// Settings read from `[components.journal.default]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultJournalOptions {
    /// Longer entries are cut.
    pub max_line_chars: usize,
}

impl Default for DefaultJournalOptions {
    fn default() -> Self {
        Self {
            max_line_chars: DEFAULT_MAX_LINE_CHARS,
        }
    }
}

/// The built-in journal, registered as `default`.
#[derive(Debug, Clone, Default)]
pub struct DefaultJournal {
    options: DefaultJournalOptions,
}

impl DefaultJournal {
    pub const NAME: &'static str = "default";

    pub fn new(options: DefaultJournalOptions) -> Self {
        Self { options }
    }
}

/// `journal.retrieval` for one session.
pub fn journal_retrieval(config: &JournalConfig, session_id: &str) -> Vec<RetrievalHint> {
    config
        .retrieval
        .iter()
        .map(|template| RetrievalHint {
            label: template.label.clone(),
            call: template.call.replace("{session}", session_id),
        })
        .collect()
}

/// One part of the journal, its entries newest first.
struct Part {
    heading: &'static str,
    /// Share of the budget relative to the other parts; what a part does
    /// not use goes to the later ones.
    weight: usize,
    entries: Vec<String>,
}

impl Part {
    fn heading_line(&self, shown: usize) -> String {
        let total = self.entries.len();
        if shown == total {
            format!("\n{} ({total}):\n", self.heading)
        } else {
            format!(
                "\n{} ({total}, {} not shown):\n",
                self.heading,
                total - shown
            )
        }
    }
}

impl Journal for DefaultJournal {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn write(&self, input: &JournalInput<'_>, budget_bytes: usize) -> String {
        let parts: Vec<Part> = self
            .parts(input)
            .into_iter()
            .filter(|part| !part.entries.is_empty())
            .collect();
        if parts.is_empty() {
            return String::new();
        }
        let footer = footer(input.retrieval);
        let headings: usize = parts.iter().map(|part| part.heading_line(0).len()).sum();
        let Some(mut left) = budget_bytes.checked_sub(HEADER.len() + headings + footer.len())
        else {
            // Without room for the counts, a pointer to the whole journal is
            // all that can be said truthfully.
            let footer = footer.trim_start();
            return if footer.len() <= budget_bytes {
                footer.to_owned()
            } else {
                String::new()
            };
        };

        let mut text = HEADER.to_owned();
        let mut weights: usize = parts.iter().map(|part| part.weight).sum();
        for part in &parts {
            let share = left / weights * part.weight + left % weights * part.weight / weights;
            weights -= part.weight;
            let mut used = 0;
            let shown = part
                .entries
                .iter()
                .take_while(|entry| {
                    used += entry.len();
                    used <= share
                })
                .count();
            text.push_str(&part.heading_line(shown));
            for entry in &part.entries[..shown] {
                text.push_str(entry);
                left -= entry.len();
            }
        }
        text.push_str(&footer);
        text
    }
}

fn footer(retrieval: &[RetrievalHint]) -> String {
    if retrieval.is_empty() {
        return String::new();
    }
    let calls: Vec<String> = retrieval
        .iter()
        .map(|hint| format!("{}: {}", hint.label, hint.call))
        .collect();
    format!("\n{}\n", calls.join("; "))
}

/// Keys with the position of the call that last used them.
#[derive(Default)]
struct Recent<K>(HashMap<K, usize>);

impl<K: Eq + std::hash::Hash + Ord> Recent<K> {
    fn touch(&mut self, key: K, at: usize) {
        self.0.insert(key, at);
    }

    fn newest_first(self) -> Vec<K> {
        let mut keys: Vec<(K, usize)> = self.0.into_iter().collect();
        keys.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        keys.into_iter().map(|(key, _)| key).collect()
    }
}

#[derive(Clone, Copy)]
struct LastRun<'a> {
    description: Option<&'a str>,
    outcome: CallOutcome,
}

/// The log by subject instead of by time.
#[derive(Default)]
struct Digest<'a> {
    edits: HashMap<PathBuf, usize>,
    edited: Recent<PathBuf>,
    named: Recent<PathBuf>,
    read: Recent<PathBuf>,
    last_runs: HashMap<&'a str, LastRun<'a>>,
    commands: Recent<&'a str>,
}

impl<'a> Digest<'a> {
    fn new(log: &'a SessionLog, root: &Path) -> Self {
        let mut digest = Self::default();
        let mut files = ProjectFiles::new(root);
        for (at, call) in log.calls.iter().enumerate() {
            let succeeded = call.outcome == CallOutcome::Succeeded;
            match &call.work {
                CallWork::Edited(path) if succeeded => {
                    if let Some(path) = relative_path(root, path) {
                        *digest.edits.entry(path.clone()).or_default() += 1;
                        digest.edited.touch(path, at);
                    }
                }
                CallWork::Read(path) if succeeded => {
                    if let Some(path) = relative_path(root, path) {
                        digest.read.touch(path, at);
                    }
                }
                CallWork::Ran {
                    command,
                    description,
                } if !command.trim().is_empty() => {
                    let command = command.trim();
                    digest.last_runs.insert(
                        command,
                        LastRun {
                            description: description.as_deref(),
                            outcome: call.outcome,
                        },
                    );
                    digest.commands.touch(command, at);
                    for path in files.named_in(command) {
                        digest.named.touch(path, at);
                    }
                }
                _ => {}
            }
        }
        digest
    }
}

/// Recognizes existing project files in shell commands.
struct ProjectFiles<'a> {
    root: &'a Path,
    known: HashMap<String, Option<PathBuf>>,
}

impl<'a> ProjectFiles<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            known: HashMap::new(),
        }
    }

    fn named_in(&mut self, command: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for word in command.split(|c| !is_path_char(c)) {
            let word = word.trim_end_matches(['.', ':']);
            if !word.contains(['.', '/', std::path::MAIN_SEPARATOR]) {
                continue;
            }
            if !self.known.contains_key(word) {
                let file = existing_file(self.root, Path::new(word));
                self.known.insert(word.to_owned(), file);
            }
            found.extend(self.known[word].clone());
        }
        found
    }
}

fn is_path_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '/' | '.' | '_' | '-' | '+' | '@')
        || (cfg!(windows) && matches!(c, '\\' | ':'))
}

/// Only paths inside the project are looked at on disk.
fn existing_file(root: &Path, named: &Path) -> Option<PathBuf> {
    let inside = if named.is_absolute() {
        named.strip_prefix(root).ok()?
    } else {
        named
    };
    relative_path(root, inside).filter(|path| root.join(path).is_file())
}

impl DefaultJournal {
    fn parts(&self, input: &JournalInput<'_>) -> Vec<Part> {
        let digest = Digest::new(input.log, input.project_root);
        let edits = digest.edits;
        let edited = digest.edited.newest_first();
        let mut listed: HashSet<PathBuf> = edited.iter().cloned().collect();
        let mut unlisted = |files: Recent<PathBuf>| -> Vec<String> {
            files
                .newest_first()
                .into_iter()
                .filter(|path| listed.insert(path.clone()))
                .map(|path| self.entry(&path.to_string_lossy()))
                .collect()
        };
        let named = unlisted(digest.named);
        let read = unlisted(digest.read);
        let (failed, other): (Vec<&str>, Vec<&str>) = digest
            .commands
            .newest_first()
            .into_iter()
            .partition(|command| digest.last_runs[command].outcome == CallOutcome::Failed);
        vec![
            Part {
                heading: "Files edited",
                weight: 30,
                entries: edited
                    .iter()
                    .map(|path| {
                        self.entry(&format!("{} ({}x)", path.to_string_lossy(), edits[path]))
                    })
                    .collect(),
            },
            Part {
                heading: "Other files named in commands, which may have changed them",
                weight: 15,
                entries: named,
            },
            Part {
                heading: "Commands that failed and were not repeated successfully",
                weight: 15,
                entries: failed
                    .into_iter()
                    .map(|command| self.entry(&described(command, digest.last_runs[command])))
                    .collect(),
            },
            Part {
                heading: "Other commands",
                weight: 20,
                entries: other
                    .into_iter()
                    .map(|command| {
                        let run = digest.last_runs[command];
                        self.entry(&format!(
                            "{}: {}",
                            outcome_name(run.outcome),
                            described(command, run)
                        ))
                    })
                    .collect(),
            },
            Part {
                heading: "Stored outputs (id, tool, size, call)",
                weight: 10,
                entries: input
                    .outputs
                    .iter()
                    .map(|output| self.entry(&stored_output(output)))
                    .collect(),
            },
            Part {
                heading: "Other files read",
                weight: 10,
                entries: read,
            },
        ]
    }

    fn entry(&self, text: &str) -> String {
        match text.char_indices().nth(self.options.max_line_chars) {
            Some((cut, _)) => format!("- {}…\n", &text[..cut]),
            None => format!("- {text}\n"),
        }
    }
}

fn outcome_name(outcome: CallOutcome) -> &'static str {
    match outcome {
        CallOutcome::Succeeded => "ok",
        CallOutcome::Failed => "failed",
        CallOutcome::Background => "in background",
        CallOutcome::Unfinished => "no result",
    }
}

/// What a command was for, then the command: many start with the same
/// uninformative line (`python3 - <<EOF`).
fn described(command: &str, run: LastRun<'_>) -> String {
    match run.description.map(str::trim) {
        Some(description) if !description.is_empty() => {
            format!("{}: {}", one_line(description), one_line(command))
        }
        _ => one_line(command),
    }
}

/// The first line of a text, saying how many follow.
fn one_line(text: &str) -> String {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default().trim_end();
    match lines.count() {
        0 => first.to_owned(),
        more => format!("[+{more} lines] {first}"),
    }
}

fn stored_output(output: &StoredOutput) -> String {
    let input: serde_json::Value =
        serde_json::from_str(&output.meta.tool_input).unwrap_or_default();
    let call = ["command", "file_path", "pattern"]
        .iter()
        .find_map(|field| input.get(*field)?.as_str())
        .map_or_else(String::new, one_line);
    format!(
        "{}: {}, {} lines: {call}",
        output.id.0, output.meta.tool_name, output.total_lines
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ctxgraph_core::journal::SessionCall;
    use proptest::prelude::*;

    fn call(work: CallWork, outcome: CallOutcome) -> SessionCall {
        SessionCall {
            tool: "T".to_owned(),
            work,
            outcome,
        }
    }

    fn ran(command: &str, outcome: CallOutcome) -> SessionCall {
        described_run(command, None, outcome)
    }

    fn described_run(
        command: &str,
        description: Option<&str>,
        outcome: CallOutcome,
    ) -> SessionCall {
        let work = CallWork::Ran {
            command: command.to_owned(),
            description: description.map(str::to_owned),
        };
        call(work, outcome)
    }

    fn write(calls: Vec<SessionCall>, root: &Path, budget: usize) -> String {
        DefaultJournal::default().write(
            &JournalInput {
                log: &SessionLog { calls },
                outputs: &[],
                project_root: root,
                retrieval: &[RetrievalHint {
                    label: "Whole journal".to_owned(),
                    call: "ctxgraph journal s-1".to_owned(),
                }],
            },
            budget,
        )
    }

    #[test]
    fn work_is_reported_by_subject_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        for file in ["src/a.rs", "src/b.rs", "src/c.rs", "notes.md"] {
            std::fs::write(root.join(file), "").unwrap();
        }
        let ok = CallOutcome::Succeeded;
        let failed = CallOutcome::Failed;
        let text = write(
            vec![
                call(CallWork::Read(root.join("src/a.rs")), ok),
                call(CallWork::Read(root.join("src/c.rs")), ok),
                call(CallWork::Edited(root.join("src/a.rs")), ok),
                call(CallWork::Edited(root.join("src/b.rs")), failed),
                call(CallWork::Edited(root.join("src/b.rs")), ok),
                call(CallWork::Edited(root.join("src/a.rs")), ok),
                call(CallWork::Edited(root.join("../outside.rs")), ok),
                ran("cargo test", failed),
                ran("cargo clippy", failed),
                ran("sed -i s/a/b/ ./notes.md missing.md src/a.rs", ok),
                ran("cargo test", ok),
                described_run(
                    "python3 <<EOF\nprint(1)\nEOF",
                    Some("Print one"),
                    CallOutcome::Background,
                ),
            ],
            &root,
            6000,
        );
        assert_eq!(
            text,
            "[ctxgraph] What was done in this session so far, from its transcript. \
Newest first in each part.

Files edited (2):
- src/a.rs (2x)
- src/b.rs (1x)

Other files named in commands, which may have changed them (1):
- notes.md

Commands that failed and were not repeated successfully (1):
- cargo clippy

Other commands (3):
- in background: Print one: [+2 lines] python3 <<EOF
- ok: cargo test
- ok: sed -i s/a/b/ ./notes.md missing.md src/a.rs

Other files read (1):
- src/c.rs

Whole journal: ctxgraph journal s-1
"
        );
    }

    #[test]
    fn nothing_done_is_nothing_said() {
        assert_eq!(write(Vec::new(), Path::new("/work"), 6000), "");
    }

    fn any_call() -> impl Strategy<Value = SessionCall> {
        let work = prop_oneof![
            "[a-zé]{1,40}".prop_map(|name| CallWork::Edited(PathBuf::from(name))),
            "[a-zé]{1,40}".prop_map(|name| CallWork::Read(PathBuf::from(name))),
            ("[a-zé \n]{1,300}", prop::option::of("[a-zé \n]{0,80}")).prop_map(
                |(command, description)| CallWork::Ran {
                    command,
                    description
                }
            ),
        ];
        let outcome = prop_oneof![
            Just(CallOutcome::Succeeded),
            Just(CallOutcome::Failed),
            Just(CallOutcome::Background),
            Just(CallOutcome::Unfinished),
        ];
        (work, outcome).prop_map(|(work, outcome)| call(work, outcome))
    }

    /// Each heading's total and number of omitted entries, and the entries
    /// listed below it.
    fn headings(text: &str) -> Vec<(String, usize, usize, usize)> {
        let mut out: Vec<(String, usize, usize, usize)> = Vec::new();
        for line in text.lines() {
            if line.starts_with("- ") {
                out.last_mut().unwrap().3 += 1;
            } else if let Some(counts) = line.strip_suffix("):") {
                let (name, counts) = counts.rsplit_once(" (").unwrap();
                let mut numbers = counts
                    .split(", ")
                    .map(|n| n.split(' ').next().unwrap().parse().unwrap());
                out.push((
                    name.to_owned(),
                    numbers.next().unwrap(),
                    numbers.next().unwrap_or(0),
                    0,
                ));
            }
        }
        out
    }

    proptest! {
        #[test]
        fn the_text_fits_the_budget_and_counts_what_it_omits(
            calls in prop::collection::vec(any_call(), 0..60),
            budget in 0usize..4000,
        ) {
            let root = Path::new("/nonexistent-project");
            let text = write(calls.clone(), root, budget);
            prop_assert!(text.len() <= budget);
            let whole = headings(&write(calls, root, usize::MAX));
            for (_, total, omitted, shown) in &whole {
                prop_assert_eq!(*omitted, 0);
                prop_assert_eq!(total, shown);
            }
            if text.starts_with("[ctxgraph]") {
                let cut = headings(&text);
                prop_assert_eq!(cut.len(), whole.len());
                for (cut, whole) in cut.iter().zip(&whole) {
                    prop_assert_eq!(&cut.0, &whole.0);
                    prop_assert_eq!(cut.1, whole.1);
                    prop_assert_eq!(cut.2 + cut.3, cut.1);
                }
            }
        }
    }
}
