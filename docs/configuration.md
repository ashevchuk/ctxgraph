# Configuration and commands

## Where configuration comes from

Values are merged key by key, later sources overriding earlier ones:

1. built-in defaults;
2. the user file: `config.toml` in the platform configuration directory
   (`~/.config/ctxgraph/` on Linux);
3. the project file: `.ctxgraph.toml` at the project root;
4. environment variables `CTXGRAPH_SECTION__KEY=value`.

In a variable name, `__` separates nesting levels and names are lowercased:
`CTXGRAPH_HOOK__DEADLINE_MS=500` sets `hook.deadline_ms`,
`CTXGRAPH_COMPONENTS__SELECTOR__DEFAULT__HEAD_LINES=20` sets
`components.selector.default.head_lines`. Values are read as TOML (`10`,
`true`, `["a", "b"]`) and otherwise taken as plain strings. Variables that
start with `CTXGRAPH_` but contain no `__` are not configuration values.

Arrays, including `[[policy]]` and `[[classifier]]`, are replaced whole by
the source that sets them. Unknown keys are errors that name the file or
variable that set them.

`ctxgraph config show` prints every effective value and its source.

### Directories

| What | Default (Linux) |
|---|---|
| User configuration | `~/.config/ctxgraph/config.toml` |
| Databases | `~/.local/share/ctxgraph/projects/<dir name>-<hash>.sqlite`, one per project root |
| Error log | `~/.local/state/ctxgraph/errors.log` |
| Settings backups made by `setup` | `~/.local/state/ctxgraph/claude-code-backups/` |

macOS and Windows use their platform directories. `CTXGRAPH_HOME=<dir>`
puts everything under `<dir>/config`, `<dir>/data` and `<dir>/state`.

The project root is `--project` when given, otherwise the directory the
host announces (`CLAUDE_PROJECT_DIR` for Claude Code), otherwise the
working directory.

## Keys

### `[hook]`

| Key | Default | Meaning |
|---|---|---|
| `hook.deadline_ms` | `2000` | After this long the hook gives up and the tool output passes unchanged. |
| `hook.policies` | `["rules"]` | Policies asked in order; the first with an opinion decides. `rules` evaluates `[[policy]]`. |
| `hook.exempt_commands` | ctxgraph's own binary at the start of a command | Regular expressions for shell commands whose output is never trimmed. |
| `hook.exempt_tools` | `["mcp__ctxgraph__*", "mcp__*_ctxgraph__*"]` | Tool name globs whose output is never trimmed. |

### `[output]`

| Key | Default | Meaning |
|---|---|---|
| `output.trim_threshold_bytes` | `8192` | Outputs up to this size pass through. |
| `output.selection_budget_bytes` | `6144` | Bytes of original lines shown in a trimmed output. |
| `output.manifest_budget_bytes` | `2048` | Bytes for the manifest, separate from the selection. |
| `output.chunk_lines` | `40` | Lines per stored chunk; search hits point into chunks. |
| `output.chunker` | `"lines"` | Chunker by name. |
| `output.classifiers` | all built-ins | Classifiers by name, in the order they run: `cargo`, `gcc` (also clang), `cmake` (also make, ninja), `pytest`, `python`, `tsc`, `eslint`, `jest` (also vitest), `node`, `generic`, plus any `[[classifier]]` names. |
| `output.selector` | `"default"` | Selector by name. |
| `output.renderer` | `"default"` | Manifest renderer by name. |
| `output.parallel_min_lines` | `4096` | Outputs with at least this many lines are classified on several threads. |
| `output.max_threads` | `0` | Most threads for one output; `0` means one per CPU. |
| `output.retrieval` | `show` and `search` commands | `[[output.retrieval]]` entries with `label` and `call`; `{source}` in `call` becomes the stored output's id. Every manifest lists them. |

### `[[policy]]`

Rules in priority order; the first rule whose conditions all match decides.
Setting `policy` replaces the default rules: a `Read` of a whole file (no
`offset` or `limit`) above the threshold is answered with the file's
outline from the code graph (or trimmed if the graph has no definitions for
it), and every other tool's output above the threshold is trimmed.

