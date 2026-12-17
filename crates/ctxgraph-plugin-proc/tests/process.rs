//! The process plugin host against `plugins/tests/scripted-process`
//! (design 5.5.3).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ctxgraph_core::config::{PluginSpec, ProcessConfig};
use ctxgraph_core::event::{Action, HookEvent, HookKind, ToolOutput};
use ctxgraph_core::graph::{Endpoint, Enrichment, Score};
use ctxgraph_core::output::SelectionInput;
use ctxgraph_core::signal::ClassifyContext;
use ctxgraph_core::traits::{LoadedPlugin, PluginHost as _};
use ctxgraph_plugin_proc::{ProcessHost, ProcessSettings};
use serde_json::json;

/// `python3`, or `python` where only that exists (Windows runners).
fn python() -> &'static str {
    static PYTHON: std::sync::OnceLock<&str> = std::sync::OnceLock::new();
    PYTHON.get_or_init(|| {
        for candidate in ["python3", "python"] {
            let works = std::process::Command::new(candidate)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success());
            if works {
                return candidate;
            }
        }
        panic!("these tests need python3 or python on PATH");
    })
}

struct Fixture {
    dir: tempfile::TempDir,
    stderr: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            stderr: Arc::default(),
        }
    }

    /// A plugin directory for `interface`, named `name`.
    fn plugin(&self, name: &str, interface: &str) -> PathBuf {
        let dir = self.dir.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins/tests/scripted-process/plugin.py");
        std::fs::copy(source, dir.join("plugin.py")).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!(
                "name = {name:?}\nversion = \"0.1.0\"\nkind = \"process\"\ninterface = {interface:?}\ninterface_version = \"0.1.0\"\ncommand = [{:?}, \"plugin.py\"]\n",
                python()
            ),
        )
        .unwrap();
        dir
    }

    fn host(&self, config: ProcessConfig) -> ProcessHost {
        let lines = self.stderr.clone();
        ProcessHost::new(ProcessSettings {
            project_root: self.dir.path().to_path_buf(),
            config,
            stderr: Arc::new(move |line: &str| lines.lock().unwrap().push(line.to_owned())),
        })
    }

    fn load(
        &self,
        name: &str,
        interface: &str,
        options: serde_json::Value,
        config: ProcessConfig,
    ) -> LoadedPlugin {
        let spec = PluginSpec {
            name: name.to_owned(),
            path: self.plugin(name, interface),
            capabilities: Vec::new(),
            enabled: true,
            options: toml::Value::try_from(options)
                .unwrap()
                .as_table()
                .unwrap()
                .clone(),
        };
        self.host(config)
            .load(&spec)
            .unwrap_or_else(|err| panic!("{err}"))
    }
}

fn quick() -> ProcessConfig {
    ProcessConfig {
        call_timeout_ms: 5_000,
        enrich_timeout_ms: 5_000,
        restart_delay_ms: 300,
    }
}

fn probe() -> HookEvent {
    HookEvent {
        host: "claude-code".to_owned(),
        kind: HookKind::PreToolUse,
        session_id: "s".to_owned(),
        tool_use_id: None,
        tool_name: Some("Probe".to_owned()),
        tool_input: json!({"a": 1}),
        output: Some(ToolOutput {
            text: "abc".to_owned(),
            persisted: None,
        }),
        cwd: PathBuf::from("/work"),
        project_root: None,
        session_source: None,
        raw: json!({}),
    }
}

fn deny_message(action: Option<Action>) -> String {
    match action {
        Some(Action::DenyRedirect { message }) => message,
        other => panic!("{other:?}"),
    }
}

fn pid(message: &str) -> &str {
    message.split_whitespace().next().unwrap()
}

#[test]
fn every_interface_answers_over_json_rpc() {
    let fixture = Fixture::new();
    let classifier = fixture.load("c", "classifier", json!({}), quick());
    let context = ClassifyContext {
        tool_name: "Bash",
        command: None,
    };
    let found = classifier.classifiers[0].classify_all(&context, &["ok", "FAIL x", "ok"]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].line, 2);
    assert!(!classifier.classifiers[0].is_fallback());

    let selector = fixture.load("s", "selector", json!({}), quick());
    let shown = selector.selectors[0].select(&SelectionInput {
        lines: &["a", "b", "c"],
        signals: &[],
        budget_bytes: 10,
        query: None,
    });
    assert_eq!(shown.shown.len(), 1);
    assert_eq!((shown.shown[0].first, shown.shown[0].last), (1, 2));

    let policy = fixture.load("p", "policy", json!({}), quick());
    let message = deny_message(policy.policies[0].evaluate(&probe()).unwrap());
    assert!(
        message.ends_with(r#"kind=pre_tool_use input={"a": 1} bytes=3"#),
        "{message}"
    );

    let extractor = fixture.load("e", "extractor", json!({}), quick());
    assert_eq!(extractor.extractors[0].extensions(), &["txt"]);
    assert_eq!(extractor.extractors[0].version(), "0.1.0+1");
    let graph = extractor.extractors[0]
        .extract(Path::new("a.txt"), b"x\ndef run\n")
        .unwrap();
    assert_eq!(graph.nodes.len(), 2);
    assert_eq!(graph.nodes[1].id.0, "a.txt#run");
    assert_eq!(graph.edges[0].origin.as_deref(), Some("e"));
    let not_utf8 = extractor.extractors[0].extract(Path::new("b.txt"), &[0xff, 0xfe]);
    assert!(not_utf8.unwrap_err().to_string().contains("not UTF-8"));

    let enricher = fixture.load("n", "enricher", json!({"state": "v1"}), quick());
    let enricher = &enricher.enrichers[0];
    assert_eq!(enricher.version(), "0.1.0+1");
    let Enrichment::Contribution(contribution) = enricher.enrich(fixture.dir.path(), None).unwrap()
    else {
        panic!("a contribution");
    };
    assert_eq!(contribution.state, "v1");
    assert_eq!(contribution.nodes[0].key, "topic");
    assert_eq!(
        contribution.edges[0].from,
        Endpoint::At {
            path: PathBuf::from("notes.txt"),
            line: 2
        }
    );
    assert_eq!(contribution.edges[0].score, Score::new(0.5));
    assert_eq!(
        enricher.enrich(fixture.dir.path(), Some("v1")).unwrap(),
        Enrichment::Unchanged
    );
}

