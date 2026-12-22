# ctxgraph implementation plan

Source of truth for scope and decisions:
[2026-12-12-ctxgraph-design.md](2026-12-12-ctxgraph-design.md). Section
numbers below refer to that document. This plan orders the work; it does not
change the design. A change of design goes into the design document first.

Each step lists what it produces and the check that marks it done. A step is
done only when its check has been run and passed.

## Status (2026-12-22)

Phases 1 to 6 are done: their checks were run, and CI builds and tests on
Linux, macOS and Windows. The latency budgets hold with the database in
memory. On an NVMe disk two do not (`docs/benchmarks.md`): a 1 MB trim in
the hook's own process takes 70.4 ms at p95 against 50 ms (D11; 44.2 ms
through the daemon), and an edit through the daemon 21.6 ms against 20 ms
(D12).

Phase 7:

| Item | Design | State |
|---|---|---|
| Compaction journal | 5.12 | done |
| Communities | 5.13 | done |
| The language of a `.h` file | 5.14 | done |
| What is trimmed by default | 5.15 | done |
| Definitions and calls the graph misses or invents | 5.4 | done |
| C++ type references, macros and conversion operators in the graph | 5.4 | done |
| Qualified names and lexical scoping when references resolve | 5.4 | done |
| Imports of files, JavaScript modules, C++ members by class, macros hidden from the C and C++ parsers | 5.4 | done |
| Calls on variables, parameters and fields linked by their declared type | 5.4 | done |
| Type aliases and return types of factories in declared types | 5.4 | done |
| Types of call chains, method results and fields; factories chosen by visibility | 5.4 | done |
| Definitions narrowed to the files a file imports | 5.4 | done |
| C and C++ internal linkage, globals declared in included files, names in the global namespace | 5.4 | done |
| Calls of local variables and parameters not linked to functions of their name | 5.4 | done |
| Built-in types, modules imported under another name, what collections hold, locals by line | 5.4 | done |
| Names imported under another name, constructors as methods, maps and enumerations in loops | 5.4 | done |
| Where the graph stops knowing: stale places, where a path breaks, calls through function pointers, generated files | 5.16 | done |
| Callbacks stored through a parameter | 5.16 | planned |
| Latency budgets measured on a disk | 5.11 | open: on NVMe a 1 MB trim in a hook's own process (70.4 ms, budget 50 ms) and a single-file update through the daemon (21.6 ms, budget 20 ms) |
| Hosts Codex and Gemini CLI; languages Java, Perl, shell | none yet | postponed until the existing parts hold up on real projects and sessions |

The `SessionStart` hook (phase 3, step 3) is installed by `ctxgraph
setup` and the packaged plugin; tests check the installed settings and
that both register the same events.

## Phase 1: feasibility spike (throwaway)

Code lives in `spike/` and is deleted at the end of the phase; only the
findings document stays.

1. Minimal hook binary or script that logs the full `PostToolUse` payload for
   Bash, Read, Grep, Edit and one MCP tool to a file.
   Check: payload samples captured for each tool on the installed Claude Code
   version (record `claude --version`).
2. Return a replacement through `hookSpecificOutput.updatedToolOutput` (the
   field context-mode uses for Claude Code) for each tool, with a marker
   string.
   Check: in a live session the model sees the marker instead of the original
   output, verified per tool. Record which tools accept replacement.
3. Large output that Claude Code persists to a file under
   `<claude dir>/projects/<project>/<session>/tool-results/`: find how the
   payload refers to it and whether replacement still applies.
   Check: payload sample with a persisted output; replacement result recorded.
4. Measure process start-to-exit time of a trivial Rust hook binary.
   Check: p50/p95 over 200 runs recorded.
5. Write `docs/claude-code-hooks.md`: payload shapes, replacement support per
   tool, persisted-output handling, measured latency. Delete `spike/`.
   Check: document exists; if any built-in tool cannot be replaced, the
   design's section 5.9 runner is added to phase 2 (step 2.12).

## Phase 2: output half (MVP)

1. Workspace skeleton per section 5.1: all crates as empty libraries/binary,
   shared `[workspace.lints]`, `[workspace.dependencies]`, `rust-version =
   "1.100"`, `rustfmt.toml`, `deny.toml`, `LICENSE-MIT`, `LICENSE-APACHE`,
   README with status and links.
   Check: `cargo build --workspace`, `cargo clippy --workspace -- -D
   warnings`, `cargo fmt --check`, `cargo deny check` pass.
2. CI on GitHub Actions: fmt, clippy, test, deny on Linux; build and test on
   macOS and Windows.
   Check: workflow passes on a pushed branch (push only when the user asks).
3. `ctxgraph-core`: domain types, traits from section 5.2, `Decision`,
   `Action`, config model with layered sources, error types.
   Check: unit tests for config layering and value provenance.
4. `ctxgraph-store`: schema and migrations for output tables (section 5.4),
   WAL, `0600`/`0700` permissions, `OutputStore` implementation.
   Check: integration tests on a temp database: put, search (both FTS
   tables), line range, purge by source/session/project, migration from
   empty.
