# ctxgraph

**A local helper for AI coding agents (Claude Code first) that keeps huge
command output and whole-file reads from flooding the agent's context,
without hiding anything from it.**

## Why

A coding agent works inside a limited context window. Two things fill it
fastest:

- **Long tool output.** One `cargo test`, `npm run build` or `make` can
  print thousands of lines, mostly noise around a few errors. Pasted in
  whole, it pushes earlier work out of the window. Cut blindly, the agent
  loses the one line that explains the failure and does not even know it
  is gone.
- **Reading code to find its way around.** To learn where a function is
  defined or who calls it, the agent greps and reads whole files, paying
  for thousands of lines to use a dozen.

## How it helps

- **Trims long output, and says exactly what it trimmed.** The agent sees
  the errors, failures, warnings, the head and the tail, followed by a
  manifest: what kinds of lines were hidden, where, the first example of
  each, and the command to fetch them. The full output is kept in a local,
  searchable store, so nothing is lost.
- **Keeps a graph of the project's code**: definitions, calls, imports and
  inheritance, built with tree-sitter and updated as the agent edits. The
  agent asks where something is defined, what calls it or how two things
  connect, and gets the answer instead of reading files.

It plugs into Claude Code through hooks and an MCP server. Everything runs
locally; ctxgraph itself makes no network connections (a plugin can, only
if granted).

## What it does

- **Trims long logs, always with a manifest.** Build, test and other output
  over 16 KiB is stored in full and replaced by a selection within a byte
  budget plus a manifest: how much was shown, every kind of hidden signal
  with its line range and first example, the summary line, and how to
  retrieve the rest. Error lines are linked to the functions they point at.
  Nothing is ever trimmed without a manifest, and any failure lets the
  output through unchanged.
- **Leaves alone what the agent asked for**: files, line ranges, matches
  and diffs it reads or prints pass as they are. Where Claude Code itself
  cuts an output down to a 2 KB preview, the agent gets a 16 KB selection
  instead.
- **Answers whole-file reads with an outline.** Reading a large indexed
  source file returns its definitions with line ranges, so the agent reads
  only the part it needs.
- **Keeps a code graph** of C, C++, Python, JavaScript, TypeScript and Rust
  (and any language a plugin adds): built by `ctxgraph index`,
  re-extracted after each edit, queried with `ctxgraph graph
  node|neighbors|path|outline|community|overview`.
- **Serves both through MCP** (`ctxgraph mcp`), so the agent retrieves
  hidden lines and queries the graph as tools.
- **Stays fast.** A per-user daemon keeps compiled patterns, open databases
  and parse trees warm; hooks start it on demand, hand it their work and
  fall back to doing it themselves when it is absent or slow
  (`ctxgraph daemon status|stop`). Measured budgets are in
  [docs/benchmarks.md](docs/benchmarks.md).
- **Is extensible.** Classifiers, selectors, policies, languages and graph
  enrichers can be added as sandboxed WebAssembly components or as
  programs in any language speaking JSON-RPC; most behavior is also
  configurable without code (declarative classifiers, policy rules).
- **Imports graphify.** An adapter brings graphify's inferred edges,
  concepts and documents into the graph, with their confidence scores.

## Install

ctxgraph builds from source with Rust 1.100 or newer:

```sh
cargo install --path crates/ctxgraph-cli
```

Then add it to Claude Code, either through its settings:

```sh
ctxgraph setup            # user settings; --scope project|local for others
ctxgraph doctor           # checks configuration, database and pipeline
ctxgraph index            # in each project: builds its code graph
```

`ctxgraph setup` installs the hooks and prints the `claude mcp add` command
for the MCP server; `ctxgraph setup --remove` takes the hooks out and
restores the settings file. Or load the bundled Claude Code plugin, which
brings the hooks and the MCP server at once (with `ctxgraph` on `PATH`):

```sh
claude --plugin-dir packaging/claude-code
```

To take it out again:

```sh
ctxgraph setup --remove        # with the --scope used for setup
claude mcp remove ctxgraph     # if the MCP server was added (same --scope)
ctxgraph daemon stop
```

The agent reaches for the graph tools only when the project's `CLAUDE.md`
says to, for example that questions about who calls what or how a call
reaches something go to `graph_neighbors` and `graph_path` before grep.
Without such a note it greps.

Stored outputs and code graphs stay in the data directory until deleted
(`ctxgraph stats` prints the path); [docs/security.md](docs/security.md)
lists what is stored where and how to remove it.

## What the agent sees

A `cargo test` run that printed 24 KiB comes back as the selected lines
followed by:

```
[ctxgraph] Output trimmed: showing 115 of 672 lines (6144 of 24304 bytes). Full output stored as source 1.
Hidden signals:
  error: 14 (lines 84-630), first: error: test failed, to rerun pass `--bin demo`
  warning: 28 (lines 52-632), first: warning: `demo` (bin "demo" test) generated 1 warning (run `cargo fix --bin "demo" -p demo --tests` to apply 1 suggestion)
  failure: 29 (lines 58-646), first: test parser::tests::rejects_garbage ... FAILED
  panic: 7 (lines 528-654), first: thread 'parser::tests::rejects_garbage' (1801506) panicked at src/parser.rs:2:47:
  test-summary: 14 (lines 82-628), first: test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
Summary: test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
Retrieve hidden lines:
  Lines: ctxgraph show 1 --lines A-B
  Search: ctxgraph search "<text>" --source 1
```

