# ctxgraph plugin for Claude Code

Registers ctxgraph's `PostToolUse` hook. The plugin does not ship the
binary: `ctxgraph` must be on `PATH` (for example after
`cargo install --path crates/ctxgraph-cli`).

Load it for one session:

```sh
claude --plugin-dir packaging/claude-code
```

Without the plugin system, `ctxgraph setup` writes the same hook into
Claude Code settings and `ctxgraph setup --remove` takes it out again.
