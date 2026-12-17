//! Plugins from `[[plugins]]` working through the engine like built-ins
//! (design 5.5.1): named in the classifier chain, the policy list and the
//! languages, loaded only when used.

#[path = "../../ctxgraph-plugin-wasm/tests/support/mod.rs"]
mod support;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ctxgraph_core::event::HookKind;
use ctxgraph_core::traits::GraphStore as _;
use ctxgraph_engine::{HookContext, IndexRun, Paths, Setup, Triage};
use serde_json::{Value, json};

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("project")).unwrap();
        Self { dir }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    fn plugin(&self, crate_dir: &str) -> PathBuf {
        support::plugin_dir(&self.dir.path().join("plugins"), crate_dir)
    }

    /// Writes the project configuration and loads it.
    fn setup(&self, config: &str) -> Setup {
        std::fs::write(self.root().join(".ctxgraph.toml"), config).unwrap();
        Setup::load(
            Paths::new(Some(self.dir.path().join("home"))).unwrap(),
            self.root(),
            Vec::new(),
        )
        .unwrap()
    }
}

fn plugin_entry(name: &str, path: &Path) -> String {
    format!(
        "[[plugins]]\nname = {name:?}\npath = {:?}\n",
        path.to_string_lossy()
    )
}

fn go_test_log() -> String {
    let mut log = String::new();
    for i in 0..300 {
        writeln!(log, "=== RUN   TestCase{i}").unwrap();
        writeln!(log, "--- PASS: TestCase{i} (0.00s)").unwrap();
        if i == 150 {
            log.push_str("    middle_test.go:7: want 1, got 2\n--- FAIL: TestMiddle (0.00s)\n");
        }
    }
    log.push_str("FAIL\nFAIL\texample.com/m\t0.31s\n");
    log
}

fn bash_payload(command: &str, stdout: &str) -> Vec<u8> {
    json!({
        "session_id": "s-1", "cwd": "/work", "hook_event_name": "PostToolUse",
        "tool_name": "Bash", "tool_input": {"command": command},
        "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false, "isImage": false}
    })
    .to_string()
    .into_bytes()
}

fn shown(setup: &Setup, kind: HookKind, payload: &[u8]) -> String {
    let engine = setup
        .engine("claude-code", setup.registries().unwrap())
        .unwrap();
    let answer = engine
        .handle(kind, payload, &HookContext::default())
        .unwrap()
        .expect("an answer");
    let value: Value = serde_json::from_str(&answer).unwrap();
    value["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap_or_else(|| {
            value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
        })
        .to_owned()
}

#[test]
fn a_classifier_plugin_in_the_chain_changes_what_a_trim_shows() {
    let project = Project::new();
    let plugin = project.plugin("examples/go-test-classifier");
    let payload = bash_payload("go test ./...", &go_test_log());

    let without = shown(
        &project.setup("[output]\ntrim_threshold_bytes = 8192\n"),
        HookKind::PostToolUse,
        &payload,
    );
    assert!(!without.contains("--- FAIL: TestMiddle"), "{without}");

    let config = format!(
        "[output]\ntrim_threshold_bytes = 8192\nclassifiers = [\"go-test-classifier\", \"cargo\", \"generic\"]\n\n{}",
        plugin_entry("go-test-classifier", &plugin)
    );
    let with = shown(&project.setup(&config), HookKind::PostToolUse, &payload);
    assert!(with.contains("--- FAIL: TestMiddle"), "{with}");
    assert!(with.contains("middle_test.go:7: want 1, got 2"), "{with}");
}

