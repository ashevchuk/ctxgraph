//! The `ctxgraph` command-line tool.

mod plugin;

use std::io::{Read as _, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use ctxgraph_core::event::HookKind;
use ctxgraph_core::graph::{Direction, EdgeKind};
use ctxgraph_core::output::{PurgeScope, SearchMode, SourceId};
use ctxgraph_core::traits::OutputStore;
use ctxgraph_daemon::delegate::{Caller, Delegation, delegate};
use ctxgraph_engine::hook::{CLAUDE_CODE_HOST, CLAUDE_PROJECT_DIR};
use ctxgraph_engine::ops;
use ctxgraph_engine::setup::{HOME_ENV, env_vars, project_root};
use ctxgraph_engine::{ErrorSink, FileErrorLog, IndexRun, Paths, Setup};
use ctxgraph_graph::query::PathOptions;
use ctxgraph_host_claude::CLAUDE_CONFIG_DIR;

/// Claude Code tells hooks the project root through this variable.

#[derive(Debug, Parser)]
#[command(
    name = "ctxgraph",
    version,
    about = "Trims large tool output into a searchable local index"
)]
struct Cli {
    /// Project root; defaults to the working directory.
    #[arg(long, global = true)]
    project: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Answer a hook call from a coding agent; the payload is read from stdin.
    /// Always exits 0: failures are logged and the tool call proceeds.
    Hook {
        /// Host whose protocol to speak, e.g. claude-code.
        host: String,
        /// Hook point the host is calling.
        event: HookEvent,
    },
    /// Search stored outputs.
    Search {
        /// Words to find, or a path or identifier fragment.
        text: String,
        /// Only this stored output.
        #[arg(long)]
        source: Option<String>,
        /// Only outputs from this agent session.
        #[arg(long)]
        session: Option<String>,
        /// words: stemmed words, all must occur; substring: fragments of 3+
        /// characters; auto: words, then substrings to fill the limit.
        #[arg(long, value_enum, default_value_t = Mode::Auto)]
        mode: Mode,
        /// Most hits to print.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Print lines of a stored output.
    Show {
        /// Id of the stored output, as named in the manifest.
        source: String,
        /// Line range such as 40-80, or a single line.
        #[arg(long)]
        lines: Option<String>,
        /// Print lines without line numbers.
        #[arg(long)]
        raw: bool,
    },
    /// Show what the project's database holds.
    Stats,
    /// Print what an agent session edited, ran and read, from the host's
    /// transcript of it.
    Journal {
        /// Session id, as named in the journal added after a compaction.
        session: String,
        /// Host that ran the session.
        #[arg(long, default_value = CLAUDE_CODE_HOST)]
        host: String,
    },
    /// Query the code graph.
    #[command(subcommand)]
    Graph(GraphCommand),
    /// Serve MCP over stdin and stdout: output retrieval and graph queries.
    Mcp,
    /// Run, inspect or stop the background daemon that answers hooks.
    #[command(subcommand)]
    Daemon(DaemonCommand),
    /// List, install or check plugins.
    #[command(subcommand)]
    Plugin(PluginCommand),
    /// Index the project's source files into the code graph. Unchanged
    /// files are skipped; does nothing while another indexer runs.
    Index,
    /// Delete stored outputs.
    Purge(PurgeArgs),
    /// Inspect configuration.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Check paths, configuration, database and pipeline.
    Doctor,
    /// Install ctxgraph's hook into Claude Code settings, or remove it.
    Setup(SetupArgs),
}

// Doc comments here are `--help` text, where backticks would be printed.
#[allow(clippy::doc_markdown)]
#[derive(Debug, Args)]
struct SetupArgs {
    /// Which Claude Code settings file to edit.
    #[arg(long, value_enum, default_value_t = Scope::User)]
    scope: Scope,
    /// Edit this settings file instead of the scope's.
    #[arg(long)]
    settings: Option<PathBuf>,
    /// Binary the hook runs; defaults to this executable.
    #[arg(long)]
    binary: Option<PathBuf>,
    /// Also install the PreToolUse hook, needed only by deny-redirect policies.
    #[arg(long)]
    pre_tool_use: bool,
    /// Remove ctxgraph's hooks, restoring the original file when unchanged.
    #[arg(long)]
    remove: bool,
}

#[allow(clippy::doc_markdown)]
#[derive(Debug, Clone, Copy, ValueEnum)]
enum Scope {
    /// ~/.claude/settings.json (or under CLAUDE_CONFIG_DIR).
    User,
    /// <project>/.claude/settings.json, shared with the team.
    Project,
    /// <project>/.claude/settings.local.json, this machine only.
    Local,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum HookEvent {
    PostToolUse,
    PreToolUse,
    SessionStart,
}

impl From<HookEvent> for HookKind {
    fn from(event: HookEvent) -> Self {
        match event {
            HookEvent::PostToolUse => Self::PostToolUse,
            HookEvent::PreToolUse => Self::PreToolUse,
            HookEvent::SessionStart => Self::SessionStart,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Mode {
    Auto,
    Words,
    Substring,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct PurgeArgs {
    /// One stored output.
    #[arg(long)]
    source: Option<String>,
    /// Everything stored from one agent session.
    #[arg(long)]
    session: Option<String>,
    /// Every output stored for the project root.
    #[arg(long)]
    this_project: bool,
    /// Every output in the project's database; the code graph stays.
    #[arg(long)]
    all: bool,
}

// Doc comments here are `--help` text, where backticks would be printed.
#[allow(clippy::doc_markdown)]
#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Serve hooks until idle for daemon.idle_secs; hooks start it on
    /// demand. Exits at once if a daemon already runs.
    Run,
    /// Print the running daemon's process, build and projects; exits 1 when
    /// none runs.
    Status,
    /// Ask the running daemon to exit and wait until it has.
    Stop,
}

// Doc comments here are `--help` text, where backticks would be printed.
#[allow(clippy::doc_markdown)]
#[derive(Debug, Subcommand)]
enum PluginCommand {
    /// Configured plugins with their state, and installed ones not configured.
    List,
    /// Check a plugin directory (plugin.toml and its component), copy it
    /// into the data directory and print the [[plugins]] entry to add.
    Install {
        /// Directory holding plugin.toml and the component it names.
        dir: PathBuf,
    },
    /// Load the enabled plugins (or one) and report their load time, the
    /// cost of a typical call and capabilities asked for versus granted.
    /// Exits 1 when one fails to load.
    Check {
        /// Only this plugin.
        name: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum GraphCommand {
    /// Find definitions by name, qualified name or node id.
    Node {
        name: String,
        /// Most nodes to print.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Definitions connected to one definition.
    Neighbors {
        /// A unique name, a qualified name or a node id.
        node: String,
        #[arg(long, value_enum, default_value_t = Dir::Both)]
        direction: Dir,
        /// Edge kind to follow (calls, uses, imports, contains, references,
        /// inherits); repeatable; default all.
        #[arg(long = "kind")]
        kinds: Vec<String>,
        /// Most neighbors to print.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Shortest chain of edges from one definition to another. It passes a
    /// C or C++ call through a field holding many callbacks and marks that
    /// step as one of them.
    Path {
        from: String,
        to: String,
        #[arg(long, value_enum, default_value_t = Dir::Out)]
        direction: Dir,
        /// Edge kind to follow; repeatable; default all.
        #[arg(long = "kind")]
        kinds: Vec<String>,
        /// Longest path, in edges.
        #[arg(long, default_value_t = 6)]
        max_depth: usize,
    },
    /// Definitions in one file with their line ranges.
    Outline { path: PathBuf },
    /// Files that belong together with one file, judged by their uses of
    /// each other.
    Community {
        path: PathBuf,
        /// Most files to print.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Languages, definition kinds, largest files, most referenced nodes
    /// and the parts of the project.
    Overview {
        /// Entries per list.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
}

/// Edge direction: out follows what a definition uses, in what uses it.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum Dir {
    Out,
    In,
    Both,
}

impl From<Dir> for Direction {
    fn from(dir: Dir) -> Self {
        match dir {
            Dir::Out => Self::Outgoing,
            Dir::In => Self::Incoming,
            Dir::Both => Self::Both,
        }
    }
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print the effective configuration and where each value comes from.
    Show,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Command::Hook { host, event } = &cli.command {
        hook(cli.project.clone(), host, *event);
        return ExitCode::SUCCESS;
    }
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn paths() -> ctxgraph_core::Result<Paths> {
    Paths::new(std::env::var_os(HOME_ENV).map(PathBuf::from))
}

fn load(project: Option<PathBuf>, announced: Option<PathBuf>) -> Result<Setup> {
    let cwd = std::env::current_dir().context("cannot read the working directory")?;
    let root = project_root(project, announced, cwd);
    Ok(Setup::load(paths()?, root, env_vars())?)
}

/// Anti-goal A2: nothing here may fail the tool call. Configuration errors go
/// to the default error log; everything after loading runs under
/// `run_fail_open` with the configured deadline and log.
fn hook(project: Option<PathBuf>, host: &str, event: HookEvent) {
    let Ok(paths) = paths() else { return };
    let default_log = FileErrorLog::new(paths.default_error_log());
    let label = format!("{host} {event:?}");

    let mut payload = Vec::new();
    if let Err(err) = std::io::stdin().read_to_end(&mut payload) {
        default_log.record(&format!("{label}: cannot read payload: {err}"));
        return;
    }
    let started = Instant::now();
    let announced = (host == CLAUDE_CODE_HOST)
        .then(|| std::env::var_os(CLAUDE_PROJECT_DIR).map(PathBuf::from))
        .flatten();
    let project_arg = project.clone();
    let setup = match catch_unwind(AssertUnwindSafe(|| load(project, announced))) {
        // Nothing would keep a plugin process running past this hook, and
        // starting one costs more than a hook's budget (design 5.5.3).
        Ok(Ok(setup)) => Setup {
            process_plugins: false,
            ..setup
        },
        Ok(Err(err)) => {
            default_log.record(&format!("{label}: {err:#}"));
            return;
        }
        Err(_) => {
            default_log.record(&format!("{label}: panic while loading configuration"));
            return;
        }
    };

    let kind: HookKind = event.into();
    let caller = Caller {
        project: project_arg,
        cwd: std::env::current_dir().unwrap_or_default(),
        env: env_vars(),
    };
    let emit = |output: &str| {
        let mut stdout = std::io::stdout().lock();
        // A host that stopped reading gets the original output anyway.
        let _ = stdout.write_all(output.as_bytes());
        let _ = stdout.flush();
    };
    let answer = |spent| {
        ctxgraph_engine::hook::answer_in_process(&setup, host, kind, &payload, &label, spent, emit);
    };
    // The daemon has nothing to add to a call that does nothing (design 5.11).
    if setup.resolved.config.daemon.enabled
        && let Ok(Some(output)) = catch_unwind(AssertUnwindSafe(|| {
            ctxgraph_engine::hook::pass_through_answer(&setup, host, kind, &payload)
        }))
    {
        if let Some(output) = output {
            emit(&output);
        }
        return;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        delegate(&setup, host, kind, &payload, caller)
    })) {
        Ok(Delegation::Answered(output)) => {
            if let Some(output) = output {
                emit(&output);
            }
        }
        Ok(Delegation::Local { problem }) => {
            if let Some(problem) = problem {
                FileErrorLog::new(setup.error_log_path())
                    .record(&format!("{label}: {problem}; answered without the daemon"));
            }
            // Asking the daemon used part of the hook's deadline.
            answer(started.elapsed());
        }
        Err(_) => {
            default_log.record(&format!("{label}: panic while asking the daemon"));
            answer(started.elapsed());
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match &cli.command {
        Command::Doctor => return Ok(doctor(cli.project)),
        Command::Setup(args) => return setup(cli.project, args).map(|()| ExitCode::SUCCESS),
        _ => {}
    }
    // An MCP server started by Claude Code learns the project the same way
    // a hook does.
    let announced = matches!(cli.command, Command::Mcp)
        .then(|| std::env::var_os(CLAUDE_PROJECT_DIR).map(PathBuf::from))
        .flatten();
    let setup = load(cli.project, announced)?;
    match cli.command {
        Command::Hook { .. } | Command::Doctor | Command::Setup(_) => {
            unreachable!("handled before")
        }
        Command::Search {
            text,
            source,
            session,
            mode,
            limit,
        } => {
            let mode = match mode {
                Mode::Auto => SearchMode::Auto,
                Mode::Words => SearchMode::Words,
                Mode::Substring => SearchMode::Substring,
            };
            print!(
                "{}",
                ops::search(&setup, &text, mode, source, session, limit)?
            );
        }
        Command::Show { source, lines, raw } => {
            let range = lines.as_deref().map(ops::parse_lines).transpose()?;
            print!("{}", ops::show(&setup, &source, range, !raw)?);
        }
        Command::Stats => print!("{}", ops::stats(&setup)?),
        Command::Journal { session, host } => {
            print!("{}", ops::session_journal(&setup, &host, &session)?);
        }
        Command::Graph(command) => print!("{}", graph(&setup, command)?),
        Command::Daemon(command) => return daemon(&setup, &command),
        Command::Plugin(PluginCommand::List) => print!("{}", plugin::list(&setup)),
        Command::Plugin(PluginCommand::Install { dir }) => {
            print!("{}", plugin::install(&setup, &dir)?);
        }
        Command::Plugin(PluginCommand::Check { name }) => {
            let (report, code) = plugin::check(&setup, name.as_deref())?;
            print!("{report}");
            return Ok(code);
        }
        Command::Mcp => {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(ctxgraph_mcp::serve_stdio(setup))
                .map_err(|err| anyhow::anyhow!(err))?;
        }
        Command::Index => index(&setup)?,
        Command::Purge(args) => {
            let scope = if let Some(source) = args.source {
                PurgeScope::Source(SourceId(source))
            } else if let Some(session) = args.session {
                PurgeScope::Session(session)
            } else if args.this_project {
                PurgeScope::Project(setup.project_root.clone())
            } else {
                PurgeScope::All
            };
            let removed = setup.open_store()?.purge(&scope)?;
            println!("removed {removed} stored output(s)");
        }
        Command::Config(ConfigCommand::Show) => {
            for (key, value, source) in setup.resolved.entries() {
                println!("{key} = {value}  # {source}");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn settings_path(scope: Scope, project: Option<PathBuf>) -> Result<PathBuf> {
    if let Scope::User = scope {
        let dir = match std::env::var_os(CLAUDE_CONFIG_DIR) {
            Some(dir) => PathBuf::from(dir),
            None => directories::BaseDirs::new()
                .context("cannot determine the home directory")?
                .home_dir()
                .join(".claude"),
        };
        return Ok(dir.join("settings.json"));
    }
    let cwd = std::env::current_dir().context("cannot read the working directory")?;
    let root = project_root(project, None, cwd);
    let file = match scope {
        Scope::Project => "settings.json",
        Scope::Local | Scope::User => "settings.local.json",
    };
    Ok(root.join(".claude").join(file))
}

fn setup(project: Option<PathBuf>, args: &SetupArgs) -> Result<()> {
    use ctxgraph_host_claude::settings::{Backups, Event, Removal, install, uninstall};

    let settings = match &args.settings {
        Some(path) => path.clone(),
        None => settings_path(args.scope, project)?,
    };
    let backups = Backups::new(paths()?.state_dir.join("claude-code-backups"));
    if args.remove {
        match uninstall(&settings, &backups)? {
            Removal::Restored => println!(
                "Removed ctxgraph from {}; the file is back to its original content.",
                settings.display()
            ),
            Removal::EntriesRemoved { backup } => println!(
                "Removed ctxgraph's hooks from {}. The file changed after setup, so the \
                 original was not restored; its backup is at {}.",
                settings.display(),
                backup.display()
            ),
            Removal::NothingToDo => println!("No ctxgraph hooks in {}.", settings.display()),
        }
        println!(
            "If you added the MCP server, remove it with: claude mcp remove ctxgraph --scope {}",
            mcp_scope(args.scope)
        );
        return Ok(());
    }
    let binary = match &args.binary {
        Some(path) => path.clone(),
        None => std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .context("cannot locate the ctxgraph executable; pass --binary")?,
    };
    let mut events = vec![Event::PostToolUse, Event::SessionStart];
    if args.pre_tool_use {
        events.push(Event::PreToolUse);
    }
    install(&settings, &backups, &binary, &events)?;
    println!(
        "Installed the ctxgraph hooks into {} (runs {}).",
        settings.display(),
        binary.display()
    );
    // Claude Code keeps MCP servers in its own state file, which it rewrites
    // while running; its CLI is the safe way to change that file.
    println!(
        "To add the MCP server (output retrieval and graph queries), run:\n  \
         claude mcp add --scope {} ctxgraph -- {} mcp",
        mcp_scope(args.scope),
        shell_word(&binary.to_string_lossy())
    );
    Ok(())
}

/// The `claude mcp add --scope` value matching a settings scope.
fn mcp_scope(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "user",
        Scope::Project => "project",
        Scope::Local => "local",
    }
}

/// Quotes a path for a copy-pasted shell command when it has spaces.
fn shell_word(text: &str) -> String {
    if text.contains(char::is_whitespace) {
        format!("\"{text}\"")
    } else {
        text.to_owned()
    }
}

/// How long `daemon status` and `daemon stop` wait for an answer.
const DAEMON_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// How long `daemon stop` waits for the process to release its lock.
const DAEMON_STOP_WAIT: Duration = Duration::from_secs(15);

fn daemon(setup: &Setup, command: &DaemonCommand) -> Result<ExitCode> {
    use ctxgraph_daemon::client::{CallError, call};
    use ctxgraph_daemon::endpoint::Endpoint;
    use ctxgraph_daemon::handler::EngineHandler;
    use ctxgraph_daemon::protocol::{
        BinaryIdentity, Envelope, PROTOCOL_VERSION, Request, Response,
    };
    use ctxgraph_daemon::server::{Exit, run};

    let endpoint = Endpoint::for_paths(&setup.paths);
    let identity = BinaryIdentity::current().context("cannot identify this executable")?;
    let ask = |request: Request| {
        call(
            &endpoint,
            &Envelope {
                protocol: PROTOCOL_VERSION,
                identity: identity.clone(),
                request,
            },
            DAEMON_COMMAND_TIMEOUT,
        )
    };
    match command {
        DaemonCommand::Run => {
            let idle = Duration::from_secs(setup.resolved.config.daemon.idle_secs);
            let handler = std::sync::Arc::new(EngineHandler::new(setup.paths.clone()));
            let exit = run(&endpoint, identity.clone(), handler, idle)?;
            if exit == Exit::AlreadyRunning {
                eprintln!("A daemon is already running for this data home.");
            }
            Ok(ExitCode::SUCCESS)
        }
        DaemonCommand::Status => match ask(Request::Status) {
            Ok(Response::Status(status)) => {
                println!("pid:      {}", status.pid);
                println!("binary:   {}", status.identity.path.display());
                println!("requests: {}", status.requests);
                println!("socket:   {}", endpoint.address.display());
                for project in &status.projects {
                    println!("project:  {}", project.display());
                }
                Ok(ExitCode::SUCCESS)
            }
            Ok(Response::Refused { reason }) => {
                println!("A daemon of another build is running: {reason}");
                Ok(ExitCode::FAILURE)
            }
            Ok(other) => bail!("unexpected daemon answer {other:?}"),
            Err(CallError::NotRunning) => {
                println!("No daemon is running.");
                Ok(ExitCode::FAILURE)
            }
            Err(err) => bail!("{err}"),
        },
        DaemonCommand::Stop => match ask(Request::Stop) {
            Ok(Response::Stopping) => {
                let deadline = Instant::now() + DAEMON_STOP_WAIT;
                while Instant::now() < deadline {
                    if matches!(ask(Request::Status), Err(CallError::NotRunning)) {
                        println!("The daemon stopped.");
                        return Ok(ExitCode::SUCCESS);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                bail!("the daemon did not stop within {DAEMON_STOP_WAIT:?}")
            }
            Ok(Response::Refused { reason }) => {
                bail!("a daemon of another build is running and was not stopped: {reason}")
            }
            Ok(other) => bail!("unexpected daemon answer {other:?}"),
            Err(CallError::NotRunning) => {
                println!("No daemon is running.");
                Ok(ExitCode::SUCCESS)
            }
            Err(err) => bail!("{err}"),
        },
    }
}

fn graph(setup: &Setup, command: GraphCommand) -> Result<String> {
    let kinds = |names: &[String]| -> Vec<EdgeKind> {
        names.iter().map(|k| EdgeKind::from_name(k)).collect()
    };
    Ok(match command {
        GraphCommand::Node { name, limit } => ops::graph_node(setup, &name, limit)?,
        GraphCommand::Neighbors {
            node,
            direction,
            kinds: names,
            limit,
        } => ops::graph_neighbors(setup, &node, direction.into(), &kinds(&names), limit)?,
        GraphCommand::Path {
            from,
            to,
            direction,
            kinds: names,
            max_depth,
        } => ops::graph_path(
            setup,
            &from,
            &to,
            &PathOptions {
                direction: direction.into(),
                kinds: kinds(&names),
                max_depth,
                ..PathOptions::default()
            },
        )?,
        GraphCommand::Outline { path } => ops::graph_outline(setup, &path)?,
        GraphCommand::Community { path, limit } => ops::graph_community(setup, &path, limit)?,
        GraphCommand::Overview { limit } => ops::graph_overview(setup, limit)?,
    })
}

fn index(setup: &Setup) -> Result<()> {
    match setup.index(&setup.registries()?)? {
        IndexRun::Finished(report, enrichments) => {
            println!(
                "Indexed {}: {} files scanned, {} extracted, {} unchanged, {} removed, {} skipped.",
                setup.project_root.display(),
                report.scanned,
                report.extracted,
                report.unchanged,
                report.removed,
                report.skipped
            );
            for (path, error) in &report.errors {
                println!("error: {}: {error}", path.display());
            }
            for (enricher, outcome) in &enrichments {
                println!("enricher {enricher}: {outcome}");
            }
        }
        IndexRun::AlreadyRunning(progress) => println!(
            "An indexer is already running for {}: {} of {} files.",
            setup.project_root.display(),
            progress.done,
            progress.total
        ),
    }
    Ok(())
}

/// Prints one line per check; exits 1 if any check fails.
fn doctor(project: Option<PathBuf>) -> ExitCode {
    let mut failed = false;
    let mut report = |name: &str, outcome: Result<String>| match outcome {
        Ok(detail) => println!("ok    {name}: {detail}"),
        Err(err) => {
            failed = true;
            println!("FAIL  {name}: {err:#}");
        }
    };
    report("version", Ok(env!("CARGO_PKG_VERSION").to_owned()));
    let setup = load(project, None);
    match &setup {
        Ok(setup) => {
            report("project root", Ok(setup.project_root.display().to_string()));
            for file in &setup.files {
                let state = if file.found { "found" } else { "not present" };
                report("config", Ok(format!("{} ({state})", file.source)));
            }
            report("configuration", Ok("valid".to_owned()));
            report(
                "database",
                setup
                    .open_store()
                    .and_then(|store| store.stats())
                    .map(|stats| {
                        format!(
                            "{} ({} sources)",
                            setup.database_path().display(),
                            stats.sources
                        )
                    })
                    .map_err(Into::into),
            );
            report(
                "error log",
                Ok(setup.error_log_path().display().to_string()),
            );
            report(
                "extractors",
                setup
                    .registries()
                    .and_then(|registries| setup.extractors(&registries))
                    .and_then(|extractors| {
                        extractors.iter().try_for_each(|e| e.prepare())?;
                        Ok(extractors
                            .iter()
                            .map(|e| e.language().to_owned())
                            .collect::<Vec<_>>()
                            .join(", "))
                    })
                    .map_err(Into::into),
            );
            report(
                "pipeline",
                setup
                    .registries()
                    .and_then(|registries| setup.engine(CLAUDE_CODE_HOST, registries))
                    .and_then(|engine| engine.prepare().map(|()| format!("{engine:?}")))
                    .map_err(Into::into),
            );
        }
        Err(err) => report("configuration", Err(anyhow::anyhow!("{err:#}"))),
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
