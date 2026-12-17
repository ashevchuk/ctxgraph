use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ctxgraph_core::config::{ActionSpec, ClassifierRule, Config, PolicyRule};
use ctxgraph_core::event::{Action, HookEvent, HookKind, OutlineFallback};
use ctxgraph_core::output::{
    LineRange, NewSource, PurgeScope, SearchHit, SearchQuery, SourceId, SourceMeta, StoreStats,
    StoredOutput,
};
use ctxgraph_core::signal::Severity;
use ctxgraph_core::traits::{OutputStore, Policy};
use ctxgraph_core::{Error, Result};
use ctxgraph_engine::{
    Engine, ErrorSink, HookContext, Registries, StoreFactory, Triage, run_fail_open,
};
use ctxgraph_store::{SqliteOutputStore, StoreOptions};
use serde_json::{Value, json};

fn big_output() -> String {
    let mut out = String::new();
    for i in 1..=400 {
        match i {
            50 | 150 | 250 => writeln!(out, "error[E0308]: mismatched types #{i}").unwrap(),
            120 => out.push_str("warning: unused variable: `x`\n"),
            300 => out.push_str("LINT[W7] trailing comma\n"),
            _ => writeln!(out, "   Compiling crate{i} v0.1.0").unwrap(),
        }
    }
    out
}

/// The defaults with a threshold that [`big_output`] (12 KB) exceeds.
fn test_config() -> Config {
    let mut config = Config::default();
    config.output.trim_threshold_bytes = 8 * 1024;
    config
}

fn bash(command: &str, stdout: &str) -> Vec<u8> {
    json!({
        "session_id": "s-1",
        "transcript_path": "/nonexistent/s-1.jsonl",
        "cwd": "/work",
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": command, "description": "Build the workspace"},
        "tool_response": {
            "stdout": stdout, "stderr": "", "interrupted": false,
            "isImage": false, "noOutputExpected": false
        },
        "tool_use_id": "toolu_1"
    })
    .to_string()
    .into_bytes()
}

fn mcp(tool: &str, text: &str) -> Vec<u8> {
    json!({
        "session_id": "s-1", "cwd": "/work", "tool_name": tool,
        "tool_input": {}, "tool_response": [{"type": "text", "text": text}]
    })
    .to_string()
    .into_bytes()
}

struct Setup {
    _dir: tempfile::TempDir,
    db: PathBuf,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("output.sqlite");
        Self { _dir: dir, db }
    }

    fn store(&self) -> StoreFactory {
        let db = self.db.clone();
        Box::new(move || {
            Ok(
                Box::new(SqliteOutputStore::open(&db, &StoreOptions::default())?)
                    as Box<dyn OutputStore>,
            )
        })
    }

    fn engine(&self, config: &Config) -> Engine {
        Engine::assemble(
            config,
            Registries::with_builtins(),
            "claude-code",
            self.store(),
        )
        .unwrap()
    }

    fn stored_sources(&self) -> u64 {
        SqliteOutputStore::open(&self.db, &StoreOptions::default())
            .unwrap()
            .stats()
            .unwrap()
            .sources
    }
}

fn post(engine: &Engine, payload: &[u8]) -> Option<Value> {
    engine
        .handle(HookKind::PostToolUse, payload, &HookContext::default())
        .unwrap()
        .map(|out| serde_json::from_str(&out).unwrap())
}

fn rule(tools: &[&str], command: Option<&str>, action: ActionSpec) -> PolicyRule {
    PolicyRule {
        name: None,
        tools: tools.iter().map(|t| (*t).to_owned()).collect(),
        command: command.map(str::to_owned),
        except_command: None,
        paths: Vec::new(),
        without_input: Vec::new(),
        min_output_bytes: None,
        persisted: None,
        action,
    }
}

