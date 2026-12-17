//! Installing and removing ctxgraph's hooks in a Claude Code settings file.
//!
//! Installing keeps a backup of the file's exact bytes (or the fact that it
//! did not exist). Removing takes out only ctxgraph's entries and, when the
//! result matches the backup, restores the original bytes.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ctxgraph_core::{Error, Result};
use serde_json::{Map, Value, json};

/// Seconds Claude Code waits for the hook; the hook's own deadline is
/// shorter, so this only guards against a hung process.
const HOOK_TIMEOUT_SECS: u64 = 10;
/// Separates a hook command that runs ctxgraph from other commands.
const HOOK_SUBCOMMAND: &str = " hook claude-code ";

/// Hook points ctxgraph can be installed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    PostToolUse,
    PreToolUse,
    SessionStart,
}

impl Event {
    fn settings_key(self) -> &'static str {
        match self {
            Self::PostToolUse => "PostToolUse",
            Self::PreToolUse => "PreToolUse",
            Self::SessionStart => "SessionStart",
        }
    }

    fn cli_name(self) -> &'static str {
        match self {
            Self::PostToolUse => "post-tool-use",
            Self::PreToolUse => "pre-tool-use",
            Self::SessionStart => "session-start",
        }
    }
}

/// The command line Claude Code runs for `event`.
pub fn hook_command(binary: &Path, event: Event) -> String {
    format!(
        "\"{}\"{HOOK_SUBCOMMAND}{}",
        binary.display(),
        event.cli_name()
    )
}

/// What [`uninstall`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// The original bytes were restored (or the file deleted, if there was
    /// none) and the backup was discarded.
    Restored,
    /// The file was edited after installation; only ctxgraph's entries were
    /// removed and the backup was kept at this path.
    EntriesRemoved { backup: PathBuf },
    /// Nothing of ctxgraph's was found and there was no backup.
    NothingToDo,
}

/// Where backups of settings files are kept.
#[derive(Debug, Clone)]
pub struct Backups {
    dir: PathBuf,
}

impl Backups {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Backup files are named after a hash of the settings path, so several
    /// settings files can be installed into independently.
    fn paths(&self, settings: &Path) -> (PathBuf, PathBuf) {
        let hash = blake3::hash(settings.to_string_lossy().as_bytes()).to_hex();
        let stem = &hash[..16];
        (
            self.dir.join(format!("{stem}.bak")),
            self.dir.join(format!("{stem}.absent")),
        )
    }
}

/// Adds ctxgraph's hooks for `events` to `settings`, replacing any earlier
/// ctxgraph entries. The first installation's backup is kept on repeats.
pub fn install(settings: &Path, backups: &Backups, binary: &Path, events: &[Event]) -> Result<()> {
    let original = read_optional(settings)?;
    let mut root = parse(settings, original.as_deref())?;

    let (bak, absent) = backups.paths(settings);
    if !bak.exists() && !absent.exists() {
        std::fs::create_dir_all(&backups.dir).map_err(|e| io_error(&backups.dir, &e))?;
        match &original {
            Some(bytes) => std::fs::write(&bak, bytes).map_err(|e| io_error(&bak, &e))?,
            None => std::fs::write(&absent, b"").map_err(|e| io_error(&absent, &e))?,
        }
    }

    remove_entries(&mut root);
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(hooks) = hooks else {
        return Err(settings_error(settings, "\"hooks\" is not an object"));
    };
    for event in events {
        let list = hooks
            .entry(event.settings_key())
            .or_insert_with(|| Value::Array(Vec::new()));
        let Value::Array(list) = list else {
            return Err(settings_error(
                settings,
                &format!("\"hooks.{}\" is not an array", event.settings_key()),
            ));
        };
        list.push(json!({
            "matcher": "*",
            "hooks": [{
                "type": "command",
                "command": hook_command(binary, *event),
                "timeout": HOOK_TIMEOUT_SECS,
            }]
        }));
    }
    write_json(settings, &root)
}

/// Removes ctxgraph's hooks from `settings`; see [`Removal`].
pub fn uninstall(settings: &Path, backups: &Backups) -> Result<Removal> {
    let current = read_optional(settings)?;
    let (bak, absent) = backups.paths(settings);
    let mut root = parse(settings, current.as_deref())?;
    let removed = remove_entries(&mut root);

    let backup = if bak.exists() {
        Some(std::fs::read(&bak).map_err(|e| io_error(&bak, &e))?)
    } else {
        None
    };
    if backup.is_none() && !absent.exists() {
        if removed {
            write_json(settings, &root)?;
            return Ok(Removal::EntriesRemoved { backup: bak });
        }
        return Ok(Removal::NothingToDo);
    }

    let original = parse(settings, backup.as_deref())?;
    if root == original {
        match backup {
            Some(bytes) => write_atomic(settings, &bytes)?,
            None if settings.exists() => {
                std::fs::remove_file(settings).map_err(|e| io_error(settings, &e))?;
            }
            None => {}
        }
        for path in [&bak, &absent] {
            if path.exists() {
                std::fs::remove_file(path).map_err(|e| io_error(path, &e))?;
            }
        }
        return Ok(Removal::Restored);
    }
    if removed {
        write_json(settings, &root)?;
    }
    Ok(Removal::EntriesRemoved {
        backup: if absent.exists() { absent } else { bak },
    })
}

