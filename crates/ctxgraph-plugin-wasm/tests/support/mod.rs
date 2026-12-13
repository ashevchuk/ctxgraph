//! Builds the guest plugins in `plugins/` for tests and lays them out as
//! plugin directories. Shared by the tests of several crates.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub const WASM_TARGET: &str = "wasm32-wasip2";

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Builds every guest once per test process; the build fails the test with
/// cargo's output, for example when the `wasm32-wasip2` target is missing.
fn built() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let workspace = repo_root().join("plugins");
        let target_dir = workspace.join("target");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let output = Command::new(cargo)
            .args([
                "build",
                "--release",
                "--target",
                WASM_TARGET,
                "--manifest-path",
            ])
            .arg(workspace.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target_dir)
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .output()
            .expect("cargo runs");
        assert!(
            output.status.success(),
            "building the guest plugins for {WASM_TARGET} failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        target_dir.join(WASM_TARGET).join("release")
    })
}

/// A plugin directory under `parent` for the guest crate at
/// `plugins/<crate_dir>` (`examples/go-test-classifier`, ...): its
/// `plugin.toml` and its built component as `plugin.wasm`.
pub fn plugin_dir(parent: &Path, crate_dir: &str) -> PathBuf {
    let source = repo_root().join("plugins").join(crate_dir);
    let crate_name = Path::new(crate_dir)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .replace('-', "_");
    let dir = parent.join(Path::new(crate_dir).file_name().unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(source.join("plugin.toml"), dir.join("plugin.toml")).unwrap();
    std::fs::copy(
        built().join(format!("{crate_name}.wasm")),
        dir.join("plugin.wasm"),
    )
    .unwrap();
    dir
}

/// `python3`, or `python` where only that exists (Windows runners).
pub fn python() -> &'static str {
    static PYTHON: OnceLock<&str> = OnceLock::new();
    PYTHON.get_or_init(|| {
        for candidate in ["python3", "python"] {
            let works = Command::new(candidate)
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

/// A directory under `parent` for the scripted process plugin, named `name`
/// and implementing `interface`.
pub fn process_plugin_dir(parent: &Path, name: &str, interface: &str) -> PathBuf {
    let dir = parent.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(
        repo_root().join("plugins/tests/scripted-process/plugin.py"),
        dir.join("plugin.py"),
    )
    .unwrap();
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
