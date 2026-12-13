//! End-to-end: `ctxgraph plugin` commands and hooks with WASM plugins, in
//! the hook's own process and through the daemon (design 5.5.1, D16).

#[path = "../../ctxgraph-plugin-wasm/tests/support/mod.rs"]
mod support;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("project")).unwrap();
        Self { dir }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    fn cmd(&self, daemon: bool) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ctxgraph"));
        cmd.env("CTXGRAPH_HOME", self.home())
            // Behavior, not speed: a loaded runner compiling a plugin in a
            // debug daemon must not turn the answer into a fallback.
            .env("CTXGRAPH_HOOK__DEADLINE_MS", "60000")
            .env("CTXGRAPH_DAEMON__REPLY_TIMEOUT_MS", "60000")
            .env("CTXGRAPH_DAEMON__ENABLED", daemon.to_string())
            .env("CLAUDE_PROJECT_DIR", self.project())
            .current_dir(self.project());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(false).args(args).output().unwrap()
    }

    fn configure(&self, config: &str) {
        std::fs::write(self.project().join(".ctxgraph.toml"), config).unwrap();
    }

    fn hook(&self, daemon: bool, event: &str, payload: &serde_json::Value) -> String {
        use std::io::Write as _;
        let mut child = self
            .cmd(daemon)
            .args(["hook", "claude-code", event])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    }

    fn error_log(&self) -> String {
        std::fs::read_to_string(self.home().join("state/errors.log")).unwrap_or_default()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.run(&["daemon", "stop"]);
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn go_test_payload() -> serde_json::Value {
    let mut log = String::new();
    for i in 0..300 {
        writeln!(log, "=== RUN   TestCase{i}\n--- PASS: TestCase{i} (0.00s)").unwrap();
        if i == 150 {
            log.push_str("--- FAIL: TestMiddle (0.00s)\n");
        }
    }
    json!({
        "session_id": "s-1", "cwd": "/work", "hook_event_name": "PostToolUse",
        "tool_name": "Bash", "tool_input": {"command": "go test ./..."},
        "tool_response": {"stdout": log, "stderr": "", "interrupted": false, "isImage": false}
    })
}

#[test]
fn install_list_and_check_a_plugin() {
    let env = Env::new();
    let source = support::plugin_dir(env.dir.path(), "tests/probe-policy");
    let installed = env.run(&["plugin", "install", &source.to_string_lossy()]);
    assert!(installed.status.success(), "{}", text(&installed));
    let report = text(&installed);
    // Joined part by part: the report prints the platform's separators.
    let target = env.home().join("data").join("plugins").join("probe-policy");
    assert!(
        report.starts_with(&format!(
            "installed probe-policy policy 0.1.0 into {}",
            target.display()
        )),
        "{report}"
    );
    assert!(
        report.contains("[[plugins]]\nname = \"probe-policy\""),
        "{report}"
    );
    assert!(report.contains("# it asks for: read:<dir>"), "{report}");
    assert!(target.join("plugin.toml").is_file() && target.join("plugin.wasm").is_file());

    let listed = text(&env.run(&["plugin", "list"]));
    assert!(
        listed.contains("probe-policy  installed, not configured"),
        "{listed}"
    );

    env.configure(&format!(
        "[[plugins]]\nname = \"probe-policy\"\npath = {:?}\ncapabilities = [\"network\", \"env:HOME\"]\n",
        target.to_string_lossy()
    ));
    let listed = text(&env.run(&["plugin", "list"]));
    assert!(
        listed.starts_with("probe-policy  enabled  policy wasm 0.1.0"),
        "{listed}"
    );
    assert!(listed.contains("  granted: network, env:HOME"), "{listed}");

    let checked = env.run(&["plugin", "check"]);
    let report = text(&checked);
    assert!(checked.status.success(), "{report}");
    assert!(
        report.contains("probe-policy  ok  policy 0.1.0  load "),
        "{report}"
    );
    assert!(report.contains("evaluate one event: "), "{report}");
    assert!(
        report.contains("asks for, not granted: read:<dir>, write:<dir>, env:<NAME>"),
        "{report}"
    );
    assert!(
        report.contains("granted, not asked for: env:HOME"),
        "{report}"
    );

    // Installing again replaces it.
    let again = text(&env.run(&["plugin", "install", &source.to_string_lossy()]));
    assert!(again.starts_with("replaced probe-policy"), "{again}");
}

#[test]
fn install_refuses_what_does_not_load_and_check_fails_on_it() {
    let env = Env::new();
    let source = support::plugin_dir(env.dir.path(), "tests/probe-policy");
    std::fs::write(source.join("plugin.wasm"), b"junk").unwrap();
    let refused = env.run(&["plugin", "install", &source.to_string_lossy()]);
    assert!(!refused.status.success());
    assert!(
        text(&refused).contains("does not load"),
        "{}",
        text(&refused)
    );
    assert!(
        !env.home()
            .join("data")
            .join("plugins")
            .join("probe-policy")
            .exists()
    );

    env.configure(&format!(
        "[[plugins]]\nname = \"broken\"\npath = {:?}\n",
        source.to_string_lossy()
    ));
    let checked = env.run(&["plugin", "check"]);
    assert_eq!(checked.status.code(), Some(1), "{}", text(&checked));
    assert!(
        text(&checked).contains("broken  FAILED  plugin broken: cannot compile"),
        "{}",
        text(&checked)
    );
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The answer with the stored output's id removed, which differs per call.
fn without_source_ids(answer: &str) -> String {
    answer
        .lines()
        .map(|line| {
            line.split_whitespace()
                .map(|w| {
                    if w.trim_matches(|c: char| !c.is_ascii_digit())
                        .chars()
                        .all(|c| c.is_ascii_digit())
                        && w.chars().any(|c| c.is_ascii_digit())
                    {
                        "N"
                    } else {
                        w
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_classifier_plugin_answers_the_same_in_the_hook_and_through_the_daemon() {
    let env = Env::new();
    let plugin = support::plugin_dir(env.dir.path(), "examples/go-test-classifier");
    env.configure(&format!(
        "[output]\nclassifiers = [\"go-test-classifier\", \"generic\"]\n\n[[plugins]]\nname = \"go-test-classifier\"\npath = {:?}\n",
        plugin.to_string_lossy()
    ));
    let payload = go_test_payload();
    let local = env.hook(false, "post-tool-use", &payload);
    assert!(local.contains("--- FAIL: TestMiddle"), "{local}");

    let mut daemon = env
        .cmd(false)
        .args(["daemon", "run"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the daemon answers", || {
        env.run(&["daemon", "status"]).status.success()
    });
    let delegated = env.hook(true, "post-tool-use", &payload);
    let status = text(&env.run(&["daemon", "status"]));
    assert!(status.contains("requests: 1"), "{status}");
    assert_eq!(without_source_ids(&delegated), without_source_ids(&local));
    assert_eq!(env.error_log(), "");
    env.run(&["daemon", "stop"]);
    daemon.wait().unwrap();
}

#[test]
fn a_failing_plugin_lets_the_tool_call_through_and_logs_one_line() {
    let env = Env::new();
    let plugin = support::plugin_dir(env.dir.path(), "tests/probe-policy");
    env.configure(&format!(
        "[hook]\npolicies = [\"probe-policy\", \"rules\"]\n\n[[plugins]]\nname = \"probe-policy\"\npath = {:?}\noptions = {{ panic = true }}\n",
        plugin.to_string_lossy()
    ));
    let probe =
        json!({"session_id": "s-1", "cwd": "/work", "tool_name": "Probe", "tool_input": {}});
    assert_eq!(env.hook(false, "pre-tool-use", &probe), "");
    let log = env.error_log();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(
        log.contains("plugin probe-policy: evaluate failed"),
        "{log}"
    );
}

#[test]
fn a_granted_variable_reaches_the_plugin_through_the_daemon() {
    let env = Env::new();
    let plugin = support::plugin_dir(env.dir.path(), "tests/probe-policy");
    env.configure(&format!(
        "[hook]\npolicies = [\"probe-policy\", \"rules\"]\n\n[[plugins]]\nname = \"probe-policy\"\npath = {:?}\ncapabilities = [\"env:PROBE_VALUE\"]\noptions = {{ env = \"PROBE_VALUE\" }}\n",
        plugin.to_string_lossy()
    ));
    let probe =
        json!({"session_id": "s-1", "cwd": "/work", "tool_name": "Probe", "tool_input": {}});
    let mut daemon = env
        .cmd(false)
        .args(["daemon", "run"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the daemon answers", || {
        env.run(&["daemon", "status"]).status.success()
    });
    let cmd_value = |value: &str| {
        use std::io::Write as _;
        let mut child = env
            .cmd(true)
            .env("PROBE_VALUE", value)
            .args(["hook", "claude-code", "pre-tool-use"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(probe.to_string().as_bytes())
            .unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    let first = cmd_value("one");
    let second = cmd_value("two");
    assert!(first.contains("env=one;"), "{first}");
    assert!(second.contains("env=two;"), "{second}");
    let status = text(&env.run(&["daemon", "status"]));
    assert!(status.contains("requests: 2"), "{status}");
    assert_eq!(env.error_log(), "");
    env.run(&["daemon", "stop"]);
    daemon.wait().unwrap();
}