/// Removes every hook entry that runs ctxgraph and any list or object that
/// becomes empty because of it. Returns whether anything was removed.
fn remove_entries(root: &mut Map<String, Value>) -> bool {
    let Some(Value::Object(hooks)) = root.get_mut("hooks") else {
        return false;
    };
    let mut removed = false;
    for groups in hooks.values_mut() {
        let Value::Array(groups) = groups else {
            continue;
        };
        for group in groups.iter_mut() {
            if let Some(Value::Array(commands)) = group.get_mut("hooks") {
                let before = commands.len();
                commands.retain(|c| !runs_ctxgraph(c));
                removed |= commands.len() != before;
            }
        }
        groups.retain(
            |g| !matches!(g.get("hooks"), Some(Value::Array(commands)) if commands.is_empty()),
        );
    }
    if removed {
        hooks.retain(|_, groups| !matches!(groups, Value::Array(g) if g.is_empty()));
        if hooks.is_empty() {
            root.remove("hooks");
        }
    }
    removed
}

/// True for a hook whose command starts a `ctxgraph` binary with the
/// `hook claude-code` subcommand.
fn runs_ctxgraph(hook: &Value) -> bool {
    let Some(command) = hook.get("command").and_then(Value::as_str) else {
        return false;
    };
    let Some(index) = command.find(HOOK_SUBCOMMAND) else {
        return false;
    };
    let program = command[..index].trim().trim_matches('"');
    // Split on both separators: settings written on Windows hold `\` paths
    // and must be recognized on every platform.
    program
        .rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| name.starts_with("ctxgraph"))
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_error(path, &err)),
    }
}

fn parse(path: &Path, bytes: Option<&[u8]>) -> Result<Map<String, Value>> {
    let Some(bytes) = bytes else {
        return Ok(Map::new());
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(settings_error(path, "top level is not a JSON object")),
        Err(err) => Err(settings_error(path, &err.to_string())),
    }
}

fn write_json(path: &Path, root: &Map<String, Value>) -> Result<()> {
    let mut text =
        serde_json::to_string_pretty(root).map_err(|e| settings_error(path, &e.to_string()))?;
    text.push('\n');
    write_atomic(path, text.as_bytes())
}

/// Writes through a temporary file in the same directory and renames it, so
/// a crash never leaves a half-written settings file. Keeps the original
/// file's permissions.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| io_error(dir, &e))?;
    let name = path
        .file_name()
        .map_or_else(|| "settings".into(), |n| n.to_string_lossy().into_owned());
    let temp = dir.join(format!(".{name}.ctxgraph-tmp"));
    let mut file = std::fs::File::create(&temp).map_err(|e| io_error(&temp, &e))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_error(&temp, &e))?;
    drop(file);
    if let Ok(metadata) = std::fs::metadata(path) {
        std::fs::set_permissions(&temp, metadata.permissions()).map_err(|e| io_error(&temp, &e))?;
    }
    std::fs::rename(&temp, path).map_err(|e| io_error(path, &e))
}

fn settings_error(path: &Path, message: &str) -> Error {
    Error::Config {
        origin: format!("Claude Code settings {}", path.display()),
        message: message.to_owned(),
    }
}

