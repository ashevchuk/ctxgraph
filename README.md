# ctxgraph

A tool for coding agents. It trims large tool output into a local index and
always shows a manifest of what was hidden, and it keeps a tree-sitter graph
of the project. Claude Code is the first supported host.

## Status

Early development. Working: the `ctxgraph hook claude-code post-tool-use`
hook (trims large output, stores it, replaces it with shown lines plus a
manifest), and `search`, `show`, `stats`, `purge`, `config show` and
`doctor`; `ctxgraph setup` (and `setup --remove`) for Claude Code settings,
and a Claude Code plugin in `packaging/claude-code/`. Not yet: the code
graph, plugins.

## Documents

- [Design](docs/plans/2026-12-12-ctxgraph-design.md)
- [Implementation plan](docs/plans/2026-12-12-ctxgraph-plan.md)
- [Claude Code hook behavior](docs/claude-code-hooks.md)

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
