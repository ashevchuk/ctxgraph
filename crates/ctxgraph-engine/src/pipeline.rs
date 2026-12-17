//! The hook pipeline: decode, decide, trim and store, encode.

use std::cell::OnceCell;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ctxgraph_core::config::Config;
use ctxgraph_core::event::{Action, Budget, Decision, HookEvent, HookKind, OutlineFallback};
use ctxgraph_core::journal::JournalInput;
use ctxgraph_core::output::{GraphLink, NewSource, RetrievalHint, SourceId, SourceMeta};
use ctxgraph_core::signal::{ClassifyContext, LineSignal};
use ctxgraph_core::traits::{
    Chunker, Host, Journal, ManifestRenderer, OutputStore, Policy, Selector, SignalClassifier,
};
use ctxgraph_core::{Error, Result};
use ctxgraph_graph::query::OutlineEntry;
use ctxgraph_output::classify::{ClassifierChain, Parallelism, RegexClassifier};
use ctxgraph_output::trim::{TrimInput, trim};
use regex::Regex;

use crate::glob::Glob;
use crate::journal::journal_retrieval;
use crate::registry::Registries;

/// Facts about the hook invocation that are not in the payload.
#[derive(Debug, Clone, Default)]
pub struct HookContext {
    /// Project root announced by the host (Claude Code sets
    /// `CLAUDE_PROJECT_DIR`); the payload's `cwd` is used when absent.
    pub project_dir: Option<PathBuf>,
}

/// What a hook call needs, judged without side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Triage {
    /// Nothing would happen; this is what to print, if anything.
    PassThrough(Option<String>),
    /// The call trims, denies, outlines, updates the graph or starts a
    /// session.
    Work,
}

/// Opens the output store; called on the first trim only.
pub type StoreFactory = Box<dyn Fn() -> Result<Box<dyn OutputStore>> + Send + Sync>;

/// A classifier named in `output.classifiers`.
#[derive(Debug, Clone)]
enum ClassifierSlot {
    /// From `[[classifier]]`; compiled at assembly so mistakes show early.
    Configured(RegexClassifier),
    /// From the registry; built on first use.
    Registered(String),
}

/// Commands and tools whose output is never trimmed (anti-goal A7).
#[derive(Debug)]
struct Exemptions {
    commands: Vec<Regex>,
    tools: Vec<Glob>,
}

/// An assembled pipeline for one host. Most hook calls pass small outputs
/// through, so the parts only a trim needs (the store and the registered
/// classifiers, whose patterns take milliseconds to compile) are built on
/// the first trim. [`Engine::prepare`] builds them up front.
pub struct Engine {
    config: Config,
    registries: Registries,
    host: Box<dyn Host>,
    chunker: Box<dyn Chunker>,
    selector: Box<dyn Selector>,
    renderer: Box<dyn ManifestRenderer>,
    policies: Vec<Box<dyn Policy>>,
    journal: Option<Box<dyn Journal>>,
    exemptions: OnceCell<Exemptions>,
    classifier_slots: Vec<ClassifierSlot>,
    classifiers: OnceCell<ClassifierChain>,
    store_factory: StoreFactory,
    store: OnceCell<Box<dyn OutputStore>>,
    session_start: Option<Box<dyn SessionStartAction>>,
    graph_update: Option<Box<dyn GraphUpdate>>,
    graph_lookup: Option<Box<dyn GraphLookup>>,
}

/// Code-graph lookups used while answering a hook.
pub trait GraphLookup: Send + Sync {
    /// The outline of `path` (absolute), or `None` when the graph holds no
    /// definitions for it.
    fn outline(&self, path: &Path) -> Result<Option<Vec<OutlineEntry>>>;

    /// Graph nodes mentioned in `lines`.
    fn links(&self, lines: &[&str]) -> Result<Vec<GraphLink>>;
}

/// Brings the graph up to date after a tool changed a file.
pub trait GraphUpdate: Send + Sync {
    fn file_changed(&self, path: &Path) -> Result<()>;
}

/// Whether `action` does anything at hook point `kind`: deny and redirect
/// only before a tool runs, trim and outline only after.
fn acts_at(action: &Action, kind: HookKind) -> bool {
    match action {
        Action::Pass => false,
        Action::DenyRedirect { .. } => kind == HookKind::PreToolUse,
        Action::Trim { .. } | Action::Outline { .. } => kind == HookKind::PostToolUse,
    }
}