| Field | Meaning |
|---|---|
| `name` | Optional, used in error messages. |
| `tools` | Tool name globs; default `["*"]`. |
| `command` | Regular expression matched against the shell command. |
| `paths` | Globs matched against the tool input's `file_path`, `path` or `notebook_path`. `*` stops at `/`, `**` does not. |
| `without_input` | Tool input keys that must be absent, e.g. `["offset", "limit"]` for a whole-file `Read`. |
| `min_output_bytes` | Output size above which the rule matches. Trim rules without it use `output.trim_threshold_bytes`. |
| `action` | `{ kind = "trim" }` (optional `selection_budget_bytes`, `manifest_budget_bytes`), `{ kind = "pass" }`, `{ kind = "deny_redirect", message = "..." }` (needs the PreToolUse hook: `ctxgraph setup --pre-tool-use`), or `{ kind = "outline" }` (the file's outline from the code graph instead of its text; files the graph does not know are trimmed). Outline rules without `min_output_bytes` also use `output.trim_threshold_bytes`. |

```toml
[[policy]]
name = "keep-git-output"
tools = ["Bash"]
command = "^git (log|diff)"
action = { kind = "pass" }

[[policy]]
tools = ["*"]
action = { kind = "trim" }
```

### `[[classifier]]`

Classifiers defined by a regular expression. A configured classifier runs
only where `output.classifiers` lists its name.

| Field | Meaning |
|---|---|
| `name` | Name to list in `output.classifiers`. |
| `pattern` | Regular expression matched against each output line. |
| `tools` | Tool name globs; default `["*"]`. |
| `command` | Regular expression the shell command must match. |
| `kind` | `error`, `warning`, `failure`, `panic`, `test-summary`, `summary`, or any other name for a custom kind. |
| `severity` | `info`, `warning`, `error` or `fatal`. |
| `fallback` | `true`: runs only on outputs in which no other classifier recognized a line. |

```toml
[output]
classifiers = ["my-lint", "cargo", "generic"]

[[classifier]]
name = "my-lint"
pattern = '^LINT\[[EW]\d+\]'
command = "^my-lint"
kind = "lint-finding"
severity = "warning"
```

### `[components.<kind>.<name>]`

Options for one implementation, passed to it unchanged.

| Table | Keys |
|---|---|
| `components.selector.default` | `head_lines` (10), `tail_lines` (10), `context_before` (0), `context_after` (2), `min_query_word_chars` (4), `fill_gap_lines` (1) |
| `components.renderer.default` | `max_graph_links` (5), `max_text_chars` (160) |
| `components.store.sqlite` | `busy_timeout_ms` (1000), `cache_size_kib` (8192), `index_on_write` (false: outputs are indexed for search by the next search) |
| `components.extractor.<language>` | `query_file` (tree-sitter tags query used instead of the built-in one), `extra_query_file` (query appended to it). Relative paths resolve against the working directory. A changed query re-extracts that language's files. |
| `components.host.claude-code` | `text_fields` (tool name to JSON pointers of its output text), `drop_on_replace`, `persisted_path_field`, `persisted_size_field`, `mcp_prefix`; see `docs/claude-code-hooks.md` |

### `[storage]` and `[log]`

| Key | Default | Meaning |
|---|---|---|
| `storage.path` | unset | Database file to use instead of the per-project default. |
| `log.level` | `"warn"` | Log level. |
| `log.path` | unset | Error log file instead of the default. |

### `[graph]`

`ctxgraph index` builds the code graph; agent sessions start it in the
background.

| Key | Default | Meaning |
|---|---|---|
| `graph.languages` | `c`, `cpp`, `python`, `typescript`, `tsx`, `javascript`, `rust` | Extractors by name; files of other languages are not indexed. |
| `graph.max_file_bytes` | `1048576` | Larger files (generated or minified code) are not indexed. |
| `graph.index_on_session_start` | `true` | Start a background index when an agent session starts. |
| `graph.stale_lock_secs` | `120` | An index lock not updated for this long belongs to a crashed indexer and is taken over. |
| `graph.language_families` | `[["c", "cpp"], ["javascript", "typescript", "tsx"]]` | Languages whose code calls each other. A reference (a call, import or type use found by name) resolves only to definitions in its own family; a language in no family is its own. |
| `graph.mention_resolver` | `"default"` | Mention resolver by name. It finds `path:line[:col]`, `path(line,col)`, `File "path", line N` and names in backticks in hidden signal lines (and the few lines after each) and links them to graph nodes in the manifest. |
| `graph.outline_max_entries` | `300` | Most definitions listed when a whole-file read is answered with an outline. |
| `graph.update_tools` | `["Edit", "Write", "MultiEdit", "NotebookEdit"]` | Tools whose call changed a file (named by `file_path` or `notebook_path` in the tool input); the file is re-extracted right after the call, or queued while an indexer runs. |

### Reserved for later phases

`[[plugins]]` with `name`, `path`, `capabilities`, `enabled` and `options`
(plugins, phases 5 and 6) is accepted and validated but not used yet.

## Commands

| Command | What it does |
|---|---|
| `ctxgraph hook <host> <event>` | Answers a hook call; the payload is read from stdin. Hosts: `claude-code`. Events: `post-tool-use`, `pre-tool-use`, `session-start`. Always exits 0; failures go to the error log and the tool output passes unchanged. |
| `ctxgraph search <text> [--source ID] [--session ID] [--mode auto\|words\|substring] [--limit N]` | Searches stored outputs. Prints `source:line  snippet`. |
| `ctxgraph show <source> [--lines A-B] [--raw]` | Prints lines of a stored output, numbered unless `--raw`. |
| `ctxgraph stats` | Database path; how many outputs, chunks and bytes it holds; graph files, nodes, edges and references; indexing progress while an indexer runs. |
| `ctxgraph index` | Indexes the project's source files into the code graph. Files whose content and extractor are unchanged are skipped; files that disappeared leave the graph. Reports and does nothing while another indexer runs. Agent sessions start it in the background (`graph.index_on_session_start`). |
| `ctxgraph purge --source ID \| --session ID \| --this-project \| --all` | Deletes stored outputs. |
| `ctxgraph config show` | Effective configuration with the source of each value. |
| `ctxgraph doctor` | Checks configuration, database and pipeline; exits 1 on a failure. |
| `ctxgraph setup [--scope user\|project\|local] [--settings PATH] [--binary PATH] [--pre-tool-use] [--remove]` | Installs ctxgraph's hook into Claude Code settings, or removes it. See below. |

Every command takes `--project <dir>`.

### `ctxgraph setup`

Edits Claude Code's user settings (`~/.claude/settings.json`, or under
`CLAUDE_CONFIG_DIR`), the project's `.claude/settings.json`
(`--scope project`) or `.claude/settings.local.json` (`--scope local`).
Before the first change it saves the file's exact content, or notes that
the file did not exist. Running it again replaces ctxgraph's entry.

`--remove` takes out ctxgraph's entries only. If the file is otherwise as
it was, its original bytes come back (or it is deleted, if it did not
exist); if it was edited since, the edits stay and the backup is kept.
