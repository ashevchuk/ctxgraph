//! Process-level timing of the hook binary (design section 8): start to exit,
//! answered in the hook's own process and through the daemon. Criterion
//! cannot time a child process from spawn to exit, so this is a plain
//! harness.

use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::Instant;

#[path = "../../ctxgraph-plugin-wasm/tests/support/mod.rs"]
mod support;

const RUNS: usize = 200;
/// Design decision D14: the pass-through p50 above the p50 of a bare process
/// start (`--version`) measured in the same run.
const PASS_THROUGH_OWN_WORK_BUDGET_P50_MS: f64 = 1.5;
/// Design decision D11: trimming 1 MB in a cold hook process, p95.
const COLD_TRIM_BUDGET_P95_MS: f64 = 50.0;
/// Design section 8 and D12: updating the graph for an edited file of up to
/// 2,000 lines, through the daemon, from hook start to exit.
const UPDATE_BUDGET_P95_MS: f64 = 20.0;
/// Design section 8 and D18: with typical plugins enabled, hooks answered
/// through the daemon stay within twice the built-in budgets. A cold hook
/// process pays for loading the plugin and is reported, not budgeted.
const PLUGIN_BUDGET_FACTOR: f64 = 2.0;

/// Runs `args` `RUNS` times with `stdin`, calling `before` with the run
/// number first, and returns sorted wall times in ms.
fn time_runs_with(
    args: &[&str],
    stdin: &[u8],
    home: &std::path::Path,
    project: &std::path::Path,
    daemon: bool,
    before: &dyn Fn(usize),
) -> Vec<f64> {
    let mut times: Vec<f64> = (0..RUNS)
        .map(|run| {
            before(run);
            let start = Instant::now();
            let mut child = Command::new(env!("CARGO_BIN_EXE_ctxgraph"))
                .args(args)
                .env("CTXGRAPH_HOME", home)
                .env("CTXGRAPH_DAEMON__ENABLED", daemon.to_string())
                .env("CLAUDE_PROJECT_DIR", project)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(stdin).unwrap();
            let output = child.wait_with_output().unwrap();
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            assert!(output.status.success());
            elapsed
        })
        .collect();
    times.sort_by(f64::total_cmp);
    times
}

fn time_runs(
    args: &[&str],
    stdin: &[u8],
    home: &std::path::Path,
    project: &std::path::Path,
    daemon: bool,
) -> Vec<f64> {
    time_runs_with(args, stdin, home, project, daemon, &|_| {})
}

fn ctxgraph(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ctxgraph"))
        .args(args)
        .env("CTXGRAPH_HOME", home)
        .output()
        .unwrap()
}

