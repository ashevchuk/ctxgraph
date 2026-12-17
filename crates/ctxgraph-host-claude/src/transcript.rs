//! Reading what an agent did from Claude Code's session transcript: one JSON
//! entry per line, described in `docs/claude-code-hooks.md`. The format is
//! not a documented interface, so unknown entries are skipped, but a
//! transcript in which nothing is recognizable is an error.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use ctxgraph_core::Result;
use ctxgraph_core::journal::{CallOutcome, CallWork, SessionCall, SessionLog};
use serde::Deserialize;
use serde_json::Value;

use crate::{ClaudeCodeOptions, transcript_error};

/// Tool input fields that name the file a tool works on.
const FILE_FIELDS: &[&str] = &["file_path", "notebook_path"];

/// Only the entry's type: most of a transcript is entries of no interest,
/// and skipping their content makes reading several times faster.
#[derive(Deserialize)]
struct EntryType<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
}

pub(crate) fn read(path: &Path, options: &ClaudeCodeOptions) -> Result<SessionLog> {
    let file = std::fs::File::open(path)
        .map_err(|err| transcript_error(format!("{}: {err}", path.display())))?;
    parse(std::io::BufReader::new(file), options)
        .map_err(|message| transcript_error(format!("{}: {message}", path.display())))
}

fn parse(
    mut reader: impl BufRead,
    options: &ClaudeCodeOptions,
) -> std::result::Result<SessionLog, String> {
    let mut log = SessionLog::default();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let (mut entries, mut messages, mut tool_uses) = (0u64, 0u64, 0u64);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|err| err.to_string())?
            == 0
        {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        entries += 1;
        // The last entry may be half written while the hook runs.
        let Ok(EntryType { kind: Some(kind) }) = serde_json::from_slice(&line) else {
            continue;
        };
        if kind != "assistant" && kind != "user" {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let Some(blocks) = entry.pointer("/message/content").and_then(Value::as_array) else {
            continue;
        };
        if kind == "assistant" {
            messages += 1;
        }
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    tool_uses += 1;
                    if let Some((id, call)) = tool_call(block, options)
                        && !by_id.contains_key(id)
                    {
                        by_id.insert(id.to_owned(), log.calls.len());
                        log.calls.push(call);
                    }
                }
                Some("tool_result") => {
                    let call = block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .and_then(|id| by_id.get(id));
                    if let Some(&index) = call {
                        record_result(&mut log.calls[index], block);
                    }
                }
                _ => {}
            }
        }
    }
    if entries > 0 && messages == 0 {
        return Err(format!("no assistant message among {entries} entries"));
    }
    if tool_uses > 0 && log.calls.is_empty() {
        return Err(format!("none of {tool_uses} tool calls is readable"));
    }
    Ok(log)
}

/// A call starts out unfinished, or in the background when asked for so;
/// its result, if any, follows in a later entry.
fn tool_call<'a>(block: &'a Value, options: &ClaudeCodeOptions) -> Option<(&'a str, SessionCall)> {
    let id = block.get("id")?.as_str()?;
    let tool = block.get("name")?.as_str()?;
    let input = block.get("input")?;
    let is = |tools: &[String]| tools.iter().any(|t| t == tool);
    let file = || {
        FILE_FIELDS
            .iter()
            .find_map(|field| input.get(*field)?.as_str())
            .map(PathBuf::from)
    };
    let work = if is(&options.edit_tools) {
        file().map(CallWork::Edited)
    } else if is(&options.read_tools) {
        file().map(CallWork::Read)
    } else if is(&options.shell_tools) {
        input
            .get("command")
            .and_then(Value::as_str)
            .map(|command| CallWork::Ran {
                command: command.to_owned(),
                description: input
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
    } else {
        None
    };
    let background = input.get("run_in_background").and_then(Value::as_bool) == Some(true);
    Some((
        id,
        SessionCall {
            tool: tool.to_owned(),
            work: work.unwrap_or(CallWork::Other),
            outcome: if background {
                CallOutcome::Background
            } else {
                CallOutcome::Unfinished
            },
        },
    ))
}

fn record_result(call: &mut SessionCall, block: &Value) {
    if block.get("is_error").and_then(Value::as_bool) == Some(true) {
        call.outcome = CallOutcome::Failed;
    } else if call.outcome == CallOutcome::Unfinished {
        call.outcome = CallOutcome::Succeeded;
    }
}

/// The transcript of `session_id` under `projects`, whichever project
/// directory it is in.
pub(crate) fn find(projects: &Path, session_id: &str) -> Result<Option<PathBuf>> {
    let entries = match std::fs::read_dir(projects) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(transcript_error(format!("{}: {err}", projects.display()))),
    };
    let file = format!("{session_id}.jsonl");
    for entry in entries {
        let entry =
            entry.map_err(|err| transcript_error(format!("{}: {err}", projects.display())))?;
        let path = entry.path().join(&file);
        if path.is_file() {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_text(text: &str) -> std::result::Result<SessionLog, String> {
        parse(text.as_bytes(), &ClaudeCodeOptions::default())
    }

    #[test]
    fn a_transcript_of_unknown_shape_is_an_error_not_an_empty_log() {
        let error = parse_text("{\"kind\":\"assistant\"}\n{\"kind\":\"user\"}\n").unwrap_err();
        assert!(error.contains("no assistant message among 2"), "{error}");
        let renamed =
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","tool":"Bash"}]}}"#;
        let error = parse_text(renamed).unwrap_err();
        assert!(error.contains("none of 1 tool calls"), "{error}");
    }

    #[test]
    fn a_conversation_without_tool_calls_is_an_empty_log() {
        let text = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#;
        assert_eq!(parse_text(text), Ok(SessionLog::default()));
        assert_eq!(parse_text(""), Ok(SessionLog::default()));
    }
}
