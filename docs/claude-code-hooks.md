# Claude Code hooks: what ctxgraph relies on

Measured on Claude Code 2.1.332 (Linux, 2026-12-12) with `claude -p`, a
`PostToolUse` command hook matching `*`, and a minimal stdio MCP server.
Recorded payloads are in `fixtures/claude-code/` (home directory and ids
replaced by placeholders).

Reference: <https://code.claude.com/docs/en/hooks>.

## Outcome

`PostToolUse` can replace the output of every tool tested: Bash, Read, Grep,
Edit and an MCP tool. The permission-checked runner (design section 5.9) is
not needed for these tools and stays out of phase 2.

## PostToolUse payload

Top-level keys: `cwd`, `duration_ms`, `effort` (object, e.g.
`{"level": "medium"}`), `hook_event_name`, `permission_mode`, `prompt_id`,
`session_id`, `tool_input`, `tool_name`, `tool_response`, `tool_use_id`,
`transcript_path`.

`tool_response` is a structured object for built-in tools:

| Tool | `tool_response` fields |
|---|---|
| Bash | `stdout`, `stderr`, `interrupted`, `isImage`, `noOutputExpected`; plus `persistedOutputPath`, `persistedOutputSize` when the output was persisted |
| Read | `type` (`"text"`), `file` { `filePath`, `content`, `numLines`, `startLine`, `totalLines` } |
| Grep | `mode`, `numFiles`, `filenames`, `content`, `numLines`, `totalLines` |
| Edit | `filePath`, `oldString`, `newString`, `originalFile`, `structuredPatch`, `userModified`, `replaceAll` |
| MCP tool | array of content blocks, e.g. `[{"type": "text", "text": "..."}]` |

## Replacing output

The hook prints:

```json
{"hookSpecificOutput": {"hookEventName": "PostToolUse", "updatedToolOutput": <value>}}
```

- For built-in tools `<value>` must have the same shape as `tool_response`.
  Copy the object and change the text fields. A plain string is silently
  ignored for Bash, Read, Grep and Edit: the model sees the original output
  and nothing reports an error. This looks like "replacement works only for
  MCP tools", but it is a shape mismatch.
- For MCP tools a plain string or an array of content blocks is accepted.
- `updatedMCPToolOutput` is the older MCP-only field. Use `updatedToolOutput`.
- The model sees text that Claude Code renders from the object, not the
  object itself. Read adds line numbers to `file.content`. The Edit message
  is a fixed template filled in from `filePath`.
- The tool has already run when the hook fires. Replacement changes only
  what the model sees.
- `decision: "block"` with `reason` adds the reason next to the original
  output and does not hide it.

Text fields that ctxgraph replaces:

| Tool | Field |
|---|---|
| Bash | `stdout` (and `stderr` when it is trimmed) |
| Read | `file.content` |
| Grep | `content` |
| Edit | none: the output is a short template, pass it through |
| MCP tool | the whole value (string or content blocks) |

These defaults can be changed without a new build in
`[components.host.claude-code]`: `text_fields` maps a tool name to JSON
pointers into `tool_response` (the first receives the replacement, the rest
are emptied), `drop_on_replace` lists pointers removed from a replacement,
`persisted_path_field` and `persisted_size_field` locate a persisted output,
and `mcp_prefix` identifies MCP tools. An MCP result that contains a
non-text block (an image, a resource) is never replaced, because a text
replacement would drop it.

## Persisted output

When Bash output is too large, Claude Code writes it in full to
`<claude dir>/projects/<project>/<session>/tool-results/<id>.txt` **before**
the hook runs. The payload then contains:

- `stdout` truncated to 30,000 characters;
- `persistedOutputPath`: absolute path to the full output;
- `persistedOutputSize`: size in bytes.

Without a hook, the model sees a `<persisted-output>` block with the path and
a 2 KB preview.

When a replacement keeps `persistedOutputPath`/`persistedOutputSize`, Claude
Code still wraps the replacement `stdout` in `<persisted-output>` and shows
the path to the full file. When the replacement drops both fields, the model
sees only the replacement text. The file stays on disk either way.

Consequences for ctxgraph:

- Read the full output from `persistedOutputPath`, not from the truncated
  `stdout`. Only accept paths inside that session's `tool-results` directory.
- Drop both `persisted*` fields from the replacement, so the manifest is the
  only view the model gets. It points to ctxgraph's own index instead.

## Latency

Process start to exit, 200 runs, the recorded Bash payload on stdin:

| Binary | p50 | p95 |
|---|---|---|
| `/bin/true` | 0.82 ms | 1.73 ms |
| Trivial Rust binary (reads stdin, exits; release, LTO) | 1.03 ms | 2.35 ms |
| Python 3 script (reads stdin, writes one file) | 31.28 ms | 34.53 ms |

Starting the process uses about half of the 5 ms p95 pass-through budget
(design section 8). The default timeout for a command hook is 600 s. ctxgraph
sets its own deadline (anti-goal A2).

## Not covered

- Other built-in tools (Write, Glob, WebFetch, Agent, ...): not tested.
- Whether Read or Grep output is ever persisted like Bash output: not seen.
- Grep in `files_with_matches` or `count` mode puts its result in
  `filenames` / counts, not `content`; ctxgraph leaves those outputs alone.
- Behaviour in interactive sessions and with the `--output-format
  stream-json` transcript: only `claude -p` was tested.

## SessionStart and the transcript

Measured on Claude Code 2.1.351 (Linux, 2026-12-17).

After a compaction `SessionStart` runs with `source: "compact"` and the
same `session_id`, between `PreCompact` and `PostCompact`; only the latter
carries the summary. This answer adds text to the model's context:

```json
{"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "<text>"}}
```

According to the reference, text over 10,000 characters is saved to a file
and replaced by its path and a preview.

`transcript_path` names the session's transcript,
`<configuration directory>/projects/<project>/<session id>.jsonl`, one JSON
entry per line. It keeps growing across compactions. The format is not a
documented interface; ctxgraph relies on these parts only
(`fixtures/claude-code/transcript.jsonl`):

- `type` is `assistant` or `user`; entries of other types are skipped.
- `message.content` is an array of blocks, or a string without tool calls.
- A `tool_use` block has `id`, `name` and `input`.
- A `tool_result` block has `tool_use_id` and, for a failed or refused
  call, `is_error: true`.

A transcript without any assistant message, or whose tool calls are all
unreadable, is reported in the error log as a changed format.