#[test]
fn large_output_is_trimmed_stored_and_replaced_with_a_manifest() {
    let setup = Setup::new();
    let engine = setup.engine(&Config::default());
    let output = big_output().repeat(2);
    let answer = post(&engine, &bash("cargo build", &output)).expect("a replacement");

    let stdout = answer["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!(stdout.contains("[ctxgraph] Output trimmed"), "{stdout}");
    assert!(stdout.contains("ctxgraph show 1 --lines A-B"), "{stdout}");
    assert!(
        stdout.contains("error[E0308]: mismatched types #50"),
        "{stdout}"
    );
    assert!(stdout.len() < output.len() / 2);
    assert_eq!(setup.stored_sources(), 1);
}

#[test]
fn output_below_the_threshold_passes_untouched_and_is_not_stored() {
    let setup = Setup::new();
    let engine = setup.engine(&test_config());
    assert_eq!(post(&engine, &bash("ls", "a\nb\n")), None);
    assert_eq!(setup.stored_sources(), 0);
}

#[test]
fn pass_rule_lets_large_output_through() {
    let setup = Setup::new();
    let mut config = test_config();
    config
        .policy
        .insert(0, rule(&["Bash"], Some("^cargo "), ActionSpec::Pass));
    let engine = setup.engine(&config);
    assert_eq!(post(&engine, &bash("cargo build", &big_output())), None);
    // A command the rule does not match falls through to the trim rule.
    assert!(post(&engine, &bash("make", &big_output())).is_some());
}

#[test]
fn deny_redirect_denies_pre_tool_use_only() {
    let setup = Setup::new();
    let config = Config {
        policy: vec![rule(
            &["Bash"],
            Some("^find "),
            ActionSpec::DenyRedirect {
                message: "use ctxgraph search".into(),
            },
        )],
        ..test_config()
    };
    let engine = setup.engine(&config);
    let payload = bash("find / -name x", "");
    let answer: Value = serde_json::from_str(
        &engine
            .handle(HookKind::PreToolUse, &payload, &HookContext::default())
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(
        answer["hookSpecificOutput"]["permissionDecisionReason"],
        "use ctxgraph search"
    );
    assert_eq!(post(&engine, &payload), None);
}

#[test]
fn outline_without_graph_lookup_falls_back_to_trimming() {
    let setup = Setup::new();
    let config = Config {
        policy: vec![rule(
            &["Bash"],
            None,
            ActionSpec::Outline {
                fallback: OutlineFallback::Trim,
            },
        )],
        ..test_config()
    };
    let engine = setup.engine(&config);
    let answer = post(&engine, &bash("cat big.rs", &big_output())).expect("a replacement");
    let stdout = answer["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!(stdout.contains("[ctxgraph] Output trimmed"), "{stdout}");
}

#[test]
fn ctxgraph_own_commands_and_tools_are_never_trimmed() {
    let setup = Setup::new();
    let engine = setup.engine(&test_config());
    for command in [
        "ctxgraph show 1 --lines 1-400",
        "  /usr/local/bin/ctxgraph search error",
    ] {
        assert_eq!(
            post(&engine, &bash(command, &big_output())),
            None,
            "{command}"
        );
    }
    for tool in [
        "mcp__ctxgraph__output_show",
        "mcp__plugin_ctxgraph__output_show",
    ] {
        assert_eq!(post(&engine, &mcp(tool, &big_output())), None, "{tool}");
    }
    // Mentioning ctxgraph is not enough to be exempt.
    assert!(
        post(
            &engine,
            &bash("cargo build 2>&1 | tee ctxgraph.log", &big_output())
        )
        .is_some()
    );
    assert!(post(&engine, &mcp("mcp__other__fetch", &big_output())).is_some());
    assert_eq!(setup.stored_sources(), 2);
}

#[test]
fn output_that_fits_the_budget_completely_is_allowed() {
    let setup = Setup::new();
    let mut config = test_config();
    config.output.selection_budget_bytes = 1_000_000;
    let engine = setup.engine(&config);
    assert_eq!(post(&engine, &bash("cargo build", &big_output())), None);
}

#[test]
fn configured_classifier_signals_reach_the_manifest() {
    let setup = Setup::new();
    let mut config = test_config();
    config.classifier.push(ClassifierRule {
        name: "my-lint".into(),
        pattern: r"^LINT\[".into(),
        tools: vec!["*".into()],
        command: None,
        kind: "lint-finding".into(),
        severity: Severity::Warning,
        fallback: false,
    });
    config.output.classifiers = vec!["my-lint".into(), "cargo".into()];
    // No room for any line: every signal must be counted in the manifest.
    config.output.selection_budget_bytes = 1;
    let engine = setup.engine(&config);
    let answer = post(&engine, &bash("cargo build", &big_output())).unwrap();
    let stdout = answer["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!(
        stdout.contains("lint-finding: 1 (lines 300-300)"),
        "{stdout}"
    );
    assert!(stdout.contains("error: 3 (lines 50-250)"), "{stdout}");
}

#[derive(Debug)]
struct AlwaysPass;

impl Policy for AlwaysPass {
    fn name(&self) -> &'static str {
        "always-pass"
    }

    fn evaluate(&self, _: &HookEvent) -> Result<Option<Action>> {
        Ok(Some(Action::Pass))
    }
}

#[test]
fn registered_policies_run_in_the_configured_order() {
    let setup = Setup::new();
    let mut registries = Registries::with_builtins();
    registries
        .policies
        .register("always-pass", Box::new(|_, _| Ok(Box::new(AlwaysPass))));
    let mut config = test_config();
    config.hook.policies = vec!["always-pass".into(), "rules".into()];
    let engine = Engine::assemble(&config, registries, "claude-code", setup.store()).unwrap();
    assert_eq!(post(&engine, &bash("cargo build", &big_output())), None);
}

#[test]
fn configuration_mistakes_name_their_place() {
    let setup = Setup::new();
    let assemble = |config: &Config| {
        Engine::assemble(
            config,
            Registries::with_builtins(),
            "claude-code",
            setup.store(),
        )
        .unwrap_err()
        .to_string()
    };

    let mut config = test_config();
    config.output.selector = "fancy".into();
    let err = assemble(&config);
    assert!(
        err.contains("unknown selector \"fancy\"") && err.contains("default"),
        "{err}"
    );

    let mut config = test_config();
    let mut options = toml::Table::new();
    options.insert("bogus".into(), toml::Value::Integer(1));
    config
        .components
        .entry("selector".into())
        .or_default()
        .insert("default".into(), options);
    let err = assemble(&config);
    assert!(
        err.contains("[components.selector.default]") && err.contains("bogus"),
        "{err}"
    );

    let config = Config {
        policy: vec![rule(&["Bash"], Some("("), ActionSpec::Pass)],
        ..test_config()
    };
    let err = assemble(&config);
    assert!(err.contains("policy rule #1"), "{err}");
}

#[test]
fn component_options_reach_the_implementation() {
    let setup = Setup::new();
    let mut config = test_config();
    let mut options = toml::Table::new();
    options.insert("max_text_chars".into(), toml::Value::Integer(5));
    config
        .components
        .entry("renderer".into())
        .or_default()
        .insert("default".into(), options);
    config.output.selection_budget_bytes = 100;
    let engine = setup.engine(&config);
    let answer = post(&engine, &bash("cargo build", &big_output())).unwrap();
    let stdout = answer["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!(stdout.contains("first: error…"), "{stdout}");
}

#[derive(Default, Clone)]
struct MemorySink(Arc<Mutex<Vec<String>>>);

impl ErrorSink for MemorySink {
    fn record(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

impl MemorySink {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[derive(Clone, Copy)]
enum Fault {
    Fail,
    Slow,
    Panic,
}

struct FaultyStore(Fault);

impl OutputStore for FaultyStore {
    fn put(&self, _: &NewSource<'_>) -> Result<SourceId> {
        match self.0 {
            Fault::Fail => Err(Error::Storage("disk full".into())),
            Fault::Slow => {
                std::thread::sleep(Duration::from_secs(2));
                Ok(SourceId("1".into()))
            }
            Fault::Panic => panic!("store exploded"),
        }
    }
    fn meta(&self, _: &SourceId) -> Result<Option<SourceMeta>> {
        unreachable!()
    }
    fn session_outputs(&self, _: &str) -> Result<Vec<StoredOutput>> {
        unreachable!()
    }
    fn search(&self, _: &SearchQuery) -> Result<Vec<SearchHit>> {
        unreachable!()
    }
    fn lines(&self, _: &SourceId, _: LineRange) -> Result<Vec<String>> {
        unreachable!()
    }
    fn stats(&self) -> Result<StoreStats> {
        unreachable!()
    }
    fn purge(&self, _: &PurgeScope) -> Result<u64> {
        unreachable!()
    }
}

fn fail_open_with(fault: Fault, deadline: Duration) -> (Option<String>, Vec<String>) {
    let engine = Engine::assemble(
        &test_config(),
        Registries::with_builtins(),
        "claude-code",
        Box::new(move || Ok(Box::new(FaultyStore(fault)) as Box<dyn OutputStore>)),
    )
    .unwrap();
    let sink = MemorySink::default();
    let payload = bash("cargo build", &big_output());
    let output = run_fail_open("claude-code PostToolUse", deadline, &sink, move || {
        engine.handle(HookKind::PostToolUse, &payload, &HookContext::default())
    });
    (output, sink.lines())
}

#[test]
fn store_failure_allows_and_logs_one_line() {
    let (output, lines) = fail_open_with(Fault::Fail, Duration::from_secs(10));
    assert_eq!(output, None);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("disk full"), "{lines:?}");
}

#[test]
fn missed_deadline_allows_and_logs_one_line() {
    let (output, lines) = fail_open_with(Fault::Slow, Duration::from_millis(100));
    assert_eq!(output, None);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("deadline of 100 ms exceeded"),
        "{lines:?}"
    );
}

#[test]
fn panic_allows_and_logs_one_line() {
    let (output, lines) = fail_open_with(Fault::Panic, Duration::from_secs(10));
    assert_eq!(output, None);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("panic: store exploded"), "{lines:?}");
}

#[test]
fn file_error_log_appends_single_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path: &Path = &dir.path().join("logs/errors.log");
    let log = ctxgraph_engine::FileErrorLog::new(path);
    log.record("first\nwith newline");
    log.record("second");
    let text = std::fs::read_to_string(path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].ends_with("first with newline"));
    assert!(lines[1].ends_with("second"));
}

fn counting_factory(opened: Arc<Mutex<u32>>, fails: bool) -> StoreFactory {
    Box::new(move || {
        *opened.lock().unwrap() += 1;
        if fails {
            Err(Error::Storage("cannot open database".into()))
        } else {
            Ok(Box::new(FaultyStore(Fault::Fail)) as Box<dyn OutputStore>)
        }
    })
}

#[test]
fn small_outputs_never_open_the_store() {
    let opened = Arc::new(Mutex::new(0));
    let engine = Engine::assemble(
        &test_config(),
        Registries::with_builtins(),
        "claude-code",
        counting_factory(opened.clone(), false),
    )
    .unwrap();
    for _ in 0..3 {
        assert_eq!(post(&engine, &bash("ls", "a\nb\n")), None);
    }
    assert_eq!(*opened.lock().unwrap(), 0);
}

#[test]
fn prepare_builds_lazy_parts_and_reports_their_errors() {
    let opened = Arc::new(Mutex::new(0));
    let engine = Engine::assemble(
        &test_config(),
        Registries::with_builtins(),
        "claude-code",
        counting_factory(opened.clone(), true),
    )
    .unwrap();
    let err = engine.prepare().unwrap_err();
    assert!(err.to_string().contains("cannot open database"), "{err}");
    assert_eq!(*opened.lock().unwrap(), 1);
}

#[test]
fn unknown_classifier_is_reported_at_assembly() {
    let setup = Setup::new();
    let mut config = test_config();
    config.output.classifiers = vec!["cargo".into(), "nope".into()];
    let err = Engine::assemble(
        &config,
        Registries::with_builtins(),
        "claude-code",
        setup.store(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("unknown classifier \"nope\""), "{err}");
}

struct CountingStart(Arc<Mutex<u32>>);

impl ctxgraph_engine::SessionStartAction for CountingStart {
    fn run(&self, event: &HookEvent) -> Result<()> {
        assert_eq!(event.kind, HookKind::SessionStart);
        *self.0.lock().unwrap() += 1;
        Ok(())
    }
}

fn session_start_payload() -> Vec<u8> {
    json!({"session_id": "s-1", "cwd": "/work", "hook_event_name": "SessionStart", "source": "startup"})
        .to_string()
        .into_bytes()
}

#[test]
fn session_start_runs_the_action_only_when_enabled() {
    for (enabled, expected) in [(true, 1), (false, 0)] {
        let setup = Setup::new();
        let mut config = test_config();
        config.graph.index_on_session_start = enabled;
        let runs = Arc::new(Mutex::new(0));
        let engine = Engine::assemble(
            &config,
            Registries::with_builtins(),
            "claude-code",
            setup.store(),
        )
        .unwrap()
        .with_session_start(Box::new(CountingStart(runs.clone())));
        let out = engine
            .handle(
                HookKind::SessionStart,
                &session_start_payload(),
                &HookContext::default(),
            )
            .unwrap();
        assert_eq!(out, None);
        assert_eq!(*runs.lock().unwrap(), expected, "enabled = {enabled}");
    }
}

fn extract_rust(config: &Config, source: &str) -> Result<Vec<(String, String)>> {
    let extractor = Registries::with_builtins()
        .extractors
        .build("rust", config)?;
    let graph = extractor.extract(Path::new("src/a.rs"), source.as_bytes())?;
    Ok(graph
        .nodes
        .into_iter()
        .skip(1)
        .map(|n| (n.kind.to_string(), n.qualified_name))
        .collect())
}

fn with_extractor_option(key: &str, path: &Path) -> Config {
    let mut config = test_config();
    let mut table = toml::Table::new();
    table.insert(
        key.into(),
        toml::Value::String(path.to_string_lossy().into_owned()),
    );
    config
        .components
        .entry("extractor".into())
        .or_default()
        .insert("rust".into(), table);
    config
}

#[test]
fn extractor_queries_can_be_extended_or_replaced_from_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let source = "struct S;\nfn f() { let x = 1; }\n";
    assert_eq!(
        extract_rust(&test_config(), source).unwrap(),
        vec![("type".into(), "S".into()), ("function".into(), "f".into())]
    );

    let extra = dir.path().join("extra.scm");
    std::fs::write(
        &extra,
        "(let_declaration pattern: (identifier) @name) @definition.variable\n",
    )
    .unwrap();
    let extended =
        extract_rust(&with_extractor_option("extra_query_file", &extra), source).unwrap();
    assert!(
        extended.contains(&("variable".into(), "f::x".into())),
        "{extended:?}"
    );

    let only = dir.path().join("only.scm");
    std::fs::write(
        &only,
        "(function_item name: (identifier) @name) @definition.function\n",
    )
    .unwrap();
    assert_eq!(
        extract_rust(&with_extractor_option("query_file", &only), source).unwrap(),
        vec![("function".into(), "f".into())]
    );

    let err = extract_rust(
        &with_extractor_option("query_file", &dir.path().join("missing.scm")),
        source,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("[components.extractor.rust]"), "{err}");
}

struct RecordingUpdate(Arc<Mutex<Vec<PathBuf>>>);

impl ctxgraph_engine::GraphUpdate for RecordingUpdate {
    fn file_changed(&self, path: &Path) -> Result<()> {
        self.0.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }
}

fn tool_payload(tool: &str, input: &Value) -> Vec<u8> {
    json!({
        "session_id": "s-1", "cwd": "/work", "tool_name": tool,
        "tool_input": input, "tool_response": {"type": "update"}
    })
    .to_string()
    .into_bytes()
}

#[test]
fn files_changed_by_update_tools_reach_the_graph_update() {
    let setup = Setup::new();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let engine = setup
        .engine(&test_config())
        .with_graph_update(Box::new(RecordingUpdate(recorded.clone())));
    let cases = [
        (
            "Edit",
            json!({"file_path": "/work/src/a.rs", "old_string": "a", "new_string": "b"}),
        ),
        (
            "Write",
            json!({"file_path": "src/b.rs", "content": "fn b() {}"}),
        ),
        (
            "NotebookEdit",
            json!({"notebook_path": "/work/n.ipynb", "new_source": "x"}),
        ),
        (
            "Bash",
            json!({"command": "touch c.rs", "file_path": "/work/c.rs"}),
        ),
        ("Read", json!({"file_path": "/work/d.rs"})),
    ];
    for (tool, input) in cases {
        engine
            .handle(
                HookKind::PostToolUse,
                &tool_payload(tool, &input),
                &HookContext::default(),
            )
            .unwrap();
        engine
            .handle(
                HookKind::PreToolUse,
                &tool_payload(tool, &input),
                &HookContext::default(),
            )
            .unwrap();
    }
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![
            PathBuf::from("/work/src/a.rs"),
            PathBuf::from("/work/src/b.rs"),
            PathBuf::from("/work/n.ipynb"),
        ]
    );
}