The full output stays available, from the shell or the MCP tools:

```sh
ctxgraph search "rejects_garbage" --source 1
ctxgraph show 1 --lines 260-300
ctxgraph stats                     # what the project's database holds, and where
ctxgraph purge --this-project
```

## The code graph

```sh
ctxgraph index                         # build or bring up to date
ctxgraph graph node parse              # where `parse` is defined
ctxgraph graph neighbors Lexer::next   # what it calls and what calls it
ctxgraph graph path main parse         # how one reaches the other
ctxgraph graph outline src/lib.rs      # definitions of a file with line ranges
ctxgraph graph community src/lib.rs    # files that belong together with it
ctxgraph graph overview                # languages, sizes, most referenced, parts
```

Each agent session starts a background index of its project (the
`SessionStart` hook, installed by `ctxgraph setup` and the plugin), and
files the agent edits are re-extracted as it goes. `ctxgraph index` does
the same by hand. A file changed in another way (a checkout, `sed`,
another editor) is re-extracted when a graph answer or a Read outline
names it, and the answer says so.

References are resolved when the graph is queried:

- A name links to the nearest definitions the referring file can see. In C
  and C++ these are the definitions in the files it includes, and `static`
  or anonymous-namespace definitions stay within their own file and the
  files including it. A local variable or parameter hides a function of
  its name.
- A call on a variable, parameter or field links to a member of its type.
  The type comes from the declaration, a constructor or factory in the
  initializer, a call chain (`repo.find().items`), or the collection or map
  a loop goes over (`for item in &self.items`). A library type, built-in
  types such as `str` included, makes no edge.
- A name with too many candidates is reported as ambiguous rather than
  guessed, and so is a call like `items.len()` on a value of unknown type,
  which more likely means a library type than the project's own `len`
  (`graph.library_methods`).
- Each edge says how it was established, for example
  `calls (inferred 0.80 by graphify)`.

## After a compaction

When Claude Code compacts a long conversation, ctxgraph reminds the agent
what it did: files edited, commands that still fail, other commands with
their outcome, stored outputs and files read, within 6,000 bytes. The
whole list is `ctxgraph journal <session>` or the MCP tool
`session_journal`. It is read from Claude Code's own transcript, and
`journal.enabled = false` turns it off.

## Plugins

```sh
ctxgraph plugin install path/to/plugin   # checks it loads, copies it, prints the entry to add
ctxgraph plugin list
ctxgraph plugin check                     # load time, cost of a typical call, capabilities
```

A WASM plugin reaches no file, environment variable or network unless its
configuration grants it; a process plugin runs with your permissions.
[docs/plugins.md](docs/plugins.md) explains writing one (with the Rust SDK
or in any language), the interfaces, the process protocol and the graphify
adapter. Examples are in `plugins/examples/`, the adapter in
`plugins/graphify/`.

## Stored data

Stored outputs are kept in plain text, without redaction or expiry, until
purged. Read [docs/security.md](docs/security.md) before use: it lists what
is stored where, who can read it and how to remove it.

## Status

Phases 1 to 6 of the [implementation plan](docs/plans/2026-12-12-ctxgraph-plan.md)
are done: output trimming, the code graph, MCP, the daemon, WASM plugins,
process plugins and graph enrichers. CI builds and tests on Linux, macOS
and Windows. Of phase 7, the journal after a context compaction, the parts
of a project (`graph community`, `graph overview`) and telling C from C++
in `.h` files are done; the default trimming rules were corrected from
recorded sessions, and reference resolution from real projects. Open: on
an NVMe disk, a 1 MB trim in the hook's own process and an edit through
the daemon take longer than their budgets
([benchmarks](docs/benchmarks.md)). Codex and Gemini CLI as hosts, and
Java, Perl and shell as languages, are postponed until the existing parts
hold up in daily use.

## Development

```sh
cargo test --workspace
cargo bench -p ctxgraph-cli --bench hook_process   # exits non-zero when a budget is missed
```

The tests build the guest plugins in `plugins/` for WebAssembly, so they
need the `wasm32-wasip2` target (`rustup target add wasm32-wasip2`), and
they run the process plugins with Python 3. Design decisions are recorded
in the [design document](docs/plans/2026-12-12-ctxgraph-design.md); a
change of behavior goes there first.

To keep `target/` small:

- Run one test file with `cargo test --workspace --test cli`, not
  `cargo test -p ctxgraph-cli`: `-p` selects other dependency features, so
  wasmtime and cranelift are built and kept a second time.
- Run `cargo clean` after upgrading Rust or dependencies; cargo does not
  remove the old versions' artifacts.
- Development builds carry line tables only, and none for dependencies.
  For a debugger, build with `CARGO_PROFILE_DEV_DEBUG=full`.

## Documents

- [Design](docs/plans/2026-12-12-ctxgraph-design.md)
- [Implementation plan](docs/plans/2026-12-12-ctxgraph-plan.md)
- [Configuration and commands](docs/configuration.md)
- [Plugins](docs/plugins.md)
- [Claude Code hook behavior](docs/claude-code-hooks.md)
- [Security and stored data](docs/security.md)
- [Benchmarks](docs/benchmarks.md)

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
