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
| Plugins installed by `plugin install` | `~/.local/share/ctxgraph/plugins/<name>/` |
| Compiled WASM plugins (cache) | `~/.cache/ctxgraph/wasm/` |

macOS and Windows use their platform directories. `CTXGRAPH_HOME=<dir>`
puts everything under `<dir>/config`, `<dir>/data`, `<dir>/state` and
`<dir>/cache`.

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
| `output.trim_threshold_bytes` | `16384` | Outputs up to this size pass through. |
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
Setting `policy` replaces the default rules, which are, in this order:

1. `outline-large-file-read`: a `Read` of a whole file (no `offset` or
   `limit`) above the threshold is answered with the file's outline from the
   code graph. A file the graph has no definitions for passes.
2. `keep-read-text`: every other `Read` passes, above all the line ranges an
   outline tells the agent to read.
3. `trim-persisted-output`: an output so large that Claude Code saved it to a
   file and shows the agent a 2 KB preview (over 30,000 characters for Bash)
   is trimmed with a selection of 16 KB instead.
4. `trim-large-output`: any other output above the threshold is trimmed,
   except that of shell commands that print text the agent chose: `cat`,
   `sed -n`, `head`, `tail`, `nl`, `awk`, `bat`, `less`, `grep`, `egrep`,
   `rg`, `jq`, `diff`, `git diff`, `git show`, `git log`, `git blame`,
   `git grep` and `gh pr diff`. Each counts as any command of the line: at
   its start or after `;`, `&`, `|`, `(`, a line break, `xargs` or
   `-exec`, also behind `sudo`.

`ctxgraph config show` prints them in full, to copy and change.

