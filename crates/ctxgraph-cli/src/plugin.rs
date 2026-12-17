//! `ctxgraph plugin list|install|check` (design section 5.5.1).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use ctxgraph_core::config::PluginSpec;
use ctxgraph_core::event::{HookEvent, HookKind, ToolOutput};
use ctxgraph_core::output::SelectionInput;
use ctxgraph_core::plugin::Interface;
use ctxgraph_core::signal::ClassifyContext;
use ctxgraph_core::traits::{LoadedPlugin, PluginHost as _};
use ctxgraph_engine::{ErrorSink as _, FileErrorLog, Setup};
use ctxgraph_plugin_proc::{PROCESS_KIND, ProcessHost, ProcessManifest, ProcessSettings};
use ctxgraph_plugin_wasm::{MANIFEST_FILE, PluginManifest, WASM_KIND, WasmHost, WasmSettings};

/// Calls timed per plugin; the median is reported.
const TIMED_CALLS: usize = 20;
/// An enricher reads a whole project; fewer runs are timed.
const TIMED_ENRICH_CALLS: usize = 3;
/// Lines in the sample output a classifier or selector is timed on.
const SAMPLE_LINES: usize = 1_000;

fn wasm_host(setup: &Setup) -> WasmHost {
    WasmHost::new(WasmSettings {
        cache_dir: setup.paths.cache_dir.join("wasm"),
        project_root: setup.project_root.clone(),
        env: setup.env.clone(),
        limits: setup.resolved.config.wasm.clone(),
    })
}

fn process_host(setup: &Setup) -> ProcessHost {
    let log = FileErrorLog::new(setup.error_log_path());
    ProcessHost::new(ProcessSettings {
        project_root: setup.project_root.clone(),
        config: setup.resolved.config.process.clone(),
        stderr: std::sync::Arc::new(move |line: &str| log.record(line)),
    })
}

/// What a manifest says, whatever the plugin's kind.
struct Described {
    name: String,
    version: String,
    kind: String,
    interface: Interface,
    capabilities: Vec<String>,
    /// Files `install` copies; `None` copies the whole directory.
    files: Option<Vec<String>>,
}

