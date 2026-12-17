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
        "[output]\ntrim_threshold_bytes = 8192\nclassifiers = [\"go-test-classifier\", \"generic\"]\n\n[[plugins]]\nname = \"go-test-classifier\"\npath = {:?}\n",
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

#[test]
fn enricher_edges_show_in_graph_neighbors_with_score_and_origin() {
    let env = Env::new();
    let plugin = support::plugin_dir(env.dir.path(), "tests/fixed-enricher");
    std::fs::create_dir_all(env.project().join("src")).unwrap();
    std::fs::write(
        env.project().join("src/lib.rs"),
        "pub fn parse() {\n    let x = 1;\n}\n",
    )
    .unwrap();
    env.configure(&format!(
        "[graph]\nenrichers = [\"fixed-enricher\"]\n\n[[plugins]]\nname = \"fixed-enricher\"\npath = {:?}\noptions = {{ state = \"s\", path = \"src/lib.rs\", line = 2, score = 0.8 }}\n",
        plugin.to_string_lossy()
    ));
    let indexed = text(&env.run(&["index"]));
    assert!(
        indexed.contains(
            "enricher fixed-enricher: 1 nodes, 1 edges, 1 edges dropped (unresolved endpoints)"
        ),
        "{indexed}"
    );
    let neighbors = text(&env.run(&["graph", "neighbors", "parse"]));
    assert!(
        neighbors.contains("-> relates_to (inferred 0.80 by fixed-enricher) concept The idea  /enrichment/fixed-enricher  id: /enrichment/fixed-enricher#idea"),
        "{neighbors}"
    );
    let again = text(&env.run(&["index"]));
    assert!(
        again.contains("enricher fixed-enricher: unchanged"),
        "{again}"
    );
}

fn probe_payload() -> serde_json::Value {
    json!({"session_id": "s-1", "cwd": "/work", "tool_name": "Probe", "tool_input": {}})
}

/// Processes running the scripted plugin from `dir` (Linux: read from
/// `/proc`).
fn running_plugins(dir: &std::path::Path) -> usize {
    std::fs::read_dir("/proc").map_or(0, |entries| {
        entries
            .flatten()
            .filter(|e| std::fs::read_link(e.path().join("cwd")).is_ok_and(|cwd| cwd == dir))
            .count()
    })
}

