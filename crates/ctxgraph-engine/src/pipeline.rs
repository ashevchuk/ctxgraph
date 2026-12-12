//! The hook pipeline: decode, decide, trim and store, encode.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use ctxgraph_core::config::{Config, RetrievalTemplate};
use ctxgraph_core::event::{Action, Budget, Decision, HookEvent, HookKind};
use ctxgraph_core::output::{NewSource, RetrievalHint, SourceMeta};
use ctxgraph_core::signal::ClassifyContext;
use ctxgraph_core::traits::{
    Chunker, Host, ManifestRenderer, OutputStore, Policy, Selector, SignalClassifier,
};
use ctxgraph_core::{Error, Result};
use ctxgraph_output::classify::{ClassifierChain, RegexClassifier};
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

/// An assembled pipeline for one host.
pub struct Engine {
    host: Box<dyn Host>,
    store: Box<dyn OutputStore>,
    chunker: Box<dyn Chunker>,
    classifiers: ClassifierChain,
    selector: Box<dyn Selector>,
    renderer: Box<dyn ManifestRenderer>,
    policies: Vec<Box<dyn Policy>>,
    exempt_commands: Vec<Regex>,
    exempt_tools: Vec<Glob>,
    retrieval: Vec<RetrievalTemplate>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("host", &self.host.name())
            .field("classifiers", &self.classifiers)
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
    /// `output.classifiers` can order them among built-ins.
    pub fn assemble(
        config: &Config,
        registries: &Registries,
        host: &str,
        store: Box<dyn OutputStore>,
    ) -> Result<Self> {
        let mut configured = Vec::new();
        for rule in &config.classifier {
            let classifier = RegexClassifier::from_rule(rule).map_err(|err| Error::Config {
                origin: format!("classifier {:?}", rule.name),
                message: err.to_string(),
            })?;
            configured.push((rule.name.clone(), classifier));
        }
        let classifiers = config
            .output
            .classifiers
            .iter()
            .map(|name| match configured.iter().find(|(n, _)| n == name) {
                Some((_, c)) => Ok(Box::new(c.clone()) as Box<dyn SignalClassifier>),
                None => registries.classifiers.build(name, config),
            })
            .collect::<Result<Vec<_>>>()?;

        let config_error = |origin: &str, err: regex::Error| Error::Config {
            origin: origin.to_owned(),
            message: err.to_string(),
        };
        Ok(Self {
            host: registries.hosts.build(host, config)?,
            store,
            chunker: registries.chunkers.build(&config.output.chunker, config)?,
            classifiers: ClassifierChain::new(classifiers),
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
            exempt_commands: config
                .hook
                .exempt_commands
                .iter()
                .map(|p| Regex::new(p))
                .collect::<Result<_, _>>()
                .map_err(|err| config_error("hook.exempt_commands", err))?,
            exempt_tools: config
                .hook
                .exempt_tools
                .iter()
                .map(|p| Glob::new(p))
                .collect::<Result<_, _>>()
                .map_err(|err| config_error("hook.exempt_tools", err))?,
            retrieval: config.output.retrieval.clone(),
        })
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
        let decision = self.decide(&event)?;
        self.host.encode(&event, &decision)
    }

    fn decide(&self, event: &HookEvent) -> Result<Decision> {
        if self.is_exempt(event) {
            return Ok(Decision::Allow);
        }
        let mut action = Action::Pass;
        for policy in &self.policies {
            if let Some(chosen) = policy.evaluate(event)? {
                action = chosen;
                break;
            }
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
    fn is_exempt(&self, event: &HookEvent) -> bool {
        let tool = event.tool_name.as_deref().unwrap_or_default();
        if self.exempt_tools.iter().any(|g| g.is_match(tool)) {
            return true;
        }
        command(event).is_some_and(|c| self.exempt_commands.iter().any(|p| p.is_match(c)))
    }

    fn trim(&self, event: &HookEvent, budget: Budget) -> Result<Decision> {
        let Some(full) = self.host.read_full_output(event)? else {
            return Ok(Decision::Allow);
        };
        let lines: Vec<&str> = full.lines().collect();
        let tool = event.tool_name.as_deref().unwrap_or_default();
        let signals = self.classifiers.classify(
            &ClassifyContext {
                tool_name: tool,
                command: command(event),
            },
            &lines,
        );
        let chunks = self.chunker.chunk(&full);
        let source = self.store.put(&NewSource {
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