#[test]
fn update_tools_can_be_configured_away() {
    let setup = Setup::new();
    let mut config = test_config();
    config.graph.update_tools.clear();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let engine = setup
        .engine(&config)
        .with_graph_update(Box::new(RecordingUpdate(recorded.clone())));
    engine
        .handle(
            HookKind::PostToolUse,
            &tool_payload("Edit", &json!({"file_path": "/work/a.rs"})),
            &HookContext::default(),
        )
        .unwrap();
    assert_eq!(*recorded.lock().unwrap(), Vec::<PathBuf>::new());
}

#[test]
fn triage_answers_only_calls_that_do_nothing_and_never_opens_the_store() {
    let opened = Arc::new(Mutex::new(0));
    let config = Config {
        policy: vec![
            rule(
                &["Bash"],
                Some("^find "),
                ActionSpec::DenyRedirect {
                    message: "use ctxgraph search".into(),
                },
            ),
            rule(
                &["Bash"],
                Some("^cat "),
                ActionSpec::Outline {
                    fallback: OutlineFallback::Trim,
                },
            ),
        ]
        .into_iter()
        .chain(test_config().policy)
        .collect(),
        ..test_config()
    };
    let engine = Engine::assemble(
        &config,
        Registries::with_builtins(),
        "claude-code",
        counting_factory(opened.clone(), false),
    )
    .unwrap();
    let triage = |kind, payload: &[u8]| {
        engine
            .triage(kind, payload, &HookContext::default())
            .unwrap()
    };
    let edit = tool_payload("Edit", &json!({"file_path": "/work/a.rs"}));

    let passing = [
        (HookKind::PostToolUse, bash("ls", "a\nb\n")),
        (HookKind::PreToolUse, bash("cargo build", "")),
        (HookKind::PostToolUse, bash("find / -name x", "")),
        (HookKind::PreToolUse, bash("cat big.rs", "")),
        (HookKind::PreToolUse, edit.clone()),
        (
            HookKind::PostToolUse,
            tool_payload("Read", &json!({"file_path": "/work/a.rs"})),
        ),
    ];
    for (kind, payload) in &passing {
        let expected = engine
            .handle(*kind, payload, &HookContext::default())
            .unwrap();
        assert_eq!(triage(*kind, payload), Triage::PassThrough(expected));
    }

    let working = [
        (HookKind::PostToolUse, bash("make", &big_output())),
        (HookKind::PreToolUse, bash("find / -name x", "")),
        (HookKind::PostToolUse, bash("cat big.rs", &big_output())),
        (HookKind::PostToolUse, edit),
        (HookKind::SessionStart, session_start_payload()),
    ];
    for (kind, payload) in &working {
        assert_eq!(triage(*kind, payload), Triage::Work, "{kind:?}");
    }
    assert_eq!(*opened.lock().unwrap(), 0);
}

