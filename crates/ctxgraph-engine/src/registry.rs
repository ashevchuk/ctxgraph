//! Registries of named implementations. Built-ins and plugins register
//! factories the same way; configuration picks them by name.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ctxgraph_core::config::Config;
use ctxgraph_core::traits::{
    Chunker, CommunityDetector, Enricher, Extractor, Host, Journal, ManifestRenderer,
    MentionResolver, Policy, Selector, SignalClassifier,
};
use ctxgraph_core::{Error, Result};
use ctxgraph_graph::community::Louvain;
use ctxgraph_graph::mention::DefaultMentionResolver;
use ctxgraph_graph::{BUILTIN_LANGUAGES, QueryExtractor, builtin_spec};
use ctxgraph_host_claude::ClaudeCodeHost;
use ctxgraph_output::chunker::LineChunker;
use ctxgraph_output::classify::{BUILTIN_NAMES, builtin};
use ctxgraph_output::manifest::DefaultManifestRenderer;
use ctxgraph_output::select::DefaultSelector;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use toml::Table;

use crate::journal::DefaultJournal;
use crate::rules::RulePolicy;

/// Builds an implementation from the full configuration and its own options
/// table (`[components.<kind>.<name>]`, empty when absent).
pub type Factory<T> = Box<dyn Fn(&Config, &Table) -> Result<Box<T>> + Send + Sync>;

pub struct Registry<T: ?Sized> {
    kind: &'static str,
    factories: BTreeMap<String, Factory<T>>,
}

impl<T: ?Sized> std::fmt::Debug for Registry<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("kind", &self.kind)
            .field("names", &self.factories.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl<T: ?Sized> Registry<T> {
    pub fn new(kind: &'static str) -> Self {
        Self {
            kind,
            factories: BTreeMap::new(),
        }
    }

    /// Registers `factory` under `name`, replacing an earlier registration.
    pub fn register(&mut self, name: impl Into<String>, factory: Factory<T>) {
        self.factories.insert(name.into(), factory);
    }

    pub fn kind(&self) -> &'static str {
        self.kind
    }

    pub fn contains(&self, name: &str) -> bool {
        self.factories.contains_key(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.factories.keys().map(String::as_str)
    }

    pub fn build(&self, name: &str, config: &Config) -> Result<Box<T>> {
        let factory = self.factories.get(name).ok_or_else(|| Error::Config {
            origin: format!("{} name", self.kind),
            message: format!(
                "unknown {} {name:?}; known: {}",
                self.kind,
                self.names().collect::<Vec<_>>().join(", ")
            ),
        })?;
        let empty = Table::new();
        let options = config
            .components
            .get(self.kind)
            .and_then(|by_name| by_name.get(name))
            .unwrap_or(&empty);
        factory(config, options)
    }
}

/// Deserializes an implementation's options table.
pub fn options<T: DeserializeOwned>(kind: &str, name: &str, table: &Table) -> Result<T> {
    toml::Value::Table(table.clone())
        .try_into()
        .map_err(|err: toml::de::Error| Error::Config {
            origin: format!("[components.{kind}.{name}]"),
            message: err.message().to_owned(),
        })
}

/// One registry per extension kind.
#[derive(Debug)]
pub struct Registries {
    pub hosts: Registry<dyn Host>,
    pub chunkers: Registry<dyn Chunker>,
    pub classifiers: Registry<dyn SignalClassifier>,
    pub selectors: Registry<dyn Selector>,
    pub renderers: Registry<dyn ManifestRenderer>,
    pub policies: Registry<dyn Policy>,
    pub extractors: Registry<dyn Extractor>,
    pub resolvers: Registry<dyn MentionResolver>,
    pub enrichers: Registry<dyn Enricher>,
    pub journals: Registry<dyn Journal>,
    pub communities: Registry<dyn CommunityDetector>,
}

/// Settings for a built-in extractor, read from `[components.extractor.<language>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtractorOptions {
    /// Tags query to use instead of the built-in one.
    pub query_file: Option<PathBuf>,
    /// Tags query appended to the built-in (or replacing) one.
    pub extra_query_file: Option<PathBuf>,
}

/// Settings of the built-in community detector, read from
/// `[components.community.louvain]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LouvainOptions {
    /// A higher value gives more and smaller groups.
    pub resolution: f64,
}

impl Default for LouvainOptions {
    fn default() -> Self {
        Self {
            resolution: Louvain::DEFAULT_RESOLUTION,
        }
    }
}

fn build_louvain(table: &Table) -> Result<Louvain> {
    let LouvainOptions { resolution } = options("community", Louvain::NAME, table)?;
    if !(resolution.is_finite() && resolution > 0.0) {
        return Err(Error::Config {
            origin: format!("[components.community.{}]", Louvain::NAME),
            message: format!("resolution must be a positive number, not {resolution}"),
        });
    }
    Ok(Louvain::new(resolution))
}

fn read_query(language: &str, path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|err| Error::Config {
        origin: format!("[components.extractor.{language}]"),
        message: format!("{}: {err}", path.display()),
    })
}