/// Tool input fields that name the file a tool changed.
const CHANGED_FILE_FIELDS: &[&str] = &["file_path", "notebook_path"];

/// Runs when an agent session starts and `graph.index_on_session_start` is
/// set; the CLI uses it to start a background index. It must return
/// quickly.
pub trait SessionStartAction: Send + Sync {
    fn run(&self, event: &HookEvent) -> Result<()>;
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let classifiers: Vec<&str> = self
            .classifier_slots
            .iter()
            .map(|slot| match slot {
                ClassifierSlot::Configured(c) => c.name(),
                ClassifierSlot::Registered(name) => name,
            })
            .collect();
        f.debug_struct("Engine")
            .field("host", &self.host.name())
            .field("classifiers", &classifiers)
            .field("selector", &self.selector.name())
            .field("renderer", &self.renderer.name())
            .field(
                "policies",
                &self.policies.iter().map(|p| p.name()).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Builds the pipeline that `config` selects from `registries`.
    /// `[[classifier]]` entries are registered under their names first, so
    /// `output.classifiers` can order them among built-ins. Unknown names
    /// and invalid options are reported here, not on the first trim.
    pub fn assemble(
        config: &Config,
        registries: Registries,
        host: &str,
        store_factory: StoreFactory,
    ) -> Result<Self> {
        let mut classifier_slots = Vec::new();
        for name in &config.output.classifiers {
            let slot =
                match config.classifier.iter().find(|rule| &rule.name == name) {
                    Some(rule) => ClassifierSlot::Configured(
                        RegexClassifier::from_rule(rule).map_err(|err| Error::Config {
                            origin: format!("classifier {:?}", rule.name),
                            message: err.to_string(),
                        })?,
                    ),
                    None if registries.classifiers.contains(name) => {
                        ClassifierSlot::Registered(name.clone())
                    }
                    None => {
                        return Err(Error::Config {
                            origin: "output.classifiers".to_owned(),
                            message: format!(
                                "unknown classifier {name:?}; known: {}",
                                registries
                                    .classifiers
                                    .names()
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        });
                    }
                };
            classifier_slots.push(slot);
        }

        Ok(Self {
            host: registries.hosts.build(host, config)?,
            chunker: registries.chunkers.build(&config.output.chunker, config)?,
            selector: registries
                .selectors
                .build(&config.output.selector, config)?,
            renderer: registries
                .renderers
                .build(&config.output.renderer, config)?,
            policies: config
                .hook
                .policies
                .iter()
                .map(|name| registries.policies.build(name, config))
                .collect::<Result<_>>()?,
            journal: config
                .journal
                .enabled
                .then(|| {
                    registries
                        .journals
                        .build(&config.journal.implementation, config)
                })
                .transpose()?,
            exemptions: OnceCell::new(),
            config: config.clone(),
            registries,
            classifier_slots,
            classifiers: OnceCell::new(),
            store_factory,
            store: OnceCell::new(),
            session_start: None,
            graph_update: None,
            graph_lookup: None,
        })
    }

    #[must_use]
    pub fn with_graph_lookup(mut self, lookup: Box<dyn GraphLookup>) -> Self {
        self.graph_lookup = Some(lookup);
        self
    }

    #[must_use]
    pub fn with_graph_update(mut self, update: Box<dyn GraphUpdate>) -> Self {
        self.graph_update = Some(update);
        self
    }

    /// Re-extracts the file a `graph.update_tools` tool changed.
    fn update_graph(&self, event: &HookEvent) -> Result<()> {
        match (&self.graph_update, self.changed_file(event)) {
            (Some(update), Some(path)) => update.file_changed(&path),
            _ => Ok(()),
        }
    }

    /// The absolute path of the file a `graph.update_tools` tool changed.
    fn changed_file(&self, event: &HookEvent) -> Option<PathBuf> {
        let tool = event.tool_name.as_deref().unwrap_or_default();
        if !self.config.graph.update_tools.iter().any(|t| t == tool) {
            return None;
        }
        let path = CHANGED_FILE_FIELDS
            .iter()
            .find_map(|field| event.tool_input.get(*field).and_then(|p| p.as_str()))?;
        let path = Path::new(path);
        Some(if path.is_absolute() {
            path.to_path_buf()
        } else {
            event.cwd.join(path)
        })
    }

    #[must_use]
    pub fn with_session_start(mut self, action: Box<dyn SessionStartAction>) -> Self {
        self.session_start = Some(action);
        self
    }

    /// Builds the parts that are otherwise built on the first trim, so
    /// their errors surface now.
    pub fn prepare(&self) -> Result<()> {
        self.exemptions()?;
        for policy in &self.policies {
            policy.prepare()?;
        }
        self.classifiers()?;
        self.store()?;
        Ok(())
    }

    fn exemptions(&self) -> Result<&Exemptions> {
        if let Some(exemptions) = self.exemptions.get() {
            return Ok(exemptions);
        }
        let hook = &self.config.hook;
        let config_error = |origin: &str, err: regex::Error| Error::Config {
            origin: origin.to_owned(),
            message: err.to_string(),
        };
        let built = Exemptions {
            commands: hook
                .exempt_commands
                .iter()
                .map(|p| Regex::new(p))
                .collect::<Result<_, _>>()
                .map_err(|err| config_error("hook.exempt_commands", err))?,
            tools: hook
                .exempt_tools
                .iter()
                .map(|p| Glob::new(p))
                .collect::<Result<_, _>>()
                .map_err(|err| config_error("hook.exempt_tools", err))?,
        };
        Ok(self.exemptions.get_or_init(|| built))
    }

    fn classifiers(&self) -> Result<&ClassifierChain> {
        if let Some(chain) = self.classifiers.get() {
            return Ok(chain);
        }
        // Built-in classifiers compile several patterns each; building them
        // side by side saves milliseconds on the first trim of a process.
        let (registry, config) = (&self.registries.classifiers, &self.config);
        let built = std::thread::scope(|scope| {
            let pending: Vec<_> = self
                .classifier_slots
                .iter()
                .map(|slot| {
                    scope.spawn(move || match slot {
                        ClassifierSlot::Configured(c) => {
                            Ok(Box::new(c.clone()) as Box<dyn SignalClassifier>)
                        }
                        ClassifierSlot::Registered(name) => registry.build(name, config),
                    })
                })
                .collect();
            pending
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect::<Result<Vec<_>>>()
        })?;
        let parallelism = Parallelism {
            min_lines: self.config.output.parallel_min_lines,
            max_threads: self.config.output.max_threads,
        };
        Ok(self
            .classifiers
            .get_or_init(|| ClassifierChain::new(built).with_parallelism(parallelism)))
    }

    fn store(&self) -> Result<&dyn OutputStore> {
        if let Some(store) = self.store.get() {
            return Ok(store.as_ref());
        }
        let opened = (self.store_factory)()?;
        Ok(self.store.get_or_init(|| opened).as_ref())
    }

    /// Handles one hook payload; returns what to print, if anything.
    pub fn handle(
        &self,
        kind: HookKind,
        payload: &[u8],
        context: &HookContext,
    ) -> Result<Option<String>> {
        let event = self.decode(kind, payload, context)?;
        if event.kind == HookKind::PostToolUse {
            self.update_graph(&event)?;
        }
        let decision = self.decide(&event)?;
        self.host.encode(&event, &decision)
    }

    /// Answers a call that would do nothing, as [`Engine::handle`] would,
    /// without opening a store or touching the graph.
    pub fn triage(&self, kind: HookKind, payload: &[u8], context: &HookContext) -> Result<Triage> {
        let event = self.decode(kind, payload, context)?;
        if event.kind == HookKind::SessionStart
            || (event.kind == HookKind::PostToolUse && self.changed_file(&event).is_some())
            || acts_at(&self.chosen_action(&event)?, event.kind)
        {
            return Ok(Triage::Work);
        }
        self.host
            .encode(&event, &Decision::Allow)
            .map(Triage::PassThrough)
    }

    fn decode(&self, kind: HookKind, payload: &[u8], context: &HookContext) -> Result<HookEvent> {
        let mut event = self.host.decode(kind, payload)?;
        event.project_root = context
            .project_dir
            .clone()
            .or_else(|| Some(event.cwd.clone()));
        Ok(event)
    }

    /// The first policy's opinion, or [`Action::Pass`].
    fn chosen_action(&self, event: &HookEvent) -> Result<Action> {
        for policy in &self.policies {
            if let Some(chosen) = policy.evaluate(event)? {
                return Ok(chosen);
            }
        }
        Ok(Action::Pass)
    }

    fn decide(&self, event: &HookEvent) -> Result<Decision> {
        if event.kind == HookKind::SessionStart {
            if self.config.graph.index_on_session_start
                && let Some(start) = &self.session_start
            {
                start.run(event)?;
            }
            return self.add_journal(event);
        }
        let action = self.chosen_action(event)?;
        // Exemptions only matter when something would happen, so passing
        // calls never compile their patterns.
        if !acts_at(&action, event.kind) || self.is_exempt(event)? {
            return Ok(Decision::Allow);
        }
        Ok(match action {
            Action::DenyRedirect { message } if event.kind == HookKind::PreToolUse => {
                Decision::Deny { reason: message }
            }
            Action::Trim { budget } if event.kind == HookKind::PostToolUse => {
                self.trim(event, budget)?
            }
            Action::Outline { fallback } if event.kind == HookKind::PostToolUse => {
                self.outline(event, fallback)?
            }
            // Deny and trim only apply at their own hook point; outlines need
            // the code graph, which arrives in phase 3.
            Action::Pass
            | Action::Outline { .. }
            | Action::DenyRedirect { .. }
            | Action::Trim { .. } => Decision::Allow,
        })
    }

    /// After a compaction the agent gets back what it did in the session.
    fn add_journal(&self, event: &HookEvent) -> Result<Decision> {
        let wanted = event
            .session_source
            .as_ref()
            .is_some_and(|source| self.config.journal.sources.contains(source));
        let (Some(journal), true) = (&self.journal, wanted) else {
            return Ok(Decision::Allow);
        };
        let Some(log) = self.host.session_log(event)? else {
            return Ok(Decision::Allow);
        };
        let text = journal.write(
            &JournalInput {
                log: &log,
                outputs: &self.store()?.session_outputs(&event.session_id)?,
                project_root: event.project_root.as_deref().unwrap_or(&event.cwd),
                retrieval: &journal_retrieval(&self.config.journal, &event.session_id),
            },
            self.config.journal.budget_bytes,
        );
        Ok(if text.is_empty() {
            Decision::Allow
        } else {
            Decision::AddContext { text }
        })
    }

    /// ctxgraph's own retrieval output is never trimmed (anti-goal A7).
    fn is_exempt(&self, event: &HookEvent) -> Result<bool> {
        let exemptions = self.exemptions()?;
        let tool = event.tool_name.as_deref().unwrap_or_default();
        if exemptions.tools.iter().any(|g| g.is_match(tool)) {
            return Ok(true);
        }
        Ok(command(event).is_some_and(|c| exemptions.commands.iter().any(|p| p.is_match(c))))
    }

    /// A whole-file read becomes the file's outline from the graph; files the
    /// graph does not know get the `fallback`.
    fn outline(&self, event: &HookEvent, fallback: OutlineFallback) -> Result<Decision> {
        let without_outline = || match fallback {
            OutlineFallback::Trim => self.trim(event, self.config.output.default_budget()),
            OutlineFallback::Pass => Ok(Decision::Allow),
        };
        let Some(lookup) = &self.graph_lookup else {
            return without_outline();
        };
        let Some(path) = changed_file(event) else {
            return without_outline();
        };
        let Some(entries) = lookup.outline(&path)? else {
            return without_outline();
        };
        let Some(full) = self.host.read_full_output(event)? else {
            return Ok(Decision::Allow);
        };
        let lines: Vec<&str> = full.lines().collect();
        let (source, _) = self.store_output(event, &full, &lines)?;
        let shown = event
            .project_root
            .as_deref()
            .and_then(|root| ctxgraph_graph::index::relative_path(root, &path))
            .unwrap_or_else(|| path.clone());
        Ok(Decision::Replace {
            text: render_outline(
                &shown,
                lines.len(),
                full.len(),
                &entries,
                self.config.graph.outline_max_entries,
                self.config.output.selection_budget_bytes,
                &self.retrieval_hints(&source),
            ),
        })
    }

    /// Classifies and stores an output; returns its id and signals.
    fn store_output(
        &self,
        event: &HookEvent,
        full: &str,
        lines: &[&str],
    ) -> Result<(SourceId, Vec<LineSignal>)> {
        let tool = event.tool_name.as_deref().unwrap_or_default();
        let signals = self.classifiers()?.classify(
            &ClassifyContext {
                tool_name: tool,
                command: command(event),
            },
            lines,
        );
        let chunks = self.chunker.chunk(full);
        let source = self.store()?.put(&NewSource {
            meta: SourceMeta {
                host: event.host.clone(),
                session_id: event.session_id.clone(),
                project_root: event.project_root.clone(),
                tool_name: tool.to_owned(),
                tool_input: event.tool_input.to_string(),
                created_unix_ms: now_unix_ms(),
            },
            text: full,
            chunks: &chunks,
            signals: &signals,
        })?;
        Ok((source, signals))
    }

    fn retrieval_hints(&self, source: &SourceId) -> Vec<RetrievalHint> {
        self.config
            .output
            .retrieval
            .iter()
            .map(|t| RetrievalHint {
                label: t.label.clone(),
                call: t.call.replace("{source}", &source.0),
            })
            .collect()
    }

    fn trim(&self, event: &HookEvent, budget: Budget) -> Result<Decision> {
        let Some(full) = self.host.read_full_output(event)? else {
            return Ok(Decision::Allow);
        };
        let lines: Vec<&str> = full.lines().collect();
        let (source, signals) = self.store_output(event, &full, &lines)?;
        let retrieval = self.retrieval_hints(&source);
        // Graph links only enrich the manifest; if the graph cannot be read
        // the output is still trimmed, without them.
        let find_links = |lines: &[&str]| -> Vec<GraphLink> {
            self.graph_lookup
                .as_ref()
                .and_then(|lookup| lookup.links(lines).ok())
                .unwrap_or_default()
        };
        let trimmed = trim(
            &TrimInput {
                lines: &lines,
                total_bytes: full.len() as u64,
                signals: &signals,
                budget,
                query: event.tool_input.get("description").and_then(|d| d.as_str()),
                source,
                retrieval,
                graph_links: Vec::new(),
                link_finder: Some(&find_links),
                max_mention_lines: self.config.graph.max_mention_lines,
            },
            self.selector.as_ref(),
            self.renderer.as_ref(),
        );
        Ok(if trimmed.is_complete() {
            Decision::Allow
        } else {
            Decision::Replace { text: trimmed.text }
        })
    }
}

/// The file a tool read or changed, absolute (relative paths against cwd).
fn changed_file(event: &HookEvent) -> Option<PathBuf> {
    let path = CHANGED_FILE_FIELDS
        .iter()
        .find_map(|field| event.tool_input.get(*field).and_then(|p| p.as_str()))?;
    let path = Path::new(path);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        event.cwd.join(path)
    })
}

