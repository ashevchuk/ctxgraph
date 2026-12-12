//! The `ctxgraph` command-line tool.

use std::io::{Read as _, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use ctxgraph_core::event::HookKind;
use ctxgraph_core::output::{LineRange, PurgeScope, SearchMode, SearchQuery, SourceId};
use ctxgraph_core::traits::OutputStore;
use ctxgraph_engine::setup::{HOME_ENV, env_vars, project_root};
use ctxgraph_engine::{
    ErrorSink, FileErrorLog, HookContext, Paths, Registries, Setup, run_fail_open,
};

/// Claude Code tells hooks the project root through this variable.
const CLAUDE_PROJECT_DIR: &str = "CLAUDE_PROJECT_DIR";
const CLAUDE_CODE_HOST: &str = "claude-code";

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
        event: HookEvent,
    },
    /// Search stored outputs.
    Search {
        text: String,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long, value_enum, default_value_t = Mode::Auto)]
        mode: Mode,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Print lines of a stored output.
    Show {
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
    /// Delete stored outputs.
    Purge(PurgeArgs),
    /// Inspect configuration.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Check paths, configuration, database and pipeline.
    Doctor,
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
    #[arg(long)]
    source: Option<String>,
    #[arg(long)]
    session: Option<String>,
    /// Everything stored for the project root.
    #[arg(long)]
    this_project: bool,
    #[arg(long)]
    all: bool,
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
    let announced = (host == CLAUDE_CODE_HOST)
        .then(|| std::env::var_os(CLAUDE_PROJECT_DIR).map(PathBuf::from))
        .flatten();
    let setup = match catch_unwind(AssertUnwindSafe(|| load(project, announced))) {
        Ok(Ok(setup)) => setup,
        Ok(Err(err)) => {
            default_log.record(&format!("{label}: {err:#}"));
            return;
        }
        Err(_) => {
            default_log.record(&format!("{label}: panic while loading configuration"));
            return;
        }
    };

    let sink = FileErrorLog::new(setup.error_log_path());
    let deadline = Duration::from_millis(setup.resolved.config.hook.deadline_ms);
    let host = host.to_owned();
    // The root as `Setup` resolved it (canonical), so stored outputs match
    // what `purge --this-project` and other commands compute.
    let context = HookContext {
        project_dir: Some(setup.project_root.clone()),
    };
    let output = run_fail_open(&label, deadline, &sink, move || {
        let engine = setup.engine(&host, Registries::with_builtins())?;
        engine.handle(event.into(), &payload, &context)
    });
    if let Some(output) = output {
        let mut stdout = std::io::stdout().lock();
        // A host that stopped reading gets the original output anyway.
        let _ = stdout.write_all(output.as_bytes());
        let _ = stdout.flush();
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    if let Command::Doctor = cli.command {
        return Ok(doctor(cli.project));
    }
    let setup = load(cli.project, None)?;
    match cli.command {
        Command::Hook { .. } | Command::Doctor => unreachable!("handled before"),
        Command::Search {
            text,
            source,
            session,
            mode,
            limit,
        } => {
            let hits = setup.open_store()?.search(&SearchQuery {
                text,
                mode: match mode {
                    Mode::Auto => SearchMode::Auto,
                    Mode::Words => SearchMode::Words,
                    Mode::Substring => SearchMode::Substring,
                },
                source: source.map(SourceId),
                session_id: session,
                limit,
            })?;
            if hits.is_empty() {
                println!("No matches.");
            }
            for hit in hits {
                println!(
                    "{}:{}  {}",
                    hit.source.0,
                    hit.lines.first,
                    hit.snippet.replace('\n', " ")
                );
            }
        }
        Command::Show { source, lines, raw } => {
            let store = setup.open_store()?;
            let id = SourceId(source);
            if store.meta(&id)?.is_none() {
                bail!("no stored output with id {}", id.0);
            }
            let range = match lines.as_deref() {
                Some(text) => parse_range(text)?,
                None => LineRange {
                    first: 1,
                    last: u64::MAX,
                },
            };
            for (number, line) in (range.first..).zip(store.lines(&id, range)?) {
                if raw {
                    println!("{line}");
                } else {
                    println!("{number:>6}  {line}");
                }
            }
        }
        Command::Stats => {
            let stats = setup.open_store()?.stats()?;
            println!("database: {}", setup.database_path().display());
            println!("sources:  {}", stats.sources);
            println!("chunks:   {}", stats.chunks);
            println!("bytes:    {}", stats.stored_bytes);
        }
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

fn parse_range(text: &str) -> Result<LineRange> {
    let parse = |s: &str| -> Result<u64> {
        let n: u64 = s
            .trim()
            .parse()
            .with_context(|| format!("invalid line number {s:?}"))?;
        if n == 0 {
            bail!("line numbers start at 1");
        }
        Ok(n)
    };
    let range = if let Some((first, last)) = text.split_once('-') {
        LineRange {
            first: parse(first)?,
            last: parse(last)?,
        }
    } else {
        let line = parse(text)?;
        LineRange {
            first: line,
            last: line,
        }
    };
    if range.last < range.first {
        bail!("line range {text:?} ends before it starts");
    }
    Ok(range)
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
                "pipeline",
                setup
                    .engine(CLAUDE_CODE_HOST, Registries::with_builtins())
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
