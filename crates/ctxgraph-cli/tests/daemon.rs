//! The hook with and without the daemon (design section 5.11): absent,
//! killed, hung, of another build, idle. Every test stops the daemons it
//! started.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

const WAIT: Duration = Duration::from_secs(20);

fn repo_file(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

struct Env {
    dir: tempfile::TempDir,
    binary: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("project")).unwrap();
        Self {
            dir,
            binary: PathBuf::from(env!("CARGO_BIN_EXE_ctxgraph")),
        }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    fn cmd_with(&self, binary: &Path) -> Command {
        let mut cmd = Command::new(binary);
        cmd.env("CTXGRAPH_HOME", self.home())
            .env("CLAUDE_PROJECT_DIR", self.project())
            .env("CTXGRAPH_HOOK__DEADLINE_MS", "60000")
            .env_remove("CTXGRAPH_DAEMON__ENABLED")
            .current_dir(self.project());
        cmd
    }

    fn cmd(&self) -> Command {
        self.cmd_with(&self.binary)
    }

    /// Runs the hook with a large cargo log; returns its stdout.
    fn hook_with(&self, cmd: &mut Command) -> String {
        let log = std::fs::read_to_string(repo_file("fixtures/logs/cargo-build.log")).unwrap();
        self.hook_output(cmd, &log.repeat(20))
    }

    /// Runs the hook with `stdout` as the tool's output; returns its stdout.
    fn hook_output(&self, cmd: &mut Command, stdout: &str) -> String {
        use std::io::Write as _;
        let mut payload: Value = serde_json::from_str(
            &std::fs::read_to_string(repo_file("fixtures/claude-code/post-tool-use-bash.json"))
                .unwrap(),
        )
        .unwrap();
        payload["cwd"] = self.project().to_string_lossy().into_owned().into();
        payload["tool_response"]["stdout"] = stdout.into();
        let mut child = cmd
            .args(["hook", "claude-code", "post-tool-use"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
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

    fn hook(&self) -> String {
        self.hook_with(&mut self.cmd())
    }

    /// Whether a daemon answered, and what `daemon status` printed on both
    /// streams plus the error logs, for failure messages.
    fn status_with(&self, binary: &Path) -> (bool, String) {
        let output = self
            .cmd_with(binary)
            .args(["daemon", "status"])
            .output()
            .unwrap();
        (
            output.status.success(),
            format!(
                "{}{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                self.error_log()
            ),
        )
    }

    fn status(&self) -> (bool, String) {
        self.status_with(&self.binary)
    }

    fn running(&self) -> bool {
        self.status().0
    }

    fn pid(&self) -> u32 {
        let (running, text) = self.status();
        assert!(running, "{text}");
        text.lines()
            .find_map(|l| l.strip_prefix("pid:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn start_daemon_with(&self, binary: &Path, extra_env: &[(&str, &str)]) -> Daemon {
        let mut cmd = self.cmd_with(binary);
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        Daemon(
            cmd.args(["daemon", "run"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn sources(&self) -> u64 {
        let output = self.cmd().arg("stats").output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        text.lines()
            .find_map(|l| l.strip_prefix("sources:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn error_log(&self) -> String {
        let mut text = String::new();
        for entry in walk(&self.home()) {
            if entry.extension().is_some_and(|e| e == "log") {
                text.push_str(&std::fs::read_to_string(&entry).unwrap_or_default());
            }
        }
        text
    }
}

/// Copies an executable and waits until it can be started: a process that
/// another test starts meanwhile inherits the copy's open file for a moment,
/// and Linux refuses to run a file open for writing.
fn copy_binary(from: &Path, to: &Path) {
    std::fs::copy(from, to).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Command::new(to).arg("--version").output() {
            Err(err)
                if err.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => {
                result.unwrap();
                return;
            }
        }
    }
}

/// A daemon a test started; killed when the test ends, even by a failed
/// assertion, so none outlives its temporary home.
struct Daemon(std::process::Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.cmd().args(["daemon", "stop"]).output();
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(walk(&path));
            } else {
                found.push(path);
            }
        }
    }
    found
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The answer with the stored output's id removed, which differs per call.
fn normalized(answer: &str) -> String {
    let value: Value = serde_json::from_str(answer).unwrap_or_else(|_| panic!("{answer:?}"));
    let text = value["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    regex_free_replace(text)
}

fn regex_free_replace(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.contains("source ")
                || line.contains("ctxgraph show ")
                || line.contains("--source ")
            {
                line.split_whitespace()
                    .map(|w| {
                        if w.chars().all(|c| c.is_ascii_digit() || c == '.') {
                            "N"
                        } else {
                            w
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn kill(pid: u32) {
    #[cfg(unix)]
    let status = Command::new("kill").args(["-9", &pid.to_string()]).status();
    #[cfg(windows)]
    let status = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .status();
    assert!(status.unwrap().success());
}

#[test]
fn without_a_daemon_the_hook_answers_and_starts_one() {
    let env = Env::new();
    assert!(!env.running());
    let local = env.hook();
    assert!(local.contains("[ctxgraph] Output trimmed"), "{local}");
    wait_until("the started daemon answers", || env.running());

    let delegated = env.hook();
    assert_eq!(normalized(&delegated), normalized(&local));
    assert!(env.status().1.contains("requests: 1"), "{}", env.status().1);
    // Each call stored its output once.
    assert_eq!(env.sources(), 2);
}

#[test]
fn a_pass_through_neither_asks_nor_starts_the_daemon() {
    let env = Env::new();
    let small = "Finished `dev` profile in 0.1s\n";
    let without_daemon = env.hook_output(env.cmd().env("CTXGRAPH_DAEMON__ENABLED", "false"), small);
    assert_eq!(env.hook_output(&mut env.cmd(), small), without_daemon);
    // A daemon started by the hook would be answering well within this.
    std::thread::sleep(Duration::from_secs(1));
    assert!(!env.running(), "{}", env.status().1);

    let _daemon = env.start_daemon_with(&env.binary, &[]);
    wait_until("the daemon answers", || env.running());
    assert_eq!(env.hook_output(&mut env.cmd(), small), without_daemon);
    assert!(env.status().1.contains("requests: 0"), "{}", env.status().1);
    assert!(env.hook().contains("[ctxgraph] Output trimmed"));
    assert!(env.status().1.contains("requests: 1"), "{}", env.status().1);
    assert_eq!(env.error_log(), "");
}

#[test]
fn the_daemon_answers_with_the_hooks_configuration() {
    let env = Env::new();
    let raised = ("CTXGRAPH_OUTPUT__TRIM_THRESHOLD_BYTES", "100000000");
    // Set only for the daemon: it must apply the hook's configuration.
    let mut daemon = env.start_daemon_with(&env.binary, &[raised]);
    wait_until("the daemon answers", || env.running());
    let answer = env.hook();
    assert!(answer.contains("[ctxgraph] Output trimmed"), "{answer}");
    let (_, status) = env.status();
    assert!(status.contains("requests: 1"), "{status}");

    // Set only for the hook: it passes the output through by its own
    // configuration, without asking the daemon.
    let mut cmd = env.cmd();
    cmd.env(raised.0, raised.1);
    let answer = env.hook_with(&mut cmd);
    assert_eq!(answer, "", "a raised threshold passes the output through");
    let (_, status) = env.status();
    assert!(status.contains("requests: 1"), "{status}");
    env.cmd().args(["daemon", "stop"]).output().unwrap();
    assert!(daemon.0.wait().unwrap().success());
}

#[test]
fn a_killed_daemon_is_replaced() {
    let env = Env::new();
    let _daemon = env.start_daemon_with(&env.binary, &[]);
    wait_until("the daemon answers", || env.running());
    let pid = env.pid();
    kill(pid);
    wait_until("the killed daemon stops answering", || !env.running());

    let answer = env.hook();
    assert!(answer.contains("[ctxgraph] Output trimmed"), "{answer}");
    wait_until("a new daemon answers", || env.running());
    assert_ne!(env.pid(), pid);
}

#[test]
fn a_daemon_of_another_build_is_not_used() {
    let env = Env::new();
    let other = env
        .dir
        .path()
        .join(if cfg!(windows) { "other.exe" } else { "other" });
    copy_binary(&env.binary, &other);
    let mut daemon = env.start_daemon_with(&other, &[]);
    wait_until("the other build's daemon answers", || {
        env.status_with(&other).0
    });

    let answer = env.hook();
    assert!(answer.contains("[ctxgraph] Output trimmed"), "{answer}");
    let (_, status) = env.status_with(&other);
    assert!(status.contains("requests: 0"), "{status}");
    // The other build stays: its own binary did not change.
    assert!(env.status_with(&other).0);

    // Once its own binary is replaced, as an upgrade does, the next
    // foreign request ends it. A running executable can be renamed on
    // every platform, but not written to.
    std::fs::rename(&other, other.with_extension("old")).unwrap();
    copy_binary(&env.binary, &other);
    std::fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    env.hook();
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(status) = daemon.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the replaced daemon did not exit"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_idle_daemon_exits() {
    let env = Env::new();
    let mut daemon = env.start_daemon_with(&env.binary, &[("CTXGRAPH_DAEMON__IDLE_SECS", "1")]);
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(status) = daemon.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "the idle daemon did not exit");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!env.running());
}

#[test]
fn a_second_daemon_exits_at_once() {
    let env = Env::new();
    let _first = env.start_daemon_with(&env.binary, &[]);
    wait_until("the first daemon answers", || env.running());
    let output = env.cmd().args(["daemon", "run"]).output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("already running"));
}

/// A daemon that accepts the connection but never answers: the hook gives
/// up after `daemon.reply_timeout_ms` and answers itself.
#[cfg(unix)]
#[test]
fn a_hung_daemon_is_bypassed() {
    let env = Env::new();
    // Where the daemon of this data home listens.
    let socket_parent = {
        let state = env.home().join("state/daemon");
        std::fs::create_dir_all(&state).unwrap();
        state
    };
    let socket = socket_parent.join("daemon.sock");
    assert!(
        socket.as_os_str().len() <= 100,
        "test home too long: {}",
        socket.display()
    );
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    // Hold the lock as a starting daemon would, so no real one starts.
    let lock = std::fs::File::create(socket_parent.join("daemon.lock")).unwrap();
    lock.lock().unwrap();
    let accepted = std::thread::spawn(move || listener.accept().map(|(stream, _)| stream));

    let started = Instant::now();
    let mut cmd = env.cmd();
    cmd.env("CTXGRAPH_DAEMON__REPLY_TIMEOUT_MS", "300");
    let answer = env.hook_with(&mut cmd);
    assert!(answer.contains("[ctxgraph] Output trimmed"), "{answer}");
    assert!(started.elapsed() < Duration::from_secs(10));
    let _held = accepted.join().unwrap().unwrap();
    assert!(
        env.error_log()
            .contains("did not answer in time; answered without the daemon"),
        "{}",
        env.error_log()
    );
}

#[test]
fn the_daemon_checkpoints_after_its_answers() {
    const LIMIT_KIB: u64 = 256;
    let env = Env::new();
    let limit = LIMIT_KIB.to_string();
    let hook = || {
        let mut cmd = env.cmd();
        cmd.env(
            "CTXGRAPH_COMPONENTS__STORE__SQLITE__CHECKPOINT_WAL_KIB",
            &limit,
        );
        let answer = env.hook_with(&mut cmd);
        assert!(answer.contains("[ctxgraph] Output trimmed"), "{answer}");
    };
    let log_bytes = || {
        walk(&env.home())
            .iter()
            .filter(|path| path.to_string_lossy().ends_with(".sqlite-wal"))
            .map(|path| std::fs::metadata(path).map_or(0, |file| file.len()))
            .sum::<u64>()
    };
    let _daemon = env.start_daemon_with(&env.binary, &[]);
    wait_until("the daemon answers", || env.running());
    wait_until("the log starts anew", || {
        let before = log_bytes();
        // Far below the size at which a commit would checkpoint by itself.
        assert!(before < 8 * LIMIT_KIB * 1024, "the log grew to {before}");
        hook();
        log_bytes() < before
    });
    assert_eq!(env.error_log(), "");
}
