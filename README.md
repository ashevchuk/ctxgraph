# ctxgraph

A tool for coding agents. It trims large tool output into a local index and
always shows a manifest of what was hidden, and it keeps a tree-sitter graph
of the project. Claude Code is the first supported host.

## Status

Early development. Working:

- the Claude Code hook: large output is trimmed, stored and replaced with
  the most useful lines plus a manifest of what was hidden, with error
  lines linked to the functions they point at; a whole-file read of
  indexed code is answered with the file's outline;
- the code graph: `ctxgraph index` (also started in the background when a
  session starts, and kept current after edits) and `ctxgraph graph
  node|neighbors|path|outline|overview`;
- the MCP server `ctxgraph mcp`, with the same retrieval and graph queries
  as tools;
- a per-user daemon (`ctxgraph daemon run|status|stop`) that hooks start
  on demand and hand their work to, falling back to doing it themselves;
- `search`, `show`, `stats`, `purge`, `config show`, `doctor`, and `setup`
  (and `setup --remove`) for Claude Code settings; a Claude Code plugin in
  `packaging/claude-code/`;
- plugins (`ctxgraph plugin list|install|check`) that add classifiers,
  selectors, policies, languages and graph enrichers: WASM components,
  sandboxed and granted only what their configuration allows, and
  programs in any language speaking JSON-RPC to the daemon; see
  [docs/plugins.md](docs/plugins.md);
- a graphify adapter (`plugins/graphify/`) that adds graphify's inferred
  edges, concepts and documents to the code graph.

## Usage

Build and install the binary, then add the hook to Claude Code:

```sh
cargo install --path crates/ctxgraph-cli
ctxgraph setup            # user settings; --scope project|local for others
ctxgraph doctor           # checks configuration, database and pipeline
```

`ctxgraph setup` prints the `claude mcp add` command that adds the MCP
server. Or load the plugin instead, which brings the hook and the MCP
server: `claude --plugin-dir packaging/claude-code` (with `ctxgraph` on
`PATH`). `ctxgraph setup --remove` takes the hook out and restores the
settings file.

When a tool prints more than 8 KiB, the model sees the most useful lines
(every kind of error, warning and failure, the head and tail) followed by a
manifest of what was hidden:

```
[ctxgraph] Output trimmed: showing 126 of 420 lines (6144 of 15189 bytes). Full output stored as source 1.
Hidden signals:
  error: 6 (lines 168-378), first: error: test failed, to rerun pass `--bin demo`
  failure: 11 (lines 184-394), first: test parser::tests::rejects_garbage ... FAILED
Summary: test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
Retrieve hidden lines:
  Lines: ctxgraph show 1 --lines A-B
  Search: ctxgraph search "<text>" --source 1
```

The full output stays searchable:

```sh
ctxgraph search "rejects_garbage" --source 1
ctxgraph show 1 --lines 180-200
ctxgraph purge --this-project
```

Stored outputs are kept in plain text until purged; read
[docs/security.md](docs/security.md) before use.

## Documents

- [Design](docs/plans/2026-12-12-ctxgraph-design.md)
- [Implementation plan](docs/plans/2026-12-12-ctxgraph-plan.md)
- [Claude Code hook behavior](docs/claude-code-hooks.md)
- [Configuration and commands](docs/configuration.md)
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