/// Whether the default rules act on `command` printing `stdout`.
fn default_rules_trim(command: &str, stdout: &str) -> bool {
    let setup = Setup::new();
    post(&setup.engine(&Config::default()), &bash(command, stdout)).is_some()
}

#[test]
fn by_default_text_the_agent_asked_for_is_not_trimmed() {
    let output = big_output().repeat(2);
    for command in [
        "cat src/lib.rs",
        "cd app && sed -n 1,400p src/lib.rs",
        "git status; git diff HEAD~1",
        "git -C app show HEAD",
        "cargo test 2>&1 | tail -80",
        "ls\nhead -50 a.txt",
        "sudo cat /var/log/syslog",
        "find . -name '*.rs' | xargs grep -n main",
    ] {
        assert!(!default_rules_trim(command, &output), "{command}");
    }
    for command in [
        "cargo build",
        "make all",
        "git status",
        "./concat.sh",
        "echo category",
        "npm run tail-logs",
        "sed -i s/a/b/ f && make",
    ] {
        assert!(default_rules_trim(command, &output), "{command}");
    }
    // Trimming less than half away is not worth hiding anything.
    assert!(!default_rules_trim("cargo build", &big_output()));
}

#[test]
fn by_default_an_output_the_host_cut_is_shown_at_length() {
    let dir = tempfile::tempdir().unwrap();
    let results = dir.path().join("s-1/tool-results");
    std::fs::create_dir_all(&results).unwrap();
    let full = big_output().repeat(5);
    let saved = results.join("out.txt");
    std::fs::write(&saved, &full).unwrap();
    let mut payload: Value = serde_json::from_slice(&bash("cat build.log", &full[..2000])).unwrap();
    payload["transcript_path"] = json!(dir.path().join("s-1.jsonl"));
    payload["tool_response"]["persistedOutputPath"] = json!(saved);
    payload["tool_response"]["persistedOutputSize"] = json!(full.len());

    let setup = Setup::new();
    let answer = post(
        &setup.engine(&Config::default()),
        payload.to_string().as_bytes(),
    )
    .expect("a replacement");
    let shown = answer["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!((14_000..19_000).contains(&shown.len()), "{}", shown.len());
    assert!(shown.contains("ctxgraph show 1 --lines A-B"), "{shown}");
}

#[test]
fn a_bad_exception_is_reported_when_the_engine_is_prepared() {
    let setup = Setup::new();
    let mut config = Config::default();
    config.policy.truncate(1);
    config.policy[0].name = Some("mine".to_owned());
    config.policy[0].except_command = Some("(".to_owned());
    let err = setup.engine(&config).prepare().unwrap_err().to_string();
    assert!(err.contains("policy rule \"mine\""), "{err}");
}
