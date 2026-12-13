//! Design section 8: a full `ctxgraph index` of a 100,000-line repository
//! within 10 s, timed as a process from start to exit. Exits non-zero over
//! budget.
//!
//! The corpus is generated (six languages, deterministic) unless
//! `CTXGRAPH_BENCH_CORPUS` names a directory to index instead.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const RUNS: usize = 5;
const CORPUS_LINES: usize = 100_000;
const LINES_PER_FILE: usize = 500;
const BUDGET_MS: f64 = 10_000.0;
const CORPUS_ENV: &str = "CTXGRAPH_BENCH_CORPUS";

/// One generated file of about `LINES_PER_FILE` lines: definitions that call
/// definitions of the neighboring file, so references resolve across files.
fn source(language: &str, file: usize) -> String {
    let next = file + 1;
    let mut out = String::new();
    let mut i = 0;
    while out.lines().count() < LINES_PER_FILE {
        match language {
            "rs" => writeln!(
                out,
                "/// Step {i}.\npub fn f{file}_{i}(input: &str) -> usize {{\n    let parts: Vec<&str> = input.split(',').collect();\n    if parts.is_empty() {{\n        return 0;\n    }}\n    f{next}_{i}(input) + parts.len()\n}}\n\npub struct S{file}_{i} {{\n    count: usize,\n}}\n\nimpl S{file}_{i} {{\n    pub fn run(&mut self) -> usize {{\n        self.count += f{file}_{i}(\"a,b\");\n        self.count\n    }}\n}}\n"
            ),
            "py" => writeln!(
                out,
                "def f{file}_{i}(text):\n    \"\"\"Step {i}.\"\"\"\n    parts = text.split(',')\n    if not parts:\n        return 0\n    return f{next}_{i}(text) + len(parts)\n\n\nclass C{file}_{i}:\n    def __init__(self):\n        self.count = 0\n\n    def run(self):\n        self.count += f{file}_{i}('a,b')\n        return self.count\n\n"
            ),
            "ts" => writeln!(
                out,
                "export function f{file}_{i}(text: string): number {{\n  const parts = text.split(',');\n  if (parts.length === 0) {{\n    return 0;\n  }}\n  return f{next}_{i}(text) + parts.length;\n}}\n\nexport class C{file}_{i} {{\n  private count = 0;\n\n  run(): number {{\n    this.count += f{file}_{i}('a,b');\n    return this.count;\n  }}\n}}\n"
            ),
            "js" => writeln!(
                out,
                "function f{file}_{i}(text) {{\n  const parts = text.split(',');\n  if (parts.length === 0) {{\n    return 0;\n  }}\n  return f{next}_{i}(text) + parts.length;\n}}\n\nclass C{file}_{i} {{\n  constructor() {{\n    this.count = 0;\n  }}\n\n  run() {{\n    this.count += f{file}_{i}('a,b');\n    return this.count;\n  }}\n}}\n"
            ),
            "c" => writeln!(
                out,
                "/* Step {i}. */\nint f{file}_{i}(const char *text) {{\n    int parts = 1;\n    for (const char *p = text; *p; p++) {{\n        if (*p == ',') {{\n            parts++;\n        }}\n    }}\n    return f{next}_{i}(text) + parts;\n}}\n\nstruct s{file}_{i} {{\n    int count;\n}};\n"
            ),
            "cpp" => writeln!(
                out,
                "int f{file}_{i}(const std::string &text) {{\n    int parts = 1;\n    for (char c : text) {{\n        if (c == ',') {{\n            parts++;\n        }}\n    }}\n    return f{next}_{i}(text) + parts;\n}}\n\nclass C{file}_{i} {{\npublic:\n    int run() {{\n        count += f{file}_{i}(\"a,b\");\n        return count;\n    }}\nprivate:\n    int count = 0;\n}};\n"
            ),
            other => unreachable!("no generator for {other}"),
        }
        .unwrap();
        i += 1;
    }
    out
}

/// Writes the generated corpus under `root` and returns its line count.
fn generate(root: &Path) -> usize {
    const LANGUAGES: [&str; 6] = ["rs", "py", "ts", "js", "c", "cpp"];
    let mut lines = 0;
    let mut file = 0;
    while lines < CORPUS_LINES {
        let language = LANGUAGES[file % LANGUAGES.len()];
        let dir = root.join(language).join(format!("m{}", file / 60));
        std::fs::create_dir_all(&dir).unwrap();
        let text = source(language, file);
        lines += text.lines().count();
        std::fs::write(dir.join(format!("f{file}.{language}")), text).unwrap();
        file += 1;
    }
    lines
}

fn index(home: &Path, project: &Path) -> (f64, String) {
    let start = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_ctxgraph"))
        .args(["--project", &project.to_string_lossy(), "index"])
        .env("CTXGRAPH_HOME", home)
        .output()
        .unwrap();
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (elapsed, String::from_utf8(output.stdout).unwrap())
}

fn main() -> std::process::ExitCode {
    let dir = tempfile::tempdir().unwrap();
    let (project, described) = if let Some(path) = std::env::var_os(CORPUS_ENV) {
        let path = PathBuf::from(path);
        let described = path.display().to_string();
        (path, described)
    } else {
        let root = dir.path().join("corpus");
        let lines = generate(&root);
        (root, format!("generated corpus, {lines} lines"))
    };
    println!("index_process: {described}");

    let mut full = Vec::new();
    for run in 0..RUNS {
        // A fresh home each run: an empty database, a full index.
        let home = dir.path().join(format!("home-{run}"));
        let (ms, report) = index(&home, &project);
        if run == 0 {
            print!("  {report}");
        }
        full.push(ms);
    }
    full.sort_by(f64::total_cmp);
    let home = dir.path().join("home-0");
    let mut unchanged: Vec<f64> = (0..RUNS).map(|_| index(&home, &project).0).collect();
    unchanged.sort_by(f64::total_cmp);

    println!(
        "full index ({RUNS} runs): median {:.0} ms, max {:.0} ms (budget {BUDGET_MS:.0} ms)",
        full[RUNS / 2],
        full[RUNS - 1]
    );
    println!(
        "re-index, nothing changed ({RUNS} runs): median {:.0} ms, max {:.0} ms",
        unchanged[RUNS / 2],
        unchanged[RUNS - 1]
    );
    if full[RUNS / 2] > BUDGET_MS {
        eprintln!("full index median over budget");
        // Returned, not `process::exit`: the temporary directory (hundreds
        // of megabytes, often on a RAM-backed /tmp) must be dropped.
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
