//! Locating files and loading configuration for one project.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ctxgraph_core::config::{ConfigLayer, ConfigSource, ENV_PREFIX, ResolvedConfig, resolve};
use std::time::Duration;

use ctxgraph_core::output::GraphLink;
use ctxgraph_core::traits::{Extractor, OutputStore};
use ctxgraph_core::traits::{GraphStore, MentionResolver};
use ctxgraph_core::{Error, Result};
use ctxgraph_graph::builtin_spec;
use ctxgraph_graph::index::relative_path;
use ctxgraph_graph::index::{
    EditOutcome, FileOutcome, IndexOptions, IndexReport, Indexer, content_hash, index_project,
    update_or_queue,
};
use ctxgraph_graph::lock::{LockFiles, Progress};
use ctxgraph_graph::query::{GraphQueries, OutlineEntry};
use ctxgraph_store::{
    SqliteGraphStore, SqliteOutputStore, StoreOptions, checkpoint, checkpoint_due,
};

use crate::enrich::EnrichOutcome;
use crate::generated::ConfiguredGeneratedFiles;
use crate::pipeline::{Engine, GraphLookup};
use crate::registry::{Registries, options};

/// Puts all of ctxgraph's files under one directory instead of the
/// platform's configuration, data and state directories.
pub const HOME_ENV: &str = "CTXGRAPH_HOME";
/// Project configuration file name, at the project root.
pub const PROJECT_FILE: &str = ".ctxgraph.toml";
/// Longest project name kept in a database file name.
const MAX_NAME_CHARS: usize = 40;
/// With background checkpoints a commit checkpoints by itself only when the
/// log is this many times over its limit.
const BACKGROUND_CHECKPOINT_SLACK: u32 = 16;
/// Hex digits of the project path hash in a database file name.
const HASH_DIGITS: usize = 16;

/// Base directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl Paths {
    /// Directories under `home` when given (see [`HOME_ENV`]), otherwise the
    /// platform's directories for ctxgraph.
    pub fn new(home: Option<PathBuf>) -> Result<Self> {
        if let Some(home) = home {
            return Ok(Self {
                config_dir: home.join("config"),
                data_dir: home.join("data"),
                state_dir: home.join("state"),
                cache_dir: home.join("cache"),
            });
        }
        let dirs = directories::ProjectDirs::from("", "", "ctxgraph").ok_or_else(|| {
            Error::Other("cannot determine the home directory; set CTXGRAPH_HOME".into())
        })?;
        Ok(Self {
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_dir().to_path_buf(),
            state_dir: dirs
                .state_dir()
                .unwrap_or_else(|| dirs.data_dir())
                .to_path_buf(),
            cache_dir: dirs.cache_dir().to_path_buf(),
        })
    }

    pub fn user_config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn default_error_log(&self) -> PathBuf {
        self.state_dir.join("errors.log")
    }

    /// One database per project root: a readable name plus a hash of the
    /// full path, so projects with the same directory name stay apart.
    pub fn database_for(&self, project_root: &Path) -> PathBuf {
        let name: String = project_root
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .take(MAX_NAME_CHARS)
            .collect();
        let name = if name.is_empty() {
            "root".to_owned()
        } else {
            name
        };
        let hash = blake3::hash(project_root.to_string_lossy().as_bytes()).to_hex();
        self.data_dir
            .join("projects")
            .join(format!("{name}-{}.sqlite", &hash[..HASH_DIGITS]))
    }
}

/// The project root: an explicit choice, then the host's announcement,
/// then the working directory. Canonical when the directory exists.
pub fn project_root(
    explicit: Option<PathBuf>,
    announced: Option<PathBuf>,
    cwd: PathBuf,
) -> PathBuf {
    let root = explicit.or(announced).unwrap_or(cwd);
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// Environment variables as strings; variables that are not valid UTF-8
/// cannot be configuration values and are skipped.
pub fn env_vars() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// Most graph links collected for one manifest.
const MAX_GRAPH_LINKS: usize = 20;

/// [`GraphLookup`] on the project's graph store, opened per lookup.
struct ProjectGraph {
    setup: Setup,
    registries: Registries,
    resolver: OnceLock<std::result::Result<Box<dyn MentionResolver>, String>>,
}

impl ProjectGraph {
    fn resolver(&self) -> Result<&dyn MentionResolver> {
        let config = &self.setup.resolved.config;
        self.resolver
            .get_or_init(|| {
                self.registries
                    .resolvers
                    .build(&config.graph.mention_resolver, config)
                    .map_err(|err| err.to_string())
            })
            .as_deref()
            .map_err(|message| Error::Config {
                origin: "graph.mention_resolver".to_owned(),
                message: message.clone(),
            })
    }
}

impl std::fmt::Debug for ProjectGraph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectGraph")
            .field("root", &self.setup.project_root)
            .field(
                "resolver",
                &self.setup.resolved.config.graph.mention_resolver,
            )
            .finish_non_exhaustive()
    }
}