/// Starts the daemon for `home` and waits until it answers.
fn start_daemon(home: &std::path::Path, project: &std::path::Path) -> std::process::Child {
    let child = Command::new(env!("CARGO_BIN_EXE_ctxgraph"))
        .args(["--project", &project.to_string_lossy(), "daemon", "run"])
        .env("CTXGRAPH_HOME", home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    while !ctxgraph(home, &["daemon", "status"]).status.success() {
        assert!(Instant::now() < deadline, "the daemon did not start");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child
}

/// The budgeted figure of each case: p50 for pass-through, p95 otherwise.
struct Suite {
    pass_through_p50: f64,
    trim: f64,
    edit_changed: f64,
}

fn p50(times: &[f64]) -> f64 {
    times[RUNS / 2]
}

fn report(name: &str, times: &[f64]) -> f64 {
    let p95 = times[RUNS * 95 / 100];
    println!(
        "{name} ({RUNS} runs): p50 {:.2} ms, p95 {p95:.2} ms, max {:.2} ms",
        times[RUNS / 2],
        times[RUNS - 1]
    );
    p95
}

fn suite(home: &std::path::Path, project: &std::path::Path, payload: &[u8], daemon: bool) -> Suite {
    let mode = if daemon {
        "through the daemon"
    } else {
        "cold process"
    };
    let hook = time_runs(
        &["hook", "claude-code", "post-tool-use"],
        payload,
        home,
        project,
        daemon,
    );
    report(&format!("hook pass-through, {mode}"), &hook);

    let log_text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/logs/cargo-test.log"),
    )
    .unwrap();
    let mut large: serde_json::Value = serde_json::from_slice(payload).unwrap();
    large["tool_input"]["command"] = "cargo test".into();
    large["tool_response"]["stdout"] = log_text.repeat(1024 * 1024 / log_text.len() + 1).into();
    let large = large.to_string().into_bytes();
    let trim = time_runs(
        &["hook", "claude-code", "post-tool-use"],
        &large,
        home,
        project,
        daemon,
    );
    let trim_p95 = report(&format!("hook trim 1 MB, {mode}"), &trim);

    // An edit of a 2,000-line Rust file: the hook re-extracts it.
    let source_file = project.join("src/engine.rs");
    std::fs::create_dir_all(source_file.parent().unwrap()).unwrap();
    let mut source = String::new();
    for i in 0..400 {
        writeln!(
            source,
            "pub fn step_{i}(value: usize) -> usize {{\n    let doubled = value * 2;\n    step_{}(doubled)\n}}\n",
            i + 1
        )
        .unwrap();
    }
    std::fs::write(&source_file, &source).unwrap();
    let mut edit: serde_json::Value = serde_json::from_slice(payload).unwrap();
    edit["tool_name"] = "Write".into();
    edit["tool_input"] = serde_json::json!({"file_path": source_file, "content": source});
    edit["tool_response"] = serde_json::json!({"type": "update", "filePath": source_file});
    let edit = edit.to_string().into_bytes();
    let args = ["hook", "claude-code", "post-tool-use"];
    let unchanged = time_runs(&args, &edit, home, project, daemon);
    report(
        &format!("hook edit, 2,000-line file unchanged, {mode}"),
        &unchanged,
    );
    let changed = time_runs_with(&args, &edit, home, project, daemon, &|run| {
        let mut content = source.clone();
        writeln!(content, "// revision {run}").unwrap();
        std::fs::write(&source_file, content).unwrap();
    });
    let edit_p95 = report(
        &format!("hook edit, 2,000-line file changed (one line), {mode}"),
        &changed,
    );
    Suite {
        pass_through_p50: p50(&hook),
        trim: trim_p95,
        edit_changed: edit_p95,
    }
}

/// Pass-through own work (p50 above `baseline_p50`) and 1 MB trim p95 with
/// a policy plugin, which runs on every hook call, and a classifier plugin
/// in the trim's chain.
fn plugin_suite(
    home: &std::path::Path,
    project: &std::path::Path,
    payload: &[u8],
    daemon: bool,
    baseline_p50: f64,
) -> (f64, f64) {
    let mode = if daemon {
        "through the daemon"
    } else {
        "cold process"
    };
    let args = ["hook", "claude-code", "post-tool-use"];
    let hook = time_runs(&args, payload, home, project, daemon);
    report(&format!("plugins: hook pass-through, {mode}"), &hook);
    let mut large: serde_json::Value = serde_json::from_slice(payload).unwrap();
    let log = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/logs/cargo-test.log"),
    )
    .unwrap();
    large["tool_input"]["command"] = "cargo test".into();
    large["tool_response"]["stdout"] = log.repeat(1024 * 1024 / log.len() + 1).into();
    let trim = time_runs(
        &args,
        &large.to_string().into_bytes(),
        home,
        project,
        daemon,
    );
    let trim_p95 = report(&format!("plugins: hook trim 1 MB, {mode}"), &trim);
    (p50(&hook) - baseline_p50, trim_p95)
}

/// Enables the example classifier and the test policy in `project`.
fn enable_plugins(project: &std::path::Path, plugins_parent: &std::path::Path) {
    let classifier = support::plugin_dir(plugins_parent, "examples/go-test-classifier");
    let policy = support::plugin_dir(plugins_parent, "tests/probe-policy");
    let config = format!(
        "[hook]\npolicies = [\"probe-policy\", \"rules\"]\n\n[output]\nclassifiers = [\"go-test-classifier\", \"cargo\", \"gcc\", \"cmake\", \"pytest\", \"python\", \"tsc\", \"eslint\", \"jest\", \"node\", \"generic\"]\n\n[[plugins]]\nname = \"go-test-classifier\"\npath = {:?}\n\n[[plugins]]\nname = \"probe-policy\"\npath = {:?}\n",
        classifier.to_string_lossy(),
        policy.to_string_lossy()
    );
    std::fs::write(project.join(".ctxgraph.toml"), config).unwrap();
}

