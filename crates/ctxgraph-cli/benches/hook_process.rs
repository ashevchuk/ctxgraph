//! Process-level timing of the hook binary (design section 8): start to exit
//! for a small output that passes through. Criterion cannot time a child
//! process from spawn to exit, so this is a plain harness.

use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::Instant;

const RUNS: usize = 200;
const BUDGET_P95_MS: f64 = 5.0;
/// Design decision D11: trimming 1 MB in a cold hook process, p95.
const COLD_TRIM_BUDGET_P95_MS: f64 = 50.0;

/// Runs `args` `RUNS` times with `stdin`, calling `before` with the run
/// number first, and returns sorted wall times in ms.
fn time_runs_with(
    args: &[&str],
    stdin: &[u8],
    home: &std::path::Path,
    project: &std::path::Path,
    before: &dyn Fn(usize),
) -> Vec<f64> {
    let mut times: Vec<f64> = (0..RUNS)
        .map(|run| {
            before(run);
            let start = Instant::now();
            let mut child = Command::new(env!("CARGO_BIN_EXE_ctxgraph"))
                .args(args)
                .env("CTXGRAPH_HOME", home)
                .env("CTXGRAPH_DAEMON__ENABLED", "false")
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
) -> Vec<f64> {
    time_runs_with(args, stdin, home, project, &|_| {})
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

fn main() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let payload = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/claude-code/post-tool-use-bash.json"),
    )
    .unwrap();

    let baseline = time_runs(&["--version"], b"", home.path(), &project);
    report("process baseline (--version)", &baseline);
    let hook = time_runs(
        &["hook", "claude-code", "post-tool-use"],
        &payload,
        home.path(),
        &project,
    );
    let p95 = report("hook pass-through", &hook);

    let log_text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/logs/cargo-test.log"),
    )
    .unwrap();
    let mut large: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    large["tool_input"]["command"] = "cargo test".into();
    large["tool_response"]["stdout"] = log_text.repeat(1024 * 1024 / log_text.len() + 1).into();
    let large = large.to_string().into_bytes();
    let trim = time_runs(
        &["hook", "claude-code", "post-tool-use"],
        &large,
        home.path(),
        &project,
    );
    let trim_p95 = report("hook trim 1 MB, cold process", &trim);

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
    let mut edit: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    edit["tool_name"] = "Write".into();
    edit["tool_input"] = serde_json::json!({"file_path": source_file, "content": source});
    edit["tool_response"] = serde_json::json!({"type": "update", "filePath": source_file});
    let edit = edit.to_string().into_bytes();
    let args = ["hook", "claude-code", "post-tool-use"];
    let unchanged = time_runs(&args, &edit, home.path(), &project);
    report(
        "hook edit, 2,000-line file unchanged, cold process",
        &unchanged,
    );
    let changed = time_runs_with(&args, &edit, home.path(), &project, &|run| {
        let mut content = source.clone();
        writeln!(content, "// revision {run}").unwrap();
        std::fs::write(&source_file, content).unwrap();
    });
    report("hook edit, 2,000-line file changed, cold process", &changed);

    let log = home.path().join("state/errors.log");
    assert!(
        !log.exists(),
        "pass-through must not log errors: {}",
        log.display()
    );
    println!(
        "budgets: pass-through p95 <= {BUDGET_P95_MS} ms, cold 1 MB trim p95 <= {COLD_TRIM_BUDGET_P95_MS} ms"
    );
    if p95 > BUDGET_P95_MS || trim_p95 > COLD_TRIM_BUDGET_P95_MS {
        eprintln!("over budget");
        std::process::exit(1);
    }
}