impl GraphLookup for ProjectGraph {
    fn outline(&self, path: &Path) -> Result<Option<Vec<OutlineEntry>>> {
        let Some(relative) = relative_path(&self.setup.project_root, path) else {
            return Ok(None);
        };
        let store = self.setup.open_graph_store()?;
        if self.setup.changed_since_indexed(&store, &relative)?
            && self.setup.file_changed(&self.registries, path)? == EditOutcome::Queued
        {
            // The graph's lines stay stale until the running indexer gets to
            // the file, so it is read as one the graph does not know.
            return Ok(None);
        }
        let entries = GraphQueries::new(&store).outline(&relative)?;
        Ok((!entries.is_empty()).then_some(entries))
    }

    fn links(&self, lines: &[&str]) -> Result<Vec<GraphLink>> {
        let store = self.setup.open_graph_store()?;
        // Nothing to link to before the first index.
        if store.stats()?.files == 0 {
            return Ok(Vec::new());
        }
        let resolver = self.resolver()?;
        let mut mentions = std::collections::HashSet::new();
        let mut seen = std::collections::HashSet::new();
        let mut found = Vec::new();
        for line in lines {
            for mention in resolver.find_mentions(line) {
                // Logs repeat the same locations; each is resolved once.
                if !mentions.insert(mention.clone()) {
                    continue;
                }
                let Some(id) = resolver.resolve(&mention, &store, &self.setup.project_root)? else {
                    continue;
                };
                if !seen.insert(id.clone()) {
                    continue;
                }
                if let Some(node) = store.node(&id)? {
                    found.push(GraphLink {
                        node: id,
                        name: node.qualified_name,
                        path: node.path,
                        line: node.span.start_line,
                    });
                }
                if found.len() == MAX_GRAPH_LINKS {
                    return Ok(found);
                }
            }
        }
        Ok(found)
    }
}

/// Outcome of [`Setup::index`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexRun {
    /// The index report, and each configured enricher's outcome.
    Finished(IndexReport, Vec<(String, EnrichOutcome)>),
    /// Another indexer holds the lock; its progress.
    AlreadyRunning(Progress),
}

/// A configuration file that was looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    pub source: ConfigSource,
    pub path: PathBuf,
    pub found: bool,
}

/// Everything needed to serve one project.
#[derive(Debug, Clone)]
pub struct Setup {
    pub paths: Paths,
    pub project_root: PathBuf,
    pub resolved: ResolvedConfig,
    pub files: Vec<ConfigFile>,
    /// The variables `env:` plugin grants name, with their values from the
    /// environment the configuration was read with. Only those are kept:
    /// `Setup` is cloned several times per hook call.
    pub env: Vec<(String, String)>,
    /// Whether process plugins may be started here; a hook answering in its
    /// own process sets it off (design 5.5.3).
    pub process_plugins: bool,
    /// The caller runs [`Setup::checkpoint`] after its work, so the stores
    /// do not make a request wait for it.
    pub background_checkpoints: bool,
}

