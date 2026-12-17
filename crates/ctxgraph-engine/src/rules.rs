//! The `rules` policy: evaluates `[[policy]]` entries from configuration.

use ctxgraph_core::config::{ActionSpec, Config, OutputConfig, PolicyRule};
use ctxgraph_core::event::{Action, HookEvent};
use ctxgraph_core::traits::Policy;
use ctxgraph_core::{Error, Result};
use regex::Regex;
use std::sync::OnceLock;

use crate::glob::Glob;

/// Tool input fields that hold the file a tool works on.
const PATH_FIELDS: &[&str] = &["file_path", "path", "notebook_path"];

#[derive(Debug)]
struct CompiledRule {
    tools: Vec<Glob>,
    command: Option<Regex>,
    except_command: Option<LazyPattern>,
    paths: Vec<Glob>,
    without_input: Vec<String>,
    min_output_bytes: Option<usize>,
    persisted: Option<bool>,
    action: ActionSpec,
}

/// A pattern compiled when first asked for.
#[derive(Debug)]
struct LazyPattern {
    /// Where the pattern comes from, for error messages.
    origin: String,
    pattern: String,
    compiled: OnceLock<std::result::Result<Regex, String>>,
}

impl LazyPattern {
    fn get(&self) -> Result<&Regex> {
        self.compiled
            .get_or_init(|| Regex::new(&self.pattern).map_err(|err| err.to_string()))
            .as_ref()
            .map_err(|message| Error::Config {
                origin: self.origin.clone(),
                message: message.clone(),
            })
    }
}

/// First matching rule wins. A trim rule without its own size limit only
/// matches outputs above `output.trim_threshold_bytes`.
#[derive(Debug)]
pub struct RulePolicy {
    rules: Vec<CompiledRule>,
    output: OutputConfig,
}

impl RulePolicy {
    pub const NAME: &'static str = "rules";

    pub fn from_config(config: &Config) -> Result<Self> {
        let rules = config
            .policy
            .iter()
            .enumerate()
            .map(|(index, rule)| compile(index, rule))
            .collect::<Result<_>>()?;
        Ok(Self {
            rules,
            output: config.output.clone(),
        })
    }

    fn matches(&self, rule: &CompiledRule, event: &HookEvent) -> Result<bool> {
        let tool = event.tool_name.as_deref().unwrap_or_default();
        if !rule.tools.iter().any(|g| g.is_match(tool)) {
            return Ok(false);
        }
        if let Some(wanted) = rule.persisted {
            let persisted = event.output.as_ref().is_some_and(|o| o.persisted.is_some());
            if persisted != wanted {
                return Ok(false);
            }
        }
        if let Some(pattern) = &rule.command
            && !shell_command(event).is_some_and(|c| pattern.is_match(c))
        {
            return Ok(false);
        }
        if !rule.paths.is_empty() {
            let path_matches = PATH_FIELDS
                .iter()
                .filter_map(|field| event.tool_input.get(*field).and_then(|p| p.as_str()))
                .any(|path| rule.paths.iter().any(|g| g.is_match(path)));
            if !path_matches {
                return Ok(false);
            }
        }
        if rule
            .without_input
            .iter()
            .any(|key| event.tool_input.get(key).is_some_and(|v| !v.is_null()))
        {
            return Ok(false);
        }
        let min_size = match (&rule.min_output_bytes, &rule.action) {
            (Some(min), _) => Some(*min),
            (None, ActionSpec::Trim { .. } | ActionSpec::Outline { .. }) => {
                Some(self.output.trim_threshold_bytes)
            }
            (None, _) => None,
        };
        if let Some(min) = min_size
            && output_size(event).is_none_or(|size| size <= min as u64)
        {
            return Ok(false);
        }
        match (&rule.except_command, shell_command(event)) {
            (Some(pattern), Some(command)) => Ok(!pattern.get()?.is_match(command)),
            _ => Ok(true),
        }
    }
}

impl Policy for RulePolicy {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn evaluate(&self, event: &HookEvent) -> Result<Option<Action>> {
        for rule in &self.rules {
            if self.matches(rule, event)? {
                return Ok(Some(rule.action.to_action(&self.output)));
            }
        }
        Ok(None)
    }

    fn prepare(&self) -> Result<()> {
        self.rules
            .iter()
            .filter_map(|rule| rule.except_command.as_ref())
            .try_for_each(|pattern| pattern.get().map(drop))
    }
}

fn shell_command(event: &HookEvent) -> Option<&str> {
    event.tool_input.get("command").and_then(|c| c.as_str())
}

/// Size of the complete output: the persisted file's when the host saved one.
fn output_size(event: &HookEvent) -> Option<u64> {
    event.output.as_ref().map(|output| match &output.persisted {
        Some(persisted) => persisted.size_bytes.max(output.text.len() as u64),
        None => output.text.len() as u64,
    })
}

fn compile(index: usize, rule: &PolicyRule) -> Result<CompiledRule> {
    let origin = || match &rule.name {
        Some(name) => format!("policy rule {name:?}"),
        None => format!("policy rule #{}", index + 1),
    };
    let invalid = |err: regex::Error| Error::Config {
        origin: origin(),
        message: err.to_string(),
    };
    Ok(CompiledRule {
        tools: rule
            .tools
            .iter()
            .map(|t| Glob::new(t))
            .collect::<Result<_, _>>()
            .map_err(invalid)?,
        command: rule
            .command
            .as_deref()
            .map(Regex::new)
            .transpose()
            .map_err(invalid)?,
        except_command: rule.except_command.as_ref().map(|pattern| LazyPattern {
            origin: origin(),
            pattern: pattern.clone(),
            compiled: OnceLock::new(),
        }),
        paths: rule
            .paths
            .iter()
            .map(|p| Glob::new(p))
            .collect::<Result<_, _>>()
            .map_err(invalid)?,
        without_input: rule.without_input.clone(),
        min_output_bytes: rule.min_output_bytes,
        persisted: rule.persisted,
        action: rule.action.clone(),
    })
}