/// The outline shown instead of a whole file's text.
fn render_outline(
    path: &Path,
    lines: usize,
    bytes: usize,
    entries: &[OutlineEntry],
    max_entries: usize,
    budget_bytes: usize,
    retrieval: &[RetrievalHint],
) -> String {
    let mut out = format!(
        "[ctxgraph] Outline of {}: {lines} lines, {bytes} bytes. The file's text is not \
         shown; read the line ranges you need (Read with offset and limit).\n",
        path.display()
    );
    let mut listed = 0;
    for entry in entries.iter().take(max_entries) {
        let span = &entry.node.span;
        let mut line = String::new();
        let _ = writeln!(
            line,
            "  L{}-{}{:width$} {}{} {}",
            span.start_line,
            span.end_line,
            "",
            "  ".repeat(entry.depth),
            entry.node.kind,
            entry.node.qualified_name,
            width = 10usize.saturating_sub(format!("{}-{}", span.start_line, span.end_line).len()),
        );
        if out.len() + line.len() > budget_bytes {
            break;
        }
        out.push_str(&line);
        listed += 1;
    }
    if let (Some(first), Some(last)) = (entries.get(listed), entries.last()) {
        let _ = writeln!(
            out,
            "  … {} more definitions, lines {}-{}",
            entries.len() - listed,
            first.node.span.start_line,
            last.node.span.end_line
        );
    }
    if !retrieval.is_empty() {
        out.push_str("Full text stored:\n");
        for hint in retrieval {
            let _ = writeln!(out, "  {}: {}", hint.label, hint.call);
        }
    }
    out
}

fn command(event: &HookEvent) -> Option<&str> {
    event.tool_input.get("command").and_then(|c| c.as_str())
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