| Field | Meaning |
|---|---|
| `name` | Optional, used in error messages. |
| `tools` | Tool name globs; default `["*"]`. |
| `command` | Regular expression matched against the shell command. |
| `except_command` | Regular expression the shell command must not match. |
| `paths` | Globs matched against the tool input's `file_path`, `path` or `notebook_path`. `*` stops at `/`, `**` does not. |
| `without_input` | Tool input keys that must be absent, e.g. `["offset", "limit"]` for a whole-file `Read`. |
| `min_output_bytes` | Output size above which the rule matches. Trim rules without it use `output.trim_threshold_bytes`. |
| `persisted` | `true`: only outputs the host saved to a file, leaving the agent a preview; `false`: only others. |
| `action` | `{ kind = "trim" }` (optional `selection_budget_bytes`, `manifest_budget_bytes`), `{ kind = "pass" }`, `{ kind = "deny_redirect", message = "..." }` (needs the PreToolUse hook: `ctxgraph setup --pre-tool-use`), or `{ kind = "outline" }` (the file's outline from the code graph instead of its text; files the graph does not know are trimmed, or pass with `fallback = "pass"`). Outline rules without `min_output_bytes` also use `output.trim_threshold_bytes`. |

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
| `components.selector.default` | `head_lines` (10), `tail_lines` (10), `context_before` (0), `context_after` (2), `min_query_word_chars` (4), `fill_gap_lines` (1), `fill_budget` (true: what is left of the budget shows more lines from both ends) |
| `components.renderer.default` | `max_graph_links` (5), `max_text_chars` (160) |
| `components.store.sqlite` | `busy_timeout_ms` (1000), `cache_size_kib` (8192), `index_on_write` (false: outputs are indexed for search by the next search), `checkpoint_wal_kib` (4096: the write-ahead log is copied into the database beyond this size; the daemon does it after answering) |
| `components.extractor.<language>` | `query_file` (tree-sitter tags query used instead of the built-in one), `extra_query_file` (query appended to it). Relative paths resolve against the working directory. A changed query re-extracts that language's files. |
| `components.host.claude-code` | `text_fields` (tool name to JSON pointers of its output text), `drop_on_replace`, `persisted_path_field`, `persisted_size_field`, `mcp_prefix`, `edit_tools`, `read_tools`, `shell_tools` (tools the journal reports as editing, reading and running commands), `projects_dir` (where Claude Code keeps session transcripts; by default `projects` under `CLAUDE_CONFIG_DIR` or `~/.claude`); see `docs/claude-code-hooks.md` |
| `components.journal.default` | `max_line_chars` (160) |
| `components.community.louvain` | `resolution` (1.0); a higher value gives more and smaller parts |

### `[storage]` and `[log]`

| Key | Default | Meaning |
|---|---|---|
| `storage.path` | unset | Database file to use instead of the per-project default. |
| `log.level` | `"warn"` | Log level. |
| `log.path` | unset | Error log file instead of the default. |

### `[graph]`

`ctxgraph index` builds the code graph. The `SessionStart` hook
(`ctxgraph hook claude-code session-start`), installed by `ctxgraph setup`
and the packaged plugin, starts it in the background.

| Key | Default | Meaning |
|---|---|---|
| `graph.languages` | `c`, `cpp`, `python`, `typescript`, `tsx`, `javascript`, `rust` | Extractors by name; files of other languages are not indexed. A `.h` file is C++ when it contains something C does not have (a class, a namespace, `std::`), else C; with only one of the two listed, it is that one. |
| `graph.max_file_bytes` | `1048576` | Larger files (generated code) are not indexed. |
| `graph.max_mean_line_bytes` | `500` | Files whose lines are longer than this on average (minified code, embedded data) are not indexed; `0` means no limit. |
| `graph.generated_files` | `["moc_*", "ui_*.h", "qrc_*", "*.pb.*", "*_pb2.py", "*.g.*"]` | Globs of generated files; a glob without `/` matches the file name, one with `/` the path from the project root. Their definitions are listed after hand-written ones of the same name; they stay in the graph and in every answer. |
| `graph.generated_markers` | `["DO NOT EDIT", "@generated", "^Generated by", "^Code generated", "^Auto-generated", "^Autogenerated", "^Automatically generated", "^This file was generated", "^This file is generated"]` | Notices in a file's first 10 lines that mark it generated, case sensitive: a phrase found anywhere in a line, or, with a leading `^`, one the line starts with after comment signs. A change takes effect at the next indexing. |
| `graph.index_on_session_start` | `true` | Start a background index when an agent session starts; needs the `SessionStart` hook. |
| `graph.stale_lock_secs` | `120` | An index lock not updated for this long belongs to a crashed indexer and is taken over. |
| `graph.language_families` | `[["c", "cpp"], ["javascript", "typescript", "tsx"]]` | Languages whose code calls each other. A reference (a call, import or type use found by name) resolves only to definitions in its own family; a language in no family is its own. |
| `graph.reference_scopes` | `["file", "directory", "project"]` | Where a reference (a call, import or type use found by name) looks for definitions of its name, nearest first: the referring file, its directory, the whole project, always within the language family. The first scope holding any definition decides; scopes left out are not tried, so `["file"]` links only within files. Only definitions the reference can name count: a call names a function, method or type, inheritance a type. A call on a value whose type is known links to that type's member; on a value of unknown type (`items.append(x)` with `items` untyped) it can still link by name to the project's only `append`, which `graph.library_methods` limits. |
| `graph.enrichers` | `[]` | Enrichers (plugins of interface `enricher`) run after every index run, in this order. Each replaces its previous contribution, or keeps it when its input has not changed or it fails; the index report says which. Contributions of enrichers no longer listed are removed. |
| `graph.max_reference_candidates` | `3` | More definitions than this in the deciding scope (overloads in one file count once) leave the reference ambiguous: it makes no edge, and `graph neighbors` lists it with its number of definitions. Without this limit, a call of `new` would link to every `new` in the project. |
| `graph.max_path_fanout` | `50` | Most functions a C or C++ call through a field may hold for `graph path` to pass through it to each of them; the step is marked `one of N functions stored in <field>`. Other answers keep `graph.max_reference_candidates` and report such a call as ambiguous with its count. `0` lets no path through. |
| `graph.library_methods` | `["builtin"]`: 143 names such as `len`, `get`, `push`, `contains` | Method names that usually belong to a library type. Called on a value (`items.len()`), they are not linked to a project's method of that name; `graph neighbors` lists them as ambiguous. Calls on the enclosing object (`self.len()`) and qualified calls (`Items::len()`) are linked as usual. The list replaces the default; `"builtin"` in it stands for the built-in names, so `["builtin", "refresh"]` adds one. |
| `graph.community_detector` | `"louvain"` | Community detector by name. It groups the files that use each other most into the parts shown by `graph overview` and `graph community`. |
| `graph.mention_resolver` | `"default"` | Mention resolver by name. It finds `path:line[:col]`, `path(line,col)`, `File "path", line N` and names in backticks in hidden signal lines (and the few lines after each) and links them to graph nodes in the manifest. |
| `graph.max_mention_lines` | `1000` | Most hidden output lines searched for mentions of code (and the three lines after each signal) when trimming, taken from the most severe signals first. A 1 MB log has tens of thousands; searching all of them added over 200 ms to a trim. |
| `graph.outline_max_entries` | `300` | Most definitions listed when a whole-file read is answered with an outline. |
| `graph.update_tools` | `["Edit", "Write", "MultiEdit", "NotebookEdit"]` | Tools whose call changed a file (named by `file_path` or `notebook_path` in the tool input); the file is re-extracted right after the call, or queued while an indexer runs. |

### `[journal]`

After Claude Code compacts a conversation, the `SessionStart` hook adds a
journal of the session to the agent's context: files edited, other files
named in commands, commands that failed and were not repeated
successfully, other commands with their outcome, stored outputs and files
read. Each part is newest first and says how many entries it leaves out.

It is read from Claude Code's transcript of the session; ctxgraph stores
nothing for it. Not included: work of subagents, which have transcripts of
their own, and files outside the project. A command that failed counts as
repeated only when its text is the same.

| Key | Default | Meaning |
|---|---|---|
| `journal.enabled` | `true` | Whether a journal is added at all. |
| `journal.sources` | `["compact"]` | Session starts that get one, in Claude Code's words: `compact`, `resume`, `startup`, `clear`, `fork`. |
| `journal.budget_bytes` | `6000` | Longest journal. Claude Code accepts up to 10,000 characters; a longer journal is not added and an error is logged. |
| `journal.implementation` | `"default"` | Journal by name. |
| `journal.retrieval` | one entry, `ctxgraph journal {session}` | Ways to get the whole journal, named at its end: a list of `{ label, call }`, with `{session}` replaced by the session id. |

### `[mcp]`

| Key | Default | Meaning |
|---|---|---|
| `mcp.max_output_bytes` | `40000` | Longest answer of an MCP tool. A longer one is cut at a line boundary and ends with a note saying so; Claude Code saves MCP answers over 50,000 characters to a file instead of showing them. |

### `[daemon]`

Hooks hand their work to a per-user daemon that keeps compiled patterns and
open databases (design section 5.11), and do it themselves whenever the
daemon is absent, slow, or of another build.

| Key | Default | Meaning |
|---|---|---|
| `daemon.enabled` | `true` | A hook call with work to do (trim, deny, outline, graph update, session start) asks the daemon first, and starts it (detached, in its own process group) when none runs; a call that passes through is answered by the hook alone. `false`: every hook answers in its own process. |
| `daemon.idle_secs` | `900` | The daemon exits after this long without a request. It reads this from the project whose hook started it. |
| `daemon.reply_timeout_ms` | `1000` | How long a hook waits for the daemon's answer before doing the work itself, within what is left of `hook.deadline_ms`. A daemon that was only slow may still finish, so the output can then be stored twice. |
| `daemon.retained_trees` | `64` | Edited files per language whose parse trees the daemon keeps, so the next edit re-parses only what changed. |

The daemon loads each request's configuration from the hook's project and
the environment variables the hook forwards, so a hook's settings apply
whether or not the daemon answers it.

### `[[plugins]]`

Each entry loads one plugin; see [plugins.md](plugins.md) for writing and
installing them. A plugin is used by naming it where built-ins are named:
a classifier in `output.classifiers`, a selector as `output.selector`, a
policy in `hook.policies`, an extractor in `graph.languages`, an enricher
in `graph.enrichers`.

| Key | Default | Meaning |
|---|---|---|
| `name` | (required) | The name the plugin is registered under. It must differ from the other plugins' names and from the built-ins of the same kind. |
| `path` | (required) | Directory holding the plugin's `plugin.toml` and component. |
| `capabilities` | `[]` | What a WASM plugin may reach: `read:<dir>` and `write:<dir>` (a directory, relative paths against the project root; `write` includes reading), `env:<NAME>` (one environment variable), `network` (any address, and name lookup). Nothing else is reachable. A process plugin is not sandboxed and ignores this. |
| `enabled` | `true` | `false` keeps the entry without reading the plugin at all. |
| `options` | `{}` | A table passed to the plugin unchanged, as JSON. |

A plugin is read and compiled the first time the hook, the daemon or a
command needs it, not when the configuration loads, so a hook that only
passes output through never loads a classifier plugin. A plugin that fails
to load or to run makes that hook call pass the tool output unchanged and
logs one line (the same as any other failure).

Process plugins (`kind = "process"` in `plugin.toml`) run in the daemon
and in commands such as `index`, never in a hook that answers in its own
process: there a process classifier finds nothing, a process selector is
replaced by `default`, a process policy has no opinion and a process
extractor's files are left for the next index run. A hook whose
`hook.policies` name a plugin hands even a pass-through to the daemon.

### `[process]`

| Key | Default | Meaning |
|---|---|---|
| `process.call_timeout_ms` | `1000` | Longest wait for a process plugin's answer to a call made for hook work or extraction. A plugin over it is killed. |
| `process.enrich_timeout_ms` | `120000` | Longest wait for an enricher's run. |
| `process.restart_delay_ms` | `1000` | Wait before starting a plugin that failed (timed out, exited or answered out of protocol) again; it doubles with each failure in a row, up to a minute. Calls fail at once while it waits. |

### `[wasm]`

Limits on every call into a WASM plugin. A call over either limit fails.

| Key | Default | Meaning |
|---|---|---|
| `wasm.fuel_per_call` | `1000000000` | Fuel for one call; WebAssembly instructions use about one unit each, so the default is around a second of work. |
| `wasm.max_memory_bytes` | `268435456` | Largest memory one plugin instance may grow to (256 MiB). |

## Commands

| Command | What it does |
|---|---|
| `ctxgraph hook <host> <event>` | Answers a hook call; the payload is read from stdin. Hosts: `claude-code`. Events: `post-tool-use`, `pre-tool-use`, `session-start`. Always exits 0; failures go to the error log and the tool output passes unchanged. |
| `ctxgraph search <text> [--source ID] [--session ID] [--mode auto\|words\|substring] [--limit N]` | Searches stored outputs. Prints `source:line  snippet`. |
| `ctxgraph show <source> [--lines A-B] [--raw]` | Prints lines of a stored output, numbered unless `--raw`; all of them without `--lines`. |
| `ctxgraph journal <session> [--host NAME]` | The whole journal of a session (see `[journal]`), whichever project directory Claude Code keeps its transcript in. The session id is named at the end of an added journal. |
| `ctxgraph graph node <name> [--limit N]` | Definitions with that name, qualified name (`Lexer::next`) or node id: kind, file and line range, and the id where it is not `<file>#<qualified name>`. |
| `ctxgraph graph neighbors <node> [--direction out\|in\|both] [--kind K]... [--limit N]` | Definitions connected to one: out is what it calls, names as a value without calling it (`uses`: a callback passed or stored), imports, contains or inherits, in is what does that to it. `--kind` (repeatable) keeps only those edge kinds. A C or C++ call through a field holding a function pointer links to the functions stored in that field (`calls (inferred by function-pointer)`). References that cannot be linked (too many definitions, `graph.max_reference_candidates`, or a library method's name, `graph.library_methods`) are listed after the neighbors as ambiguous, with their number of definitions. |
| `ctxgraph graph path <from> <to> [--direction out\|in\|both] [--kind K]... [--max-depth N]` | Shortest chain of edges from one definition to another, at most `--max-depth` (6) edges. Without one, following outgoing calls, it lists the calls in the definitions reached that link to nothing (calls no name tells, of a variable, a computed member such as `handlers["save"]()` or Python's `getattr`; through a field; to a member the graph does not know; ambiguous) and counts those that look like library calls. |
| `ctxgraph graph outline <file>` | Definitions in one file with line ranges, indented by nesting. The path is absolute or relative to the project root. |
| `ctxgraph graph community <file> [--limit N]` | Files that belong together with one file, judged by their uses of each other whatever their directories; those with the closest ties to the group first. |
| `ctxgraph graph overview [--limit N]` | Files by language, definitions by kind, largest files, most referenced definitions, and the parts of the project: groups of files that use each other most, each with its main directories, central files and the parts it uses most. Parts are computed for each answer and may shift when the code changes, so a part's number means nothing outside that answer. |
| `ctxgraph mcp` | Serves the MCP tools below over stdin and stdout. |
| `ctxgraph daemon run` | Serves hooks until idle for `daemon.idle_secs`; exits at once when a daemon of this data home already runs. Hooks start it on demand. |
| `ctxgraph daemon status` | The running daemon's process id, executable, request count, socket and projects; exits 1 when none runs. |
| `ctxgraph daemon stop` | Asks the running daemon to exit and waits until it has. A daemon of another build refuses, since requests from other builds are refused. |
| `ctxgraph plugin list` | Configured plugins (enabled or not, interface, kind, version, path, granted capabilities) and installed plugins not in the configuration. |
| `ctxgraph plugin install <dir>` | Checks a plugin directory (its `plugin.toml` and component or program load and fit their interface), copies it to the data directory's `plugins/<name>/` (replacing an earlier copy; a WASM plugin's manifest and component, a process plugin's whole directory) and prints the `[[plugins]]` entry to add. Copies nothing when the plugin does not load. |
| `ctxgraph plugin check [name]` | Loads the enabled plugins, or the named one, and reports the load time, the median time of a typical call (an enricher's run over the project), and for a WASM plugin the capabilities it asks for but is not granted or is granted without asking; a process plugin is reported as not sandboxed. Exits 1 when a plugin fails to load. |
| `ctxgraph stats` | Database path; how many outputs, chunks and bytes it holds; graph files, nodes, edges and references; indexing progress while an indexer runs. |
| `ctxgraph index` | Indexes the project's source files into the code graph. Files whose content and extractor are unchanged are skipped; files that disappeared leave the graph. Reports and does nothing while another indexer runs. The `SessionStart` hook starts it in the background (`graph.index_on_session_start`). Afterwards the enrichers in `graph.enrichers` run, and each one's outcome is printed. |
| `ctxgraph purge --source ID \| --session ID \| --this-project \| --all` | Deletes stored outputs. |
| `ctxgraph config show` | Effective configuration with the source of each value. |
| `ctxgraph doctor` | Checks configuration, database and pipeline; exits 1 on a failure. |
| `ctxgraph setup [--scope user\|project\|local] [--settings PATH] [--binary PATH] [--pre-tool-use] [--remove]` | Installs ctxgraph's hooks into Claude Code settings, or removes them. See below. |

Every command takes `--project <dir>`. Without it the project is the
working directory; for `hook claude-code` and `mcp`, `CLAUDE_PROJECT_DIR`
comes before the working directory.

Where a graph command takes one definition (`neighbors`, `path`), it takes
a node id (it contains `#`, such as `src/lib.rs#Lexer::next`) or a name.
Answers print a node's id only where it is not its file and qualified name
joined by `#`: for an overload (`#name@line`), a file (`path#`) or an
enricher's node. A name must match one definition; when several do, the
command fails and lists their ids. A declaration without a body (a C++
prototype in a header) does not count beside a definition of its qualified
name. A file node (`src/main.rs` for `main`) counts only when no definition
has the name. While an indexer runs, graph answers start with a line saying
so and how far it is, since the graph is incomplete.

### MCP tools

`ctxgraph mcp` offers these tools. Each answers with the same text as the
matching command, cut at `mcp.max_output_bytes`. The server reads the
configuration when it starts; Claude Code restarts it with each session. A failure (an unknown
name, an ambiguous name, a missing stored output) is returned as a tool
error whose text says what was wrong, so the model can correct the call.

| Tool | Arguments | Command |
|---|---|---|
| `output_search` | `text`, `source`, `session`, `mode`, `limit` | `ctxgraph search` |
| `output_show` | `source`, `lines` | `ctxgraph show` |
| `session_journal` | `session` | `ctxgraph journal` |
| `graph_node` | `name`, `limit` | `ctxgraph graph node` |
| `graph_neighbors` | `node`, `direction` (`out`, `in`, `both`), `kinds`, `limit` | `ctxgraph graph neighbors` |
| `graph_path` | `from`, `to`, `direction`, `kinds`, `max_depth` | `ctxgraph graph path` |
| `graph_outline` | `path` | `ctxgraph graph outline` |
| `graph_community` | `path`, `limit` | `ctxgraph graph community` |
| `graph_overview` | `limit` | `ctxgraph graph overview` |
| `stats` | none | `ctxgraph stats` |

Claude Code names them `mcp__ctxgraph__<tool>` (or
`mcp__plugin_ctxgraph_ctxgraph__<tool>` from the plugin); the default
`hook.exempt_tools` keeps their answers from being trimmed again.

Claude Code keeps MCP servers in its own state file, which it rewrites
while it runs, so `ctxgraph setup` does not edit it: it prints the
`claude mcp add --scope <scope> ctxgraph -- <binary> mcp` command for the
same scope, and `setup --remove` prints the matching `claude mcp remove`.
The plugin declares the server in its `.mcp.json`.

### `ctxgraph setup`

Edits Claude Code's user settings (`~/.claude/settings.json`, or under
`CLAUDE_CONFIG_DIR`), the project's `.claude/settings.json`
(`--scope project`) or `.claude/settings.local.json` (`--scope local`).
Before the first change it saves the file's exact content, or notes that
the file did not exist. It installs the `PostToolUse` and `SessionStart`
hooks, and `PreToolUse` with `--pre-tool-use`. Running it again replaces
ctxgraph's entries.

`--remove` takes out ctxgraph's entries only. If the file is otherwise as
it was, its original bytes come back (or it is deleted, if it did not
exist); if it was edited since, the edits stay and the backup is kept.