#[test]
fn a_policy_plugin_decides_before_the_rules_and_triage_respects_it() {
    let project = Project::new();
    let plugin = project.plugin("tests/probe-policy");
    let config = format!(
        "[hook]\npolicies = [\"probe-policy\", \"rules\"]\n\n{}",
        plugin_entry("probe-policy", &plugin)
    );
    let setup = project.setup(&config);
    let probe =
        json!({"session_id": "s-1", "cwd": "/work", "tool_name": "Probe", "tool_input": {}})
            .to_string()
            .into_bytes();
    let reason = shown(&setup, HookKind::PreToolUse, &probe);
    assert!(reason.starts_with("event=none:{}:"), "{reason}");

    let engine = setup
        .engine("claude-code", setup.registries().unwrap())
        .unwrap();
    let context = HookContext::default();
    assert_eq!(
        engine
            .triage(HookKind::PreToolUse, &probe, &context)
            .unwrap(),
        Triage::Work
    );
    // Other tools get no opinion from the plugin, and small output passes.
    let small = bash_payload("ls", "a\n");
    assert!(matches!(
        engine
            .triage(HookKind::PostToolUse, &small, &context)
            .unwrap(),
        Triage::PassThrough(_)
    ));
}

#[test]
fn an_extractor_plugin_indexes_its_language_and_its_paths_are_mentions() {
    let project = Project::new();
    let plugin = project.plugin("examples/markdown-extractor");
    std::fs::create_dir_all(project.root().join("docs")).unwrap();
    std::fs::write(
        project.root().join("docs/guide.md"),
        "# Guide\n## Setup\nRun it.\n",
    )
    .unwrap();
    std::fs::write(
        project.root().join("README.md"),
        "# Readme\nSee [setup](docs/guide.md#setup).\n",
    )
    .unwrap();
    let config = format!(
        "[graph]\nlanguages = [\"rust\", \"markdown-extractor\"]\n\n{}",
        plugin_entry("markdown-extractor", &plugin)
    );
    let setup = project.setup(&config);
    let registries = setup.registries().unwrap();
    match setup.index(&registries).unwrap() {
        IndexRun::Finished(report, _) => {
            assert_eq!(report.extracted, 2, "{report:?}");
            assert!(report.errors.is_empty(), "{report:?}");
        }
        IndexRun::AlreadyRunning(_) => panic!("no other indexer runs"),
    }
    let store = setup.open_graph_store().unwrap();
    let found = store.find_by_name("setup", 5).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id.0, "docs/guide.md#guide/setup");
    let record = store.file(Path::new("docs/guide.md")).unwrap().unwrap();
    assert_eq!(record.language, "markdown-extractor");
    assert_eq!(record.extractor_version, "0.1.0+1");
    let readme = store.find_by_name("readme", 5).unwrap();
    let neighbors = store
        .neighbors(
            &readme[0].id,
            ctxgraph_core::graph::Direction::Outgoing,
            &[],
        )
        .unwrap();
    assert!(
        neighbors.iter().any(|(_, node)| node.id == found[0].id),
        "{neighbors:?}"
    );

    let resolver = registries
        .resolvers
        .build("default", &setup.resolved.config)
        .unwrap();
    let mentions = resolver.find_mentions("see docs/guide.md:2 for details");
    assert_eq!(mentions.len(), 1, "{mentions:?}");
}

#[test]
fn plugins_load_only_when_their_registry_builds_them() {
    let project = Project::new();
    let plugin = project.plugin("examples/go-test-classifier");
    std::fs::write(plugin.join("plugin.wasm"), b"not a component").unwrap();
    let config = format!(
        "[output]\ntrim_threshold_bytes = 8192\nclassifiers = [\"go-test-classifier\", \"generic\"]\n\n{}",
        plugin_entry("go-test-classifier", &plugin)
    );
    let setup = project.setup(&config);
    let engine = setup
        .engine("claude-code", setup.registries().unwrap())
        .unwrap();
    let context = HookContext::default();
    assert_eq!(
        engine
            .handle(HookKind::PostToolUse, &bash_payload("ls", "a\n"), &context)
            .unwrap(),
        None
    );
    let err = engine
        .handle(
            HookKind::PostToolUse,
            &bash_payload("go test", &go_test_log()),
            &context,
        )
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("plugin go-test-classifier: cannot compile"),
        "{err}"
    );
}