5. `ctxgraph-output`: chunker, built-in `SignalClassifier`s (section 5.2
   list), default `Selector`, `ManifestRenderer` (section 6).
   Check: snapshot tests on recorded logs in `fixtures/logs/` (one per
   toolchain); property test: every signal is shown or counted (anti-goal
   A1); manifest overflow keeps counts and drops texts.
6. `ctxgraph-host-claude`: decode/encode per `docs/claude-code-hooks.md`,
   persisted-output reading restricted to the session's tool-results dir.
   Check: round-trip tests on the payload samples from phase 1.
7. `ctxgraph-engine`: registries, policy evaluation, fail-open wrapper with
   deadline and error log (anti-goal A2), self-trim exemption (A7).
   Check: tests for each policy action; injected store failure and timeout
   both yield `Allow` and one log line.
8. `ctxgraph-cli`: `hook claude-code`, `search`, `show`, `stats`, `purge`,
   `config show`, `doctor`.
   Check: `assert_cmd` end-to-end tests feeding recorded payloads; ctxgraph's
   own commands are never trimmed.
9. Benchmarks: hook pass-through, 1 MB trim, FTS search (section 8 budgets),
   plus a process-spawn harness.
   Check: all budgets met; results recorded in `docs/benchmarks.md`.
10. Packaging and setup: `packaging/claude-code/` plugin, `ctxgraph setup`
    and `setup --remove` with settings backup.
    Check: setup then remove on a temp home leaves settings byte-identical
    to the original; a live Claude Code session shows a trimmed output with
    manifest.
11. User docs: README usage, `docs/configuration.md`, `docs/security.md`
    (section 5.10 content).
    Check: every CLI command and config key is documented; security doc
    covers each point in section 5.10.
12. Only if phase 1 requires it: permission-checked runner (section 5.9) and
    its `DenyRedirect` policy.
    Check: tests for allow/deny/ask matching against sample settings,
    compound commands, unparseable commands, unparseable settings file.

## Phase 3: graph half

1. Graph schema and `GraphStore` in `ctxgraph-store` (section 5.4).
   Check: integration tests for upsert/delete per file and queries.
2. `Extractor` implementations for C, C++, Python, TypeScript, JavaScript,
   Rust in `ctxgraph-graph`, each behind a cargo feature.
   Check: snapshot tests on `fixtures/projects/<lang>/`.
3. Indexer: gitignore-aware walk, blake3 hashing, extractor versioning,
   lock file and pending queue, detached background run from `SessionStart`
   (section 5.3).
   Check: re-index of an unchanged tree touches no file; concurrent edit
   during indexing is applied; queries during indexing report progress.
4. Incremental update on Edit/Write/MultiEdit hooks.
   Check: edit-then-query test; budget "single-file update" met.
5. Graph queries with `petgraph`: node, neighbors, path, outline, overview.
   Check: tests on fixture projects.
6. Read outline action and `MentionResolver` linking output to nodes.
   Check: whole-file Read over threshold returns outline + manifest;
   compiler error lines resolve to the right function nodes.
7. `ctxgraph-mcp` with the tools from section 5.7, CLI `graph` and `index`
   subcommands.
   Check: MCP handshake and each tool tested; live session uses them.
8. Benchmarks: full index of a 100k-line repo, single-file update.
   Check: budgets met; `docs/benchmarks.md` updated.

## Phase 4: daemon (D12)

Moved ahead of the plugin phases by decision D12.
1. Daemon: per-user process on a local socket (Unix socket; named pipe on
   Windows), started on demand, exits when idle; version handshake so a hook
   never talks to a daemon of another build.
2. Hook delegation with fallback: the hook sends the payload and answers
   with the daemon's reply, or does the work itself when the daemon is
   absent, busy past the deadline or of another version.
3. Warm state in the daemon: compiled tags queries and classifiers, open
   databases per project, retained parse trees for incremental re-parsing
   of edited files; background indexing moves into it.
4. Benchmarks: single-file update through the daemon, edit hook end to end,
   pass-through with and without the daemon.
Check for the phase: hook works with and without the daemon (tests for
absent, killed and mismatched daemons); single-file update budget (section
8) met through the daemon; `docs/benchmarks.md` updated.

## Phase 5: WASM plugins

1. WIT package `ctxgraph:plugin@0.1.0` in `wit/` (section 5.5).
2. `ctxgraph-plugin-wasm`: component host, capability grants, fuel/epoch
   limits, compiled-module cache.
3. `ctxgraph-plugin-sdk` and two examples in `plugins/examples/`
   (a classifier and an extractor).
4. `plugin list|install|check` CLI, per-plugin cost measurement.
Check for the phase: examples load and run through the engine; a plugin
without grants cannot read files or the network (test); hook budget rule
from section 8 evaluated and recorded.

## Phase 6: process plugins and graph enrichers (D19-D22)

1. Enricher kind (design 5.5.2): core types and trait, migration 5
   (`files.kind`, `nodes.path`, `edges.score`), store of contributions, endpoint
   resolution, `graph.enrichers`, runs after index; WASM enricher world.
   Check: store and resolution tests; a WASM test enricher's edges appear
   in `graph neighbors` with origin and score and are replaced on re-run.