#[test]
fn a_process_policy_answers_through_the_daemon_from_one_kept_process() {
    let env = Env::new();
    let plugin = support::process_plugin_dir(env.dir.path(), "proc-policy", "policy");
    env.configure(&format!(
        "[hook]\npolicies = [\"proc-policy\", \"rules\"]\n\n[[plugins]]\nname = \"proc-policy\"\npath = {:?}\n",
        plugin.to_string_lossy()
    ));
    // Without the daemon the process policy has no opinion and nothing starts.
    assert_eq!(env.hook(false, "pre-tool-use", &probe_payload()), "");
    if cfg!(target_os = "linux") {
        assert_eq!(running_plugins(&plugin), 0);
    }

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
    let first = env.hook(true, "pre-tool-use", &probe_payload());
    let second = env.hook(true, "pre-tool-use", &probe_payload());
    let reason = |answer: &str| -> String {
        let value: serde_json::Value =
            serde_json::from_str(answer).unwrap_or_else(|_| panic!("{answer:?}"));
        value["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (first, second) = (reason(&first), reason(&second));
    assert!(first.contains("kind=pre_tool_use"), "{first}");
    assert_eq!(
        first.split_whitespace().next(),
        second.split_whitespace().next(),
        "one plugin process answers both calls"
    );
    if cfg!(target_os = "linux") {
        assert_eq!(running_plugins(&plugin), 1);
    }
    assert_eq!(env.error_log(), "");
    env.run(&["daemon", "stop"]);
    daemon.wait().unwrap();
    if cfg!(target_os = "linux") {
        wait_until("the plugin exits with the daemon", || {
            running_plugins(&plugin) == 0
        });
    }
}

#[test]
fn a_hanging_process_plugin_never_holds_a_hook_past_its_timeout() {
    let env = Env::new();
    let plugin = support::process_plugin_dir(env.dir.path(), "stuck", "policy");
    env.configure(&format!(
        "[hook]\npolicies = [\"stuck\", \"rules\"]\n\n[process]\ncall_timeout_ms = 300\n\n[[plugins]]\nname = \"stuck\"\npath = {:?}\noptions = {{ hang_on = \"evaluate\" }}\n",
        plugin.to_string_lossy()
    ));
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
    let start = Instant::now();
    assert_eq!(env.hook(true, "pre-tool-use", &probe_payload()), "");
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
    let log = env.error_log();
    assert!(
        log.contains("plugin stuck: evaluate: no answer in time"),
        "{log}"
    );
    env.run(&["daemon", "stop"]);
    daemon.wait().unwrap();
}

#[test]
fn index_runs_a_process_extractor_and_enricher() {
    let env = Env::new();
    let extractor = support::process_plugin_dir(env.dir.path(), "txt-lang", "extractor");
    let enricher = support::process_plugin_dir(env.dir.path(), "topics", "enricher");
    std::fs::write(env.project().join("notes.txt"), "intro\ndef summary\n").unwrap();
    env.configure(&format!(
        "[graph]\nlanguages = [\"rust\", \"txt-lang\"]\nenrichers = [\"topics\"]\n\n[[plugins]]\nname = \"txt-lang\"\npath = {:?}\n\n[[plugins]]\nname = \"topics\"\npath = {:?}\n",
        extractor.to_string_lossy(),
        enricher.to_string_lossy()
    ));
    let indexed = text(&env.run(&["index"]));
    assert!(indexed.contains("1 extracted"), "{indexed}");
    assert!(
        indexed.contains("enricher topics: 1 nodes, 1 edges, 0 edges dropped"),
        "{indexed}"
    );
    let neighbors = text(&env.run(&["graph", "neighbors", "summary"]));
    assert!(
        neighbors.contains("-> about (inferred 0.50 by topics) concept Topic"),
        "{neighbors}"
    );
}

/// The graphify adapter, with the manifest naming this machine's Python.
fn graphify_plugin(parent: &std::path::Path) -> PathBuf {
    let dir = parent.join("graphify");
    std::fs::create_dir_all(&dir).unwrap();
    let source = support::repo_root().join("plugins/graphify");
    std::fs::copy(source.join("adapter.py"), dir.join("adapter.py")).unwrap();
    let manifest = std::fs::read_to_string(source.join("plugin.toml"))
        .unwrap()
        .replace("\"python3\"", &format!("{:?}", support::python()));
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    dir
}

/// A graph.json as graphify writes it, for `src/lib.rs` below.
fn graphify_graph(score: f64) -> String {
    json!({
        "directed": true, "multigraph": false, "graph": {},
        "nodes": [
            {"id": "src_lib_parse", "label": "parse", "file_type": "code", "source_file": "src/lib.rs", "source_location": "L1"},
            {"id": "src_lib_lex", "label": "lex", "file_type": "code", "source_file": "src/lib.rs", "source_location": "L5"},
            {"id": "tokens", "label": "Tokens", "file_type": "concept", "source_file": ""},
            {"id": "lonely", "label": "Lonely", "file_type": "concept", "source_file": ""},
            {"id": "design_md_why", "label": "Why parse first", "file_type": "rationale", "source_file": "DESIGN.md", "source_location": "L3"}
        ],
        "links": [
            {"source": "src_lib_parse", "target": "src_lib_lex", "relation": "calls", "confidence": "INFERRED", "confidence_score": score, "source_file": "src/lib.rs", "source_location": "L2"},
            {"source": "src_lib_parse", "target": "src_lib_lex", "relation": "references", "confidence": "EXTRACTED", "confidence_score": 1.0},
            {"source": "src_lib_lex", "target": "tokens", "relation": "conceptually_related_to", "confidence": "AMBIGUOUS", "confidence_score": 0.4},
            {"source": "design_md_why", "target": "src_lib_parse", "relation": "rationale_for", "confidence": "EXTRACTED", "confidence_score": 1.0},
            {"source": "src_lib_parse", "target": "nowhere", "relation": "calls", "confidence": "INFERRED", "confidence_score": 0.9}
        ],
        "hyperedges": []
    })
    .to_string()
}

#[test]
fn the_graphify_adapter_brings_inferred_edges_and_concepts() {
    let env = Env::new();
    let plugin = graphify_plugin(env.dir.path());
    std::fs::create_dir_all(env.project().join("src")).unwrap();
    std::fs::create_dir_all(env.project().join("graphify-out")).unwrap();
    std::fs::write(
        env.project().join("src/lib.rs"),
        "pub fn parse() {\n    lex();\n}\n\npub fn lex() {}\n",
    )
    .unwrap();
    let graph = env.project().join("graphify-out/graph.json");
    std::fs::write(&graph, graphify_graph(0.8)).unwrap();
    env.configure(&format!(
        "[graph]\nenrichers = [\"graphify\"]\n\n[[plugins]]\nname = \"graphify\"\npath = {:?}\n",
        plugin.to_string_lossy()
    ));
    let indexed = text(&env.run(&["index"]));
    // Kept: the inferred call, the ambiguous link to a concept, the
    // rationale; the extracted code-to-code reference is not imported, an
    // edge to an unknown node is skipped by the adapter, and the concept
    // without edges is left out.
    assert!(
        indexed.contains("enricher graphify: 2 nodes, 3 edges, 0 edges dropped"),
        "{indexed}"
    );
    let parse = text(&env.run(&["graph", "neighbors", "parse"]));
    assert!(
        parse.contains("-> calls (inferred 0.80 by graphify) function lex"),
        "{parse}"
    );
    assert!(
        parse.contains(
            "<- rationale_for (extracted by graphify) rationale Why parse first  DESIGN.md:3-3"
        ),
        "{parse}"
    );
    assert!(
        !parse.contains("references (extracted by graphify)"),
        "{parse}"
    );
    let lex = text(&env.run(&["graph", "neighbors", "lex"]));
    assert!(
        lex.contains("-> conceptually_related_to (inferred 0.40 by graphify) concept Tokens"),
        "{lex}"
    );

    assert!(text(&env.run(&["index"])).contains("enricher graphify: unchanged"));
    // A rebuilt graph replaces the contribution. Its state is size and
    // modification time, so the new graph differs in size too: some file
    // systems keep whole seconds.
    std::fs::write(&graph, graphify_graph(0.65)).unwrap();
    assert!(text(&env.run(&["index"])).contains("enricher graphify: 2 nodes, 3 edges"));
    let parse = text(&env.run(&["graph", "neighbors", "parse"]));
    assert!(
        parse.contains("calls (inferred 0.65 by graphify)"),
        "{parse}"
    );
    assert!(!parse.contains("0.80"), "{parse}");

    // Without a graph the adapter contributes nothing.
    std::fs::remove_file(&graph).unwrap();
    assert!(
        text(&env.run(&["index"])).contains("enricher graphify: 0 nodes, 0 edges"),
        "graph removed"
    );
}

#[test]
fn install_list_and_check_a_process_plugin() {
    let env = Env::new();
    let source = support::process_plugin_dir(env.dir.path(), "proc-tool", "enricher");
    let installed = env.run(&["plugin", "install", &source.to_string_lossy()]);
    assert!(installed.status.success(), "{}", text(&installed));
    let target = env.home().join("data").join("plugins").join("proc-tool");
    assert!(
        target.join("plugin.py").is_file(),
        "the whole directory is copied"
    );
    assert!(text(&installed).starts_with("installed proc-tool enricher 0.1.0"));

    env.configure(&format!(
        "[[plugins]]\nname = \"proc-tool\"\npath = {:?}\ncapabilities = [\"network\"]\n",
        target.to_string_lossy()
    ));
    let listed = text(&env.run(&["plugin", "list"]));
    assert!(
        listed.starts_with("proc-tool  enabled  enricher process 0.1.0"),
        "{listed}"
    );
    let checked = env.run(&["plugin", "check"]);
    let report = text(&checked);
    assert!(checked.status.success(), "{report}");
    assert!(
        report.contains("proc-tool  ok  enricher 0.1.0  load "),
        "{report}"
    );
    assert!(report.contains("enrich the project: "), "{report}");
    assert!(report.contains("(median of 3)"), "{report}");
    assert!(
        report.contains("a process plugin: not sandboxed"),
        "{report}"
    );
}
