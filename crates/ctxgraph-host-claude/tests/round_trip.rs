//! Decode and encode against payloads recorded from Claude Code 2.1.332
//! (`fixtures/claude-code/`).

use std::path::{Path, PathBuf};

use ctxgraph_core::event::{Decision, HookKind};
use ctxgraph_core::journal::{CallOutcome, CallWork};
use ctxgraph_core::traits::Host;
use ctxgraph_host_claude::{ClaudeCodeHost, ClaudeCodeOptions};
use serde_json::{Value, json};

const MARKER: &str = "TRIMMED-BY-CTXGRAPH";

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/claude-code")
        .join(name);
    std::fs::read(path).unwrap()
}

fn host() -> ClaudeCodeHost {
    ClaudeCodeHost::default()
}

/// Encodes a replacement and returns `updatedToolOutput`.
fn replace(payload: &[u8]) -> Value {
    let event = host().decode(HookKind::PostToolUse, payload).unwrap();
    let encoded = host()
        .encode(
            &event,
            &Decision::Replace {
                text: MARKER.to_owned(),
            },
        )
        .unwrap()
        .unwrap();
    let answer: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(answer["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    answer["hookSpecificOutput"]["updatedToolOutput"].clone()
}

/// Feeds a replacement back as if it were the tool's response.
fn decode_with_response(payload: &[u8], response: Value) -> String {
    let mut raw: Value = serde_json::from_slice(payload).unwrap();
    raw["tool_response"] = response;
    let event = host()
        .decode(HookKind::PostToolUse, raw.to_string().as_bytes())
        .unwrap();
    event.output.unwrap().text
}

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

#[test]
fn bash_decodes_stdout_and_replaces_in_its_own_shape() {
    let payload = fixture("post-tool-use-bash.json");
    let event = host().decode(HookKind::PostToolUse, &payload).unwrap();
    assert_eq!(event.session_id, "00000000-0000-0000-0000-000000000000");
    assert_eq!(event.tool_name.as_deref(), Some("Bash"));
    assert_eq!(event.tool_input["command"], "echo BASH_ORIG_OUTPUT");
    assert_eq!(
        event.tool_use_id.as_deref(),
        Some("toolu_01TWzMUixXPz6PLGfBMARu6A")
    );
    let output = event.output.as_ref().unwrap();
    assert_eq!(output.text, "BASH_ORIG_OUTPUT");
    assert_eq!(output.persisted, None);

    let original: Value = serde_json::from_slice(&payload).unwrap();
    let updated = replace(&payload);
    assert_eq!(keys(&updated), keys(&original["tool_response"]));
    assert_eq!(updated["stdout"], MARKER);
    assert_eq!(updated["stderr"], "");
    assert_eq!(
        updated["interrupted"],
        original["tool_response"]["interrupted"]
    );
    assert_eq!(decode_with_response(&payload, updated), MARKER);
}

#[test]
fn read_and_grep_replace_their_content_fields() {
    for (name, pointer, original_text) in [
        (
            "post-tool-use-read.json",
            "/file/content",
            "alpha line\nbeta line\ngamma SECRET_WORD_ORIG line\n",
        ),
        (
            "post-tool-use-grep.json",
            "/content",
            "3:gamma SECRET_WORD_ORIG line",
        ),
    ] {
        let payload = fixture(name);
        let event = host().decode(HookKind::PostToolUse, &payload).unwrap();
        assert_eq!(event.output.unwrap().text, original_text, "{name}");

        let updated = replace(&payload);
        assert_eq!(updated.pointer(pointer).unwrap(), MARKER, "{name}");
        let original: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(keys(&updated), keys(&original["tool_response"]), "{name}");
        assert_eq!(decode_with_response(&payload, updated), MARKER, "{name}");
    }
}

#[test]
fn mcp_content_blocks_decode_to_text_and_replace_with_a_string() {
    let payload = fixture("post-tool-use-mcp.json");
    let event = host().decode(HookKind::PostToolUse, &payload).unwrap();
    assert_eq!(event.output.unwrap().text, "ECHO: MCP_ORIG");
    let updated = replace(&payload);
    assert_eq!(updated, Value::String(MARKER.to_owned()));
    assert_eq!(decode_with_response(&payload, updated), MARKER);
}

#[test]
fn mcp_result_with_an_image_is_not_offered_for_replacement() {
    let payload = fixture("post-tool-use-mcp.json");
    let mut raw: Value = serde_json::from_slice(&payload).unwrap();
    raw["tool_response"] = json!([
        {"type": "text", "text": "caption"},
        {"type": "image", "data": "AAAA", "mimeType": "image/png"}
    ]);
    let event = host()
        .decode(HookKind::PostToolUse, raw.to_string().as_bytes())
        .unwrap();
    assert_eq!(event.output, None);
}

#[test]
fn edit_output_is_not_offered_and_cannot_be_replaced() {
    let payload = fixture("post-tool-use-edit.json");
    let event = host().decode(HookKind::PostToolUse, &payload).unwrap();
    assert_eq!(event.output, None);
    let err = host()
        .encode(
            &event,
            &Decision::Replace {
                text: MARKER.into(),
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("Edit"), "{err}");
}

#[test]
fn persisted_bash_output_is_reported_and_its_fields_are_dropped_on_replace() {
    let payload = fixture("post-tool-use-bash-persisted.json");
    let event = host().decode(HookKind::PostToolUse, &payload).unwrap();
    let output = event.output.unwrap();
    assert_eq!(output.text.len(), 30_000);
    let persisted = output.persisted.unwrap();
    assert_eq!(persisted.size_bytes, 668_894);
    assert!(persisted.path.ends_with("tool-results/bhb2bj6pl.txt"));

    let updated = replace(&payload);
    assert_eq!(updated["stdout"], MARKER);
    assert!(updated.get("persistedOutputPath").is_none());
    assert!(updated.get("persistedOutputSize").is_none());
}

#[test]
fn allow_prints_nothing_and_deny_answers_pre_tool_use() {
    let payload = fixture("post-tool-use-bash.json");
    let post = host().decode(HookKind::PostToolUse, &payload).unwrap();
    assert_eq!(host().encode(&post, &Decision::Allow).unwrap(), None);

    let pre = host().decode(HookKind::PreToolUse, &payload).unwrap();
    assert_eq!(pre.output, None);
    let encoded = host()
        .encode(
            &pre,
            &Decision::Deny {
                reason: "use ctxgraph".into(),
            },
        )
        .unwrap()
        .unwrap();
    let answer: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(
        answer,
        json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": "use ctxgraph"
        }})
    );
    assert!(
        host()
            .encode(&post, &Decision::Deny { reason: "x".into() })
            .is_err()
    );
}