2. `ctxgraph-plugin-proc` (design 5.5.3): JSON-RPC over stdio, the five
   interfaces, lifecycle with timeouts and restart delay, standard error to
   the log; registered like WASM plugins; in the daemon and CLI only.
   Check: tests with a scripted plugin for each interface, a crashing and a
   hanging plugin (restarted, never blocks a hook beyond its timeout).
3. graphify adapter (design 5.5.4) in `plugins/graphify/`.
   Check: on a recorded graph.json, INFERRED edges appear with provenance
   and score; concepts appear as nodes; unchanged input is not re-read.
4. Docs (configuration, security, plugins), CLI `plugin` commands for
   process plugins, benchmarks of a process plugin call through the daemon.
Check for the phase: a crashed plugin is restarted and never blocks a hook;
INFERRED edges appear with provenance.

## Phase 7: later

The items and their state are in the status table above. Each gets its own
design update before work starts.

### Compaction journal (design 5.12)

1. Core types and traits; the Claude Code host reads a session's transcript
   and encodes added context. Check: tests on a fixture transcript with
   failures, unfinished calls, unknown entries and a changed format.
2. The default journal, `[journal]` configuration, the engine's answer to
   `SessionStart`. Check: a property test that the text fits the budget and
   shown plus omitted equals the total; hook tests for `sources` and
   `enabled`.
3. `ctxgraph journal`, MCP `session_journal`, documentation. Check: CLI and
   MCP tests; every configuration key and command documented.
4. Check: a 20 MB transcript within 300 ms in a release build; a live
   compaction in Claude Code delivers the journal.

### Communities (design 5.13)

1. `GraphStore::file_links`, the trait `CommunityDetector` and Louvain.
   Check: weights on a small graph; a fixture with two clusters joined by a
   shared helper; a property test that every file is in exactly one group
   whatever the order of the links.
2. Parts in `graph overview`, `graph community`, MCP `graph_community`,
   configuration, documentation. Check: CLI and MCP tests; every key and
   command documented.
3. Check: the design's table reproduced within 10%; 1500 files answered
   within 500 ms in a release build.

### The language of a `.h` file (design 5.14)

1. `Extractor::recognizes`, the C++ signs, the choice in the indexer and
   after an edit. Check: tests per sign and look-alike; a header switches
   language when an edit adds a class; headers of C and C++ projects
   compared with the number of parse errors in both grammars.

### What is trimmed by default (design 5.15)

1. The rule conditions `persisted` and `except_command`, the default rules, filling the budget.
   Check: tests of the default rules on commands that print chosen text and
   ones that only look like it, and on an output Claude Code cut; the
   recorded sessions replayed before and after.
2. Check: a pass-through hook stays within its budget (`hook_process`).

### Definitions and calls the graph misses or invents (design 5.4)

1. C++ destructors, operators, members defined through several qualifiers or
   of templates, aliases, qualified and template calls, `new`; TypeScript
   enums, aliases, function fields and types inside other types; Rust impls
   for qualified and borrowed types. Check: a test per shape; snapshots
   reviewed line by line.
2. `Receiver` on references, `graph.library_methods`, the reason of an
   ambiguous reference. Check: resolution tests; links of four projects
   compared before and after, samples read.

### Where the graph stops knowing (design 5.16)

1. Stale places: hash the files an answer names, re-extract changed or
   missing ones and answer again, or queue and mark them while an indexer
   runs; the same for the outline of a whole-file Read. Check: tests that
   change a file behind the index's back and get a fresh answer naming it,
   that a held lock gives the mark and a queued path, and that an
   unchanged file gives neither.
2. Where a path breaks: the unlinked calls of the reached nodes listed by
   `graph path` and MCP `graph_path` (done in 770344b). Then functions
   named as values (`uses` references in the six queries), then calls the
   graph cannot name (`dynamic_calls`: variables, computed members,
   `getattr`, with a literal key). Check: a test per form and per reason;
   a path that exists answers as before; refs, edges, index time and
   communities of the four projects compared before and after; the
   pulseview and genset-ctl callback paths found through `uses`.
3. Function pointers: registrations (positional, designated, assignment),
   calls through `S.field`, field-to-field propagation. Check: a test per
   shape and for the unique-field fallback and the candidate limit; links
   of wiki, pulseview and genset-ctl compared before and after, samples
   read.
4. Generated files: `graph.generated_files`, the first-lines check, the
   order in name lookups and ambiguity lists. Check: tests of both signs
   and of a look-alike (a comment mentioning generated values); a
   generated definition is still listed and still resolves.
5. Callbacks stored through a parameter: `RegisteredValue::Parameter`,
   `FileGraph::call_arguments`, resolution through callers with wrapper
   steps, `graph.max_path_fanout` in `graph path`. Check: a test per shape
   (direct, `&f`, qualified, through a wrapper, beyond two steps), callers,
   the ambiguity count in neighbors, a path through a fan-out marked and
   one above `max_path_fanout` not taken; genset-ctl's
   `lv_timer_handler` to `lvgl_port_flush_callback` found; links, index
   time and communities of the four projects compared before and after.