impl Setup {
    /// Reads the user and project configuration files (both optional) and
    /// the environment, and merges them over the defaults.
    pub fn load(paths: Paths, project_root: PathBuf, env: Vec<(String, String)>) -> Result<Self> {
        let candidates = [
            ConfigSource::UserFile(paths.user_config_file()),
            ConfigSource::ProjectFile(project_root.join(PROJECT_FILE)),
        ];
        let mut layers = Vec::new();
        let mut files = Vec::new();
        for source in candidates {
            let path = match &source {
                ConfigSource::UserFile(p) | ConfigSource::ProjectFile(p) => p.clone(),
                _ => unreachable!("only file sources are listed"),
            };
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    layers.push(ConfigLayer::from_toml(source.clone(), &text)?);
                    files.push(ConfigFile {
                        source,
                        path,
                        found: true,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => files.push(ConfigFile {
                    source,
                    path,
                    found: false,
                }),
                Err(err) => {
                    return Err(Error::Config {
                        origin: source.to_string(),
                        message: err.to_string(),
                    });
                }
            }
        }
        layers.extend(ConfigLayer::from_env(
            env.iter()
                .filter(|(name, _)| name.starts_with(ENV_PREFIX))
                .cloned(),
        ));
        let resolved = resolve(layers)?;
        let granted: Vec<&str> = resolved
            .config
            .plugins
            .iter()
            .flat_map(|plugin| ctxgraph_plugin_wasm::granted_env_names(&plugin.capabilities))
            .collect();
        let env = env
            .into_iter()
            .filter(|(name, _)| granted.contains(&name.as_str()))
            .collect();
        Ok(Self {
            paths,
            project_root,
            resolved,
            files,
            env,
            process_plugins: true,
            background_checkpoints: false,
        })
    }

    pub fn database_path(&self) -> PathBuf {
        self.resolved
            .config
            .storage
            .path
            .clone()
            .unwrap_or_else(|| self.paths.database_for(&self.project_root))
    }

    pub fn error_log_path(&self) -> PathBuf {
        self.resolved
            .config
            .log
            .path
            .clone()
            .unwrap_or_else(|| self.paths.default_error_log())
    }

    fn store_options(&self) -> Result<StoreOptions> {
        let empty = toml::Table::new();
        let table = self
            .resolved
            .config
            .components
            .get("store")
            .and_then(|by_name| by_name.get("sqlite"))
            .unwrap_or(&empty);
        options("store", "sqlite", table)
    }

    pub fn open_store(&self) -> Result<SqliteOutputStore> {
        SqliteOutputStore::open(&self.database_path(), &self.connection_options()?)
    }

    fn connection_options(&self) -> Result<StoreOptions> {
        let mut options = self.store_options()?;
        if self.background_checkpoints {
            options.checkpoint_wal_kib = options
                .checkpoint_wal_kib
                .saturating_mul(BACKGROUND_CHECKPOINT_SLACK);
        }
        Ok(options)
    }

    pub fn checkpoint_due(&self) -> Result<bool> {
        Ok(checkpoint_due(
            &self.database_path(),
            &self.store_options()?,
        ))
    }

    pub fn checkpoint(&self) -> Result<()> {
        checkpoint(&self.database_path(), &self.store_options()?)
    }

    pub fn open_graph_store(&self) -> Result<SqliteGraphStore> {
        Ok(
            SqliteGraphStore::open(&self.database_path(), &self.connection_options()?)?
                .with_language_families(&self.resolved.config.graph.language_families)
                .with_reference_rules(self.resolved.config.graph.reference_rules()),
        )
    }

    /// The index lock and edit queue of this project's database.
    pub fn lock_files(&self) -> LockFiles {
        LockFiles::beside(
            &self.database_path(),
            Duration::from_secs(self.resolved.config.graph.stale_lock_secs),
        )
    }

    fn indexer<'a>(
        &self,
        store: &'a SqliteGraphStore,
        extractors: Vec<Box<dyn Extractor>>,
    ) -> Result<Indexer<'a>> {
        let generated = ConfiguredGeneratedFiles::new(&self.resolved.config.graph)?;
        Ok(
            Indexer::new(&self.project_root, store, extractors, self.index_options())
                .with_generated(Box::new(generated)),
        )
    }

    fn index_options(&self) -> IndexOptions {
        let graph = &self.resolved.config.graph;
        IndexOptions {
            max_file_bytes: graph.max_file_bytes,
            max_mean_line_bytes: graph.max_mean_line_bytes,
        }
    }

    /// Extractors for `graph.languages`, in that order.
    pub fn extractors(&self, registries: &Registries) -> Result<Vec<Box<dyn Extractor>>> {
        let config = &self.resolved.config;
        config
            .graph
            .languages
            .iter()
            .map(|language| registries.extractors.build(language, config))
            .collect()
    }

    /// The extractors among `graph.languages` that claim `path`'s
    /// extension, in that order. A plugin listed after a built-in one is
    /// not loaded to ask.
    fn extractors_for(
        &self,
        registries: &Registries,
        path: &Path,
    ) -> Result<Vec<Box<dyn Extractor>>> {
        let mut claimants: Vec<Box<dyn Extractor>> = Vec::new();
        let Some(extension) = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
        else {
            return Ok(claimants);
        };
        let config = &self.resolved.config;
        for language in &config.graph.languages {
            match builtin_spec(language) {
                Some((spec, _)) if spec.extensions.contains(&extension.as_str()) => {
                    claimants.push(registries.extractors.build(language, config)?);
                }
                // A plugin's extensions are known only once it is loaded.
                None if claimants.is_empty() => {
                    let extractor = registries.extractors.build(language, config)?;
                    if extractor.extensions().contains(&extension.as_str()) {
                        claimants.push(extractor);
                    }
                }
                _ => {}
            }
        }
        Ok(claimants)
    }

    /// Brings one changed file's graph up to date, or queues it for a
    /// running indexer. Builds only the extractors for that file's extension,
    /// unless the queue already holds files, which may be of any language.
    pub fn file_changed(&self, registries: &Registries, path: &Path) -> Result<EditOutcome> {
        let files = self.lock_files();
        let extractors = if files.has_queued() {
            self.extractors(registries)?
        } else {
            self.extractors_for(registries, path)?
        };
        if extractors.is_empty() {
            return Ok(EditOutcome::Applied(FileOutcome::NotIndexed));
        }
        self.file_changed_with(extractors, &self.open_graph_store()?, path)
    }

    /// Whether the indexed file `relative` differs on disk from what was
    /// extracted, or cannot be read there any more. A file the graph has no
    /// record of has not changed since indexing.
    pub fn changed_since_indexed(&self, store: &SqliteGraphStore, relative: &Path) -> Result<bool> {
        let Some(record) = store.file(relative)? else {
            return Ok(false);
        };
        // A file that cannot be read counts as changed: re-extracting it
        // removes it when it is gone and reports any other error.
        Ok(std::fs::read(self.project_root.join(relative))
            .map_or(true, |source| content_hash(&source) != record.content_hash))
    }

    /// [`Self::file_changed`] with extractors and a store the caller keeps
    /// between edits, as the daemon does.
    pub fn file_changed_with(
        &self,
        extractors: Vec<Box<dyn Extractor>>,
        store: &SqliteGraphStore,
        path: &Path,
    ) -> Result<EditOutcome> {
        let indexer = self.indexer(store, extractors)?;
        update_or_queue(&indexer, &self.lock_files(), path)
    }

    /// The configuration files' modification times and sizes; a change in
    /// them means the configuration must be loaded again.
    pub fn config_stamp(&self) -> Vec<(PathBuf, Option<(std::time::SystemTime, u64)>)> {
        config_stamp(
            &self
                .files
                .iter()
                .map(|f| f.path.clone())
                .collect::<Vec<_>>(),
        )
    }

    /// Graph lookups for outlines and manifest links, with the resolver
    /// named by `graph.mention_resolver`.
    ///
    /// The resolver is built on the first manifest that needs links: its
    /// patterns take milliseconds to compile, which a hook that passes the
    /// output through should not pay. An unknown resolver name is still an
    /// error here.
    pub fn graph_lookup(&self, registries: Registries) -> Result<Box<dyn GraphLookup>> {
        let name = &self.resolved.config.graph.mention_resolver;
        if !registries.resolvers.contains(name) {
            registries.resolvers.build(name, &self.resolved.config)?;
        }
        Ok(Box::new(ProjectGraph {
            setup: self.clone(),
            registries,
            resolver: OnceLock::new(),
        }))
    }

    /// Indexes the project unless another indexer is running.
    pub fn index(&self, registries: &Registries) -> Result<IndexRun> {
        let files = self.lock_files();
        if let Some(progress) = files.status()? {
            return Ok(IndexRun::AlreadyRunning(progress));
        }
        let store = self.open_graph_store()?;
        let indexer = self.indexer(&store, self.extractors(registries)?)?;
        Ok(match index_project(&indexer, &files)? {
            Some(report) => IndexRun::Finished(
                report,
                crate::enrich::run_enrichers(
                    &self.resolved.config,
                    registries,
                    &store,
                    &self.project_root,
                )?,
            ),
            None => {
                IndexRun::AlreadyRunning(files.status()?.unwrap_or(Progress { done: 0, total: 0 }))
            }
        })
    }

    /// The built-in implementations and the configured plugins.
    pub fn registries(&self) -> Result<Registries> {
        let mut registries = Registries::with_builtins();
        crate::plugins::register(&mut registries, self)?;
        Ok(registries)
    }

    /// The pipeline for `host`; the database is opened on the first trim.
    pub fn engine(&self, host: &str, registries: Registries) -> Result<Engine> {
        let setup = self.clone();
        Engine::assemble(
            &self.resolved.config,
            registries,
            host,
            Box::new(move || Ok(Box::new(setup.open_store()?) as Box<dyn OutputStore>)),
        )
    }
}

