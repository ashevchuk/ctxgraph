# Plugins

A plugin adds one implementation to ctxgraph: a classifier (finds signal
lines in tool output), a selector (chooses the lines a trimmed output
shows), a policy (decides what happens to a hook call), an extractor (a
language for the code graph) or an enricher (adds to the graph of a whole
project what no single file shows). It comes in one of two kinds:

- a WebAssembly component, sandboxed, running in the hook and in the
  daemon alike. Its interface is the WIT package `ctxgraph:plugin@0.1.0`
  in [`wit/ctxgraph-plugin.wit`](../wit/ctxgraph-plugin.wit); any language
  that builds components for it can be used, and the next section uses
  the Rust SDK;
- a program in any language that speaks JSON-RPC on its standard input
  and output ([Process plugins](#process-plugins)), not sandboxed, run by
  the daemon and by commands such as `index`.

## Write one in Rust

```toml
# Cargo.toml
[package]
name = "my-classifier"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
# One feature: classifier, selector, policy, extractor or enricher.
ctxgraph-plugin-sdk = { path = "<ctxgraph>/crates/ctxgraph-plugin-sdk", features = ["classifier"] }
```

```rust
// src/lib.rs
use ctxgraph_plugin_sdk::classifier::{Context, Guest, LineSignal, Severity, Signal};

struct Lint;

impl Guest for Lint {
    fn is_fallback() -> bool {
        false
    }

    fn classify(_context: Context, lines: Vec<String>) -> Vec<LineSignal> {
        (1u64..)
            .zip(&lines)
            .filter(|(_, text)| text.starts_with("LINT "))
            .map(|(line, _)| LineSignal {
                line,
                signal: Signal { kind: "warning".to_owned(), severity: Severity::Warning },
            })
            .collect()
    }
}

ctxgraph_plugin_sdk::classifier::export_classifier!(Lint);
```

Build it for `wasm32-wasip2` (`rustup target add wasm32-wasip2`, or the
distribution's Rust WebAssembly package, such as `rust-wasm` on Arch):

```sh
cargo build --release --target wasm32-wasip2
```

`plugins/examples/` holds two complete plugins: `go-test-classifier`
(signals in `go test` output) and `markdown-extractor` (Markdown headings
as graph nodes, section links as references). `plugins/tests/` holds the
plugins ctxgraph's own tests use.

## The interfaces

Every plugin can call `options()`, which returns the `options` table of
its `[[plugins]]` entry as JSON (`{}` when there is none).

**classifier**: `classify(context, lines)` gets every line of one output
at once, with the tool name and the shell command, and returns signals on
line numbers from 1. A kind is `error`, `warning`, `failure`, `panic`,
`test-summary`, `summary` or a name of the plugin's own; the manifest
counts hidden lines per kind. `is-fallback` returning true makes it run
only on outputs where no other classifier found anything. A line number
outside the output fails the call.

**selector**: `select(input)` gets the lines, their signals, a byte budget
and a query derived from the tool call, and returns the line ranges to
show: inclusive, numbered from 1, sorted, not overlapping and within the
output; anything else fails the call. The manifest reports everything not
shown, so a selector cannot hide lines without the manifest saying so.

**policy**: `evaluate(event)` gets the hook point, host, session, tool
name, tool input (JSON), the output's size in bytes (not its text), the
working directory and the project root. It returns nothing (no opinion:
the next policy in `hook.policies` is asked), `pass`, `trim(budget)`,
`deny-redirect(message)` or `outline`, or an error. Deny applies before a
tool runs, trim and outline after; at the other hook point they do
nothing. Policies run on every hook call, so keep them cheap.
An `outline` of a file the graph does not know becomes a trim.
A plugin's policy is asked before the configured rules when it comes first
in `hook.policies`, so it also decides about a `Read` those would pass.

**extractor**: `info()` returns the plugin's extractor version and file
extensions; `extract(path, source)` gets a path relative to the project
root and the file's bytes. When several extractors claim an extension, the
first one listed in `graph.languages` takes the file, except that the
built-in `cpp` takes every `.h` file it recognizes as C++: list a plugin
for such files instead of `cpp`, not before it. `extract` returns:

- nodes, each with a `key` unique in the file, an optional `parent` key,
  a kind (`module`, `type`, `function`, `method`, `constant`, `variable`
  or one of the plugin's own; not `file`), a name, a qualified name and a
  span (byte offsets, end exclusive; lines from 1, inclusive);
- edges between nodes of the file, by key, with a kind and a confidence
  (`extracted` or `inferred`); the empty key is the file itself;
- references: a name used at a line, by the node (key) that uses it, with
  a kind such as `calls`, `imports` or `references`. They are resolved
  against definitions across the project when the graph is queried.
  A plugin does not say what a call is made on, so `graph.library_methods`
  does not apply: leave out calls on values that only a library can answer.

The host gives nodes the ids `<path>#<key>`, adds the file node and an
edge from each node's parent (or the file) to it, and records the plugin
as the origin of every edge. A repeated key, or a parent, edge or
reference naming an unknown key, fails the extraction. Change the version
in `info()` whenever the plugin would extract differently: files are
extracted again when the plugin's `plugin.toml` version or this version
changes.

**enricher**: `version()` returns the plugin's enricher version;
`enrich(project_root, previous_state)` runs after every index run and
returns `unchanged` (its input is the same as when it returned
`previous_state`) or a contribution: a new state, nodes of its own (key,
kind, name, qualified name, optionally a file and line range) and edges.
An edge's endpoints are a node id already in the graph, one of its own
node keys, or a location (path relative to the project root with `/`,
and a line), which the host resolves to the innermost definition
containing that line, or to the file. Edges carry a kind, a confidence
(`extracted` or `inferred`) and optionally a score from 0 to 1, shown by
`graph neighbors` as `inferred 0.80 by <plugin>`. A contribution replaces
the previous one as a whole; edges whose endpoint does not resolve are
dropped and counted in the index report. Own nodes get the ids
`/enrichment/<plugin>#<key>`. A WASM enricher reads the project only
through a `read:` grant.

## Package and install

A plugin directory holds the component and a `plugin.toml`:

```toml
name = "my-classifier"
version = "0.1.0"
kind = "wasm"
interface = "classifier"      # classifier, selector, policy, extractor or enricher
interface_version = "0.1.0"
component = "plugin.wasm"     # file name next to plugin.toml; this is the default
capabilities = []             # what it asks for; only the configuration grants
```

```sh
cp target/wasm32-wasip2/release/my_classifier.wasm plugin.wasm
ctxgraph plugin install .
```

`plugin install` loads the plugin first (so a component that does not fit
its interface is refused), copies the directory to
`~/.local/share/ctxgraph/plugins/<name>/` and prints the configuration
entry to add.

## Enable

Add the entry and name the plugin where its kind is chosen:

```toml
[[plugins]]
name = "my-classifier"
path = "/home/me/.local/share/ctxgraph/plugins/my-classifier"
capabilities = []              # e.g. ["read:docs", "env:MY_TOKEN", "network"]
options = { strict = true }

[output]
classifiers = ["my-classifier", "cargo", "gcc", "generic"]
# a selector:  [output] selector = "my-selector"
# a policy:    [hook] policies = ["my-policy", "rules"]
# a language:  [graph] languages = ["rust", "python", "my-language"]
# an enricher: [graph] enrichers = ["my-enricher"]
```

Plugin names share each kind's namespace with the built-ins and must not
repeat one. `ctxgraph plugin list` shows what is configured and installed;
[configuration.md](configuration.md) describes every key.

## Process plugins

A process plugin's `plugin.toml` has `kind = "process"` and a `command`
instead of a `component`:

```toml
name = "my-enricher"
version = "0.1.0"
kind = "process"
interface = "enricher"
interface_version = "0.1.0"
command = ["python3", "plugin.py"]   # a bare name is looked up on PATH
```

A program path containing a separator is taken relative to the plugin's
directory, where the plugin runs. Where Python 3 is installed as `python`
(some Windows systems), write that.

The protocol is JSON-RPC 2.0, one message per line: ctxgraph writes
requests to the plugin's standard input, the plugin writes each answer as
one line to its standard output, and must exit when its input closes.
Its standard error goes to ctxgraph's error log. The first request is

```json
{"jsonrpc": "2.0", "id": 1, "method": "initialize",
 "params": {"interface_version": "0.1.0", "interface": "enricher",
            "options": {}, "project_root": "/work/app"}}
```

answered with `{"interface": "enricher"}` (the interface it implements).
Then come the interface's methods, named and shaped as in the WIT file
with `snake_case` fields:

| Interface | Methods |
|---|---|
| classifier | `is_fallback` → bool; `classify` `{context: {tool_name, command}, lines}` → `[{line, signal: {kind, severity}}]` |
| selector | `select` `{lines, signals, budget_bytes, query}` → `[{first, last}]` |
| policy | `evaluate` `{event: {kind, host, session_id, tool_name, tool_input, output_bytes, cwd, project_root}}` → `null` or `{"action": "pass"}`, `{"action": "trim", "selection_bytes", "manifest_bytes"}`, `{"action": "deny_redirect", "message"}`, `{"action": "outline"}` |
| extractor | `info` → `{version, extensions}`; `extract` `{path, source}` → `{nodes, edges, references}` |
| enricher | `version` → string; `enrich` `{project_root, previous_state}` → `{"unchanged": true}` or `{state, nodes, edges}` |

`kind` in `evaluate` is `pre_tool_use`, `post_tool_use` or
`session_start`; `tool_input` is the tool's input as JSON. `extract` gets
the file as text, so a file that is not UTF-8 is reported as an error of
that file. An enricher's endpoint is `{"node": id}`, `{"own": key}` or
`{"at": {"path", "line"}}`. A JSON-RPC error answer fails that call only;
the plugin keeps running.

A process plugin starts on first use and keeps running in the process
that started it. A call that gets no answer within
`process.call_timeout_ms` (`process.enrich_timeout_ms` for `enrich`), a
plugin that exits, or an answer that is not JSON-RPC for that request
kills the plugin; it is started again after `process.restart_delay_ms`,
doubled for each failure in a row up to a minute. A hook answering in its
own process never starts a process plugin
([configuration.md](configuration.md#plugins)).
`plugins/tests/scripted-process/plugin.py` is a small complete example.

## The graphify adapter

`plugins/graphify/` is a process enricher for the knowledge graphs of
graphify (the Python package `graphifyy`).
It reads the project's `graphify-out/graph.json` (option `graph` for
another path) after each index run and never runs graphify itself; while
the file is unchanged it answers `unchanged` without reading it.

```toml
[[plugins]]
name = "graphify"
path = "/path/to/ctxgraph/plugins/graphify"

[graph]
enrichers = ["graphify"]
```

graphify's code nodes are matched to ctxgraph's definitions by file and
line; its concepts, documents and rationale become nodes of the adapter
(only those some kept edge reaches). Its INFERRED and AMBIGUOUS edges come
in as inferred, with graphify's confidence score; its EXTRACTED edges
only where they touch such a node, since between code they repeat what
ctxgraph's own extractors read. `graph neighbors` shows them as
`calls (inferred 0.80 by graphify)`.

## Sandbox, limits and failures

A WASM plugin reaches no file, environment variable or network unless its
entry grants it (`read:<dir>`, `write:<dir>`, `env:<NAME>`, `network`);
[security.md](security.md) says what each grant exposes. A granted
directory appears to the plugin at its absolute path written with `/`
(`C:/Users/me/project/docs` on Windows), and every path the host passes
(working directory, project root, file paths) has the same form. Each call runs in
a fresh instance: nothing a plugin keeps in memory survives to the next
call. A call is limited by `wasm.fuel_per_call` (about one unit per
instruction) and `wasm.max_memory_bytes`.

When a plugin fails (it does not load, traps, panics, exceeds a limit or
returns something invalid), the hook call it was serving passes the tool
output unchanged and one line naming the plugin goes to the error log; a
failing extractor leaves that file out of the index with the error
reported.

## Cost

`ctxgraph plugin check` loads each enabled plugin and reports its load
time and the median time of a typical call: classifying or selecting from
a 1,000-line output, evaluating one event, extracting a 1,000-line file,
or an enricher's run over the project. A plugin loads only when the work
of a hook call needs it, and the compiled component is cached under
`~/.cache/ctxgraph/wasm/`, so only the first load after an install or
upgrade compiles it. Measured costs of the
example plugins are in [benchmarks.md](benchmarks.md).