#[test]
fn plugin_configuration_mistakes_are_reported() {
    let project = Project::new();
    let classifier = project.plugin("examples/go-test-classifier");
    let cases = [
        (
            format!(
                "{}{}",
                plugin_entry("twice", &classifier),
                plugin_entry("twice", &classifier)
            ),
            "two plugins have this name",
        ),
        (
            plugin_entry("generic", &classifier),
            "a built-in classifier already has this name",
        ),
        (
            plugin_entry("absent", &project.root().join("nowhere")),
            "plugin absent:",
        ),
    ];
    for (config, expected) in cases {
        let err = project.setup(&config).registries().unwrap_err().to_string();
        assert!(err.contains(expected), "{expected:?} not in {err}");
    }
    let process = project.dir.path().join("process-plugin");
    std::fs::create_dir_all(&process).unwrap();
    std::fs::write(
        process.join("plugin.toml"),
        "kind = \"remote\"\ninterface = \"classifier\"\n",
    )
    .unwrap();
    let err = project
        .setup(&plugin_entry("proc", &process))
        .registries()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("kind \"remote\" has no host; known: process, wasm"),
        "{err}"
    );

    // A disabled plugin is not even looked at.
    let disabled = format!(
        "{}enabled = false\n",
        plugin_entry("absent", &project.root().join("nowhere"))
    );
    project.setup(&disabled).registries().unwrap();
}

#[test]
fn a_hook_leaves_pass_through_to_the_daemon_when_a_plugin_policy_is_configured() {
    use ctxgraph_engine::hook::pass_through_answer;
    let project = Project::new();
    let plugin = project.plugin("tests/probe-policy");
    let small = bash_payload("ls", "a\n");
    let entry = plugin_entry("probe-policy", &plugin);

    let builtin_only = project.setup(&entry);
    assert_eq!(
        pass_through_answer(&builtin_only, "claude-code", HookKind::PostToolUse, &small),
        Some(None)
    );
    let with_plugin = project.setup(&format!(
        "[hook]\npolicies = [\"probe-policy\", \"rules\"]\n\n{entry}"
    ));
    assert_eq!(
        pass_through_answer(&with_plugin, "claude-code", HookKind::PostToolUse, &small),
        None
    );
}

#[test]
fn an_edited_file_of_a_plugin_language_is_extracted_again() {
    let project = Project::new();
    let plugin = project.plugin("examples/markdown-extractor");
    let guide = project.root().join("guide.md");
    std::fs::write(&guide, "# Guide\n").unwrap();
    let config = format!(
        "[graph]\nlanguages = [\"rust\", \"markdown-extractor\"]\n\n{}",
        plugin_entry("markdown-extractor", &plugin)
    );
    let setup = project.setup(&config);
    std::fs::write(&guide, "# Guide\n## Added\n").unwrap();
    setup
        .file_changed(&setup.registries().unwrap(), &guide)
        .unwrap();
    let store = setup.open_graph_store().unwrap();
    let found = store.find_by_name("added", 5).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].id.0, "guide.md#guide/added");
}

fn enricher_config(plugin: &Path, options: &str, enabled: bool) -> String {
    format!(
        "[graph]\nenrichers = [{}]\n\n[[plugins]]\nname = \"fixed-enricher\"\npath = {:?}\noptions = {options}\n",
        if enabled { "\"fixed-enricher\"" } else { "" },
        plugin.to_string_lossy()
    )
}

fn index(setup: &Setup) -> Vec<(String, ctxgraph_engine::enrich::EnrichOutcome)> {
    match setup.index(&setup.registries().unwrap()).unwrap() {
        IndexRun::Finished(report, enrichments) => {
            assert!(report.errors.is_empty(), "{report:?}");
            enrichments
        }
        IndexRun::AlreadyRunning(_) => panic!("no other indexer runs"),
    }
}

