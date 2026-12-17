# ctxgraph plugin for Claude Code

Registers ctxgraph's `PostToolUse` and `SessionStart` hooks and its MCP
server (`ctxgraph mcp`, declared in `.mcp.json`), whose tools retrieve
stored output and query the code graph. The plugin does not ship the
binary: `ctxgraph` must be on `PATH` (for example after `cargo install
--path crates/ctxgraph-cli`).

Load it for one session:

```sh
claude --plugin-dir packaging/claude-code
```

Without the plugin system, `ctxgraph setup` writes the same hooks into
Claude Code settings and prints the `claude mcp add` command for the MCP
server; `ctxgraph setup --remove` takes them out again.
