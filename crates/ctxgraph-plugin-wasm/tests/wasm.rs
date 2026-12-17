//! The WASM host against the guest plugins in `plugins/` (design 5.5.1).

mod support;

use std::path::{Path, PathBuf};

use ctxgraph_core::Error;
use ctxgraph_core::config::{PluginSpec, WasmConfig};
use ctxgraph_core::event::{Action, HookEvent, HookKind, ToolOutput};
use ctxgraph_core::graph::{Confidence, EdgeKind, NodeId, NodeKind};
use ctxgraph_core::output::{LineRange, SelectionInput};
use ctxgraph_core::signal::{ClassifyContext, LineSignal, Severity, Signal, SignalKind};
use ctxgraph_core::traits::{LoadedPlugin, PluginHost};
use ctxgraph_plugin_wasm::{WasmHost, WasmSettings, guest_path};
use serde_json::json;
use support::plugin_dir;

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn host_with(&self, limits: WasmConfig, env: &[(&str, &str)]) -> WasmHost {
        WasmHost::new(WasmSettings {
            cache_dir: self.path().join("cache"),
            project_root: self.path().join("project"),
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            limits,
        })
    }

    fn host(&self) -> WasmHost {
        self.host_with(WasmConfig::default(), &[])
    }

    fn spec(
        &self,
        crate_dir: &str,
        capabilities: &[&str],
        options: serde_json::Value,
    ) -> PluginSpec {
        let path = plugin_dir(&self.path().join("plugins"), crate_dir);
        PluginSpec {
            name: Path::new(crate_dir)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            path,
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            enabled: true,
            options: toml::Value::try_from(options)
                .unwrap()
                .as_table()
                .unwrap()
                .clone(),
        }
    }
}

fn load(host: &WasmHost, spec: &PluginSpec) -> LoadedPlugin {
    host.load(spec).unwrap_or_else(|err| panic!("{err}"))
}

fn event(tool: &str, output: Option<&str>) -> HookEvent {
    HookEvent {
        host: "claude-code".to_owned(),
        kind: HookKind::PostToolUse,
        session_id: "s-1".to_owned(),
        tool_use_id: None,
        tool_name: Some(tool.to_owned()),
        tool_input: json!({"command": "go test ./..."}),
        output: output.map(|text| ToolOutput {
            text: text.to_owned(),
            persisted: None,
        }),
        cwd: PathBuf::from("/work"),
        project_root: Some(PathBuf::from("/work")),
        session_source: None,
        raw: json!({}),
    }
}

/// What the probe policy reported for one call, or the error.
fn probe(host: &WasmHost, spec: &PluginSpec) -> Result<String, Error> {
    let loaded = load(host, spec);
    match loaded.policies[0].evaluate(&event("Probe", Some("abc")))? {
        Some(Action::DenyRedirect { message }) => Ok(message),
        other => panic!("unexpected answer {other:?}"),
    }
}

#[test]
fn the_example_classifier_finds_go_test_signals() {
    let fixture = Fixture::new();
    let loaded = load(
        &fixture.host(),
        &fixture.spec("examples/go-test-classifier", &[], json!({})),
    );
    let classifier = &loaded.classifiers[0];
    assert_eq!(classifier.name(), "go-test-classifier");
    assert!(!classifier.is_fallback());
    let lines = [
        "=== RUN   TestParse",
        "    parser_test.go:42: want 3, got 4",
        "--- FAIL: TestParse (0.00s)",
        "FAIL",
        "FAIL\texample.com/parser\t0.01s",
        "ok  \texample.com/lexer\t0.02s",
        "panic: runtime error: index out of range",
    ];
    let context = ClassifyContext {
        tool_name: "Bash",
        command: Some("go test ./..."),
    };
    let signal = |line, kind: SignalKind, severity| LineSignal {
        line,
        signal: Signal { kind, severity },
    };
    assert_eq!(
        classifier.classify_all(&context, &lines),
        vec![
            signal(2, SignalKind::Error, Severity::Error),
            signal(3, SignalKind::Failure, Severity::Error),
            signal(4, SignalKind::Summary, Severity::Error),
            signal(5, SignalKind::Summary, Severity::Error),
            signal(6, SignalKind::TestSummary, Severity::Info),
            signal(7, SignalKind::Panic, Severity::Fatal),
        ]
    );
    let mut one = Vec::new();
    classifier.classify(&context, "--- FAIL: TestLex (0.00s)", &mut one);
    assert_eq!(
        one,
        vec![Signal {
            kind: SignalKind::Failure,
            severity: Severity::Error
        }]
    );
}