#[test]
fn malformed_payloads_are_decode_errors() {
    for payload in [
        &b"not json"[..],
        br#"{"cwd": "/x"}"#,
        br#"{"session_id": "s"}"#,
    ] {
        assert!(host().decode(HookKind::PostToolUse, payload).is_err());
    }
}

#[test]
fn text_fields_can_be_reconfigured_for_a_changed_format() {
    let mut options = ClaudeCodeOptions::default();
    options
        .text_fields
        .insert("Bash".into(), vec!["/output/text".into()]);
    let host = ClaudeCodeHost::new(options);
    let payload = json!({
        "session_id": "s", "cwd": "/w", "tool_name": "Bash",
        "tool_response": {"output": {"text": "new format"}, "exit": 0}
    });
    let event = host
        .decode(HookKind::PostToolUse, payload.to_string().as_bytes())
        .unwrap();
    assert_eq!(event.output.as_ref().unwrap().text, "new format");
    let encoded = host
        .encode(
            &event,
            &Decision::Replace {
                text: MARKER.into(),
            },
        )
        .unwrap()
        .unwrap();
    let answer: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(
        answer["hookSpecificOutput"]["updatedToolOutput"],
        json!({"output": {"text": MARKER}, "exit": 0})
    );
}

struct Session {
    _dir: tempfile::TempDir,
    root: PathBuf,
    transcript: PathBuf,
    results: PathBuf,
}

const SESSION: &str = "11111111-2222-3333-4444-555555555555";

fn session() -> Session {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let project = root.join("projects/-w");
    let results = project.join(SESSION).join("tool-results");
    std::fs::create_dir_all(&results).unwrap();
    let transcript = project.join(format!("{SESSION}.jsonl"));
    std::fs::write(&transcript, "").unwrap();
    Session {
        _dir: dir,
        root,
        transcript,
        results,
    }
}

fn persisted_payload(session: &Session, session_id: &str, path: &Path) -> Vec<u8> {
    json!({
        "session_id": session_id,
        "transcript_path": session.transcript,
        "cwd": "/w",
        "tool_name": "Bash",
        "tool_response": {
            "stdout": "preview", "stderr": "", "interrupted": false, "isImage": false,
            "persistedOutputPath": path, "persistedOutputSize": 9
        }
    })
    .to_string()
    .into_bytes()
}

fn read_full(payload: &[u8]) -> ctxgraph_core::Result<Option<String>> {
    let event = host().decode(HookKind::PostToolUse, payload).unwrap();
    host().read_full_output(&event)
}

