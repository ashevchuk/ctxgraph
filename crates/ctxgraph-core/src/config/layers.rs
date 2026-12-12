use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use toml::{Table, Value};

use super::model::Config;
use crate::{Error, Result};

/// Prefix of environment variables that set configuration values.
pub const ENV_PREFIX: &str = "CTXGRAPH_";
/// Separates nesting levels in an environment variable name.
const ENV_NESTING: &str = "__";

/// Where a configuration value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    Default,
    UserFile(PathBuf),
    ProjectFile(PathBuf),
    Env(String),
}

impl fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("default"),
            Self::UserFile(path) => write!(f, "user file {}", path.display()),
            Self::ProjectFile(path) => write!(f, "project file {}", path.display()),
            Self::Env(name) => write!(f, "environment variable {name}"),
        }
    }
}

/// One layer of configuration values.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigLayer {
    source: ConfigSource,
    table: Table,
}

impl ConfigLayer {
    /// Parses the text of a configuration file.
    pub fn from_toml(source: ConfigSource, text: &str) -> Result<Self> {
        let table = text.parse::<Table>().map_err(|err| Error::Config {
            origin: source.to_string(),
            message: err.to_string(),
        })?;
        Ok(Self { source, table })
    }

    /// Builds one layer per `CTXGRAPH_SECTION__KEY=value` variable, in name
    /// order. Values are read as TOML (`10`, `true`, `["a"]`) and otherwise
    /// taken as plain strings. Variables with the prefix but without a `__`
    /// are not configuration values and are skipped.
    pub fn from_env<I>(vars: I) -> Vec<Self>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let mut vars: Vec<(String, String)> = vars
            .into_iter()
            .filter(|(name, _)| {
                name.strip_prefix(ENV_PREFIX)
                    .is_some_and(|rest| rest.contains(ENV_NESTING))
            })
            .collect();
        vars.sort();
        vars.into_iter()
            .map(|(name, raw)| {
                let path: Vec<String> = name[ENV_PREFIX.len()..]
                    .split(ENV_NESTING)
                    .map(str::to_lowercase)
                    .collect();
                let table = nest(&path, parse_env_value(&raw));
                Self {
                    source: ConfigSource::Env(name),
                    table,
                }
            })
            .collect()
    }

    pub fn source(&self) -> &ConfigSource {
        &self.source
    }
}

fn parse_env_value(raw: &str) -> Value {
    format!("v = {raw}")
        .parse::<Table>()
        .ok()
        .and_then(|mut table| table.remove("v"))
        .unwrap_or_else(|| Value::String(raw.to_owned()))
}

fn nest(path: &[String], value: Value) -> Table {
    let (last, parents) = path.split_last().expect("env name has at least one key");
    let mut table = Table::new();
    table.insert(last.clone(), value);
    for key in parents.iter().rev() {
        let mut outer = Table::new();
        outer.insert(key.clone(), Value::Table(table));
        table = outer;
    }
    table
}

/// The effective configuration and the source of each value.
#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    pub config: Config,
    merged: Table,
    provenance: BTreeMap<String, ConfigSource>,
}

impl ResolvedConfig {
    /// Source of the value at a dotted key such as `output.chunk_lines`.
    /// Arrays count as single values.
    pub fn source_of(&self, key: &str) -> Option<&ConfigSource> {
        self.provenance.get(key)
    }

    /// Every effective value with its dotted key and source, in key order.
    ///
    /// # Panics
    ///
    /// Never: provenance keys are recorded from the merged table itself.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &Value, &ConfigSource)> {
        self.provenance.iter().map(|(key, source)| {
            let value = lookup(&self.merged, key).expect("provenance keys exist in merged table");
            (key.as_str(), value, source)
        })
    }
}