/// The example extractor's graph of a small guide, checking its info.
fn extracted_guide() -> ctxgraph_core::graph::FileGraph {
    let fixture = Fixture::new();
    let loaded = load(
        &fixture.host(),
        &fixture.spec("examples/markdown-extractor", &[], json!({})),
    );
    let extractor = &loaded.extractors[0];
    assert_eq!(extractor.language(), "markdown-extractor");
    assert_eq!(extractor.extensions(), &["md", "markdown"]);
    assert_eq!(extractor.version(), "0.1.0+1");
    let source = "\
# Guide
See [setup](#setup).
## Setup
```
# not a heading
```
## Usage
Back to [setup](README.md#setup).
# Guide
";
    extractor
        .extract(Path::new("docs/guide.md"), source.as_bytes())
        .unwrap()
}

#[test]
fn the_example_extractor_builds_nested_sections() {
    let graph = extracted_guide();
    let nodes: Vec<(String, NodeKind, String, u64, u64)> = graph
        .nodes
        .iter()
        .map(|n| {
            (
                n.id.0.clone(),
                n.kind.clone(),
                n.qualified_name.clone(),
                n.span.start_line,
                n.span.end_line,
            )
        })
        .collect();
    let section = NodeKind::Custom("section".to_owned());
    assert_eq!(
        nodes,
        vec![
            (
                "docs/guide.md#".to_owned(),
                NodeKind::File,
                "docs/guide.md".to_owned(),
                1,
                9
            ),
            (
                "docs/guide.md#guide".to_owned(),
                section.clone(),
                "Guide".to_owned(),
                1,
                8
            ),
            (
                "docs/guide.md#guide/setup".to_owned(),
                section.clone(),
                "Guide > Setup".to_owned(),
                3,
                6
            ),
            (
                "docs/guide.md#guide/usage".to_owned(),
                section.clone(),
                "Guide > Usage".to_owned(),
                7,
                8
            ),
            (
                "docs/guide.md#guide@9".to_owned(),
                section,
                "Guide".to_owned(),
                9,
                9
            ),
        ]
    );
}

#[test]
fn the_example_extractor_adds_containment_and_link_references() {
    let graph = extracted_guide();
    let contains: Vec<(&str, &str)> = graph
        .edges
        .iter()
        .map(|e| {
            assert_eq!(e.kind, EdgeKind::Contains);
            assert_eq!(e.confidence, Confidence::Extracted);
            assert_eq!(e.origin.as_deref(), Some("markdown-extractor"));
            (e.from.0.as_str(), e.to.0.as_str())
        })
        .collect();
    assert_eq!(
        contains,
        vec![
            ("docs/guide.md#", "docs/guide.md#guide"),
            ("docs/guide.md#guide", "docs/guide.md#guide/setup"),
            ("docs/guide.md#guide", "docs/guide.md#guide/usage"),
            ("docs/guide.md#", "docs/guide.md#guide@9"),
        ]
    );
    let references: Vec<(NodeId, &str, u64)> = graph
        .references
        .iter()
        .map(|r| (r.from.clone(), r.name.as_str(), r.line))
        .collect();
    assert_eq!(
        references,
        vec![
            (NodeId("docs/guide.md#guide".to_owned()), "setup", 2),
            (NodeId("docs/guide.md#guide/usage".to_owned()), "setup", 8),
        ]
    );
}

#[test]
fn a_selector_plugin_gets_its_options_and_its_ranges_are_used() {
    let fixture = Fixture::new();
    let loaded = load(
        &fixture.host(),
        &fixture.spec("tests/head-selector", &[], json!({"lines": 2})),
    );
    let lines = ["a", "b", "c", "d", "e", "f"];
    let signals = [LineSignal {
        line: 5,
        signal: Signal {
            kind: SignalKind::Error,
            severity: Severity::Error,
        },
    }];
    let selection = loaded.selectors[0].select(&SelectionInput {
        lines: &lines,
        signals: &signals,
        budget_bytes: 100,
        query: None,
    });
    assert_eq!(
        selection.shown,
        vec![
            LineRange { first: 1, last: 2 },
            LineRange { first: 5, last: 5 }
        ]
    );
}

#[test]
fn a_policy_plugin_sees_the_event_without_the_output_text() {
    let fixture = Fixture::new();
    let spec = fixture.spec("tests/probe-policy", &[], json!({}));
    let report = probe(&fixture.host(), &spec).unwrap();
    assert_eq!(report, r#"event=3:{"command":"go test ./..."}:/work"#);
    let loaded = load(&fixture.host(), &spec);
    assert_eq!(
        loaded.policies[0].evaluate(&event("Bash", None)).unwrap(),
        None
    );
}

#[test]
fn without_grants_a_plugin_reaches_no_file_variable_or_network() {
    let fixture = Fixture::new();
    let secret = fixture.path().join("secret.txt");
    std::fs::write(&secret, "s3cret").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let spec = fixture.spec(
        "tests/probe-policy",
        &[],
        json!({
            "read": guest_path(&secret),
            "write": guest_path(&fixture.path().join("written.txt")),
            "env": "PROBE_SECRET",
            "connect": listener.local_addr().unwrap().to_string(),
        }),
    );
    let host = fixture.host_with(WasmConfig::default(), &[("PROBE_SECRET", "s3cret")]);
    let report = probe(&host, &spec).unwrap();
    assert!(!report.contains("s3cret"), "{report}");
    assert!(report.starts_with("read=err:"), "{report}");
    assert!(report.contains(";write=err:"), "{report}");
    assert!(report.contains(";env=unset;"), "{report}");
    assert!(report.contains(";connect=err:"), "{report}");
    assert!(!fixture.path().join("written.txt").exists());
}

#[test]
fn granted_directories_variables_and_network_are_reachable() {
    let fixture = Fixture::new();
    let project = fixture.path().join("project");
    std::fs::create_dir_all(project.join("data")).unwrap();
    std::fs::create_dir_all(project.join("out")).unwrap();
    std::fs::write(project.join("data/input.txt"), "hello").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let spec = fixture.spec(
        "tests/probe-policy",
        &["read:data", "write:out", "env:PROBE_SECRET", "network"],
        json!({
            "read": guest_path(&project.join("data/input.txt")),
            "write": guest_path(&project.join("out/result.txt")),
            "env": "PROBE_SECRET",
            "connect": listener.local_addr().unwrap().to_string(),
        }),
    );
    let host = fixture.host_with(WasmConfig::default(), &[("PROBE_SECRET", "s3cret")]);
    let report = probe(&host, &spec).unwrap();
    assert!(
        report.starts_with("read=ok:hello;write=ok:;env=s3cret;connect=ok:;"),
        "{report}"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("out/result.txt")).unwrap(),
        "probe"
    );

    // A read grant does not allow writing.
    let spec = fixture.spec(
        "tests/probe-policy",
        &["read:data"],
        json!({"write": guest_path(&project.join("data/other.txt"))}),
    );
    let report = probe(&fixture.host(), &spec).unwrap();
    assert!(report.starts_with("write=err:"), "{report}");
    assert!(!project.join("data/other.txt").exists());
}

#[test]
fn a_call_that_runs_out_of_fuel_fails_and_the_next_call_works() {
    let fixture = Fixture::new();
    let limits = WasmConfig {
        fuel_per_call: 50_000_000,
        ..WasmConfig::default()
    };
    let host = fixture.host_with(limits.clone(), &[]);
    let err = probe(
        &host,
        &fixture.spec("tests/probe-policy", &[], json!({"spin": true})),
    )
    .unwrap_err();
    assert!(err.to_string().contains("probe-policy"), "{err}");
    assert!(err.to_string().contains("fuel"), "{err}");
    let report = probe(&host, &fixture.spec("tests/probe-policy", &[], json!({}))).unwrap();
    assert!(report.starts_with("event="), "{report}");
}

#[test]
fn memory_beyond_the_limit_fails_the_call() {
    let fixture = Fixture::new();
    let limits = WasmConfig {
        max_memory_bytes: 32 * 1024 * 1024,
        ..WasmConfig::default()
    };
    let host = fixture.host_with(limits, &[]);
    let spec = fixture.spec("tests/probe-policy", &[], json!({"alloc_mb": 64}));
    let err = probe(&host, &spec).unwrap_err();
    assert!(matches!(err, Error::Plugin { .. }), "{err}");
    let within = fixture.spec("tests/probe-policy", &[], json!({"alloc_mb": 8}));
    assert!(probe(&host, &within).unwrap().starts_with("alloc=8388608;"));
}

#[test]
fn a_panic_or_an_error_in_a_plugin_is_an_error_naming_it() {
    let fixture = Fixture::new();
    let host = fixture.host();
    let err = probe(
        &host,
        &fixture.spec("tests/probe-policy", &[], json!({"panic": true})),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .starts_with("plugin probe-policy: evaluate failed"),
        "{err}"
    );
    let err = probe(
        &host,
        &fixture.spec("tests/probe-policy", &[], json!({"error": "no thanks"})),
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "plugin probe-policy: no thanks");
}

fn write_manifest(dir: &Path, text: &str) {
    std::fs::write(dir.join("plugin.toml"), text).unwrap();
}

#[test]
fn bad_manifests_and_grants_are_reported_with_the_plugin_name() {
    let fixture = Fixture::new();
    let host = fixture.host();
    let mut spec = fixture.spec("tests/probe-policy", &[], json!({}));
    let original = std::fs::read_to_string(spec.path.join("plugin.toml")).unwrap();
    let cases = [
        (
            original.replace("kind = \"wasm\"", "kind = \"process\""),
            "kind \"process\" is not \"wasm\"",
        ),
        (
            original.replace(
                "interface_version = \"0.1.0\"",
                "interface_version = \"0.2.0\"",
            ),
            "interface version 0.2.0",
        ),
        (
            original.replace(
                "component = \"plugin.wasm\"",
                "component = \"../plugin.wasm\"",
            ),
            "must be a file name",
        ),
        (
            original.replace("interface = \"policy\"", "interface = \"classifier\""),
            "does not fit its interface",
        ),
        (
            original.replace(
                "component = \"plugin.wasm\"",
                "component = \"missing.wasm\"",
            ),
            "missing.wasm",
        ),
        (format!("{original}unknown = 1\n"), "unknown field"),
    ];
    for (manifest, expected) in cases {
        write_manifest(&spec.path, &manifest);
        let err = host.load(&spec).unwrap_err().to_string();
        assert!(err.contains("probe-policy"), "{err}");
        assert!(err.contains(expected), "{expected:?} not in {err}");
    }
    write_manifest(&spec.path, &original);
    spec.capabilities = vec!["filesystem".to_owned()];
    let err = host.load(&spec).unwrap_err().to_string();
    assert!(err.contains("unknown capability \"filesystem\""), "{err}");
    spec.capabilities = vec!["read:does-not-exist".to_owned()];
    let err = host.load(&spec).unwrap_err().to_string();
    assert!(err.contains("cannot open granted directory"), "{err}");
}

#[test]
fn compiled_components_go_to_the_cache_directory() {
    let fixture = Fixture::new();
    load(
        &fixture.host(),
        &fixture.spec("examples/go-test-classifier", &[], json!({})),
    );
    let cache = fixture.path().join("cache");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    // wasmtime writes cache entries on a worker thread.
    while walk_files(&cache) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "nothing cached in {}",
            cache.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn walk_files(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .map(|e| {
                if e.path().is_dir() {
                    walk_files(&e.path())
                } else {
                    1
                }
            })
            .sum()
    })
}