fn describe(plugin: &str, dir: &Path) -> ctxgraph_core::Result<Described> {
    let text = std::fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap_or_default();
    let kind = toml::from_str::<toml::Table>(&text)
        .ok()
        .and_then(|t| {
            t.get("kind")
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    if kind == PROCESS_KIND {
        let m = ProcessManifest::read(plugin, dir)?;
        Ok(Described {
            name: m.name,
            version: m.version,
            kind: m.kind,
            interface: m.interface,
            capabilities: m.capabilities,
            files: None,
        })
    } else {
        // Anything else is read as WASM, whose reader names the problem.
        let m = PluginManifest::read(plugin, dir)?;
        Ok(Described {
            files: Some(vec![MANIFEST_FILE.to_owned(), m.component.clone()]),
            name: m.name,
            version: m.version,
            kind: m.kind,
            interface: m.interface,
            capabilities: m.capabilities,
        })
    }
}

fn load(setup: &Setup, kind: &str, spec: &PluginSpec) -> ctxgraph_core::Result<LoadedPlugin> {
    if kind == WASM_KIND {
        wasm_host(setup).load(spec)
    } else {
        process_host(setup).load(spec)
    }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Where `plugin install` puts plugins.
pub fn install_dir(setup: &Setup) -> PathBuf {
    setup.paths.data_dir.join("plugins")
}

pub fn list(setup: &Setup) -> String {
    let mut out = String::new();
    let configured = &setup.resolved.config.plugins;
    for spec in configured {
        let state = if spec.enabled { "enabled" } else { "disabled" };
        let described = match describe(&spec.name, &spec.path) {
            Ok(m) => format!("{} {} {}", m.interface.name(), m.kind, m.version),
            Err(err) => format!("unreadable: {err}"),
        };
        let _ = writeln!(
            out,
            "{}  {state}  {described}  {}",
            spec.name,
            spec.path.display()
        );
        if !spec.capabilities.is_empty() {
            let _ = writeln!(out, "  granted: {}", spec.capabilities.join(", "));
        }
    }
    let dir = install_dir(setup);
    let mut installed: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => {
            let _ = writeln!(out, "cannot read {}: {err}", dir.display());
            Vec::new()
        }
    };
    installed.sort();
    for dir in installed {
        if dir.join(MANIFEST_FILE).is_file() && !configured.iter().any(|p| p.path == dir) {
            let name = dir.file_name().unwrap_or_default().to_string_lossy();
            let _ = writeln!(out, "{name}  installed, not configured  {}", dir.display());
        }
    }
    if out.is_empty() {
        out.push_str("no plugins configured or installed\n");
    }
    out
}

fn spec_for(manifest: &Described, dir: &Path) -> PluginSpec {
    PluginSpec {
        name: manifest.name.clone(),
        path: dir.to_path_buf(),
        capabilities: Vec::new(),
        enabled: true,
        options: toml::Table::new(),
    }
}

fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !name.starts_with('.')
}

pub fn install(setup: &Setup, source: &Path) -> Result<String> {
    let read = describe("(being installed)", source)?;
    if !is_plain_name(&read.name) {
        bail!(
            "plugin name {:?} must be letters, digits, '-', '_' or '.', not starting with '.'",
            read.name
        );
    }
    // Loading checks the plugin fits its interface (compiling a WASM
    // component into the cache) before anything is copied.
    load(setup, &read.kind, &spec_for(&read, source))
        .with_context(|| format!("{} does not load", source.display()))?;
    let target = install_dir(setup).join(&read.name);
    let replaced = target.exists();
    if replaced {
        std::fs::remove_dir_all(&target)
            .with_context(|| format!("cannot replace {}", target.display()))?;
    }
    std::fs::create_dir_all(&target)
        .with_context(|| format!("cannot create {}", target.display()))?;
    match &read.files {
        Some(files) => {
            for file in files {
                std::fs::copy(source.join(file), target.join(file))
                    .with_context(|| format!("cannot copy {file} to {}", target.display()))?;
            }
        }
        // A process plugin may need any file beside its program.
        None => copy_dir(source, &target)
            .with_context(|| format!("cannot copy {} to {}", source.display(), target.display()))?,
    }
    let mut out = format!(
        "{} {} {} {} into {}\n\nAdd it to the configuration to use it:\n\n[[plugins]]\nname = {:?}\npath = {:?}\n",
        if replaced { "replaced" } else { "installed" },
        read.name,
        read.interface.name(),
        read.version,
        target.display(),
        read.name,
        target.to_string_lossy(),
    );
    if !read.capabilities.is_empty() {
        let _ = writeln!(
            out,
            "# it asks for: {}\ncapabilities = []",
            read.capabilities.join(", ")
        );
    }
    let _ = writeln!(
        out,
        "\nthen name it where the {} is chosen (see docs/plugins.md).",
        read.interface.name()
    );
    Ok(out)
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

fn sample_lines() -> Vec<String> {
    (1..=SAMPLE_LINES)
        .map(|i| format!("   Compiling crate{i} v0.1.0 (/work/crate{i})"))
        .collect()
}

/// Times a typical call of whatever `loaded` implements; returns what was
/// timed and the median.
fn time_call(loaded: &LoadedPlugin, project_root: &Path) -> (&'static str, Duration) {
    let lines = sample_lines();
    let borrowed: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut samples = Vec::with_capacity(TIMED_CALLS);
    let mut timed = |call: &mut dyn FnMut()| {
        for _ in 0..TIMED_CALLS {
            let start = Instant::now();
            call();
            samples.push(start.elapsed());
        }
    };
    let what = if let Some(classifier) = loaded.classifiers.first() {
        let context = ClassifyContext {
            tool_name: "Bash",
            command: Some("cargo build"),
        };
        timed(&mut || {
            classifier.classify_all(&context, &borrowed);
        });
        "classify 1,000 lines"
    } else if let Some(selector) = loaded.selectors.first() {
        let input = SelectionInput {
            lines: &borrowed,
            signals: &[],
            budget_bytes: 6 * 1024,
            query: None,
        };
        timed(&mut || {
            selector.select(&input);
        });
        "select from 1,000 lines"
    } else if let Some(policy) = loaded.policies.first() {
        let event = HookEvent {
            host: "claude-code".to_owned(),
            kind: HookKind::PostToolUse,
            session_id: "check".to_owned(),
            tool_use_id: None,
            tool_name: Some("Bash".to_owned()),
            tool_input: serde_json::json!({"command": "cargo build"}),
            output: Some(ToolOutput {
                text: lines.join("\n"),
                persisted: None,
            }),
            cwd: PathBuf::from("/work"),
            project_root: Some(PathBuf::from("/work")),
            session_source: None,
            raw: serde_json::Value::Null,
        };
        timed(&mut || {
            let _ = policy.evaluate(&event);
        });
        "evaluate one event"
    } else if let Some(extractor) = loaded.extractors.first() {
        let source = lines.join("\n");
        timed(&mut || {
            let _ = extractor.extract(Path::new("check.txt"), source.as_bytes());
        });
        "extract a 1,000-line file"
    } else if let Some(enricher) = loaded.enrichers.first() {
        drop(timed);
        for _ in 0..TIMED_ENRICH_CALLS {
            let start = Instant::now();
            let _ = enricher.enrich(project_root, None);
            samples.push(start.elapsed());
        }
        "enrich the project"
    } else {
        return ("nothing", Duration::ZERO);
    };
    (what, median(samples))
}

fn ms(duration: Duration) -> String {
    format!("{:.2} ms", duration.as_secs_f64() * 1000.0)
}

pub fn check(setup: &Setup, only: Option<&str>) -> Result<(String, ExitCode)> {
    let plugins: Vec<&PluginSpec> = setup
        .resolved
        .config
        .plugins
        .iter()
        .filter(|p| p.enabled && only.is_none_or(|name| p.name == name))
        .collect();
    if plugins.is_empty() {
        return match only {
            Some(name) => bail!("no enabled plugin {name:?} in the configuration"),
            None => Ok(("no plugins enabled\n".to_owned(), ExitCode::SUCCESS)),
        };
    }
    let mut out = String::new();
    let mut failed = false;
    for spec in plugins {
        let start = Instant::now();
        let loaded = describe(&spec.name, &spec.path).and_then(|manifest| {
            load(setup, &manifest.kind, spec).map(|loaded| (manifest, loaded))
        });
        match loaded {
            Err(err) => {
                failed = true;
                let _ = writeln!(out, "{}  FAILED  {err}", spec.name);
            }
            Ok((manifest, loaded)) => {
                let load = start.elapsed();
                let (what, call) = time_call(&loaded, &setup.project_root);
                let runs = if loaded.enrichers.is_empty() {
                    TIMED_CALLS
                } else {
                    TIMED_ENRICH_CALLS
                };
                let _ = writeln!(
                    out,
                    "{}  ok  {} {}  load {}  {what}: {} (median of {runs})",
                    spec.name,
                    manifest.interface.name(),
                    manifest.version,
                    ms(load),
                    ms(call)
                );
                let missing: Vec<&str> = manifest
                    .capabilities
                    .iter()
                    .filter(|c| !spec.capabilities.contains(c))
                    .map(String::as_str)
                    .collect();
                let unasked: Vec<&str> = spec
                    .capabilities
                    .iter()
                    .filter(|c| !manifest.capabilities.contains(c))
                    .map(String::as_str)
                    .collect();
                if manifest.kind == PROCESS_KIND {
                    let _ = writeln!(
                        out,
                        "  a process plugin: not sandboxed, it runs with your permissions; capabilities do not apply"
                    );
                } else if !missing.is_empty() {
                    let _ = writeln!(out, "  asks for, not granted: {}", missing.join(", "));
                }
                if !unasked.is_empty() {
                    let _ = writeln!(out, "  granted, not asked for: {}", unasked.join(", "));
                }
            }
        }
    }
    let code = if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    };
    Ok((out, code))
}
