//! The `rules` policy: evaluates `[[policy]]` entries from configuration.

use ctxgraph_core::config::{ActionSpec, Config, OutputConfig, PolicyRule};
use ctxgraph_core::event::{Action, HookEvent};
use ctxgraph_core::traits::Policy;
use ctxgraph_core::{Error, Result};
use regex::Regex;

use crate::glob::Glob;

/// Tool input fields that hold the file a tool works on.
const PATH_FIELDS: &[&str] = &["file_path", "path", "notebook_path"];

#[derive(Debug)]
struct CompiledRule {
    tools: Vec<Glob>,
    command: Option<Regex>,
    paths: Vec<Glob>,
    without_input: Vec<String>,
    min_output_bytes: Option<usize>,
    action: ActionSpec,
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

    fn matches(&self, rule: &CompiledRule, event: &HookEvent) -> bool {
        let tool = event.tool_name.as_deref().unwrap_or_default();
        if !rule.tools.iter().any(|g| g.is_match(tool)) {
            return false;
        }
        if let Some(pattern) = &rule.command {
            let command = event.tool_input.get("command").and_then(|c| c.as_str());
            if !command.is_some_and(|c| pattern.is_match(c)) {
                return false;
            }
        }
        if !rule.paths.is_empty() {
            let path_matches = PATH_FIELDS
                .iter()
                .filter_map(|field| event.tool_input.get(*field).and_then(|p| p.as_str()))
                .any(|path| rule.paths.iter().any(|g| g.is_match(path)));
            if !path_matches {
                return false;
            }
        }
        if rule
            .without_input
            .iter()
            .any(|key| event.tool_input.get(key).is_some_and(|v| !v.is_null()))
        {
            return false;
        }
        let min_size = match (&rule.min_output_bytes, &rule.action) {
            (Some(min), _) => Some(*min),
            (None, ActionSpec::Trim { .. } | ActionSpec::Outline) => {
                Some(self.output.trim_threshold_bytes)
            }
            (None, _) => None,
        };
        match min_size {
            None => true,
            Some(min) => output_size(event).is_some_and(|size| size > min as u64),
        }
    }
}

impl Policy for RulePolicy {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn evaluate(&self, event: &HookEvent) -> Result<Option<Action>> {
        Ok(self
            .rules
            .iter()
            .find(|rule| self.matches(rule, event))
            .map(|rule| rule.action.to_action(&self.output)))
    }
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
        paths: rule
            .paths
            .iter()
            .map(|p| Glob::new(p))
            .collect::<Result<_, _>>()
            .map_err(invalid)?,
        without_input: rule.without_input.clone(),
        min_output_bytes: rule.min_output_bytes,
        action: rule.action.clone(),
    })
}
