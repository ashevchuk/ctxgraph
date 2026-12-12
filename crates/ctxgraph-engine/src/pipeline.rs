//! The hook pipeline: decode, decide, trim and store, encode.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ctxgraph_core::config::Config;
use ctxgraph_core::event::{Action, Budget, Decision, HookEvent, HookKind};
use ctxgraph_core::output::{NewSource, RetrievalHint, SourceMeta};
use ctxgraph_core::signal::ClassifyContext;
use ctxgraph_core::traits::{
    Chunker, Host, ManifestRenderer, OutputStore, Policy, Selector, SignalClassifier,
};
use ctxgraph_core::{Error, Result};
use ctxgraph_output::classify::{ClassifierChain, Parallelism, RegexClassifier};
use ctxgraph_output::trim::{TrimInput, trim};
use regex::Regex;

use crate::glob::Glob;
use crate::registry::Registries;

/// Facts about the hook invocation that are not in the payload.
#[derive(Debug, Clone, Default)]
pub struct HookContext {
    /// Project root announced by the host (Claude Code sets
    /// `CLAUDE_PROJECT_DIR`); the payload's `cwd` is used when absent.
    pub project_dir: Option<PathBuf>,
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
    exemptions: OnceCell<Exemptions>,
    classifier_slots: Vec<ClassifierSlot>,
    classifiers: OnceCell<ClassifierChain>,
    store_factory: StoreFactory,
    store: OnceCell<Box<dyn OutputStore>>,
    session_start: Option<Box<dyn SessionStartAction>>,
    graph_update: Option<Box<dyn GraphUpdate>>,
}

/// Brings the graph up to date after a tool changed a file.
pub trait GraphUpdate: Send + Sync {
    fn file_changed(&self, path: &Path) -> Result<()>;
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
            exemptions: OnceCell::new(),
            config: config.clone(),
            registries,
            classifier_slots,
            classifiers: OnceCell::new(),
            store_factory,
            store: OnceCell::new(),
            session_start: None,
            graph_update: None,
        })
    }

    #[must_use]
    pub fn with_graph_update(mut self, update: Box<dyn GraphUpdate>) -> Self {
        self.graph_update = Some(update);
        self
    }

    /// Re-extracts the file a `graph.update_tools` tool changed.
    fn update_graph(&self, event: &HookEvent) -> Result<()> {
        let Some(update) = &self.graph_update else {
            return Ok(());
        };
        let tool = event.tool_name.as_deref().unwrap_or_default();
        if !self.config.graph.update_tools.iter().any(|t| t == tool) {
            return Ok(());
        }
        let Some(path) = CHANGED_FILE_FIELDS
            .iter()
            .find_map(|field| event.tool_input.get(*field).and_then(|p| p.as_str()))
        else {
            return Ok(());
        };
        let path = Path::new(path);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            event.cwd.join(path)
        };
        update.file_changed(&absolute)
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
        let mut event = self.host.decode(kind, payload)?;
        event.project_root = context
            .project_dir
            .clone()
            .or_else(|| Some(event.cwd.clone()));
        if event.kind == HookKind::PostToolUse {
            self.update_graph(&event)?;
        }
        let decision = self.decide(&event)?;
        self.host.encode(&event, &decision)
    }

    fn decide(&self, event: &HookEvent) -> Result<Decision> {
        if event.kind == HookKind::SessionStart {
            if self.config.graph.index_on_session_start
                && let Some(start) = &self.session_start
            {
                start.run(event)?;
            }
            return Ok(Decision::Allow);
        }
        let mut action = Action::Pass;
        for policy in &self.policies {
            if let Some(chosen) = policy.evaluate(event)? {
                action = chosen;
                break;
            }
        }
        // Exemptions only matter when something would happen, so passing
        // calls never compile their patterns.
        if !matches!(action, Action::Pass | Action::Outline) && self.is_exempt(event)? {
            return Ok(Decision::Allow);
        }
        Ok(match action {
            Action::DenyRedirect { message } if event.kind == HookKind::PreToolUse => {
                Decision::Deny { reason: message }
            }
            Action::Trim { budget } if event.kind == HookKind::PostToolUse => {
                self.trim(event, budget)?
            }
            // Deny and trim only apply at their own hook point; outlines need
            // the code graph, which arrives in phase 3.
            Action::Pass | Action::Outline | Action::DenyRedirect { .. } | Action::Trim { .. } => {
                Decision::Allow
            }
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

    fn trim(&self, event: &HookEvent, budget: Budget) -> Result<Decision> {
        let Some(full) = self.host.read_full_output(event)? else {
            return Ok(Decision::Allow);
        };
        let lines: Vec<&str> = full.lines().collect();
        let tool = event.tool_name.as_deref().unwrap_or_default();
        let signals = self.classifiers()?.classify(
            &ClassifyContext {
                tool_name: tool,
                command: command(event),
            },
            &lines,
        );
        let chunks = self.chunker.chunk(&full);
        let source = self.store()?.put(&NewSource {
            meta: SourceMeta {
                host: event.host.clone(),
                session_id: event.session_id.clone(),
                project_root: event.project_root.clone(),
                tool_name: tool.to_owned(),
                tool_input: event.tool_input.to_string(),
                created_unix_ms: now_unix_ms(),
            },
            text: &full,
            chunks: &chunks,
            signals: &signals,
        })?;
        let retrieval = self
            .config
            .output
            .retrieval
            .iter()
            .map(|t| RetrievalHint {
                label: t.label.clone(),
                call: t.call.replace("{source}", &source.0),
            })
            .collect();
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

fn command(event: &HookEvent) -> Option<&str> {
    event.tool_input.get("command").and_then(|c| c.as_str())
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