#[test]
fn full_output_is_read_from_the_sessions_tool_results() {
    let s = session();
    let file = s.results.join("out.txt");
    std::fs::write(&file, "full text").unwrap();
    assert_eq!(
        read_full(&persisted_payload(&s, SESSION, &file)).unwrap(),
        Some("full text".into())
    );
    // Without persistence the payload text is the full output.
    let plain = fixture("post-tool-use-bash.json");
    assert_eq!(read_full(&plain).unwrap(), Some("BASH_ORIG_OUTPUT".into()));
}

#[test]
fn persisted_paths_outside_the_session_are_refused() {
    let s = session();
    let secret = s.root.join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();
    let traversal = s.results.join("../../../secret.txt");
    assert!(read_full(&persisted_payload(&s, SESSION, &traversal)).is_err());

    // Another session's results are outside this session's directory.
    let other = s.root.join("projects/-w/other-session/tool-results");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("x.txt"), "x").unwrap();
    assert!(read_full(&persisted_payload(&s, SESSION, &other.join("x.txt"))).is_err());

    // A session id that is not a plain identifier cannot redirect the check.
    let file = s.results.join("out.txt");
    std::fs::write(&file, "full").unwrap();
    assert!(read_full(&persisted_payload(&s, "../..", &file)).is_err());
}

#[cfg(unix)]
#[test]
fn symlink_out_of_tool_results_is_refused() {
    let s = session();
    let secret = s.root.join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();
    let link = s.results.join("link.txt");
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    assert!(read_full(&persisted_payload(&s, SESSION, &link)).is_err());
}

fn session_start(transcript: &Path) -> Vec<u8> {
    json!({
        "session_id": "s-1",
        "cwd": "/home/user/project",
        "hook_event_name": "SessionStart",
        "source": "compact",
        "transcript_path": transcript,
    })
    .to_string()
    .into_bytes()
}

#[test]
fn a_transcript_gives_every_call_with_its_outcome() {
    let transcript = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/claude-code/transcript.jsonl");
    let event = host()
        .decode(HookKind::SessionStart, &session_start(&transcript))
        .unwrap();
    assert_eq!(event.session_source.as_deref(), Some("compact"));
    let log = host().session_log(&event).unwrap().unwrap();
    let file = |name: &str| PathBuf::from(format!("/home/user/project/src/{name}"));
    let ran = |command: &str, description: Option<&str>| CallWork::Ran {
        command: command.to_owned(),
        description: description.map(str::to_owned),
    };
    let calls: Vec<_> = log
        .calls
        .iter()
        .map(|call| (call.tool.as_str(), call.work.clone(), call.outcome))
        .collect();
    assert_eq!(
        calls,
        [
            (
                "Read",
                CallWork::Read(file("parser.rs")),
                CallOutcome::Succeeded
            ),
            (
                "Bash",
                ran("cargo test", Some("Run tests")),
                CallOutcome::Failed
            ),
            (
                "Edit",
                CallWork::Edited(file("parser.rs")),
                CallOutcome::Succeeded
            ),
            (
                "Edit",
                CallWork::Edited(file("lexer.rs")),
                CallOutcome::Failed
            ),
            ("Bash", ran("cargo test", None), CallOutcome::Succeeded),
            ("Bash", ran("cargo run", None), CallOutcome::Background),
            (
                "mcp__docs__search",
                CallWork::Other,
                CallOutcome::Unfinished
            ),
        ]
    );
}

#[test]
fn a_session_is_found_by_id_in_any_project_directory() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("-home-user-project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("s-1.jsonl"), fixture("transcript.jsonl")).unwrap();
    let host = ClaudeCodeHost::new(ClaudeCodeOptions {
        projects_dir: Some(dir.path().to_path_buf()),
        ..ClaudeCodeOptions::default()
    });
    assert_eq!(
        host.find_session_log("s-1").unwrap().unwrap().calls.len(),
        7
    );
    assert_eq!(host.find_session_log("s-2").unwrap(), None);
    assert!(host.find_session_log("../s-1").is_err());
}

#[test]
fn added_context_answers_session_start_within_the_hosts_limit() {
    let event = host()
        .decode(
            HookKind::SessionStart,
            &session_start(Path::new("/t.jsonl")),
        )
        .unwrap();
    let add = |text: String| host().encode(&event, &Decision::AddContext { text });
    let answer: Value = serde_json::from_str(&add("done".into()).unwrap().unwrap()).unwrap();
    assert_eq!(
        answer,
        json!({"hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": "done"
        }})
    );
    assert!(add("é".repeat(10_000)).is_ok());
    let error = add("x".repeat(10_001)).unwrap_err().to_string();
    assert!(error.contains("journal.budget_bytes"), "{error}");
}
