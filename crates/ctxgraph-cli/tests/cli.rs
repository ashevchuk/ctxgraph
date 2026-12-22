//! End-to-end: the `ctxgraph` binary fed with recorded Claude Code payloads.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;

fn repo_file(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

fn payload(name: &str) -> Value {
    let path = repo_file(&format!("fixtures/claude-code/{name}"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The recorded Bash payload with a large real `cargo test` log as output.
fn large_bash(command: &str) -> Vec<u8> {
    let log = std::fs::read_to_string(repo_file("fixtures/logs/cargo-test.log")).unwrap();
    let mut p = payload("post-tool-use-bash.json");
    p["tool_input"]["command"] = command.into();
    p["tool_response"]["stdout"] = log.repeat(8).into();
    p.to_string().into_bytes()
}

struct Env {
    _dir: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        Self {
            _dir: dir,
            home,
            project,
        }
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("ctxgraph");
        // These tests check behavior, not speed; a loaded CI runner must not
        // turn a slow hook into a fail-open pass-through. Deadlines have
        // their own tests in the engine.
        // Daemon behavior has its own tests (tests/daemon.rs); here every
        // hook answers in its own process and starts no daemon.
        cmd.env("CTXGRAPH_HOOK__DEADLINE_MS", "60000")
            .env("CTXGRAPH_DAEMON__ENABLED", "false")
            // The recorded logs are between this and the default.
            .env("CTXGRAPH_OUTPUT__TRIM_THRESHOLD_BYTES", "8192")
            .env("CTXGRAPH_HOME", &self.home)
            .env("CLAUDE_PROJECT_DIR", &self.project)
            .current_dir(&self.project);
        cmd
    }

    fn hook(&self, payload: Vec<u8>) -> String {
        let output = self
            .cmd()
            .args(["hook", "claude-code", "post-tool-use"])
            .write_stdin(payload)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(output).unwrap()
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self
            .cmd()
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(output).unwrap()
    }

    fn error_log(&self) -> Vec<String> {
        read_lines(&self.home.join("state/errors.log"))
    }
}

/// Lines of a log file; a missing file has none. Any other read error fails
/// the test instead of looking like an empty log.
fn read_lines(path: &Path) -> Vec<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => panic!("cannot read {}: {err}", path.display()),
    }
}

#[test]
fn hook_trims_and_the_cli_retrieves_what_was_hidden() {
    let env = Env::new();
    let out = env.hook(large_bash("cargo test"));
    let answer: Value = serde_json::from_str(&out).unwrap();
    let stdout = answer["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!(stdout.contains("[ctxgraph] Output trimmed"), "{stdout}");
    assert!(stdout.contains("ctxgraph show 1 --lines A-B"), "{stdout}");
    assert_eq!(env.error_log(), Vec::<String>::new());

    let stats = env.run(&["stats"]);
    assert!(stats.contains("sources:  1"), "{stats}");

    let search = env.run(&["search", "sums_three_wrong", "--limit", "2"]);
    assert!(search.starts_with("1:"), "{search}");

    let shown = env.run(&["show", "1", "--lines", "40-42"]);
    assert_eq!(
        shown,
        "    40  test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n    41  \n    42  error: test failed, to rerun pass `--bin demo`\n"
    );
    let raw = env.run(&["show", "1", "--lines", "42", "--raw"]);
    assert_eq!(raw, "error: test failed, to rerun pass `--bin demo`\n");
}

#[test]
fn small_output_passes_without_any_answer() {
    let env = Env::new();
    let small = serde_json::to_vec(&payload("post-tool-use-bash.json")).unwrap();
    assert_eq!(env.hook(small), "");
    assert!(env.run(&["stats"]).contains("sources:  0"));
}

#[test]
fn ctxgraph_own_commands_are_never_trimmed() {
    let env = Env::new();
    assert_eq!(env.hook(large_bash("ctxgraph show 1 --lines 1-400")), "");
    assert!(env.run(&["stats"]).contains("sources:  0"));
}

#[test]
fn broken_configuration_allows_and_logs_one_line() {
    let env = Env::new();
    std::fs::write(env.project.join(".ctxgraph.toml"), "[hook\n").unwrap();
    assert_eq!(env.hook(large_bash("cargo test")), "");
    let log = env.error_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("project file"), "{log:?}");
}

#[test]
fn unreadable_persisted_output_allows_and_logs_one_line() {
    let env = Env::new();
    // Recorded with a path that does not exist on this machine.
    let persisted = serde_json::to_vec(&payload("post-tool-use-bash-persisted.json")).unwrap();
    assert_eq!(env.hook(persisted), "");
    let log = env.error_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("PostToolUse"), "{log:?}");
}

#[test]
fn malformed_payload_allows_and_logs_one_line() {
    let env = Env::new();
    assert_eq!(env.hook(b"{not json".to_vec()), "");
    assert_eq!(env.error_log().len(), 1);
}

/// A missed deadline ends the hook process: exit status 0, no output (the
/// tool output passes unchanged), one log line.
#[test]
fn a_missed_deadline_passes_the_output_and_logs_one_line() {
    let env = Env::new();
    let started = std::time::Instant::now();
    let out = env
        .cmd()
        .env("CTXGRAPH_HOOK__DEADLINE_MS", "1")
        .args(["hook", "claude-code", "post-tool-use"])
        .timeout(std::time::Duration::from_secs(30))
        .write_stdin(large_bash("cargo test"))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(String::from_utf8(out).unwrap(), "");
    let log = env.error_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("deadline of 1 ms exceeded"), "{log:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
}

#[test]
fn configured_log_path_is_used() {
    let env = Env::new();
    let log = env.home.join("custom/hook.log");
    let out = env
        .cmd()
        .env("CTXGRAPH_LOG__PATH", &log)
        .args(["hook", "claude-code", "post-tool-use"])
        .write_stdin(b"{not json".to_vec())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(out, Vec::<u8>::new());
    assert_eq!(read_lines(&log).len(), 1);
    assert_eq!(env.error_log(), Vec::<String>::new());
}