fn io_error(path: &Path, err: &std::io::Error) -> Error {
    Error::Other(format!("{}: {err}", path.display()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BINARY: &str = "/opt/ctx bin/ctxgraph";

    struct Fixture {
        _dir: tempfile::TempDir,
        settings: PathBuf,
        backups: Backups,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("claude/settings.json");
        let backups = Backups::new(dir.path().join("state/backups"));
        Fixture {
            _dir: dir,
            settings,
            backups,
        }
    }

    fn installed(f: &Fixture) -> Value {
        serde_json::from_slice(&std::fs::read(&f.settings).unwrap()).unwrap()
    }

    #[test]
    fn install_into_a_missing_file_and_remove_deletes_it_again() {
        let f = fixture();
        install(
            &f.settings,
            &f.backups,
            Path::new(BINARY),
            &[Event::PostToolUse],
        )
        .unwrap();
        let value = installed(&f);
        assert_eq!(
            value["hooks"]["PostToolUse"][0]["hooks"][0]["command"],
            "\"/opt/ctx bin/ctxgraph\" hook claude-code post-tool-use"
        );
        assert_eq!(
            uninstall(&f.settings, &f.backups).unwrap(),
            Removal::Restored
        );
        assert!(!f.settings.exists());
    }

    #[test]
    fn remove_restores_the_original_bytes_exactly() {
        let f = fixture();
        std::fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        // Odd formatting, key order and an unrelated hook must all survive.
        let original = b"{\n\t\"model\":  \"opus\",\n  \"hooks\": {\"PostToolUse\": [{\"matcher\": \"Edit\", \"hooks\": [{\"type\": \"command\", \"command\": \"fmt.sh\"}]}]},\n\"alpha\": 1\n}";
        std::fs::write(&f.settings, original).unwrap();

        install(
            &f.settings,
            &f.backups,
            Path::new(BINARY),
            &[Event::PostToolUse],
        )
        .unwrap();
        let value = installed(&f);
        let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["model", "hooks", "alpha"]);
        assert_eq!(value["hooks"]["PostToolUse"].as_array().unwrap().len(), 2);
        assert_eq!(
            value["hooks"]["PostToolUse"][0]["hooks"][0]["command"],
            "fmt.sh"
        );

        assert_eq!(
            uninstall(&f.settings, &f.backups).unwrap(),
            Removal::Restored
        );
        assert_eq!(std::fs::read(&f.settings).unwrap(), original);
    }

    #[test]
    fn repeated_install_keeps_one_entry_and_the_first_backup() {
        let f = fixture();
        std::fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        std::fs::write(&f.settings, b"{\"a\":1}").unwrap();
        install(
            &f.settings,
            &f.backups,
            Path::new(BINARY),
            &[Event::PostToolUse],
        )
        .unwrap();
        install(
            &f.settings,
            &f.backups,
            Path::new("/new/ctxgraph"),
            &[Event::PostToolUse],
        )
        .unwrap();
        let value = installed(&f);
        let entries = value["hooks"]["PostToolUse"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert!(
            entries[0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains("/new/ctxgraph")
        );
        assert_eq!(
            uninstall(&f.settings, &f.backups).unwrap(),
            Removal::Restored
        );
        assert_eq!(std::fs::read(&f.settings).unwrap(), b"{\"a\":1}");
    }

    #[test]
    fn edits_after_install_are_kept_and_the_backup_too() {
        let f = fixture();
        std::fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        std::fs::write(&f.settings, b"{\"a\":1}").unwrap();
        install(
            &f.settings,
            &f.backups,
            Path::new(BINARY),
            &[Event::PostToolUse],
        )
        .unwrap();
        let mut value = installed(&f);
        value["b"] = json!(2);
        std::fs::write(&f.settings, serde_json::to_vec(&value).unwrap()).unwrap();

        let Removal::EntriesRemoved { backup } = uninstall(&f.settings, &f.backups).unwrap() else {
            panic!("expected entries removed");
        };
        assert_eq!(installed(&f), json!({"a": 1, "b": 2}));
        assert_eq!(std::fs::read(backup).unwrap(), b"{\"a\":1}");
    }

    #[test]
    fn invalid_settings_are_left_untouched() {
        let f = fixture();
        std::fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        std::fs::write(&f.settings, b"{ not json").unwrap();
        let err = install(
            &f.settings,
            &f.backups,
            Path::new(BINARY),
            &[Event::PostToolUse],
        )
        .unwrap_err();
        assert!(err.to_string().contains("Claude Code settings"), "{err}");
        assert_eq!(std::fs::read(&f.settings).unwrap(), b"{ not json");
    }

    #[test]
    fn only_ctxgraph_commands_are_recognized() {
        for (command, expected) in [
            ("\"/usr/bin/ctxgraph\" hook claude-code post-tool-use", true),
            ("ctxgraph hook claude-code post-tool-use", true),
            (
                "C:\\tools\\ctxgraph.exe hook claude-code post-tool-use",
                true,
            ),
            (
                "\"C:\\Program Files\\ctxgraph.exe\" hook claude-code pre-tool-use",
                true,
            ),
            ("/usr/bin/other hook claude-code post-tool-use", false),
            ("echo ctxgraph", false),
        ] {
            assert_eq!(
                runs_ctxgraph(&json!({"command": command})),
                expected,
                "{command}"
            );
        }
    }

    #[test]
    fn nothing_to_do_without_entries_or_backup() {
        let f = fixture();
        std::fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        std::fs::write(&f.settings, b"{}").unwrap();
        assert_eq!(
            uninstall(&f.settings, &f.backups).unwrap(),
            Removal::NothingToDo
        );
        assert_eq!(std::fs::read(&f.settings).unwrap(), b"{}");
    }

    #[test]
    fn pre_tool_use_is_installed_only_when_asked() {
        let f = fixture();
        install(
            &f.settings,
            &f.backups,
            Path::new(BINARY),
            &[Event::PostToolUse, Event::PreToolUse],
        )
        .unwrap();
        let value = installed(&f);
        assert!(
            value["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .ends_with("pre-tool-use")
        );
    }
}