/// Modification time and size of each of `paths`, `None` for a missing one.
pub fn config_stamp(paths: &[PathBuf]) -> Vec<(PathBuf, Option<(std::time::SystemTime, u64)>)> {
    paths
        .iter()
        .map(|path| {
            let stamp = std::fs::metadata(path)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            (path.clone(), stamp)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(dir: &Path) -> Paths {
        Paths::new(Some(dir.to_path_buf())).unwrap()
    }

    #[test]
    fn database_names_are_readable_stable_and_distinct() {
        let p = paths(Path::new("/h"));
        let a = p.database_for(Path::new("/work/my app"));
        assert_eq!(a, p.database_for(Path::new("/work/my app")));
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("my_app-") && name.ends_with(".sqlite"),
            "{name}"
        );
        assert_eq!(name.len(), "my_app-".len() + HASH_DIGITS + ".sqlite".len());
        assert_ne!(a, p.database_for(Path::new("/other/my app")));
        assert!(a.starts_with("/h/data/projects"));
        let root = p.database_for(Path::new("/"));
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("root-")
        );
    }

    #[test]
    fn files_and_environment_layer_with_sources() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        std::fs::create_dir_all(&p.config_dir).unwrap();
        std::fs::write(p.user_config_file(), "[output]\nchunk_lines = 7\n").unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(PROJECT_FILE), "[hook]\ndeadline_ms = 99\n").unwrap();

        let setup = Setup::load(
            p,
            project.clone(),
            vec![("CTXGRAPH_LOG__LEVEL".into(), "debug".into())],
        )
        .unwrap();
        let config = &setup.resolved.config;
        assert_eq!(
            (
                config.output.chunk_lines,
                config.hook.deadline_ms,
                config.log.level.as_str()
            ),
            (7, 99, "debug")
        );
        assert!(matches!(
            setup.resolved.source_of("hook.deadline_ms"),
            Some(ConfigSource::ProjectFile(path)) if path == &project.join(PROJECT_FILE)
        ));
        assert!(setup.files.iter().all(|f| f.found));
    }

    #[test]
    fn missing_files_are_fine_and_broken_ones_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let setup = Setup::load(paths(dir.path()), dir.path().to_path_buf(), Vec::new()).unwrap();
        assert!(setup.files.iter().all(|f| !f.found));
        assert_eq!(setup.database_path(), setup.paths.database_for(dir.path()));

        std::fs::write(dir.path().join(PROJECT_FILE), "[hook\n").unwrap();
        let err = Setup::load(paths(dir.path()), dir.path().to_path_buf(), Vec::new()).unwrap_err();
        assert!(err.to_string().contains("project file"), "{err}");
    }

    #[test]
    fn storage_and_log_paths_follow_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let setup = Setup::load(
            paths(dir.path()),
            dir.path().to_path_buf(),
            vec![
                ("CTXGRAPH_STORAGE__PATH".into(), "/db/x.sqlite".into()),
                ("CTXGRAPH_LOG__PATH".into(), "/logs/e.log".into()),
            ],
        )
        .unwrap();
        assert_eq!(setup.database_path(), PathBuf::from("/db/x.sqlite"));
        assert_eq!(setup.error_log_path(), PathBuf::from("/logs/e.log"));
    }

    #[test]
    fn explicit_root_wins_over_announced_and_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        assert_eq!(
            project_root(Some(dir.path().into()), Some("/a".into()), "/b".into()),
            canonical
        );
        assert_eq!(
            project_root(None, Some("/nonexistent-a".into()), "/b".into()),
            PathBuf::from("/nonexistent-a")
        );
        assert_eq!(
            project_root(None, None, "/nonexistent-b".into()),
            PathBuf::from("/nonexistent-b")
        );
    }
}