fn lookup<'a>(table: &'a Table, dotted: &str) -> Option<&'a Value> {
    let mut parts = dotted.split('.');
    let mut value = table.get(parts.next()?)?;
    for part in parts {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

/// Merges `layers` over the built-in defaults, in the order given.
pub fn resolve<I>(layers: I) -> Result<ResolvedConfig>
where
    I: IntoIterator<Item = ConfigLayer>,
{
    let defaults = default_layer()?;
    let layers: Vec<ConfigLayer> = layers.into_iter().collect();

    let mut merged = Table::new();
    let mut provenance = BTreeMap::new();
    for layer in std::iter::once(&defaults).chain(&layers) {
        merge(
            &mut merged,
            &layer.table,
            "",
            &layer.source,
            &mut provenance,
        );
    }

    let config = Value::Table(merged.clone())
        .try_into::<Config>()
        .map_err(|err| blame(&defaults, &layers, &err))?;
    Ok(ResolvedConfig {
        config,
        merged,
        provenance,
    })
}

fn default_layer() -> Result<ConfigLayer> {
    match Value::try_from(Config::default()) {
        Ok(Value::Table(table)) => Ok(ConfigLayer {
            source: ConfigSource::Default,
            table,
        }),
        Ok(_) => unreachable!("a struct serializes to a table"),
        Err(err) => Err(Error::Other(err.into())),
    }
}

/// Names the first layer that is invalid on its own over the defaults, so the
/// error points at the file or variable to fix.
fn blame(defaults: &ConfigLayer, layers: &[ConfigLayer], merged_err: &toml::de::Error) -> Error {
    for layer in layers {
        let mut alone = Table::new();
        let mut ignored = BTreeMap::new();
        merge(
            &mut alone,
            &defaults.table,
            "",
            &defaults.source,
            &mut ignored,
        );
        merge(&mut alone, &layer.table, "", &layer.source, &mut ignored);
        if let Err(err) = Value::Table(alone).try_into::<Config>() {
            return Error::Config {
                origin: layer.source.to_string(),
                message: err.message().to_owned(),
            };
        }
    }
    Error::Config {
        origin: "merged configuration".to_owned(),
        message: merged_err.message().to_owned(),
    }
}

fn merge(
    target: &mut Table,
    overlay: &Table,
    prefix: &str,
    source: &ConfigSource,
    provenance: &mut BTreeMap<String, ConfigSource>,
) {
    for (key, value) in overlay {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if let (Some(Value::Table(existing)), Value::Table(incoming)) = (target.get_mut(key), value)
        {
            merge(existing, incoming, &path, source, provenance);
        } else {
            forget(provenance, &path);
            record(provenance, &path, value, source);
            target.insert(key.clone(), value.clone());
        }
    }
}

fn forget(provenance: &mut BTreeMap<String, ConfigSource>, path: &str) {
    let nested = format!("{path}.");
    provenance.retain(|key, _| key != path && !key.starts_with(&nested));
}

fn record(
    provenance: &mut BTreeMap<String, ConfigSource>,
    path: &str,
    value: &Value,
    source: &ConfigSource,
) {
    match value {
        Value::Table(table) => {
            for (key, nested) in table {
                record(provenance, &format!("{path}.{key}"), nested, source);
            }
        }
        _ => {
            provenance.insert(path.to_owned(), source.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ActionSpec;

    fn user(text: &str) -> ConfigLayer {
        ConfigLayer::from_toml(ConfigSource::UserFile("/u/config.toml".into()), text).unwrap()
    }

    fn project(text: &str) -> ConfigLayer {
        ConfigLayer::from_toml(ConfigSource::ProjectFile("/p/.ctxgraph.toml".into()), text).unwrap()
    }

    fn env(vars: &[(&str, &str)]) -> Vec<ConfigLayer> {
        ConfigLayer::from_env(
            vars.iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        )
    }

    #[test]
    fn defaults_alone_resolve_to_default_config() {
        let resolved = resolve([]).unwrap();
        assert_eq!(resolved.config, Config::default());
        assert_eq!(
            resolved.source_of("output.trim_threshold_bytes"),
            Some(&ConfigSource::Default)
        );
        assert!(
            resolved
                .entries()
                .all(|(_, _, source)| *source == ConfigSource::Default)
        );
    }

    #[test]
    fn later_layers_override_earlier_ones_with_provenance() {
        let mut layers = vec![
            user("[output]\ntrim_threshold_bytes = 100\nchunk_lines = 7\n"),
            project("[output]\ntrim_threshold_bytes = 200\n"),
        ];
        layers.extend(env(&[("CTXGRAPH_OUTPUT__CHUNK_LINES", "9")]));
        let resolved = resolve(layers).unwrap();

        assert_eq!(resolved.config.output.trim_threshold_bytes, 200);
        assert_eq!(resolved.config.output.chunk_lines, 9);
        assert_eq!(
            resolved.source_of("output.trim_threshold_bytes"),
            Some(&ConfigSource::ProjectFile("/p/.ctxgraph.toml".into()))
        );
        assert_eq!(
            resolved.source_of("output.chunk_lines"),
            Some(&ConfigSource::Env("CTXGRAPH_OUTPUT__CHUNK_LINES".into()))
        );
    }

    #[test]
    fn nested_override_keeps_sibling_values_and_their_sources() {
        let resolved = resolve([user("[output]\nselector = \"custom\"\n")]).unwrap();
        assert_eq!(resolved.config.output.selector, "custom");
        assert_eq!(
            resolved.config.output.manifest_budget_bytes,
            Config::default().output.manifest_budget_bytes
        );
        assert_eq!(
            resolved.source_of("output.manifest_budget_bytes"),
            Some(&ConfigSource::Default)
        );
    }

    #[test]
    fn arrays_are_replaced_whole() {
        let resolved = resolve([
            user("[output]\nclassifiers = [\"cargo\", \"generic\"]\n"),
            project("[output]\nclassifiers = [\"pytest\"]\n"),
        ])
        .unwrap();
        assert_eq!(resolved.config.output.classifiers, vec!["pytest"]);
        assert_eq!(
            resolved.source_of("output.classifiers"),
            Some(&ConfigSource::ProjectFile("/p/.ctxgraph.toml".into()))
        );
    }

    #[test]
    fn policy_rules_from_a_layer_replace_the_default_rules() {
        let resolved = resolve([project(
            "[[policy]]\ntools = [\"Bash\"]\ncommand = \"^cargo \"\naction = { kind = \"trim\", selection_budget_bytes = 100 }\n",
        )])
        .unwrap();
        assert_eq!(resolved.config.policy.len(), 1);
        let rule = &resolved.config.policy[0];
        assert_eq!(rule.tools, vec!["Bash"]);
        assert_eq!(
            rule.action,
            ActionSpec::Trim {
                selection_budget_bytes: Some(100),
                manifest_budget_bytes: None
            }
        );
        assert!(matches!(
            resolved.source_of("policy"),
            Some(ConfigSource::ProjectFile(_))
        ));
    }

    #[test]
    fn env_values_are_typed_when_they_parse_as_toml() {
        let resolved = resolve(env(&[
            ("CTXGRAPH_HOOK__DEADLINE_MS", "150"),
            ("CTXGRAPH_LOG__LEVEL", "debug"),
            ("CTXGRAPH_LOG__PATH", "/var/log/ctxgraph.log"),
            ("CTXGRAPH_GRAPH__LANGUAGES", "[\"rust\"]"),
        ]))
        .unwrap();
        assert_eq!(resolved.config.hook.deadline_ms, 150);
        assert_eq!(resolved.config.log.level, "debug");
        assert_eq!(
            resolved.config.log.path,
            Some(PathBuf::from("/var/log/ctxgraph.log"))
        );
        assert_eq!(resolved.config.graph.languages, vec!["rust"]);
    }

    #[test]
    fn env_vars_without_nesting_or_prefix_are_ignored() {
        let layers = env(&[
            ("CTXGRAPH_HOME", "/somewhere"),
            ("OTHER__THING", "1"),
            ("CTXGRAPH_LOG__LEVEL", "info"),
        ]);
        assert_eq!(layers.len(), 1);
        assert_eq!(
            layers[0].source(),
            &ConfigSource::Env("CTXGRAPH_LOG__LEVEL".into())
        );
    }

    #[test]
    fn unknown_key_is_blamed_on_the_layer_that_set_it() {
        let err = resolve([
            user("[output]\nchunk_lines = 5\n"),
            project("[output]\ntypo = 1\n"),
        ])
        .unwrap_err();
        let Error::Config { origin, message } = err else {
            panic!("expected a config error, got {err:?}");
        };
        assert_eq!(origin, "project file /p/.ctxgraph.toml");
        assert!(message.contains("typo"), "{message}");
    }

    #[test]
    fn wrong_type_from_env_is_blamed_on_the_variable() {
        let err = resolve(env(&[("CTXGRAPH_HOOK__DEADLINE_MS", "soon")])).unwrap_err();
        let Error::Config { origin, .. } = err else {
            panic!("expected a config error, got {err:?}");
        };
        assert_eq!(origin, "environment variable CTXGRAPH_HOOK__DEADLINE_MS");
    }

    #[test]
    fn invalid_toml_is_reported_with_its_source() {
        let err = ConfigLayer::from_toml(ConfigSource::UserFile("/u/c.toml".into()), "[output")
            .unwrap_err();
        assert!(matches!(err, Error::Config { origin, .. } if origin == "user file /u/c.toml"));
    }

    #[test]
    fn scalar_over_table_replaces_and_drops_nested_provenance() {
        let mut provenance = BTreeMap::new();
        let mut target = Table::new();
        let base: Table = "[a]\nb = 1\nc = 2\n".parse().unwrap();
        let over: Table = "a = 5\n".parse().unwrap();
        merge(
            &mut target,
            &base,
            "",
            &ConfigSource::Default,
            &mut provenance,
        );
        merge(
            &mut target,
            &over,
            "",
            &ConfigSource::Env("X".into()),
            &mut provenance,
        );
        assert_eq!(
            provenance.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["a"]
        );
    }

    #[test]
    fn component_options_merge_across_layers_with_provenance() {
        let resolved = resolve([
            user("[components.selector.default]\nhead_lines = 20\ntail_lines = 30\n"),
            project(
                "[components.selector.default]\ntail_lines = 50\n\
                 [components.renderer.default]\nmax_graph_links = 2\n",
            ),
        ])
        .unwrap();
        let selector = &resolved.config.components["selector"]["default"];
        assert_eq!(selector["head_lines"].as_integer(), Some(20));
        assert_eq!(selector["tail_lines"].as_integer(), Some(50));
        assert!(!selector.contains_key("max_graph_links"));
        let renderer = &resolved.config.components["renderer"]["default"];
        assert_eq!(renderer["max_graph_links"].as_integer(), Some(2));
        assert!(matches!(
            resolved.source_of("components.selector.default.head_lines"),
            Some(ConfigSource::UserFile(_))
        ));
        assert!(matches!(
            resolved.source_of("components.selector.default.tail_lines"),
            Some(ConfigSource::ProjectFile(_))
        ));
    }

    #[test]
    fn component_options_can_be_set_from_env() {
        let resolved = resolve(env(&[(
            "CTXGRAPH_COMPONENTS__SELECTOR__DEFAULT__HEAD_LINES",
            "5",
        )]))
        .unwrap();
        assert_eq!(
            resolved.config.components["selector"]["default"]["head_lines"].as_integer(),
            Some(5)
        );
    }

    #[test]
    fn declarative_classifier_and_plugin_options_parse() {
        let resolved = resolve([project(
            r#"
[output]
classifiers = ["my-lint", "generic"]

[[classifier]]
name = "my-lint"
pattern = '^LINT\[(E|W)\d+\]'
command = "^my-lint"
kind = "lint-finding"
severity = "warning"

[[plugins]]
name = "graphify"
path = "/plugins/graphify"
options = { min_confidence = 0.5 }
"#,
        )])
        .unwrap();
        let rule = &resolved.config.classifier[0];
        assert_eq!(rule.name, "my-lint");
        assert_eq!(rule.tools, vec!["*"]);
        assert_eq!(rule.severity, crate::signal::Severity::Warning);
        assert_eq!(
            crate::signal::SignalKind::from_name(&rule.kind),
            crate::signal::SignalKind::Custom("lint-finding".into())
        );
        let plugin = &resolved.config.plugins[0];
        assert!(plugin.enabled);
        assert_eq!(plugin.options["min_confidence"].as_float(), Some(0.5));
    }

    #[test]
    fn trim_action_takes_unset_budgets_from_output_config() {
        let config = Config::default();
        let action = ActionSpec::Trim {
            selection_budget_bytes: Some(10),
            manifest_budget_bytes: None,
        }
        .to_action(&config.output);
        assert_eq!(
            action,
            crate::event::Action::Trim {
                budget: crate::event::Budget {
                    selection_bytes: 10,
                    manifest_bytes: config.output.manifest_budget_bytes,
                }
            }
        );
    }
}
