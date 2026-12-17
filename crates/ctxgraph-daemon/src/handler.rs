//! Hook requests answered the way the `ctxgraph hook` command answers them,
//! with what can be kept between requests kept: the loaded configuration,
//! engines with their compiled classifiers and open store, the graph store,
//! and extractors with compiled queries and retained parse trees.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::Duration;

use ctxgraph_core::event::{HookEvent, HookKind};
use ctxgraph_core::traits::Extractor;
use ctxgraph_core::{Error, Result};
use ctxgraph_engine::enrich::EnrichOutcome;
use ctxgraph_engine::hook::{announced_project, hook_engine_with};
use ctxgraph_engine::pipeline::{Engine, GraphUpdate, HookContext, SessionStartAction};
use ctxgraph_engine::setup::{config_stamp, project_root};
use ctxgraph_engine::{ErrorSink as _, FileErrorLog, IndexRun, Paths, Setup, run_fail_open};
use ctxgraph_store::SqliteGraphStore;

use crate::protocol::HookRequest;
use crate::server::Handler;

/// Projects (with their environment) kept warm; the least recently used
/// beyond this is dropped.
const MAX_WARM_PROJECTS: usize = 16;

/// Marks background work for as long as it lives.
struct Busy(Arc<AtomicUsize>);

impl Busy {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

type Stamp = Vec<(PathBuf, Option<(std::time::SystemTime, u64)>)>;

/// The graph side of one project: compiled extractors that keep parse trees,
/// and an open store.
struct WarmGraph {
    setup: Setup,
    extractors: Vec<Arc<dyn Extractor>>,
    store: Mutex<Option<SqliteGraphStore>>,
}

impl WarmGraph {
    fn new(setup: &Setup) -> Result<Self> {
        let retained = setup.resolved.config.daemon.retained_trees;
        let extractors: Vec<Arc<dyn Extractor>> = setup
            .extractors(&setup.registries()?)?
            .into_iter()
            .map(Arc::from)
            .collect();
        for extractor in &extractors {
            extractor.retain_trees(retained);
        }
        Ok(Self {
            setup: setup.clone(),
            extractors,
            store: Mutex::new(None),
        })
    }
}

/// The engine's graph update, done with the warm extractors and store.
struct SharedGraph(Arc<WarmGraph>);

impl GraphUpdate for SharedGraph {
    fn file_changed(&self, path: &Path) -> Result<()> {
        let graph = &self.0;
        let mut store = graph.store.lock().unwrap_or_else(PoisonError::into_inner);
        if store.is_none() {
            *store = Some(graph.setup.open_graph_store()?);
        }
        let store = store
            .as_ref()
            .ok_or_else(|| Error::Other("graph store missing".into()))?;
        let extractors = graph
            .extractors
            .iter()
            .map(|e| Box::new(Arc::clone(e)) as Box<dyn Extractor>)
            .collect();
        graph
            .setup
            .file_changed_with(extractors, store, path)
            .map(|_| ())
    }
}

/// Session-start indexing on a daemon thread instead of a new process.
struct IndexInDaemon {
    setup: Setup,
    busy: Arc<AtomicUsize>,
}

impl SessionStartAction for IndexInDaemon {
    fn run(&self, _: &HookEvent) -> Result<()> {
        if self.setup.lock_files().status()?.is_some() {
            return Ok(());
        }
        let setup = self.setup.clone();
        let busy = Arc::clone(&self.busy);
        busy.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new()
            .name("ctxgraph-index".to_owned())
            .spawn(move || {
                let log = FileErrorLog::new(setup.error_log_path());
                let root = setup.project_root.display();
                match setup
                    .registries()
                    .and_then(|registries| setup.index(&registries))
                {
                    Err(err) => log.record(&format!("daemon index {root}: {err}")),
                    Ok(IndexRun::Finished(_, enrichments)) => {
                        for (enricher, outcome) in enrichments {
                            if let EnrichOutcome::Failed(err) = outcome {
                                log.record(&format!(
                                    "daemon index {root}: enricher {enricher}: {err}"
                                ));
                            }
                        }
                    }
                    Ok(IndexRun::AlreadyRunning(_)) => {}
                }
                busy.fetch_sub(1, Ordering::SeqCst);
            });
        if let Err(err) = spawned {
            self.busy.fetch_sub(1, Ordering::SeqCst);
            return Err(Error::Other(err.into()));
        }
        Ok(())
    }
}

/// One project as loaded for one set of forwarded environment variables.
struct Project {
    root: PathBuf,
    env: Vec<(String, String)>,
    stamp: Stamp,
    config_files: Vec<PathBuf>,
    setup: Setup,
    graph: Arc<WarmGraph>,
    /// Engines not in use; a request takes one or builds one.
    engines: Mutex<Vec<Engine>>,
    /// Held by the thread that is writing the log into the database.
    checkpoint: Mutex<()>,
}

impl Project {
    fn current(&self) -> bool {
        config_stamp(&self.config_files) == self.stamp
    }
}

/// Answers hooks with warm per-project state.
pub struct EngineHandler {
    paths: Paths,
    /// Most recently used last.
    projects: Mutex<Vec<Arc<Project>>>,
    /// Background work (indexing) in progress; the daemon does not exit
    /// for idleness while it runs.
    busy: Arc<AtomicUsize>,
}

impl std::fmt::Debug for EngineHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineHandler")
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

impl EngineHandler {
    pub fn new(paths: Paths) -> Self {
        Self {
            paths,
            projects: Mutex::new(Vec::new()),
            busy: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// The warm project for `root` and `env`, loaded again when its
    /// configuration files changed.
    fn project(&self, root: PathBuf, mut env: Vec<(String, String)>) -> Result<Arc<Project>> {
        env.sort();
        {
            let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(index) = projects.iter().position(|p| p.root == root && p.env == env) {
                let project = projects.remove(index);
                if project.current() {
                    projects.push(Arc::clone(&project));
                    return Ok(project);
                }
            }
        }
        let mut setup = Setup::load(self.paths.clone(), root, env.clone())?;
        setup.background_checkpoints = true;
        let config_files: Vec<PathBuf> = setup.files.iter().map(|f| f.path.clone()).collect();
        // The stamp is taken after loading; a file changed in between is
        // seen as changed on the next request, which loads it again.
        let stamp = config_stamp(&config_files);
        let project = Arc::new(Project {
            root: setup.project_root.clone(),
            env,
            stamp,
            config_files,
            graph: Arc::new(WarmGraph::new(&setup)?),
            setup,
            engines: Mutex::new(Vec::new()),
            checkpoint: Mutex::new(()),
        });
        let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
        projects.push(Arc::clone(&project));
        if projects.len() > MAX_WARM_PROJECTS {
            projects.remove(0);
        }
        Ok(project)
    }

    fn engine(&self, project: &Project, host: &str) -> Result<Engine> {
        if let Some(engine) = project
            .engines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
        {
            return Ok(engine);
        }
        hook_engine_with(
            &project.setup,
            host,
            Box::new(IndexInDaemon {
                setup: project.setup.clone(),
                busy: Arc::clone(&self.busy),
            }),
            Box::new(SharedGraph(Arc::clone(&project.graph))),
        )
    }
}

/// Checkpoints the project's database on a thread of its own when its
/// write-ahead log has grown enough.
fn checkpoint_in_background(project: &Arc<Project>, busy: Busy) {
    let log = |err: &dyn std::fmt::Display| {
        FileErrorLog::new(project.setup.error_log_path()).record(&format!(
            "daemon checkpoint {}: {err}",
            project.root.display()
        ));
    };
    match project.setup.checkpoint_due() {
        Ok(true) => {}
        Ok(false) => return,
        Err(err) => return log(&err),
    }
    let shared = Arc::clone(project);
    let spawned = std::thread::Builder::new()
        .name("ctxgraph-checkpoint".to_owned())
        .spawn(move || {
            let _busy = busy;
            let _running = match shared.checkpoint.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            if let Err(err) = shared.setup.checkpoint() {
                FileErrorLog::new(shared.setup.error_log_path()).record(&format!(
                    "daemon checkpoint {}: {err}",
                    shared.root.display()
                ));
            }
        });
    if let Err(err) = spawned {
        log(&err);
    }
}

impl Handler for EngineHandler {
    fn hook(&self, request: HookRequest) -> Option<String> {
        let default_log = FileErrorLog::new(self.paths.default_error_log());
        let label = format!("daemon {} {}", request.host, request.event);
        let Some(kind) = HookKind::from_name(&request.event) else {
            default_log.record(&format!("{label}: unknown event"));
            return None;
        };
        let announced = announced_project(&request.host, &request.env);
        let root = project_root(request.project, announced, request.cwd);
        let project = match self.project(root, request.env) {
            Ok(project) => project,
            Err(err) => {
                default_log.record(&format!("{label}: {err}"));
                return None;
            }
        };
        let sink = FileErrorLog::new(project.setup.error_log_path());
        let deadline = Duration::from_millis(project.setup.resolved.config.hook.deadline_ms);
        let engine = match self.engine(&project, &request.host) {
            Ok(engine) => engine,
            Err(err) => {
                sink.record(&format!("{label}: {err}"));
                return None;
            }
        };
        let context = HookContext {
            project_dir: Some(project.root.clone()),
        };
        let payload = request.payload;
        let pool = Arc::clone(&project);
        let answer = run_fail_open(&label, deadline, &sink, move || {
            let answer = engine.handle(kind, &payload, &context);
            // An engine whose request missed the deadline comes back late,
            // which is fine; one that panicked is not reused.
            pool.engines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(engine);
            answer
        });
        checkpoint_in_background(&project, Busy::new(&self.busy));
        answer
    }

    fn projects(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|p| p.root.clone())
            .collect();
        roots.sort();
        roots.dedup();
        roots
    }

    fn busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst) > 0
    }
}