/// The built-in extractor for `language` with its query adjusted by
/// `options`.
pub fn build_extractor(language: &str, options: &ExtractorOptions) -> Result<QueryExtractor> {
    let (spec, mut query) = builtin_spec(language).ok_or_else(|| Error::Config {
        origin: "graph.languages".to_owned(),
        message: format!("no built-in extractor for {language:?}"),
    })?;
    if let Some(path) = &options.query_file {
        query = read_query(language, path)?;
    }
    if let Some(path) = &options.extra_query_file {
        query.push('\n');
        query.push_str(&read_query(language, path)?);
    }
    QueryExtractor::new(spec, &query)
}

/// Extensions of extractors that are not built in, for the mention
/// resolver; called when the resolver is built.
pub type ExtensionSource = Box<dyn Fn(&Config) -> Result<Vec<String>> + Send + Sync>;

impl Registries {
    /// Registers the default mention resolver: it recognizes paths with the
    /// extensions of the configured built-in languages and those `extra`
    /// sources add.
    pub fn register_default_resolver(&mut self, extra: Vec<ExtensionSource>) {
        self.resolvers.register(
            DefaultMentionResolver::NAME,
            Box::new(move |config, _| {
                let mut extensions: Vec<&str> = config
                    .graph
                    .languages
                    .iter()
                    .filter_map(|l| builtin_spec(l))
                    .flat_map(|(spec, _)| spec.extensions.iter().copied())
                    .collect();
                let mut added = Vec::new();
                for source in &extra {
                    added.extend(source(config)?);
                }
                extensions.extend(added.iter().map(String::as_str));
                let resolver =
                    DefaultMentionResolver::new(&extensions).map_err(|err| Error::Config {
                        origin: "resolver default".to_owned(),
                        message: err.to_string(),
                    })?;
                Ok(Box::new(resolver))
            }),
        );
    }

    pub fn empty() -> Self {
        Self {
            hosts: Registry::new("host"),
            chunkers: Registry::new("chunker"),
            classifiers: Registry::new("classifier"),
            selectors: Registry::new("selector"),
            renderers: Registry::new("renderer"),
            policies: Registry::new("policy"),
            extractors: Registry::new("extractor"),
            resolvers: Registry::new("resolver"),
            enrichers: Registry::new("enricher"),
            journals: Registry::new("journal"),
            communities: Registry::new("community"),
        }
    }

    /// All built-in implementations.
    pub fn with_builtins() -> Self {
        let mut r = Self::empty();
        r.hosts.register(
            ClaudeCodeHost::NAME,
            Box::new(|_, table| {
                Ok(Box::new(ClaudeCodeHost::new(options(
                    "host",
                    ClaudeCodeHost::NAME,
                    table,
                )?)))
            }),
        );
        r.chunkers.register(
            LineChunker::NAME,
            Box::new(|config, _| {
                if config.output.chunk_lines == 0 {
                    return Err(Error::Config {
                        origin: "output.chunk_lines".to_owned(),
                        message: "must be positive".to_owned(),
                    });
                }
                Ok(Box::new(LineChunker::new(config.output.chunk_lines)))
            }),
        );
        for name in BUILTIN_NAMES {
            r.classifiers.register(
                *name,
                Box::new(move |_, _| {
                    builtin(name)
                        .map(|c| Box::new(c) as Box<dyn SignalClassifier>)
                        .ok_or_else(|| Error::Config {
                            origin: "classifier name".to_owned(),
                            message: format!("no built-in classifier {name:?}"),
                        })
                }),
            );
        }
        r.selectors.register(
            DefaultSelector::NAME,
            Box::new(|config, _| default_selector(config)),
        );
        r.renderers.register(
            DefaultManifestRenderer::NAME,
            Box::new(|_, table| {
                Ok(Box::new(DefaultManifestRenderer::new(options(
                    "renderer",
                    DefaultManifestRenderer::NAME,
                    table,
                )?)))
            }),
        );
        for language in BUILTIN_LANGUAGES {
            r.extractors.register(
                *language,
                Box::new(move |_, table| {
                    let extractor_options: ExtractorOptions =
                        options("extractor", language, table)?;
                    Ok(Box::new(build_extractor(language, &extractor_options)?))
                }),
            );
        }
        r.register_default_resolver(Vec::new());
        r.journals.register(
            DefaultJournal::NAME,
            Box::new(|_, table| {
                Ok(Box::new(DefaultJournal::new(options(
                    "journal",
                    DefaultJournal::NAME,
                    table,
                )?)))
            }),
        );
        r.communities.register(
            Louvain::NAME,
            Box::new(|_, table| Ok(Box::new(build_louvain(table)?))),
        );
        r.policies.register(
            RulePolicy::NAME,
            Box::new(|config, _| Ok(Box::new(RulePolicy::from_config(config)?))),
        );
        r
    }
}

/// The built-in selector with its `[components.selector.default]` options.
pub fn default_selector(config: &Config) -> Result<Box<dyn Selector>> {
    let empty = Table::new();
    let table = config
        .components
        .get("selector")
        .and_then(|by_name| by_name.get(DefaultSelector::NAME))
        .unwrap_or(&empty);
    Ok(Box::new(DefaultSelector::new(options(
        "selector",
        DefaultSelector::NAME,
        table,
    )?)))
}