#[test]
fn a_crashed_plugin_waits_out_the_delay_and_is_started_again() {
    let fixture = Fixture::new();
    let policy = fixture.load("crashing", "policy", json!({"crash_after": 2}), quick());
    let policy = &policy.policies[0];
    let first = deny_message(policy.evaluate(&probe()).unwrap());
    let err = policy.evaluate(&probe()).unwrap_err().to_string();
    assert!(
        err.starts_with("plugin crashing: evaluate: the process exited"),
        "{err}"
    );
    let waiting = policy.evaluate(&probe()).unwrap_err().to_string();
    assert!(
        waiting.contains("failed 1 times in a row; not started again"),
        "{waiting}"
    );
    std::thread::sleep(Duration::from_millis(400));
    let again = deny_message(policy.evaluate(&probe()).unwrap());
    assert_ne!(pid(&first), pid(&again), "a new process answers");
}

#[test]
fn a_hanging_plugin_is_killed_at_its_timeout() {
    let fixture = Fixture::new();
    let config = ProcessConfig {
        call_timeout_ms: 300,
        ..quick()
    };
    let policy = fixture.load("hanging", "policy", json!({"hang_on": "evaluate"}), config);
    let start = Instant::now();
    let err = policy.policies[0]
        .evaluate(&probe())
        .unwrap_err()
        .to_string();
    assert!(err.contains("evaluate: no answer in time"), "{err}");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn a_remote_error_keeps_the_process_and_garbage_restarts_it() {
    let fixture = Fixture::new();
    let erring = fixture.load("erring", "selector", json!({"error_on": "select"}), quick());
    let input = SelectionInput {
        lines: &["a"],
        signals: &[],
        budget_bytes: 10,
        query: None,
    };
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        erring.selectors[0].select(&input)
    }));
    let message = *panicked.unwrap_err().downcast::<String>().unwrap();
    assert_eq!(message, "plugin erring: asked to fail select");

    let garbled = fixture.load(
        "garbled",
        "policy",
        json!({"garbage_on": "evaluate"}),
        quick(),
    );
    let err = garbled.policies[0]
        .evaluate(&probe())
        .unwrap_err()
        .to_string();
    assert!(err.contains("protocol error: not JSON"), "{err}");
}

#[test]
fn standard_error_reaches_the_log_with_the_plugin_name() {
    let fixture = Fixture::new();
    let policy = fixture.load("talky", "policy", json!({"stderr": "warming up"}), quick());
    policy.policies[0].evaluate(&probe()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fixture
        .stderr
        .lock()
        .unwrap()
        .iter()
        .any(|l| l == "plugin talky stderr: warming up")
    {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            fixture.stderr.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn bad_manifests_are_reported() {
    let fixture = Fixture::new();
    let dir = fixture.plugin("bad", "policy");
    let original = std::fs::read_to_string(dir.join("plugin.toml")).unwrap();
    let host = fixture.host(quick());
    let spec = PluginSpec {
        name: "bad".to_owned(),
        path: dir.clone(),
        capabilities: Vec::new(),
        enabled: true,
        options: toml::Table::new(),
    };
    let cases = [
        (
            original.replace("kind = \"process\"", "kind = \"wasm\""),
            "kind \"wasm\" is not \"process\"",
        ),
        (
            original.replace(
                &format!("command = [{:?}, \"plugin.py\"]", python()),
                "command = []",
            ),
            "`command` needs a program",
        ),
    ];
    for (manifest, expected) in cases {
        std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
        let err = host.load(&spec).unwrap_err().to_string();
        assert!(err.contains(expected), "{expected:?} not in {err}");
    }
    // A policy starts its process on first use, so a missing program shows
    // there.
    std::fs::write(
        dir.join("plugin.toml"),
        original.replace(
            &format!("command = [{:?}, \"plugin.py\"]", python()),
            "command = [\"./no-such-program\"]",
        ),
    )
    .unwrap();
    let loaded = host.load(&spec).unwrap();
    let err = loaded.policies[0]
        .evaluate(&probe())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("cannot start ") && err.contains("no-such-program"),
        "{err}"
    );
}