fn main() -> std::process::ExitCode {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let payload = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/claude-code/post-tool-use-bash.json"),
    )
    .unwrap();

    let baseline = time_runs(&["--version"], b"", home.path(), &project, false);
    report("process baseline (--version)", &baseline);
    let baseline_p50 = p50(&baseline);
    let cold = suite(home.path(), &project, &payload, false);
    let mut daemon = start_daemon(home.path(), &project);
    let warm = suite(home.path(), &project, &payload, true);
    let stopped = ctxgraph(home.path(), &["daemon", "stop"]);
    assert!(stopped.status.success());
    let _ = daemon.wait();

    enable_plugins(&project, &home.path().join("plugins"));
    let (cold_plugin_work, cold_plugin_trim) =
        plugin_suite(home.path(), &project, &payload, false, baseline_p50);
    let mut daemon = start_daemon(home.path(), &project);
    let (warm_plugin_work, warm_plugin_trim) =
        plugin_suite(home.path(), &project, &payload, true, baseline_p50);
    let stopped = ctxgraph(home.path(), &["daemon", "stop"]);
    assert!(stopped.status.success());
    let _ = daemon.wait();

    // A process policy (Python) first in hook.policies; it runs only in the
    // daemon, so a hook hands even a pass-through there.
    let policy = support::process_plugin_dir(&home.path().join("plugins"), "proc-policy", "policy");
    std::fs::write(
        project.join(".ctxgraph.toml"),
        format!(
            "[hook]\npolicies = [\"proc-policy\", \"rules\"]\n\n[[plugins]]\nname = \"proc-policy\"\npath = {:?}\n",
            policy.to_string_lossy()
        ),
    )
    .unwrap();
    let mut daemon = start_daemon(home.path(), &project);
    let args = ["hook", "claude-code", "post-tool-use"];
    let process_hook = time_runs(&args, &payload, home.path(), &project, true);
    report(
        "process plugin: hook pass-through, through the daemon",
        &process_hook,
    );
    let process_work = p50(&process_hook) - baseline_p50;
    let stopped = ctxgraph(home.path(), &["daemon", "stop"]);
    assert!(stopped.status.success());
    let _ = daemon.wait();

    let log = home.path().join("state/errors.log");
    assert!(
        !log.exists(),
        "pass-through must not log errors: {}",
        log.display()
    );
    let cold_own_work = cold.pass_through_p50 - baseline_p50;
    let warm_own_work = warm.pass_through_p50 - baseline_p50;
    println!(
        "pass-through p50 above the baseline p50: {cold_own_work:.2} ms cold, {warm_own_work:.2} ms through the daemon"
    );
    println!(
        "budgets: pass-through p50 above baseline <= {PASS_THROUGH_OWN_WORK_BUDGET_P50_MS} ms, cold 1 MB trim p95 <= {COLD_TRIM_BUDGET_P95_MS} ms"
    );
    println!("budget: single-file update through the daemon p95 <= {UPDATE_BUDGET_P95_MS} ms");
    println!(
        "plugins: pass-through p50 above the baseline p50: {cold_plugin_work:.2} ms cold, {warm_plugin_work:.2} ms through the daemon"
    );
    println!(
        "plugins: 1 MB trim p95: {cold_plugin_trim:.2} ms cold, {warm_plugin_trim:.2} ms through the daemon"
    );
    println!(
        "process plugin: pass-through p50 above the baseline p50: {process_work:.2} ms through the daemon"
    );
    let plugin_work_budget = PLUGIN_BUDGET_FACTOR * PASS_THROUGH_OWN_WORK_BUDGET_P50_MS;
    let plugin_trim_budget = PLUGIN_BUDGET_FACTOR * COLD_TRIM_BUDGET_P95_MS;
    println!(
        "plugin budgets through the daemon (section 8, D18, {PLUGIN_BUDGET_FACTOR}x): pass-through above baseline <= {plugin_work_budget} ms, 1 MB trim p95 <= {plugin_trim_budget} ms; cold process reported only"
    );
    let over = [
        cold_own_work > PASS_THROUGH_OWN_WORK_BUDGET_P50_MS,
        warm_own_work > PASS_THROUGH_OWN_WORK_BUDGET_P50_MS,
        cold.trim > COLD_TRIM_BUDGET_P95_MS,
        warm.trim > COLD_TRIM_BUDGET_P95_MS,
        warm.edit_changed > UPDATE_BUDGET_P95_MS,
        warm_plugin_work > plugin_work_budget,
        warm_plugin_trim > plugin_trim_budget,
        process_work > plugin_work_budget,
    ];
    if over.contains(&true) {
        eprintln!("over budget");
        // Returned, not `process::exit`: the temporary directory (hundreds
        // of megabytes, often on a RAM-backed /tmp) must be dropped.
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