#[test]
fn config_show_names_the_source_of_each_value() {
    let env = Env::new();
    std::fs::write(
        env.project.join(".ctxgraph.toml"),
        "[output]\nchunk_lines = 12\n",
    )
    .unwrap();
    let out = env
        .cmd()
        .env("CTXGRAPH_HOOK__DEADLINE_MS", "750")
        .args(["config", "show"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("output.chunk_lines = 12  # project file "),
        "{out}"
    );
    assert!(
        out.contains("hook.deadline_ms = 750  # environment variable CTXGRAPH_HOOK__DEADLINE_MS"),
        "{out}"
    );
    assert!(
        out.contains("output.selector = \"default\"  # default"),
        "{out}"
    );
}

#[test]
fn purge_by_source_and_by_project() {
    let env = Env::new();
    env.hook(large_bash("cargo test"));
    env.hook(large_bash("cargo test --all"));
    assert!(env.run(&["purge", "--source", "1"]).contains("removed 1"));
    assert!(env.run(&["purge", "--this-project"]).contains("removed 1"));
    assert!(env.run(&["stats"]).contains("sources:  0"));
}

#[test]
fn purge_requires_exactly_one_scope() {
    let env = Env::new();
    env.cmd().args(["purge"]).assert().failure();
    env.cmd()
        .args(["purge", "--all", "--source", "1"])
        .assert()
        .failure();
}

#[test]
fn show_reports_unknown_sources_and_bad_ranges() {
    let env = Env::new();
    let missing = env
        .cmd()
        .args(["show", "9"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(
        String::from_utf8(missing)
            .unwrap()
            .contains("no stored output with id 9")
    );
    env.hook(large_bash("cargo test"));
    for range in ["0-3", "5-2", "x"] {
        env.cmd()
            .args(["show", "1", "--lines", range])
            .assert()
            .failure();
    }
}

#[test]
fn doctor_passes_on_a_healthy_setup_and_fails_on_broken_configuration() {
    let env = Env::new();
    let out = env.run(&["doctor"]);
    assert!(out.contains("ok    pipeline"), "{out}");
    assert!(!out.contains("FAIL"), "{out}");

    std::fs::write(
        env.project.join(".ctxgraph.toml"),
        "[output]\nselector = \"nope\"\n",
    )
    .unwrap();
    let out = env
        .cmd()
        .args(["doctor"])
        .assert()
        .failure()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("FAIL  pipeline") && out.contains("unknown selector"),
        "{out}"
    );
}

/// The hook and the CLI must agree on the project root when it is reached
/// through a symlink (macOS temp dirs, Windows verbatim paths behave alike).
#[cfg(unix)]
#[test]
fn project_root_through_a_symlink_is_the_same_project() {
    let env = Env::new();
    let link = env.home.with_file_name("project-link");
    std::os::unix::fs::symlink(&env.project, &link).unwrap();
    let out = env
        .cmd()
        .env("CLAUDE_PROJECT_DIR", &link)
        .args(["hook", "claude-code", "post-tool-use"])
        .write_stdin(large_bash("cargo test"))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_ne!(out, Vec::<u8>::new());
    assert!(env.run(&["purge", "--this-project"]).contains("removed 1"));
}

#[test]
fn setup_then_remove_leaves_user_settings_byte_identical() {
    let env = Env::new();
    let claude_dir = env.home.with_file_name("claude-config");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let settings = claude_dir.join("settings.json");
    let original =
        b"{\n  \"model\": \"opus\",\n    \"permissions\": {\"allow\": [\"Bash(ls:*)\"]}\n}\n";
    std::fs::write(&settings, original).unwrap();

    let setup = |args: &[&str]| {
        let out = env
            .cmd()
            .env("CLAUDE_CONFIG_DIR", &claude_dir)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(out).unwrap()
    };
    assert!(setup(&["setup"]).contains("Installed the ctxgraph hook"));
    let installed: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    let command = installed["hooks"]["PostToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(
        command.ends_with(" hook claude-code post-tool-use"),
        "{command}"
    );
    let command = installed["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(
        command.ends_with(" hook claude-code session-start"),
        "{command}"
    );
    assert_eq!(installed["model"], "opus");

    assert!(setup(&["setup", "--remove"]).contains("back to its original content"));
    assert_eq!(std::fs::read(&settings).unwrap(), original);
}

#[test]
fn setup_into_a_missing_settings_file_and_remove_deletes_it() {
    let env = Env::new();
    let settings = env.project.join(".claude/settings.local.json");
    env.run(&["setup", "--scope", "local", "--binary", "/opt/bin/ctxgraph"]);
    let installed: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(
        installed["hooks"]["PostToolUse"][0]["hooks"][0]["command"],
        "\"/opt/bin/ctxgraph\" hook claude-code post-tool-use"
    );
    assert_eq!(
        installed["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "\"/opt/bin/ctxgraph\" hook claude-code session-start"
    );
    env.run(&["setup", "--scope", "local", "--remove"]);
    assert!(!settings.exists());
}

/// Every configuration key and command is documented in
/// docs/configuration.md; this keeps the document from drifting.
#[test]
fn every_config_key_and_command_is_documented() {
    let doc = std::fs::read_to_string(repo_file("docs/configuration.md")).unwrap();
    let env = Env::new();

    let config = env.run(&["config", "show"]);
    let keys: Vec<&str> = config
        .lines()
        .map(|line| line.split(" = ").next().unwrap())
        .collect();
    assert!(keys.len() > 15, "{config}");
    let mut missing: Vec<String> = keys
        .iter()
        .filter(|key| !doc.contains(&format!("`{key}`")) && !doc.contains(&format!("[[{key}]]")))
        .map(|key| (*key).to_owned())
        .collect();
    for unset_by_default in ["storage.path", "log.path"] {
        if !doc.contains(&format!("`{unset_by_default}`")) {
            missing.push(unset_by_default.to_owned());
        }
    }

    let help = env.run(&["--help"]);
    let commands: Vec<&str> = help
        .lines()
        .skip_while(|line| !line.starts_with("Commands:"))
        .skip(1)
        .take_while(|line| line.starts_with("  "))
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != "help")
        .collect();
    assert!(commands.len() >= 8, "{help}");
    missing.extend(
        commands
            .iter()
            .filter(|name| !doc.contains(&format!("`ctxgraph {name}")))
            .map(|name| format!("command {name}")),
    );
    assert_eq!(missing, Vec::<String>::new());
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// An environment whose project holds a copy of `fixtures/projects`.
fn code_env() -> Env {
    let env = Env::new();
    copy_tree(&repo_file("fixtures/projects"), &env.project);
    env
}

fn graph_line(env: &Env) -> String {
    env.run(&["stats"])
        .lines()
        .find(|l| l.starts_with("graph:"))
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn index_extracts_then_skips_unchanged_files() {
    let env = code_env();
    let first = env.run(&["index"]);
    assert!(
        first.contains("12 files scanned, 12 extracted, 0 unchanged"),
        "{first}"
    );
    let second = env.run(&["index"]);
    assert!(
        second.contains("12 files scanned, 0 extracted, 12 unchanged"),
        "{second}"
    );
    assert!(
        graph_line(&env).starts_with("graph:    12 files,"),
        "{}",
        graph_line(&env)
    );
}

#[test]
fn index_reports_an_indexer_that_is_already_running() {
    let env = code_env();
    let stats = env.run(&["stats"]);
    let database = stats
        .lines()
        .find_map(|l| l.strip_prefix("database: "))
        .unwrap()
        .to_owned();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    std::fs::write(
        Path::new(&database).with_extension("index-lock"),
        format!("{now} 3 10\n"),
    )
    .unwrap();
    let out = env.run(&["index"]);
    assert!(
        out.contains("already running") && out.contains("3 of 10 files"),
        "{out}"
    );
    assert!(env.run(&["stats"]).contains("indexing: 3 of 10 files"));
}

fn session_start(env: &Env, extra_env: &[(&str, &str)]) {
    let payload = serde_json::json!({
        "session_id": "s-1",
        "cwd": env.project,
        "hook_event_name": "SessionStart",
        "source": "startup"
    });
    let mut cmd = env.cmd();
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let out = cmd
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload.to_string())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(out, Vec::<u8>::new());
}

#[test]
fn session_start_indexes_in_the_background() {
    let env = code_env();
    session_start(&env, &[]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let line = graph_line(&env);
        if line.starts_with("graph:    12 files,") && !env.run(&["stats"]).contains("indexing:") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background index did not finish: {line}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(env.error_log(), Vec::<String>::new());
}

#[test]
fn session_start_does_not_index_when_disabled() {
    let env = code_env();
    session_start(&env, &[("CTXGRAPH_GRAPH__INDEX_ON_SESSION_START", "false")]);
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(
        graph_line(&env).starts_with("graph:    0 files,"),
        "{}",
        graph_line(&env)
    );
}

/// A Claude Code configuration directory holding the recorded transcript as
/// session `s-1` of the environment's project, with the files it names.
fn claude_config_with_transcript(env: &Env) -> PathBuf {
    std::fs::create_dir_all(env.project.join("src")).unwrap();
    // A file the project already has keeps its content: graph answers
    // re-index files changed since indexing.
    for file in ["src/parser.rs", "src/lexer.rs"] {
        let path = env.project.join(file);
        if !path.exists() {
            std::fs::write(path, "").unwrap();
        }
    }
    let config = env.home.with_file_name("claude-config");
    let sessions = config.join("projects/any-name");
    std::fs::create_dir_all(&sessions).unwrap();
    let project = serde_json::to_string(&env.project).unwrap();
    let transcript = std::fs::read_to_string(repo_file("fixtures/claude-code/transcript.jsonl"))
        .unwrap()
        .replace("/home/user/project", project.trim_matches('"'));
    std::fs::write(sessions.join("s-1.jsonl"), transcript).unwrap();
    config
}

/// Starts session `s-1` the way Claude Code does after `source` and returns
/// the context the hook adds.
fn context_added_at_session_start(
    env: &Env,
    source: &str,
    extra_env: &[(&str, &str)],
) -> Option<String> {
    let transcript = claude_config_with_transcript(env).join("projects/any-name/s-1.jsonl");
    let payload = serde_json::json!({
        "session_id": "s-1",
        "cwd": env.project,
        "hook_event_name": "SessionStart",
        "source": source,
        "transcript_path": transcript,
    });
    let mut cmd = env.cmd();
    cmd.env("CTXGRAPH_GRAPH__INDEX_ON_SESSION_START", "false");
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let out = cmd
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload.to_string())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    if out.is_empty() {
        return None;
    }
    let answer: Value = serde_json::from_slice(&out).unwrap();
    let output = &answer["hookSpecificOutput"];
    assert_eq!(output["hookEventName"], "SessionStart");
    Some(output["additionalContext"].as_str().unwrap().to_owned())
}

#[test]
fn after_a_compaction_the_agent_gets_the_sessions_journal() {
    let env = Env::new();
    let mut large: Value = serde_json::from_slice(&large_bash("cargo test")).unwrap();
    large["session_id"] = "s-1".into();
    assert_ne!(env.hook(large.to_string().into_bytes()), "");

    let text = context_added_at_session_start(&env, "compact", &[]).unwrap();
    for wanted in [
        "Files edited (1):\n- src/parser.rs (1x)\n",
        "Other commands (2):\n- in background: cargo run\n- ok: cargo test\n",
        "(id, tool, size, call) (1):\n- 1: Bash, ",
        "Whole journal: ctxgraph journal s-1\n",
    ] {
        assert!(text.contains(wanted), "{wanted:?} not in {text}");
    }
    assert_eq!(env.error_log(), Vec::<String>::new());

    let config = claude_config_with_transcript(&env);
    let out = env
        .cmd()
        .env("CLAUDE_CONFIG_DIR", &config)
        .args(["journal", "s-1"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let whole = String::from_utf8(out).unwrap();
    assert!(whole.contains("Files edited (1):"), "{whole}");
    let out = env
        .cmd()
        .env("CLAUDE_CONFIG_DIR", &config)
        .args(["journal", "s-2"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let error = String::from_utf8(out).unwrap();
    assert!(error.contains("no transcript of session s-2"), "{error}");
}

#[test]
fn the_journal_is_added_only_where_configured() {
    let env = Env::new();
    let added = |source: &str, extra: &[(&str, &str)]| {
        context_added_at_session_start(&env, source, extra).is_some()
    };
    assert!(!added("startup", &[]));
    assert!(!added("resume", &[]));
    assert!(added(
        "resume",
        &[("CTXGRAPH_JOURNAL__SOURCES", "[\"resume\"]")]
    ));
    assert!(!added("compact", &[("CTXGRAPH_JOURNAL__ENABLED", "false")]));
    assert_eq!(env.error_log(), Vec::<String>::new());
}

#[test]
fn an_unreadable_transcript_adds_nothing_and_logs_one_line() {
    let env = Env::new();
    let payload = serde_json::json!({
        "session_id": "s-1",
        "cwd": env.project,
        "hook_event_name": "SessionStart",
        "source": "compact",
        "transcript_path": env.project.join("missing.jsonl"),
    });
    env.cmd()
        .env("CTXGRAPH_GRAPH__INDEX_ON_SESSION_START", "false")
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload.to_string())
        .assert()
        .success()
        .stdout("");
    let log = env.error_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("missing.jsonl"), "{log:?}");
}

fn graph_nodes(env: &Env) -> u64 {
    let line = graph_line(env);
    line.split(", ")
        .find_map(|part| part.strip_suffix(" nodes"))
        .unwrap_or_else(|| panic!("no node count in {line:?}"))
        .parse()
        .unwrap()
}

#[test]
fn an_edit_updates_the_graph() {
    let env = code_env();
    env.run(&["index"]);
    let before = graph_nodes(&env);

    let file = env.project.join("python/tok.py");
    let content = format!(
        "{}\n\ndef detokenize(tokens):\n    return ' '.join(tokens)\n",
        std::fs::read_to_string(&file).unwrap()
    );
    std::fs::write(&file, &content).unwrap();
    let payload = serde_json::json!({
        "session_id": "s-1",
        "cwd": env.project,
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "tool_input": {"file_path": file, "content": content},
        "tool_response": {"type": "update", "filePath": file, "content": content},
        "tool_use_id": "toolu_w"
    });
    assert_eq!(env.hook(payload.to_string().into_bytes()), "");
    assert_eq!(graph_nodes(&env), before + 1);
    assert_eq!(env.error_log(), Vec::<String>::new());
}

#[test]
fn an_edit_that_makes_a_header_cpp_changes_its_language() {
    let env = code_env();
    let file = env.project.join("shape.h");
    std::fs::write(&file, "struct shape { int area; };\n").unwrap();
    env.run(&["index"]);

    let content = "class Shape {\n public:\n  int area() { return 1; }\n};\n";
    std::fs::write(&file, content).unwrap();
    let payload = serde_json::json!({
        "session_id": "s-1",
        "cwd": env.project,
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "tool_input": {"file_path": file, "content": content},
        "tool_response": {"type": "update", "filePath": file, "content": content},
        "tool_use_id": "toolu_w"
    });
    assert_eq!(env.hook(payload.to_string().into_bytes()), "");
    assert_eq!(
        env.run(&["graph", "outline", "shape.h"]),
        "L1-4  type Shape\nL3-3    method Shape::area\n"
    );
    assert_eq!(env.error_log(), Vec::<String>::new());
}

/// A Rust file over the trim threshold: a struct with many methods.
fn large_rust_source() -> String {
    let mut source = String::from("pub struct Engine {\n    count: usize,\n}\n\nimpl Engine {\n");
    for i in 0..300 {
        writeln!(
            source,
            "    pub fn step_{i}(&mut self, value: usize) -> usize {{\n        self.count += value;\n        self.count\n    }}\n"
        )
        .unwrap();
    }
    source.push_str("}\n");
    source
}

fn read_payload(
    env: &Env,
    path: &Path,
    content: &str,
    input_extra: &[(&str, serde_json::Value)],
) -> Vec<u8> {
    let mut input = serde_json::json!({ "file_path": path });
    for (key, value) in input_extra {
        input[*key] = value.clone();
    }
    let lines = content.lines().count();
    serde_json::json!({
        "session_id": "s-1",
        "cwd": env.project,
        "hook_event_name": "PostToolUse",
        "tool_name": "Read",
        "tool_input": input,
        "tool_response": {"type": "text", "file": {
            "filePath": path, "content": content,
            "numLines": lines, "startLine": 1, "totalLines": lines
        }},
        "tool_use_id": "toolu_r"
    })
    .to_string()
    .into_bytes()
}

fn replaced_read_text(out: &str) -> String {
    let answer: Value = serde_json::from_str(out).unwrap_or_else(|_| panic!("no answer: {out:?}"));
    answer["hookSpecificOutput"]["updatedToolOutput"]["file"]["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_whole_file_read_of_indexed_code_returns_its_outline() {
    let env = Env::new();
    let file = env.project.join("src/engine.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let source = large_rust_source();
    std::fs::write(&file, &source).unwrap();
    env.run(&["index"]);

    let outline = replaced_read_text(&env.hook(read_payload(&env, &file, &source, &[])));
    assert!(
        outline.starts_with("[ctxgraph] Outline of src/engine.rs: "),
        "{outline}"
    );
    assert!(outline.contains("type Engine"), "{outline}");
    assert!(outline.contains("  method Engine::step_0"), "{outline}");
    // The outline keeps to the selection budget; the rest is summarized
    // with its line range.
    assert!(!outline.contains("  method Engine::step_299"), "{outline}");
    assert!(outline.contains(" more definitions, lines "), "{outline}");
    assert!(outline.contains("ctxgraph show 1 --lines A-B"), "{outline}");
    assert!(
        outline.len() < source.len() / 3,
        "{} vs {}",
        outline.len(),
        source.len()
    );

    // A range is what the outline tells the agent to read: it passes.
    let ranged = env.hook(read_payload(
        &env,
        &file,
        &source,
        &[("offset", 1.into()), ("limit", 2000.into())],
    ));
    assert_eq!(ranged.trim(), "");
}

#[test]
fn a_whole_file_read_the_graph_does_not_know_passes_unless_configured() {
    let env = Env::new();
    let file = env.project.join("notes.txt");
    let content = "a line of notes\n".repeat(1000);
    std::fs::write(&file, &content).unwrap();
    let payload = read_payload(&env, &file, &content, &[]);
    assert_eq!(env.hook(payload.clone()).trim(), "");

    std::fs::write(
        env.project.join(".ctxgraph.toml"),
        "[[policy]]\ntools = [\"Read\"]\naction = { kind = \"outline\" }\n",
    )
    .unwrap();
    let text = replaced_read_text(&env.hook(payload));
    assert!(text.contains("[ctxgraph] Output trimmed"), "{text}");
}

/// The sources the recorded logs in fixtures/logs came from, at the same
/// line numbers.
fn write_log_sources(project: &Path) {
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("src/parser.rs"),
        "pub fn parse(input: &str) -> u32 {\n    let unused = input.len();\n    let values: Vec<u32> = input.split(' ').map(|s| s.parse().unwrap()).collect();\n    values.iter().sum::<u32>() + \"1\"\n}\n",
    )
    .unwrap();
    std::fs::write(
        project.join("src/main.rs"),
        "mod parser;\n\nfn main() {\n    let count = 3;\n    let total: u32 = parser::parse(\"1 2 3\");\n    println!(\"{}\", total);\n}\n",
    )
    .unwrap();
    std::fs::write(
        project.join("util.c"),
        "#include <stdio.h>\nint scale(int x) { int unused; return x * 2; }\nint main(void) {\n    char *name = 42;\n    printf(\"%d\\n\", scale(\"three\"));\n    undefined_call();\n    return 0;\n}\n",
    )
    .unwrap();
}

fn manifest_for_log(env: &Env, log: &str, command: &str) -> String {
    let mut payload = payload("post-tool-use-bash.json");
    payload["cwd"] = env.project.to_string_lossy().into_owned().into();
    payload["tool_input"]["command"] = command.into();
    payload["tool_response"]["stdout"] = std::fs::read_to_string(repo_file(log)).unwrap().into();
    // Hide every line so all signals reach the manifest.
    let out = env
        .cmd()
        .env("CTXGRAPH_OUTPUT__TRIM_THRESHOLD_BYTES", "100")
        .env("CTXGRAPH_OUTPUT__SELECTION_BUDGET_BYTES", "1")
        .args(["hook", "claude-code", "post-tool-use"])
        .write_stdin(payload.to_string())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let answer: Value = serde_json::from_slice(&out).unwrap();
    answer["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn compiler_error_lines_link_to_the_functions_they_point_at() {
    let env = Env::new();
    write_log_sources(&env.project);
    env.run(&["index"]);

    let cargo = manifest_for_log(&env, "fixtures/logs/cargo-build.log", "cargo build");
    assert!(cargo.contains("Mentioned code:"), "{cargo}");
    assert!(cargo.contains("  parse src/parser.rs:1"), "{cargo}");
    assert!(cargo.contains("  main src/main.rs:3"), "{cargo}");

    let gcc = manifest_for_log(&env, "fixtures/logs/gcc.log", "gcc -Wall -c util.c");
    assert!(gcc.contains("  scale util.c:2"), "{gcc}");
    assert!(gcc.contains("  main util.c:3"), "{gcc}");
}

#[test]
fn a_name_given_to_a_graph_command_means_the_definition_over_its_declaration() {
    let env = Env::new();
    std::fs::create_dir_all(env.project.join("src")).unwrap();
    std::fs::write(
        env.project.join("src/codec.h"),
        "namespace util {\nint encode(const char* text);\n}\n",
    )
    .unwrap();
    std::fs::write(
        env.project.join("src/codec.cpp"),
        "#include \"codec.h\"\nnamespace util {\nint encode(const char* text) { return 0; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        env.project.join("src/main.cpp"),
        "#include \"codec.h\"\nint main() { return util::encode(\"x\"); }\n",
    )
    .unwrap();
    env.run(&["index"]);

    let callers = env.run(&["graph", "neighbors", "encode", "--direction", "in"]);
    assert!(
        callers.starts_with("function util::encode  src/codec.cpp:3-3"),
        "{callers}"
    );
    assert!(
        callers.contains("  <- calls (inferred) function main  src/main.cpp:2-2"),
        "{callers}"
    );
    let calls = env.run(&["graph", "neighbors", "main", "--direction", "out"]);
    assert!(calls.contains("src/codec.cpp:3-3"), "{calls}");
    assert!(!calls.contains("src/codec.h"), "{calls}");
}

#[test]
fn graph_commands_answer_from_the_index() {
    let env = Env::new();
    write_log_sources(&env.project);
    env.run(&["index"]);

    let node = env.run(&["graph", "node", "parse"]);
    assert_eq!(node.trim(), "function parse  src/parser.rs:1-5");
    let callers = env.run(&[
        "graph",
        "neighbors",
        "parse",
        "--direction",
        "in",
        "--kind",
        "calls",
    ]);
    assert!(
        callers.contains("  <- calls (inferred) function main  src/main.rs:3-7"),
        "{callers}"
    );
    let path = env.run(&["graph", "path", "src/main.rs#main", "parse"]);
    assert!(path.starts_with("function main  src/main.rs:3-7"), "{path}");
    assert!(
        path.contains("  --calls (inferred)-->\nfunction parse"),
        "{path}"
    );
    let outline = env.run(&["graph", "outline", "util.c"]);
    assert_eq!(outline, "L2-2  function scale\nL3-8  function main\n");
    let overview = env.run(&["graph", "overview"]);
    assert!(overview.starts_with("3 files, "), "{overview}");
    assert!(
        overview.contains("  src/parser.rs (1 definition)"),
        "{overview}"
    );
    let most_referenced = overview
        .split("Most referenced:\n")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .unwrap_or_default();
    assert!(
        most_referenced.contains(" references  ") || most_referenced.contains(" reference  "),
        "{overview}"
    );

    assert!(
        overview.ends_with(
            "Parts (files that use each other most):\n  \
             3 files in groups of fewer than 3, not listed\n"
        ),
        "{overview}"
    );
    let community = env.run(&["graph", "community", "src/main.rs"]);
    assert!(community.ends_with(":\n  src/parser.rs\n"), "{community}");
    let alone = env.run(&["graph", "community", "util.c"]);
    assert_eq!(alone, "util.c belongs together with no other file.\n");
    env.cmd()
        .args(["graph", "community", "nope.rs"])
        .assert()
        .failure();

    // Two functions are named main; the file node src/main.rs is not a
    // third candidate.
    let ambiguous = env
        .cmd()
        .args(["graph", "neighbors", "main"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let ambiguous = String::from_utf8(ambiguous).unwrap();
    assert!(ambiguous.contains("2 nodes are named main"), "{ambiguous}");
    assert!(ambiguous.contains("id: util.c#main"), "{ambiguous}");
}

#[test]
fn an_outline_leaves_out_prototypes_defined_in_the_same_file() {
    let env = Env::new();
    write_project_file(&env, "api.h", "void open_it(void);\n");
    write_project_file(
        &env,
        "obj.c",
        "static void draw(int x);\nvoid shown(void);\n\nstatic void draw(int x) {}\nvoid open_it(void) { draw(1); }\n",
    );
    env.run(&["index"]);
    assert_eq!(
        env.run(&["graph", "outline", "obj.c"]),
        "L2-2  function shown\nL4-4  function draw\nL5-5  function open_it\n"
    );
    assert_eq!(
        env.run(&["graph", "outline", "api.h"]),
        "L1-1  function open_it\n"
    );
}

/// `timer.c` stores the callback `timer_create` is given; `timer_exec`
/// calls it. `callbacks` functions are each passed by a call of
/// `timer_create`, directly or through wrappers.
fn write_timer_project(env: &Env, callbacks: &[&str]) {
    write_project_file(
        env,
        "timer.c",
        "struct timer { void (*cb)(int); };\n\
         void timer_create(void (*xcb)(int)) { struct timer *t = alloc(); t->cb = xcb; }\n\
         void timer_exec(struct timer *t) { t->cb(1); }\n\
         void every(void (*f)(int)) { timer_create(f); }\n\
         void twice(void (*g)(int)) { every(g); }\n\
         void thrice(void (*h)(int)) { twice(h); }\n",
    );
    let mut app = String::new();
    for name in callbacks {
        let _ = writeln!(app, "void {name}(int x) {{}}");
    }
    app.push_str("void start(void) {\n");
    for name in callbacks {
        let _ = writeln!(app, "    timer_create({name});");
    }
    app.push_str("}\n");
    write_project_file(env, "app.c", &app);
}

#[test]
fn a_callback_stored_through_a_parameter_links_from_the_call_of_its_field() {
    let env = Env::new();
    write_timer_project(&env, &["on_tick"]);
    write_project_file(
        &env,
        "more.c",
        "void on_wrapped(int x) {}\nvoid on_deep(int x) {}\nvoid on_deeper(int x) {}\n\
         void wire(void) { every(&on_wrapped); twice(on_deep); thrice(on_deeper); }\n",
    );
    env.run(&["index"]);
    let exec = env.run(&[
        "graph",
        "neighbors",
        "timer_exec",
        "--direction",
        "out",
        "--kind",
        "calls",
    ]);
    assert_eq!(
        exec,
        "function timer_exec  timer.c:3-3\n  \
         -> calls (inferred by function-pointer) function on_tick  app.c:1-1\n  \
         -> calls (inferred by function-pointer) function on_wrapped  more.c:1-1\n  \
         -> calls (inferred by function-pointer) function on_deep  more.c:2-2\n"
    );
    // thrice passes its callback on three steps from where it is stored.
    let deeper = env.run(&["graph", "neighbors", "on_deeper", "--direction", "in"]);
    assert!(!deeper.contains("timer_exec"), "{deeper}");
    let tick = env.run(&["graph", "neighbors", "on_tick", "--direction", "in"]);
    assert!(
        tick.contains("<- calls (inferred by function-pointer) function timer_exec  timer.c:3-3"),
        "{tick}"
    );
}

#[test]
fn only_a_path_passes_a_call_through_a_field_holding_many_callbacks() {
    let env = Env::new();
    write_timer_project(&env, &["cb_a", "cb_b", "cb_c", "cb_d"]);
    write_project_file(
        &env,
        "loop.c",
        "void run(struct timer *t) { timer_exec(t); }\n",
    );
    env.run(&["index"]);
    let exec = env.run(&["graph", "neighbors", "timer_exec", "--direction", "out"]);
    assert!(
        exec.contains("-> calls cb: ambiguous, 4 functions stored in that field (more than 3)"),
        "{exec}"
    );
    assert_eq!(
        env.run(&["graph", "path", "run", "cb_c"]),
        "function run  loop.c:1-1\n  \
         --calls (inferred)-->\n\
         function timer_exec  timer.c:3-3\n  \
         --calls (inferred by function-pointer, one of 4 functions stored in cb)-->\n\
         function cb_c  app.c:3-3\n"
    );

    std::fs::write(
        env.project.join(".ctxgraph.toml"),
        "[graph]\nmax_path_fanout = 3\n",
    )
    .unwrap();
    let refused = env.run(&["graph", "path", "run", "cb_c"]);
    assert!(refused.starts_with("No path from run to cb_c"), "{refused}");
    assert!(
        refused.contains(
            "cb in timer_exec: ambiguous, 4 functions stored in that field (more than 3)"
        ),
        "{refused}"
    );
}

#[test]
fn a_path_cut_at_the_step_limit_says_a_longer_one_may_exist() {
    let env = Env::new();
    write_project_file(
        &env,
        "chain.c",
        "void d(void) {}\nvoid c(void) { d(); }\nvoid b(void) { c(); }\nvoid a(void) { b(); }\n",
    );
    env.run(&["index"]);
    assert_eq!(
        env.run(&["graph", "path", "a", "d", "--max-depth", "2"]),
        "No path from a to d within 2 steps.\n\
         Nodes 2 steps away were not searched further; a longer path may exist (raise the step \
         limit, max depth).\n\
         Every call in the 3 definitions the search reached is linked.\n"
    );
    let found = env.run(&["graph", "path", "a", "d", "--max-depth", "3"]);
    assert!(found.starts_with("function a  chain.c:4-4\n"), "{found}");
}

#[test]
fn a_path_from_a_function_known_only_by_its_declaration_says_so() {
    let env = Env::new();
    write_project_file(&env, "timer.h", "unsigned handler(void);\n");
    write_project_file(&env, "flush.c", "void flush(void) {}\n");
    env.run(&["index"]);
    assert_eq!(
        env.run(&["graph", "path", "handler", "flush"]),
        "No path from handler to flush within 6 steps.\n\
         Known only from a declaration, with no body to search: function handler  timer.h:1-1\n"
    );
}

#[test]
fn definitions_in_generated_files_are_listed_after_hand_written_ones() {
    let env = Env::new();
    write_project_file(&env, "a_moc.c", "void refresh(void) {}\n");
    write_project_file(
        &env,
        "moc_view.c",
        "void refresh(void) {}\nvoid emit_changed(void) {}\n",
    );
    write_project_file(&env, "caller.c", "void notify(void) { emit_changed(); }\n");
    write_project_file(
        &env,
        "b_gen.c",
        "/*\n * Code generated by tables.py\n */\nvoid refresh(void) {}\n",
    );
    write_project_file(&env, "view.c", "void refresh(void) {}\n");
    env.run(&["index"]);
    assert_eq!(
        env.run(&["graph", "node", "refresh"]),
        "function refresh  a_moc.c:1-1\n\
         function refresh  view.c:1-1\n\
         function refresh  b_gen.c:4-4\n\
         function refresh  moc_view.c:1-1\n"
    );
    assert_eq!(
        env.run(&["graph", "neighbors", "notify", "--direction", "out"]),
        "function notify  caller.c:1-1\n  -> calls (inferred) function emit_changed  moc_view.c:2-2\n"
    );
    let ambiguous = env
        .cmd()
        .args(["graph", "neighbors", "refresh"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let ambiguous = String::from_utf8(ambiguous).unwrap();
    let ids: Vec<&str> = ambiguous
        .lines()
        .filter_map(|line| line.split("id: ").nth(1))
        .collect();
    assert_eq!(
        ids,
        [
            "a_moc.c#refresh",
            "view.c#refresh",
            "b_gen.c#refresh",
            "moc_view.c#refresh"
        ],
        "{ambiguous}"
    );

    // A new configuration takes effect at the next indexing.
    std::fs::write(
        env.project.join(".ctxgraph.toml"),
        "[graph]\ngenerated_files = [\"a_*\"]\ngenerated_markers = []\n",
    )
    .unwrap();
    env.run(&["index"]);
    assert_eq!(
        env.run(&["graph", "node", "refresh"]),
        "function refresh  b_gen.c:4-4\n\
         function refresh  moc_view.c:1-1\n\
         function refresh  view.c:1-1\n\
         function refresh  a_moc.c:1-1\n"
    );
}

/// Prepends `count` empty lines to a project file without telling the
/// graph, as a checkout or another editor would.
fn shift_lines(env: &Env, relative: &str, count: usize) {
    let file = env.project.join(relative);
    let source = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{}{source}", "\n".repeat(count))).unwrap();
}

fn database_path(env: &Env) -> PathBuf {
    let stats = env.run(&["stats"]);
    let line = stats
        .lines()
        .find_map(|l| l.strip_prefix("database: "))
        .unwrap_or_else(|| panic!("no database in {stats:?}"));
    PathBuf::from(line)
}

/// Takes the index lock as a live indexer would hold it.
fn hold_index_lock(env: &Env) -> PathBuf {
    let database = database_path(env);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    std::fs::write(
        database.with_extension("index-lock"),
        format!("{now} 0 3\n"),
    )
    .unwrap();
    database
}

#[test]
fn graph_answers_re_index_files_changed_behind_the_index_first() {
    let env = Env::new();
    write_log_sources(&env.project);
    env.run(&["index"]);

    shift_lines(&env, "util.c", 2);
    assert_eq!(
        env.run(&["graph", "outline", "util.c"]),
        "Re-indexed first, changed since indexing: util.c\n\
         L4-4  function scale\nL5-10  function main\n"
    );
    // Re-indexed once, the file is current and the note goes.
    assert_eq!(
        env.run(&["graph", "outline", "util.c"]),
        "L4-4  function scale\nL5-10  function main\n"
    );

    shift_lines(&env, "src/parser.rs", 1);
    assert_eq!(
        env.run(&["graph", "node", "parse"]),
        "Re-indexed first, changed since indexing: src/parser.rs\n\
         function parse  src/parser.rs:2-6\n"
    );

    shift_lines(&env, "src/main.rs", 1);
    let callers = env.run(&["graph", "neighbors", "parse", "--direction", "in"]);
    assert!(
        callers.starts_with("Re-indexed first, changed since indexing: src/main.rs\n"),
        "{callers}"
    );
    assert!(
        callers.contains("function main  src/main.rs:4-8"),
        "{callers}"
    );

    shift_lines(&env, "src/parser.rs", 1);
    let path = env.run(&["graph", "path", "src/main.rs#main", "parse"]);
    assert!(
        path.starts_with("Re-indexed first, changed since indexing: src/parser.rs\n"),
        "{path}"
    );
    assert!(
        path.ends_with("function parse  src/parser.rs:3-7\n"),
        "{path}"
    );

    std::fs::remove_file(env.project.join("src/parser.rs")).unwrap();
    assert_eq!(
        env.run(&["graph", "node", "parse"]),
        "Re-indexed first, changed since indexing: src/parser.rs\nNo node named parse.\n"
    );
    assert_eq!(env.error_log(), Vec::<String>::new());
}

fn write_project_file(env: &Env, relative: &str, content: &str) {
    let file = env.project.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
}

#[test]
fn a_function_named_as_a_value_is_a_step_of_a_path() {
    let env = Env::new();
    write_project_file(&env, "ui.h", "void ui_init(void);\n");
    write_project_file(
        &env,
        "ui.c",
        "#include \"ui.h\"\n\
         static void on_start(int e) {}\n\
         static void build(void) { add_event_cb(btn, on_start, 1); }\n\
         void ui_init(void) { build(); }\n",
    );
    // Not included by ui.c: its `on_start` is no candidate there.
    write_project_file(
        &env,
        "other.c",
        "void on_start(int e) {}\nvoid table(void) {}\n",
    );
    write_project_file(
        &env,
        "test.c",
        "static int *table = 0;\nvoid check(void) { center(table); }\n",
    );
    env.run(&["index"]);
    assert_eq!(
        env.run(&["graph", "path", "ui_init", "ui.c#on_start"]),
        "function ui_init  ui.c:4-4\n  \
         --calls (inferred)-->\nfunction build  ui.c:3-3\n  \
         --uses (inferred)-->\nfunction on_start  ui.c:2-2\n"
    );
    // A global variable passed by name does not link to a function of
    // that name in a file not included.
    let check = env.run(&["graph", "neighbors", "check", "--direction", "out"]);
    assert!(!check.contains("table"), "{check}");
}

#[test]
fn a_function_named_as_a_value_links_to_the_definition_of_its_prototype() {
    let env = Env::new();
    write_project_file(&env, "draw.h", "void draw_bg(int x);\n");
    write_project_file(
        &env,
        "draw_rect.c",
        "#include \"draw.h\"\nvoid draw_bg(int x) {}\n",
    );
    write_project_file(
        &env,
        "draw.c",
        "#include \"draw.h\"\nvoid init(struct ctx *c) { c->bg = draw_bg; }\n",
    );
    env.run(&["index"]);
    let init = env.run(&[
        "graph",
        "neighbors",
        "init",
        "--direction",
        "out",
        "--kind",
        "uses",
    ]);
    assert_eq!(
        init,
        "function init  draw.c:2-2\n  -> uses (inferred) function draw_bg  draw_rect.c:2-2\n"
    );
}

#[test]
fn a_type_named_as_a_value_does_not_link_to_its_constructor() {
    let env = Env::new();
    write_project_file(
        &env,
        "errors.h",
        "class PathError : public std::runtime_error {\npublic:\n  PathError();\n};\n",
    );
    write_project_file(
        &env,
        "test.cpp",
        "#include \"errors.h\"\nvoid check() { REQUIRE_THROWS_AS(open(), PathError); }\n",
    );
    env.run(&["index"]);
    let check = env.run(&["graph", "neighbors", "check", "--direction", "out"]);
    assert!(!check.contains("uses"), "{check}");
}

#[test]
fn calls_through_function_pointers_link_to_the_functions_stored_in_the_field() {
    let env = Env::new();
    write_project_file(
        &env,
        "drv.h",
        "struct drv { const char *name; int (*open)(int); int (*close)(int); };\n\
         typedef struct { int (*tick)(void); } timer_t;\n",
    );
    write_project_file(
        &env,
        "drv.c",
        "#include \"drv.h\"\n\
         static int uart_open(int p) { return p; }\n\
         static int uart_close(int p) { return p; }\n\
         static int spi_open(int p) { return p; }\n\
         static int on_tick(void) { return 0; }\n\
         static struct drv drivers[] = { { \"uart\", uart_open, uart_close }, { .open = spi_open } };\n\
         void arm(timer_t *t) { t->tick = on_tick; }\n\
         int start(struct drv *d) { return d->open(1); }\n\
         int stop(struct drv *d) { return d->close(1); }\n\
         int fire(timer_t *t) { return t->tick(); }\n",
    );
    env.run(&["index"]);
    let opened = env.run(&["graph", "neighbors", "start", "--direction", "out"]);
    assert!(
        opened.contains("-> calls (inferred by function-pointer) function uart_open")
            && opened.contains("-> calls (inferred by function-pointer) function spi_open")
            && !opened.contains("uart_close"),
        "{opened}"
    );
    let stopped = env.run(&["graph", "neighbors", "stop", "--direction", "out"]);
    assert!(
        stopped.contains("function uart_close") && !stopped.contains("open"),
        "{stopped}"
    );
    assert!(
        env.run(&["graph", "path", "fire", "on_tick"])
            .contains("--calls (inferred by function-pointer)-->\nfunction on_tick"),
    );
    let callers = env.run(&["graph", "neighbors", "spi_open", "--direction", "in"]);
    assert!(
        callers.contains("<- calls (inferred by function-pointer) function start"),
        "{callers}"
    );
    write_project_file(
        &env,
        "view.cpp",
        "class View {\npublic:\n  void (*paint)(View *);\n  static void draw(View *v);\n  \
         void init();\n  void show();\n};\n\
         void View::draw(View *v) {}\n\
         void View::init() { this->paint = &View::draw; }\n\
         void View::show() { this->paint(this); }\n",
    );
    env.run(&["index"]);
    let show = env.run(&["graph", "neighbors", "View::show", "--direction", "out"]);
    assert!(
        show.contains("-> calls (inferred by function-pointer) method View::draw"),
        "{show}"
    );
}

#[test]
fn a_function_pointer_field_follows_fields_and_unknown_objects_and_the_candidate_limit() {
    let env = Env::new();
    write_project_file(
        &env,
        "ops.c",
        "struct ops { void (*run)(void); };\n\
         static void a(void) {}\n\
         static void b(void) {}\n\
         static void c(void) {}\n\
         static void d(void) {}\n\
         static struct ops many[] = { { a }, { b }, { c }, { d } };\n\
         struct task { void (*act)(void); };\n\
         struct link { void (*hop)(void); };\n\
         static struct task t1 = { b };\n\
         void copy(struct link *l, struct task *t) { l->hop = t->act; }\n\
         void go(struct ops *o) { o->run(); }\n\
         void jump(struct link *l) { l->hop(); }\n\
         void guess(void) { current->act(); }\n",
    );
    env.run(&["index"]);
    let go = env.run(&["graph", "neighbors", "go", "--direction", "out"]);
    assert!(
        go.contains(
            "  -> calls run: ambiguous, 4 functions stored in that field (more than 3); not linked"
        ),
        "{go}"
    );
    // `hop` is stored from `act`, which holds `b`.
    let jump = env.run(&["graph", "neighbors", "jump", "--direction", "out"]);
    assert!(
        jump.contains("  -> calls (inferred by function-pointer) function b  ops.c:3-3"),
        "{jump}"
    );
    // `current` has no known type; `task` is the one struct with an `act`.
    let guess = env.run(&["graph", "neighbors", "guess", "--direction", "out"]);
    assert!(
        guess.contains("  -> calls (inferred by function-pointer) function b  ops.c:3-3"),
        "{guess}"
    );
}

#[test]
fn a_path_not_found_lists_calls_through_fields_and_unknown_members() {
    let env = Env::new();
    write_project_file(
        &env,
        "cmd.c",
        "typedef int (*handler_fn)(int);\n\
         struct cmd { int (*run)(int); handler_fn hook; };\n\
         static int cmd_add(int x) { return x + 1; }\n\
         int dispatch(struct cmd *c, int v) { return c->run(v) + c->hook(v) + c->missing(v); }\n\
         int run_all(struct cmd *c) { printf(\"x\"); return dispatch(c, 1); }\n",
    );
    env.run(&["index"]);
    // Nothing stores cmd_add in a field, so no call through one reaches it.
    let path = env.run(&["graph", "path", "run_all", "cmd_add"]);
    assert_eq!(
        path,
        "No path from run_all to cmd_add within 6 steps.\n\
         Calls that link to nothing in the 3 definitions the search reached:\n  \
         cmd.c:4  hook in dispatch: through a field of cmd (a function pointer or a stored callback)\n  \
         cmd.c:4  run in dispatch: through a field of cmd (a function pointer or a stored callback)\n  \
         cmd.c:4  missing in dispatch: cmd has no member of that name the graph knows\n  \
         Not listed, as they look like calls of libraries or macros: 0 calls on values of \
         library types or by library names, 0 calls of names the project defines only where \
         they cannot be meant, 1 call of names the project does not define.\n"
    );
    // Callers have no calls of their own to blame.
    let callers = env.run(&["graph", "path", "run_all", "cmd_add", "--direction", "in"]);
    assert_eq!(callers, "No path from run_all to cmd_add within 6 steps.\n");
}

#[test]
fn a_path_not_found_lists_calls_no_name_tells_first() {
    let env = Env::new();
    write_project_file(
        &env,
        "app.py",
        "class Store:\n    def other(self):\n        pass\n\n\n\
         def save(req):\n    pass\n\n\n\
         def dispatch(name, handler, req: Store):\n    req.missing()\n    HANDLERS[\"save\"](req)\n    \
         getattr(req, name)()\n    handler(req)\n\n\n\
         def main(req):\n    dispatch(\"save\", None, req)\n",
    );
    env.run(&["index"]);
    // The member the graph does not know comes first in the file but after
    // the calls no name tells.
    assert_eq!(
        env.run(&["graph", "path", "main", "save"]),
        "No path from main to save within 6 steps.\n\
         Calls that link to nothing in the 2 definitions the search reached:\n  \
         app.py:12  HANDLERS in dispatch: a call of the member stored under \"save\", which no name tells\n  \
         app.py:13  req in dispatch: getattr of a name chosen at run time\n  \
         app.py:14  handler in dispatch: a call of a variable or parameter, whose value the graph does not know\n  \
         app.py:11  missing in dispatch: Store has no member of that name the graph knows\n  \
         Not listed, as they look like calls of libraries or macros: 0 calls on values of \
         library types or by library names, 0 calls of names the project defines only where \
         they cannot be meant, 1 call of names the project does not define.\n"
    );
    write_project_file(
        &env,
        "app.py",
        "def save(req):\n    pass\n\n\n\
         def dispatch(handler, req):\n    handler(req)\n\n\n\
         def main(req):\n    dispatch(None, req)\n",
    );
    env.run(&["index"]);
    let again = env.run(&["graph", "path", "main", "save"]);
    assert!(again.contains("app.py:6  handler in dispatch"), "{again}");
    assert!(!again.contains("HANDLERS"), "{again}");
}

#[test]
fn a_path_not_found_lists_ambiguous_calls_and_counts_library_calls() {
    let env = Env::new();
    for i in 1..=4 {
        write_project_file(&env, &format!("d{i}/r.py"), "def run():\n    pass\n");
    }
    write_project_file(
        &env,
        "app/main.py",
        "import os\n\n\nclass Store:\n    def save(self):\n        pass\n\n\n\
         def join(a):\n    return a\n\n\ndef load():\n    pass\n\n\n\
         def helper(items: list, s: Store):\n    items.append(1)\n    s.missing()\n    \
         os.path.join(\"a\")\n    run()\n    print(\"x\")\n    s.save()\n",
    );
    env.run(&["index"]);
    assert_eq!(
        env.run(&["graph", "path", "helper", "load"]),
        "No path from helper to load within 6 steps.\n\
         Calls that link to nothing in the 2 definitions the search reached:\n  \
         app/main.py:19  missing in helper: Store has no member of that name the graph knows\n  \
         app/main.py:21  run in helper: ambiguous, 4 definitions of that name (more than 3)\n  \
         Not listed, as they look like calls of libraries or macros: 2 calls on values of \
         library types or by library names, 0 calls of names the project defines only where \
         they cannot be meant, 1 call of names the project does not define.\n"
    );
    assert_eq!(
        env.run(&["graph", "path", "load", "helper"]),
        "No path from load to helper within 6 steps.\n\
         Every call in the one definition the search reached is linked.\n"
    );
}

#[test]
fn a_path_not_found_takes_members_of_library_bases_and_library_types_for_library_calls() {
    let env = Env::new();
    write_project_file(
        &env,
        "app.cpp",
        "#include <memory>\n\
         class Application : public QApplication {\npublic:\n  void run();\n};\n\
         namespace pv {\nclass HardwareDevice {\npublic:\n  void open();\n};\n}\n\
         int goal() { return 0; }\n\
         int start(Application *a, std::shared_ptr<sigrok::HardwareDevice> d, \
         pv::HardwareDevice *h) {\n  a->exec();\n  d->driver();\n  h->driver();\n  return 0;\n}\n",
    );
    env.run(&["index"]);
    let path = env.run(&["graph", "path", "start", "goal"]);
    assert!(
        path.contains("  app.cpp:16  driver in start: HardwareDevice has no member of that name the graph knows\n"),
        "{path}"
    );
    assert!(!path.contains("exec in start"), "{path}");
    assert!(!path.contains("app.cpp:15"), "{path}");
    assert!(
        path.contains(": 2 calls on values of library types"),
        "{path}"
    );
}

#[test]
fn a_path_not_found_counts_calls_out_of_reach_and_library_qualified_ones() {
    let env = Env::new();
    write_project_file(
        &env,
        "src/main.rs",
        "use std::fs;\n\nfn read(path: &str) -> String {\n    path.to_owned()\n}\n\n\
         fn goal() {}\n\nfn start() {\n    let raw = fs::read(\"b\");\n}\n",
    );
    write_project_file(
        &env,
        "a.c",
        "static int helper(int x) { return x; }\nint other(void) { return helper(1); }\n",
    );
    write_project_file(
        &env,
        "b.c",
        "int target(void) { return 0; }\nint caller(void) { return helper(2); }\n",
    );
    env.run(&["index"]);
    assert_eq!(
        env.run(&["graph", "path", "start", "goal"]),
        "No path from start to goal within 6 steps.\n\
         Calls that link to nothing in the one definition the search reached:\n  \
         Not listed, as they look like calls of libraries or macros: 1 call on values of \
         library types or by library names, 0 calls of names the project defines only where \
         they cannot be meant, 0 calls of names the project does not define.\n"
    );
    assert_eq!(
        env.run(&["graph", "path", "caller", "target"]),
        "No path from caller to target within 6 steps.\n\
         Calls that link to nothing in the one definition the search reached:\n  \
         Not listed, as they look like calls of libraries or macros: 0 calls on values of \
         library types or by library names, 1 call of names the project defines only where \
         they cannot be meant, 0 calls of names the project does not define.\n"
    );
}

#[test]
fn a_path_not_found_examines_the_nearest_definitions_and_lists_a_few_calls() {
    let env = Env::new();
    let mut source = String::from("class Store:\n    pass\n\n\ndef goal():\n    pass\n\n\n");
    source.push_str("def start():\n");
    for i in 0..250 {
        writeln!(source, "    f{i}()").unwrap();
    }
    source.push('\n');
    for i in 0..250 {
        writeln!(source, "def f{i}(s: Store):\n    s.missing()\n").unwrap();
    }
    write_project_file(&env, "app.py", &source);
    env.run(&["index"]);
    let path = env.run(&["graph", "path", "start", "goal"]);
    assert!(
        path.contains(
            "Calls that link to nothing in the nearest 200 of the 251 definitions the search reached:\n"
        ),
        "{path}"
    );
    let listed = path
        .lines()
        .filter(|l| l.ends_with("Store has no member of that name the graph knows"))
        .count();
    assert_eq!(listed, 20, "{path}");
    // Besides the start, which calls only linked functions, the 199
    // functions examined make one each.
    assert!(path.ends_with("  … 179 more\n"), "{path}");
}

#[test]
fn a_graph_answer_that_fails_after_re_indexing_says_what_it_re_indexed() {
    let env = Env::new();
    write_log_sources(&env.project);
    env.run(&["index"]);
    std::fs::write(env.project.join("src/parser.rs"), "").unwrap();
    let failed = env
        .cmd()
        .args(["graph", "neighbors", "parse"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let failed = String::from_utf8(failed).unwrap();
    assert!(
        failed.contains(
            "Re-indexed first, changed since indexing: src/parser.rs\nno node named parse"
        ),
        "{failed}"
    );
}

#[test]
fn graph_answers_mark_changed_files_a_running_indexer_will_re_index() {
    let env = Env::new();
    write_log_sources(&env.project);
    env.run(&["index"]);
    let database = hold_index_lock(&env);

    shift_lines(&env, "util.c", 2);
    assert_eq!(
        env.run(&["graph", "outline", "util.c"]),
        "Indexing in progress (0 of 3 files); results may be incomplete.\n\
         Changed since indexing, lines may be off (the running indexer re-indexes them): util.c\n\
         L2-2  function scale\nL3-8  function main\n"
    );
    assert_eq!(
        std::fs::read_to_string(database.with_extension("index-pending")).unwrap(),
        "util.c\n"
    );
}

#[test]
fn a_whole_file_read_of_a_file_changed_behind_the_index_gets_a_fresh_outline() {
    let env = Env::new();
    let file = env.project.join("src/engine.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, large_rust_source()).unwrap();
    env.run(&["index"]);

    shift_lines(&env, "src/engine.rs", 2);
    let source = std::fs::read_to_string(&file).unwrap();
    let outline = replaced_read_text(&env.hook(read_payload(&env, &file, &source, &[])));
    assert!(outline.contains("  L3-5"), "{outline}");
    assert!(outline.contains("  L8-11"), "{outline}");
    assert!(outline.contains("method Engine::step_0"), "{outline}");
    assert_eq!(env.error_log(), Vec::<String>::new());

    // With an indexer running the graph's lines stay stale, so the read is
    // treated as one of a file the graph does not know: it passes.
    hold_index_lock(&env);
    shift_lines(&env, "src/engine.rs", 1);
    let source = std::fs::read_to_string(&file).unwrap();
    assert_eq!(env.hook(read_payload(&env, &file, &source, &[])).trim(), "");
    assert_eq!(env.error_log(), Vec::<String>::new());
}

/// Sends `calls` (tool name, arguments) to `ctxgraph mcp` after the MCP
/// handshake and returns the answers in order: the tool list first, then
/// one result per call.
fn mcp_session(
    mut cmd: assert_cmd::Command,
    calls: &[(&str, serde_json::Value)],
) -> (Value, Vec<Value>) {
    let mut input = vec![
        serde_json::json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}}),
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    ];
    for (n, (name, arguments)) in calls.iter().enumerate() {
        input.push(
            serde_json::json!({"jsonrpc": "2.0", "id": n + 2, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}}),
        );
    }
    let stdin = input.iter().fold(String::new(), |mut all, m| {
        writeln!(all, "{m}").unwrap();
        all
    });
    let out = cmd
        .arg("mcp")
        .timeout(std::time::Duration::from_secs(60))
        .write_stdin(stdin)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let mut answers: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    answers.sort_by_key(|a| a["id"].as_u64());
    assert_eq!(answers.len(), calls.len() + 2, "{answers:?}");
    assert_eq!(answers[0]["result"]["serverInfo"]["name"], "ctxgraph");
    let list = answers[1]["result"].clone();
    let results = answers[2..].iter().map(|a| a["result"].clone()).collect();
    (list, results)
}

fn tool_text(result: &Value) -> (bool, &str) {
    (
        result["isError"].as_bool().unwrap_or(false),
        result["content"][0]["text"].as_str().unwrap(),
    )
}

#[test]
fn mcp_server_answers_every_tool() {
    let env = Env::new();
    write_log_sources(&env.project);
    env.run(&["index"]);
    manifest_for_log(&env, "fixtures/logs/cargo-build.log", "cargo build");

    let calls = [
        ("output_search", serde_json::json!({"text": "cannot add"})),
        (
            "output_show",
            serde_json::json!({"source": "1", "lines": "1-3"}),
        ),
        ("session_journal", serde_json::json!({"session": "s-1"})),
        ("graph_node", serde_json::json!({"name": "scale"})),
        (
            "graph_neighbors",
            serde_json::json!({"node": "parse", "direction": "in", "kinds": ["calls"]}),
        ),
        (
            "graph_path",
            serde_json::json!({"from": "src/main.rs#main", "to": "parse"}),
        ),
        ("graph_outline", serde_json::json!({"path": "util.c"})),
        (
            "graph_community",
            serde_json::json!({"path": "src/parser.rs"}),
        ),
        ("graph_overview", serde_json::json!({})),
        ("stats", serde_json::json!({})),
    ];
    // Started outside the project, as Claude Code may; the project comes
    // from CLAUDE_PROJECT_DIR.
    let mut cmd = env.cmd();
    cmd.current_dir(env.home.parent().unwrap())
        .env("CLAUDE_CONFIG_DIR", claude_config_with_transcript(&env));
    let (list, results) = mcp_session(cmd, &calls);

    let mut names: Vec<&str> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    let mut expected: Vec<&str> = calls.iter().map(|(name, _)| *name).collect();
    expected.sort_unstable();
    assert_eq!(names, expected);

    let expect = [
        "1:",
        "     1  ",
        "Files edited (1):",
        "function scale  util.c:2-2",
        "<- calls (inferred) function main  src/main.rs:3-7",
        "--calls (inferred)-->\nfunction parse",
        "L2-2  function scale\nL3-8  function main\n",
        "src/parser.rs belongs together with 1 other file",
        "3 files, ",
        "graph:    3 files",
    ];
    for ((name, _), (result, wanted)) in calls.iter().zip(results.iter().zip(expect)) {
        let (is_error, text) = tool_text(result);
        assert!(!is_error, "{name}: {text}");
        assert!(text.contains(wanted), "{name}: {text}");
    }
}

#[test]
fn mcp_tool_failures_and_long_answers_are_reported_in_the_answer() {
    let env = Env::new();
    write_log_sources(&env.project);
    env.run(&["index"]);
    manifest_for_log(&env, "fixtures/logs/cargo-build.log", "cargo build");

    let mut cmd = env.cmd();
    cmd.env("CTXGRAPH_MCP__MAX_OUTPUT_BYTES", "200");
    let (_, results) = mcp_session(
        cmd,
        &[
            ("output_show", serde_json::json!({"source": "1"})),
            ("graph_neighbors", serde_json::json!({"node": "main"})),
            (
                "graph_neighbors",
                serde_json::json!({"node": "parse", "direction": "up"}),
            ),
            ("output_show", serde_json::json!({"source": "999"})),
        ],
    );
    let (is_error, cut) = tool_text(&results[0]);
    assert!(!is_error);
    assert!(cut.contains("[ctxgraph] Answer cut at "), "{cut}");
    assert!(cut.len() < 400, "{cut}");
    for (result, wanted) in results[1..].iter().zip([
        "2 nodes are named main",
        "unknown direction \"up\"",
        "no stored output with id 999",
    ]) {
        let (is_error, text) = tool_text(result);
        assert!(is_error, "{text}");
        assert!(text.contains(wanted), "{text}");
    }
}

/// The plugin runs `ctxgraph` with these arguments; a renamed command or
/// event would silently disable it.
#[test]
fn the_plugin_runs_commands_the_binary_has() {
    let env = Env::new();
    let read = |path: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(repo_file(path)).unwrap()).unwrap()
    };
    let mut invocations: Vec<Vec<String>> = Vec::new();
    let hooks = read("packaging/claude-code/hooks/hooks.json");
    for groups in hooks["hooks"].as_object().unwrap().values() {
        for group in groups.as_array().unwrap() {
            for hook in group["hooks"].as_array().unwrap() {
                let words: Vec<String> = hook["command"]
                    .as_str()
                    .unwrap()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
                assert_eq!(words[0], "ctxgraph");
                invocations.push(words[1..].to_vec());
            }
        }
    }
    let mcp = read("packaging/claude-code/.mcp.json");
    for server in mcp["mcpServers"].as_object().unwrap().values() {
        assert_eq!(server["command"], "ctxgraph");
        invocations.push(
            server["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap().to_owned())
                .collect(),
        );
    }
    assert_eq!(invocations.len(), 3, "{invocations:?}");
    for args in invocations {
        env.cmd().args(&args).arg("--help").assert().success();
    }

    env.run(&["setup", "--scope", "local", "--binary", "/opt/bin/ctxgraph"]);
    let installed: Value = serde_json::from_slice(
        &std::fs::read(env.project.join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    let events = |value: &Value| -> Vec<String> {
        let mut keys: Vec<String> = value["hooks"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(events(&hooks), events(&installed));
}