#[test]
fn an_enricher_contributes_after_indexing_and_its_contribution_is_replaced_as_a_whole() {
    use ctxgraph_core::graph::{Direction, Score};
    use ctxgraph_engine::enrich::EnrichOutcome;
    let project = Project::new();
    let plugin = project.plugin("tests/fixed-enricher");
    std::fs::create_dir_all(project.root().join("src")).unwrap();
    std::fs::write(
        project.root().join("src/lib.rs"),
        "pub fn parse() {\n    let x = 1;\n}\n\npub fn lex() {}\n",
    )
    .unwrap();
    let options = |state: &str| {
        format!(
            "{{ state = \"{state}\", path = \"src/lib.rs\", line = 2, score = 0.8, node = \"src/lib.rs#lex\" }}"
        )
    };
    let setup = project.setup(&enricher_config(&plugin, &options("one"), true));
    assert_eq!(
        index(&setup),
        vec![(
            "fixed-enricher".to_owned(),
            EnrichOutcome::Replaced {
                nodes: 1,
                edges: 2,
                dropped: 1
            }
        )]
    );
    let store = setup.open_graph_store().unwrap();
    let idea = ctxgraph_core::graph::NodeId("/enrichment/fixed-enricher#idea".to_owned());
    let incoming = store.neighbors(&idea, Direction::Incoming, &[]).unwrap();
    let edges: Vec<(&str, String, Option<Score>, Option<&str>)> = incoming
        .iter()
        .map(|(edge, node)| {
            (
                node.id.0.as_str(),
                edge.kind.to_string(),
                edge.score,
                edge.origin.as_deref(),
            )
        })
        .collect();
    let by = Some("fixed-enricher");
    assert_eq!(
        edges,
        vec![
            (
                "src/lib.rs#parse",
                "relates_to".to_owned(),
                Score::new(0.8),
                by
            ),
            ("src/lib.rs#lex", "rationale_for".to_owned(), None, by),
        ]
    );
    let concept = store.node(&idea).unwrap().unwrap();
    assert_eq!(concept.qualified_name, "The idea");
    assert_eq!(concept.path, Path::new("/enrichment/fixed-enricher"));
    // The contribution is not a source file.
    assert_eq!(store.stats().unwrap().files, 1);

    // Same state: unchanged. Re-extracting the file keeps the edges.
    std::fs::write(
        project.root().join("src/lib.rs"),
        "pub fn parse() {\n    let x = 2;\n}\n\npub fn lex() {}\n",
    )
    .unwrap();
    assert_eq!(index(&setup)[0].1, EnrichOutcome::Unchanged);
    assert_eq!(
        store
            .neighbors(&idea, Direction::Incoming, &[])
            .unwrap()
            .len(),
        2
    );

    // A new state replaces the contribution instead of adding to it.
    let setup = project.setup(&enricher_config(&plugin, &options("two"), true));
    assert!(matches!(index(&setup)[0].1, EnrichOutcome::Replaced { .. }));
    assert_eq!(
        store
            .neighbors(&idea, Direction::Incoming, &[])
            .unwrap()
            .len(),
        2
    );

    // A failing run keeps the previous contribution.
    let failing = project.setup(&enricher_config(
        &plugin,
        "{ fail = \"broken input\" }",
        true,
    ));
    match &index(&failing)[0].1 {
        EnrichOutcome::Failed(err) => assert!(err.contains("broken input"), "{err}"),
        other => panic!("{other:?}"),
    }
    assert!(store.node(&idea).unwrap().is_some());

    // An enricher no longer configured has its contribution removed.
    let removed = project.setup(&enricher_config(&plugin, &options("two"), false));
    assert_eq!(index(&removed), vec![]);
    assert!(store.node(&idea).unwrap().is_none());
    assert_eq!(store.stats().unwrap().files, 1);
}
