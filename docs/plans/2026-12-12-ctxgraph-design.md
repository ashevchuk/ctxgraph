# ctxgraph design

Status: approved 2026-12-12.

## 1. Intent

Coding agents degrade in two ways during long sessions:

1. **Context flooding.** Build logs, test runs, large files and command output
   fill the context window with bytes the agent mostly does not need.
2. **Lost structure.** The agent does not hold a model of the project (modules,
   types, call relations) and re-discovers it by reading files, which in turn
   floods the context.

ctxgraph is a local tool, written in Rust, that addresses both with one store:

- Large tool output is stored in a local index and replaced in the agent's
  context by a small selection plus a **mandatory manifest** of what was
  hidden. The agent must never lose information silently: it always learns
  that output was trimmed, how much, which important signals (errors,
  warnings, failures) it contained, and how to retrieve the rest.
- The project is parsed into a structural graph (files, modules, types,
  functions and their relations) that the agent can query instead of reading
  whole files.
- The two halves are linked: file/line and symbol mentions in stored output
  resolve to graph nodes.

Prior art: `mksglu/context-mode` (output indexing, hook-based replacement,
FTS5 search) and graphify (knowledge graph with query/path/explain,
EXTRACTED/INFERRED edge provenance). ctxgraph differs from context-mode by
never trimming without a manifest and by not providing a command-execution
tool that bypasses the host's permission rules.

### Project-specific principle: flexibility first

For this project, maximum flexibility and room to grow take priority over
minimalism. Every major behavior sits behind a trait with built-in
implementations, is selectable by configuration, and can be extended by
runtime plugins without rebuilding the binary. Best practices are a
requirement: layered crates, unit/integration/snapshot/property tests,
benchmarks, CI, lints.

## 2. Goals, non-goals, anti-goals

### Goals

- G1. Trim large tool output (Bash, Read, Grep, MCP tool results) in the
  host's post-tool hook, store the full output, return selection + manifest.
- G2. Full-text search and line-range retrieval over stored output.
- G3. Structural graph for C, C++, Python, TypeScript, JavaScript and Rust,
  built deterministically with tree-sitter, updated incrementally when the
  agent edits files.
- G4. Graph queries: node lookup, neighbors, shortest path, file outline,
  project overview.
- G5. Link stored output to graph nodes (`path:line` and symbol mentions).
- G6. Configurable output policies, including a context-mode-like
  deny-and-redirect mode.
- G7. Runtime plugins: in-process WASM components (first) and out-of-process
  plugins over JSON-RPC (second), behind one plugin abstraction.
- G8. Host abstraction; Claude Code is the first implemented host.
- G9. Access through both MCP tools and a CLI.
- G10. Tests, benchmarks with stated performance budgets, CI.

### Non-goals for the first release (planned later, see phases)

- LLM-based extraction or INFERRED edges in the core. They arrive as a process
  plugin (a graphify adapter is the intended first one).
- Hosts other than Claude Code (Codex, Gemini CLI and others come later as
  `Host` implementations).
- Languages beyond the six above (Java, Perl, shell come in a later wave).
- Community detection and compaction/resume journal (later phase).
- Visual graph output (HTML/SVG).
- Fetching URLs.

### Anti-goals: failures even if everything technically works

- A1. **Silent loss.** Any trimmed output delivered without a manifest, or a
  manifest that omits error-class signals present in the hidden part.
- A2. **Blocking the agent.** A hook error, timeout or corrupt database must
  result in the host's "allow unchanged" answer, never a stuck or failed tool
  call. Errors go to a log file.
- A3. **Noticeable latency.** The hook runs on every tool call; it must stay
  within the budgets in section 8.
- A4. **Permission bypass.** No tool that executes arbitrary code on the
  agent's behalf. By default the agent runs commands with the host's own
  tools under the host's permission rules and ctxgraph only processes
  results. The only exception is the permission-checked runner (section
  5.9), which exists solely as the fallback for tools whose output the host
  cannot replace, and which never runs a command the host's rules would not
  allow without asking.
- A5. **Unrequested network access or telemetry.** No network calls at all in
  the core.
- A6. **Unsandboxed third-party WASM.** A WASM plugin gets no filesystem,
  network, clock or environment access unless the configuration grants it.
- A7. **Self-trimming.** ctxgraph's own retrieval output (CLI or MCP) is never
  trimmed again by its own hook.

## 3. Decisions made by the user

- D1. One tool covering both context flooding and lost structure.
- D2. Language: Rust.
- D3. Flexibility over simplicity for this project (section 1).
- D4. Architecture: Cargo workspace with a trait-based core (A), plus runtime
  plugins of both kinds: WASM components (W) and external processes (P).
  WASM is implemented first; process plugins and the daemon follow.
- D5. First-wave languages: C/C++, Python, TypeScript/JavaScript, Rust.
- D6. Repository: github.com/ashevchuk/ctxgraph.
- D7. If the host cannot replace a built-in tool's output, the fallback is a
  permission-checked runner (section 5.9).
- D8. All tool output is stored, without exclusions, redaction or automatic
  expiry. The resulting risks are documented for users (section 5.10).
- D9. License: dual MIT OR Apache-2.0. Hosted on GitHub. Publishing to
  crates.io is not planned for now.
- D10. The dependencies in section 9 are approved. Any crate not listed there
  needs approval before it is added.
- D11. Trimming a 1 MB log has two budgets: 30 ms in process and 50 ms for a
  cold hook process from start to exit (section 8). The daemon (phase 4) is
  expected to bring the cold figure under 30 ms; it is not moved earlier for
  this. (Measured in phase 4: through the daemon a 1 MB trim is about 3 ms
  faster, not under 30 ms; both modes meet the 50 ms budget with the
  database in memory, and on an NVMe disk only the daemon does.)
- D12. The daemon comes right after the graph half (phase 4), ahead of the
  WASM plugins: an edit hook in a fresh process pays the tags query compile
  (9 to 85 ms per language) and a full parse, so the single-file update
  budget of section 8 is met through a daemon that keeps compiled queries
  and parse trees. Process plugins still follow the WASM plugins.
- D13. A reference resolves by proximity with a limit: to the definitions
  of its name in the referring file, else in the file's directory, else in
  the project (within its language family), taking the first of these
  scopes that has any; when that scope holds more than
  `graph.max_reference_candidates` (3) definitions, the reference makes no
  edge and queries report it as ambiguous with its candidate count. Name
  matching across a whole project made most inferred edges false on real
  code (every call of `new` linked to every `new`).
- D14. The pass-through budget covers the hook's own work, not process
  start-up: the pass-through p50 minus the p50 of `ctxgraph --version` in
  the same run is at most 1.5 ms (1 ms until phase 5, see below), in its
  own process and through the daemon
  (section 8). Process start-up is outside the project's control (its p95
  alone was 4.3 ms on the reference machine), so a 5 ms p95 from start to
  exit failed on start-up noise while the hook's own work was about 0.6 ms.
  Raised to 1.5 ms in phase 5: linking wasmtime doubled the binary (19.9
  to 37.7 MB, 15,500 to 27,500 relocations) and added about 0.4 ms to a
  pass-through answered in its own process, measured against the phase 4
  binary run interleaved. Its own instructions grew by about 51,000 (5%);
  the rest is spent outside them, in the kernel and in memory access to
  the larger image. Through the daemon a pass-through stays near 0.4 ms.
- D15. WASM plugins reach files, environment and network only through
  WASI, provided by `wasmtime-wasi` (added to section 9). A plugin's grants
  become its WASI context: preopened directories (read-only unless granted
  writing), named environment variables, network access; without grants
  the context is empty. Guests are ordinary `wasm32-wasip2` components.
- D16. WASM plugins run wherever the engine runs: in a hook answering in
  its own process (compiled module loaded from the on-disk cache) and in
  the daemon (kept loaded). Their cost in a cold hook is measured and
  recorded; the section 8 fallback (plugin calls only through the daemon)
  applies if it exceeds the rule there.
- D17. The example extractor plugin adds a language the built-ins lack:
  Markdown, headings as nodes and links between them as references, parsed
  line by line inside the guest without tree-sitter.
- D18. The section 8 rule for plugins (within twice the built-in budgets)
  applies to hooks answered through the daemon, where plugins stay loaded.
  A hook answering in its own process (daemon disabled, or while it
  starts) pays for loading each plugin it uses, measured and recorded in
  `docs/benchmarks.md` but not budgeted. Measured in phase 5: loading a
  plugin in a fresh hook costs about 7 ms.
- D19. Phase 6 adds a fifth extension kind, the graph enricher: given an
  indexed project, it contributes nodes and edges with provenance, replaced
  as a whole on each run. Process plugins implement it and the four
  existing kinds (classifier, selector, policy, extractor); WASM plugins
  gain the enricher world too.
- D20. The graphify adapter reads the project's existing
  `graphify-out/graph.json` and contributes again when that file changes;
  it never runs graphify, whose extraction of documents calls an LLM.
- D21. graphify nodes that match no ctxgraph definition (concepts,
  documents, rationale) become nodes of the adapter, with their own kinds
  and the adapter as origin, so their edges are kept.
- D22. The graphify adapter is a Python script using only the standard
  library: graphify is a Python tool, so its users have Python.

## 4. Approaches considered

| Option | Summary | Trade-off | Outcome |
|---|---|---|---|
| A | Workspace, trait core, compile-time extensions only | Clean, testable; extending requires rebuild | Base layer, chosen |
| B | Single crate with modules and feature flags | Fastest start; boundaries erode over time | Rejected: weak for long-term growth |
| C/W | Runtime WASM components (wasmtime, WIT) | In-process, sandboxed, any guest language; heavy dependency, compile cache needed | Chosen, implemented first |
| C/P | External process plugins, JSON-RPC over stdio | Any executable, can wrap graphify; needs a resident daemon, no isolation | Chosen, implemented second |

## 5. Architecture

### 5.1 Workspace layout

```
ctxgraph/
  Cargo.toml                 workspace, shared lints and dependency versions
  wit/                       WIT interfaces for WASM plugins (versioned package)
  crates/
    ctxgraph-core/           domain types, traits, config model, errors; no I/O
    ctxgraph-store/          SQLite implementation of storage traits
    ctxgraph-output/         chunking, signal classification, selection, manifest
    ctxgraph-graph/          tree-sitter extractors, indexer, graph algorithms
    ctxgraph-plugin-wasm/    wasmtime component host
    ctxgraph-plugin-proc/    process plugin host (phase 6)
    ctxgraph-plugin-sdk/     guest-side Rust SDK for writing WASM plugins
    ctxgraph-host-claude/    Claude Code hook protocol adapter
    ctxgraph-engine/         composition root: registries, config loading, wiring
    ctxgraph-mcp/            MCP server exposing engine operations
    ctxgraph-daemon/         daemon protocol, hook-side client, server (phase 4)
    ctxgraph-cli/            the `ctxgraph` binary
  plugins/examples/          example WASM plugins built with the SDK
  fixtures/                  sample projects and logs for tests and benchmarks
  packaging/claude-code/     Claude Code plugin (hooks + MCP registration)
  docs/
```

Dependency direction: `core` depends on nothing internal. Every other crate
depends on `core`. Only `engine` knows all implementations. `cli` and `mcp`
depend on `engine`, and so does `daemon`. Implementation crates never depend on each other except
through `core` traits.

### 5.2 Core traits (`ctxgraph-core`)

Names are indicative; the builder may refine signatures.

- `Host`: decodes a host hook payload into a canonical `HookEvent`
  (session, tool name, tool input, tool output or persisted-output path, cwd,
  project root) and encodes a `Decision` (`Allow`, `Replace{text}`,
  `Deny{reason}`) back into the host's wire format.
- `OutputStore`: put source, chunk, search (FTS), get line range, stats,
  purge.
- `GraphStore`: replace or delete everything extracted from one file (with
  the file's content hash, language and extractor version), queries by id,
  name, file and neighbors. Path and other algorithms live in
  `ctxgraph-graph` on `petgraph`.
- `Chunker`: splits text into line-aligned chunks with stable line numbers.
- `SignalClassifier`: maps a line (with tool context) to zero or more
  `Signal{kind, severity}` (error, warning, failure, panic, test-summary, ...).
  Several classifiers run together; built-ins cover cargo/rustc,
  gcc/clang, CMake/make, pytest, Python tracebacks, tsc, eslint, jest/vitest,
  node stack traces, and a generic fallback.
- `Selector`: chooses which lines/chunks to show within a byte budget.
  Default strategy: head + tail + all signal lines (up to the budget, then
  first and last per kind) + lines that match the query derived from the
  tool call (for Bash, the `description` field when present).
- `ManifestRenderer`: renders the manifest block (section 6).
- `Policy`: given a `HookEvent`, returns an `Action` (`Pass`, `Trim{budget}`,
  `DenyRedirect{message}`, `Outline`). Rules are matched from configuration.
- `Extractor`: language-specific; turns one file's source into nodes and
  edges with byte/line spans.
- `MentionResolver`: finds `path:line[:col]` and symbol mentions in output
  lines and resolves them to graph node ids.
- `PluginHost`: loads plugins of one kind (WASM or process) and exposes them
  as implementations of the traits above (`SignalClassifier`, `Extractor`,
  `Selector`, `Policy`).

Each trait has a registry in `engine`; configuration selects and orders
implementations by name. Built-in and plugin implementations are
interchangeable.

### 5.3 Runtime flow (Claude Code, phases 1-3)

- `PostToolUse` hook → `ctxgraph hook claude-code` reads the payload on stdin.
  - Output below the trim threshold, text the agent asked for (section
    5.15), or tool is ctxgraph's own: `Allow`.
  - Otherwise: store full output as a new source, classify, select, render
    manifest, return `Replace` through the host's output-replacement field.
  - Read of a whole file over the threshold: `Outline` action — return the
    file's symbol outline from the graph with line ranges, the manifest, and
    the instruction to read ranges. A declaration whose definition of the
    same name and kind lies in the same file (a C `static` prototype) is
    left out of an outline, here and in `graph outline`: the definition's
    range is the one to read.
  - Edit/Write/MultiEdit: re-extract the touched file into the graph, then
    `Allow`.
- `PreToolUse` hook: used only by `DenyRedirect` policies (off by default).
- `SessionStart` hook: open/create the project database; if the graph is
  missing or stale, spawn a detached `ctxgraph index` background process and
  return immediately (the daemon takes this over in phase 4). Optionally
  inject a short project overview (configurable, off by default).
  *My call:* a per-project lock file guarantees one indexer at a time; edit
  hooks that find the lock held write the touched path to a pending queue
  that the indexer drains before exiting. Graph queries during indexing
  return what is indexed so far and state explicitly that indexing is in
  progress with its progress count, so partial results are never presented
  as complete.
  The lock file is created atomically and holds the indexer's progress,
  rewritten as it goes; a lock not rewritten for `graph.stale_lock_secs` is
  taken to belong to a crashed indexer and is taken over. To lose no queued
  path, the indexer looks at the queue again after releasing the lock, and
  an edit hook that queued a path looks at the lock again after queueing.
  A file is re-extracted only when its content hash or its extractor's
  version changed.
- MCP server (`ctxgraph mcp`) and CLI expose retrieval and graph queries.

Every hook path is wrapped so that any error yields `Allow` and one line in
the error log (anti-goal A2). The hook enforces its own deadline.

### 5.4 Storage

- SQLite via `rusqlite` with bundled SQLite and FTS5. One database per
  project. WAL mode. Schema migrations versioned in code.
- Output: `sources`, `chunks`, two FTS5 tables (porter-stemmed words, trigram
  for paths/identifiers), `signals` (line, kind, severity), `mentions`
  (chunk line → node id).
- Full-text indexing is deferred: the hook stores chunks only, because
  indexing a large output into both FTS5 tables costs hundreds of
  milliseconds; a search first indexes the chunks stored since the last
  one. `index_on_write` in `[components.store.sqlite]` indexes on store
  instead. Word searches rank by bm25; substring searches return the most
  recent matches first.
- Signals are stored one row per output, kind and severity with the list of
  their line numbers: a large output has thousands of signal lines but only
  a few kinds, and a row per line made storing it several times slower.
- Graph: `files` (path, content hash, language, extractor version), `nodes`
  (id, kind, name, qualified name, file, span), `edges` (src, dst, kind,
  provenance EXTRACTED/INFERRED, origin plugin), `refs` (src node, target
  name, kind, line), `bindings` (scope, name, declared types), `type_of`
  (aliases and return types). A node's id is `<path>#<qualified name>`; a later
  definition with the same qualified name in the file adds `@<line>`, and
  further ones starting on that line `.2`, `.3` and so on (minified code,
  macros). The file node is `<path>#`; an anonymous definition (an empty
  name, such as C++ `enum : uint8_t { ... }`) is not a node, since its id
  would be the file's and nothing can refer to it. An extractor sees one file, so a call or import of
  something defined elsewhere is stored as a reference by name and
  resolved against `nodes` when queried, as an INFERRED edge. Updating a
  file then touches only that file's rows. A reference resolves only to nodes
  of its own language family (`graph.language_families`; by default C with
  C++ and JavaScript with TypeScript and TSX, every other language on its
  own), so a Rust call does not land on a Python function of the same name.
- Within the family, resolution follows D13: the scopes in
  `graph.reference_scopes` (default `file`, `directory`, `project`) are
  tried in order and the first holding any definition of the name decides;
  more than `graph.max_reference_candidates` there leaves the reference
  ambiguous, without edges, and `neighbors` lists it with its candidate
  count. File nodes are never targets, and a reference only considers
  definitions its kind can name: a call names a function, method or type
  (a class is called to construct it), inheritance names a type, other
  kinds name anything (`EdgeKind::can_target`). "Most referenced" counts
  resolved references only.
- Before the scopes, a name alone or qualified (not a call on a value)
  keeps the definitions in the files the referring file imports, directly
  or through the files those import (`#include`, `import`), and in the
  referring file itself, when some definitions lie there and some do not.
  A definition outside those files stays when a kept one has the same
  qualified name and either the same file stem (`one.cpp` defining what
  the included `one.h` declares) or no other file of the definition's own
  stem declares it (`model.cpp` defining a class of the included
  `window.h`), so a declaration does not cost the link to its definition,
  while `two.cpp` beside a `two.h` that is not included goes with it. Without any definition in the imported files nothing
  changes, since an include path the graph cannot resolve hides them.
- Calls qualified with the standard library's namespace (`std::move` in
  C++; `std::`, `core::` and `alloc::` paths in Rust) are not references:
  they can only name the library. Files whose lines are longer than
  `graph.max_mean_line_bytes` on average, minified libraries above all, are
  not indexed: their one-letter and common names attract calls from the
  whole project.
- Resolution has names, not types, so a call made on a value
  (`items.append(x)`) does not show whose method it is. Each call therefore
  records what it is made on (`Receiver`): nothing, a qualifier or the
  enclosing object; a value; or, in Python, JavaScript and TypeScript, a
  value or a module. A call on a value never names a free function in C,
  C++ and Rust, where only methods are called that way. If its name is in
  `graph.library_methods`, by default `"builtin"`: the methods of standard
  collections, strings, iterators, files, output streams (`print`) and the
  DOM, it is left ambiguous and `neighbors` says
  why. Over four projects (Rust, C++, Python, JavaScript) this removes 1,697
  of 29,115 resolved calls. Read one by one, about 50 of 60 removed links
  were wrong and about 53 of 60 remaining links of such calls are right.
  The cost: a project's own `get` or `bind` called on a value is listed,
  not linked.
- A qualified name (`fs::path`, `Parser::new` in C++ and Rust) is stored
  with the qualifier next to it and links only to definitions, in this
  order: inside a namespace, module or type of that name; inside a type that
  one inherits from; in a file or directory of that name (Rust modules and
  crates); beside the project's own definition of the qualifier, where a
  macro kept the parser from seeing what the namespace or class encloses.
  Without a match it names a library and stays unlinked. `crate`, `self` and `super` say nothing
  about the target; `Self` is the enclosing type.
- A definition local to a function is visible only inside that function,
  except to calls made on a value, which may have got it from there. C and
  C++ have no local functions: one is a class the parser misread, and stays
  visible. A C or C++ definition with internal linkage, declared `static`
  outside a class or inside an anonymous namespace, is visible only in its
  own file and in the files that include it, directly or not
  (`FileGraph::file_local`, captured as `@local.file`). Only a class body
  around `static` makes it something else, a member: whatever else the
  parser puts around it does not count, as a preprocessor conditional
  inside a function body often leaves the rest of the file parsed as
  nested in that body. A function or
  method declared without a body (a C or C++ prototype, a member declared
  in its class and defined outside it, a TypeScript signature) is a
  declaration (`FileGraph::declarations`). A reference that resolves to a
  declaration links to the definitions of the same qualified name and kind
  instead, wherever they lie in the language family, so a call is one edge
  to the body, not one to the header and one to the source file. Only
  definitions the narrowing by included files kept count. A declaration
  stays the target where it has no such definition (a pure virtual
  method, a function defined in a library) or more than
  `graph.max_reference_candidates` (a hook such as `setUp` that every test
  file defines). Graph commands given a name
  likewise take a definition over its declarations. A variable or
  parameter (`@shadow.name`) shadows its name for the rest of its scope, the
  closest enclosing node of a kind in `LanguageSpec::variable_scopes` (a
  block in C, C++, JavaScript, TypeScript and Rust, a function in Python):
  a call by that name alone after the declaration means the variable
  (`auto run = [&](...) {...}; run(...)`), so the extractor drops it,
  unless a definition of that name lies in the same scope (`const helper =
  () => ...`), which the resolver then finds. Among
  several definitions in the deciding scope, a name alone means the one in
  the innermost block that encloses the reference, and a call on the
  enclosing object (`self.parse()`) means that object's own method. A name
  alone is never a method outside C++ (`Receiver::Name`); in C++ it can be a
  member (`Receiver::NameOrMember`), but only of an enclosing class or of one
  it inherits from. A C++ name qualified only by `::` (`::write()`) is in the
  global namespace, which holds no members, so it is read as a name alone
  (`Receiver::Name`). A name inside Qt's `SIGNAL(...)` or `SLOT(...)` is a
  member of the object given next to it.
- An import that names a file (`#include`, JavaScript, TypeScript, Python)
  links to that file's node (`Receiver::File`), never to a definition that
  shares its name. A path starting with `./` or `../` is taken from the
  importing file; another matches the end of a project path. A bare
  JavaScript package name is a path in `node_modules`.
- What a member is called on is stored when it has a name (`WikiMath.render()`,
  `tok.read()`). If the project has a module, type or file of that name with
  such a member, the call means that one. JavaScript objects and immediately
  called functions assigned to a name or to a property of `window` are
  modules, reached only through their name or from inside them (a Rust
  module's members, which `use` names directly, are not), and `var f = Module.f` makes a bare `f()` a call of `Module.f`.
- A call on a variable, parameter or field links by the type it was
  declared with. The extractor stores each such name with the type names
  written in its declaration (`bindings`: where it is visible, its name, the
  types), and the call with the name of its object. Of a generic type only
  the outer name counts (`std::vector<Item>` has its own `begin`), except
  through smart pointers and optionals (`std::unique_ptr<Store>`,
  `Arc<Store>`, `Optional[Store]`), whose value is used as the one they
  hold. A type parameter names no type. A field of the
  enclosing object (`self.store.load()`, `this->store_`) looks only at
  fields. The object's name is looked up in the function, then in the
  fields of the enclosing types and the types they inherit from, then at
  the top level of the file, then at the top level of the files it
  imports, directly or not (`extern Store store;` in an included header).
  If a member of one of the types is a
  candidate, the call means that member and no other rule applies. If none
  of the types is the project's, the call is a library type's and makes no
  edge. Otherwise (the member comes from a base the project does not have,
  or the type is an alias) the rules for a value decide.
- Where no type is written, a constructor in the initializer stands for it
  (`Store x(path)`, `auto x = Store(...)`, `let x = Store::new()`,
  `x = Store()`, `new Store()`). Such a type is inferred: since a function
  is called the same way, a name that is no type of the project falls back
  to the rules for a value instead of meaning a library type.
- A type alias (`using Ptr = std::shared_ptr<Store>`, `typedef`, Rust and
  TypeScript `type`) and a function's declared return type are stored with
  the types they name (`type_of`). A value declared with an alias has the
  alias's types, followed through up to four aliases. A value initialized
  by a call of a project function (`auto store = makeStore()`,
  `let store = open()?`) has the function's return type, a declared one;
  Rust's `Result` and `Option` around a return type count as what they
  hold, since `?` or `unwrap` takes it out.
- A function named where a type is inferred means the definitions a call
  of that name from the declaration resolves to, so a function of the same
  name in an unrelated file lends it no return type; when the call does not
  resolve to one meaning, every function of that name with matching
  qualifiers counts.
- The object of a call is kept as a path of steps: names, fields, and calls
  with their arguments left out (`a.b().c()` is made on `a.b()`,
  `make().run()` on `make()`); an initializer that calls a method keeps the
  same path (`auto x = repo.find()`). Its type is worked out step by step:
  a name has the types of its binding, a field the declared types of that
  field of the type before it or of a type that one inherits from, a call
  of a method the return type of that method found the same way, and a call
  of a function the return type of the function the call resolves to; a
  return type `Self` means the type the method belongs to. A library
  method that gives the value it is called on or what that holds
  (`clone`, `unwrap`, `lock`, `as_ref` and the like), where the type
  declares no method of that name, keeps the type. A step whose
  type is unknown leaves the call to the rules for a value. Bindings
  initialized from one another are followed four deep, so a cycle ends.
- A collection keeps what it holds: a type `Vec<Item>`, `std::vector<Item>`,
  `list[Item]` or `Item[]` is stored as the collection (`Vec`, `Array` for
  `Item[]`) and as `[]Item`, which no project type is, so a call on the
  collection stays a library type's. The variable of a loop over a path
  (`for item in &self.items`, `for item in items.iter()`, `for item in
  self.items:`, `for (const item of items)`, `for (auto& item : items)`)
  is bound to that path with an element step `[]`, which takes `[]` off
  the types before it. A map (`HashMap<K, V>`, `std::map`, `dict[K, V]`,
  `Map<K, V>`, `Record<K, V>`) is stored with `[k]K` and `[v]V`, and the
  variables of a pair (`for (k, v) in map`, `for k, v in d.items()`,
  `for (const [k, v] of map)`, `for (auto& [k, v] : map)`) are bound with
  the steps `[k]` and `[v]`. The loop's calls stay in the path
  (`map.values().[]`); a library method that iterates (`iter`, `items`,
  `entries`, `keys`, `values`, `enumerate`) keeps, picks or pairs the
  parts of a collection, but only where the project's own types declare
  no method of that name, so a project's `values()` keeps its return type.
  `enumerate(items)` is read as `items.enumerate()`, whose pairs hold the
  index and `[v]` the element.
- A built-in type (`str`, `usize`, `string`, `number`) is a type name like
  any other, so a value of one is a library type's; `void` is none, as
  nothing has it.
- A module imported under another name (`import security_e2e as e2e`,
  `from pkg import helpers as h`) is called through its own name:
  `e2e.check()` is stored as made on `security_e2e`, and a name imported
  under another one (`from pkg.tools import check as verify`) is called as
  that name in its module: `verify()` is `pkg.tools.check()`.
- Bindings and calls on a value keep their line. Of the locals of one
  function with the name of the object, the last declared at or before the
  call's line counts, so a lambda's parameter and a later loop variable of
  the same name keep their own types; a call on a value is stored once per
  line, not once per function.
- A JavaScript or TypeScript constructor is a method of its class
  (`Page.constructor`), though the grammar's tags query leaves it out, so
  its calls and parameters are its own; a parameter with an accessibility
  modifier (`private api: Api`) is a field of the class. A parameter of
  anything that is no definition binds nothing.
- JSDoc type annotations are not read: none of the projects the graph was
  checked on writes them, and plain JavaScript values get their types
  only from `new X()`.
- Macros without a semicolon (`Q_OBJECT`, `LIB_BEGIN_NAMESPACE`, a
  `LIB_INLINE` or `LIB_DEPRECATED(...)` in front of a declaration) and Qt's
  `slots`, `signals`, `Q_PROPERTY(...)` and the types in `SIGNAL(...)` break
  C and C++ parsing: classes end early and members lose their class. They
  are blanked before parsing, byte for byte, so positions stay true.
- Overloads in one file, and a class with its constructors, count as one
  definition against `graph.max_reference_candidates`.
- A Rust macro call names only a macro (`matches!` is not a method
  `matches`). The grammar leaves a macro's arguments unparsed, so a name
  before parentheses there counts as a call; tests make most of theirs
  inside `assert!` and `assert_eq!`.
- In C, C++ and TypeScript every mention of a type is a reference to it,
  except where the name is defined, is a template or type parameter, lies in
  `std`, or is already a call or a base class. A C or C++ type named without
  a body (`class Widget;`) is not a definition, or the forward declarations
  of a common class would make every reference to it ambiguous. A type
  reference never names a method, and takes a type over anything else of the
  same name in every scope, because a constructor carries its class's name
  and often sits in a nearer file.
- Function-like C and C++ macros and C++ conversion operators
  (`operator bool`) are definitions. A variable built with arguments inside
  a function (`Database db(path);`) is not, although the grammar reads it as
  a function declaration.
- A C function whose return type is followed by an attribute macro
  (`uint32_t LV_ATTRIBUTE_TIMER_HANDLER lv_timer_handler(void) { ... }`)
  is a definition of its name. After another definition the C grammar
  ends a declaration `uint32_t LV_ATTRIBUTE_TIMER_HANDLER` with a missing
  `;` and reads the name as the return type of a definition whose
  declarator is the parameter list in parentheses. No valid C definition
  has that shape, so at file level it is taken as the function; inside a
  body a macro opening a block (`FOREACH(x) { ... }`) parses the same way
  and is not. When a path search starts at a declaration with no
  definition in the graph, the answer says there is no body to search,
  instead of reporting every call linked.
- Qualified names and type arguments (`a::b::make<int>`) are taken apart in
  the extractor, not spelled out in the query: the C++ query with three
  levels of qualifiers took 853 ms to compile, without them 79 ms. Every
  process that extracts a file pays for that.
- A file starting like a markup document is rejected by the built-in
  extractors (`Extractor::rejects`): Qt translations are XML named `.ts`.
- Resolution happens in Rust over the candidates SQL
  returns, so the scope rules stay in one function
  (`ctxgraph_core::graph::resolve_reference`) shared by every query.
- What resolving reads from the database (the definitions of a name,
  bindings, types, imports, registrations by field, callbacks passed
  through parameters) is kept by the store between queries, with the
  database's data version (`PRAGMA data_version`); a write by this store
  or another connection drops it. A path search asks for the neighbors of
  one node after another in the same files and names: with every query
  starting cold, genset-ctl's `lv_timer_handler` to
  `lvgl_port_flush_callback` resolved about 1150 nodes in 8.2 s in a debug
  build, with the kept results in 1.2 s; the search itself is the same.
  The engine opens a store for each answer, in the CLI and in the MCP
  server alike, so the kept results last one answer and grow at most to
  what the project's definitions take, as for `file_links`: the MCP server
  on genset-ctl levels off at about 190 MiB after repeated paths,
  communities and overviews. A bound on the nodes a path search loads was not
  the answer: it loaded about 1000 to 1800, each costing a cold
  resolution.
- Graph algorithms (paths, neighborhoods, later communities) load the needed
  subgraph into `petgraph`.
- *Builder's call:* exact schema, indices, FTS tokenizer options.

### 5.5 Plugins

- **WASM (phase 5):** WebAssembly Component Model via `wasmtime`. WIT package
  `ctxgraph:plugin@0.1.0` with one world per extension kind:
  `classifier`, `extractor`, `selector`, `policy`. Data passes by value.
  No WASI capabilities unless granted per plugin in configuration (A6, D15).
  Plugins run in the hook and in the daemon alike (D16).
  Compiled modules are cached on disk keyed by module hash and wasmtime
  version. Fuel or epoch limits bound execution time.
- **Process (phase 6):** JSON-RPC 2.0 over stdio, method set mirroring the
  WIT interfaces (section 5.5.3). Plugins are long-lived children of the
  daemon (or of a CLI command for its duration); a hook without the daemon
  falls back to built-ins.
  Intended first plugin: a graphify adapter that contributes INFERRED edges.
- Plugin manifest (`plugin.toml`): name, version, kind (`wasm`/`process`),
  implemented interfaces, interface version, granted capabilities.

#### 5.5.1 WASM plugins in detail (phase 5)

- **Interfaces** (`wit/ctxgraph-plugin.wit`). Every world imports `host`,
  whose `options` returns the plugin's configured `options` table as JSON.
  - `classifier`: `is-fallback` and `classify(context, lines)`, all lines
    of an output in one call, returning line signals numbered from 1. A
    call per line would cost the WASM boundary once per line; the
    `SignalClassifier` trait gains `classify_all`, whose default runs
    `classify` per line, so built-ins are unchanged.
  - `selector`: `select(input)` with lines, signals, budget and query,
    returning shown line ranges.
  - `policy`: `evaluate(event)` returning an optional action. The event
    carries the output's size, not its text: policies run on every hook
    call, pass-through included (5.11), and copying a large output into the
    guest each time would cost more than the decision.
  - `extractor`: `info` (version, extensions; the language is the
    plugin's name) and
    `extract(path, source)`. Nodes carry a key unique in the file and an
    optional parent key; the host makes ids `<path>#<key>`, adds the file
    node and the containment edges, and rejects duplicate keys and edges or
    references to unknown keys. Edges and references name nodes by key.
    Plugin edges record the plugin as origin.
- **One world per plugin.** `plugin.toml` names one `interface`; the
  plugin's implementation is registered in that kind's registry under the
  `[[plugins]]` entry's name and is then used by naming it where built-ins
  are named (`output.classifiers`, `output.selector`, `hook.policies`,
  `graph.languages`).
- **Manifest** (`plugin.toml`): `name`, `version`, `kind = "wasm"`,
  `interface`, `interface_version` (must be `0.1.0`), `component` (file
  name of the `.wasm`, default `plugin.wasm`), `capabilities` (what the
  plugin asks for; shown by `plugin check`, never granted by itself).
- **Grants** (`[[plugins]] capabilities`, D15): `read:<dir>`,
  `write:<dir>` (preopened read-only or read-write, relative paths against
  the project root; a directory appears to the guest at its absolute path
  written with `/`, as does every path the host passes, because WASI
  resolves paths and matches preopened directories by `/` only),
  `env:<NAME>`, `network`. Nothing else is reachable;
  clocks and random numbers are always provided (the WASI interfaces std
  needs), standard input is empty and output discarded. The hook forwards
  granted variables to the daemon with the configuration variables, so a
  plugin sees the same values in either process. wasmtime-wasi 51 documents
  TCP and UDP as allowed by default but turns both off, so the host sets
  them explicitly either way.
- **Isolation per call.** Each call gets a fresh store and instance from a
  pre-linked component: no state survives between calls, a trap cannot
  leave a broken instance behind, and calls from several threads never
  share a store. `wasm.fuel_per_call` bounds the instructions of one call
  and `wasm.max_memory_bytes` its linear memory.
- **Failures.** A plugin that fails to load is a configuration error naming
  the plugin (the hook fails open, A2). A trap or limit hit in a fallible
  call (policy, extractor) is an error of that call; in a classifier or
  selector, whose traits cannot fail, it panics with the plugin's name, and
  the fail-open wrapper of the hook and the daemon catches and logs it.
- **Loading.** A plugin is registered by name when the configuration is
  read (only its `plugin.toml` is read then) and loaded when its registry
  first builds it, so a hook pays only for the plugins its work uses. A
  name that a built-in of the same kind or another plugin already has is a
  configuration error. A disabled entry is not read.
- **Compile cache.** wasmtime's own cache, in `<cache dir>/wasm`, keyed by
  module hash and wasmtime version. Loaded components are kept per process
  by path, size and modification time, so the daemon compiles once.
- **CLI.** `plugin list` (configured plugins and their state), `plugin
  install <dir>` (validates, copies to `<data dir>/plugins/<name>/`,
  compiles into the cache, prints the `[[plugins]]` entry to add),
  `plugin check [name]` (loads, reports requested versus granted
  capabilities and the measured cost of instantiation and of a typical
  call).
- **SDK** (`ctxgraph-plugin-sdk`): re-exports the `wit-bindgen` bindings of
  the four worlds and an `export!` macro per world. Examples in
  `plugins/examples/` (own cargo workspace, built for `wasm32-wasip2`): a
  classifier and a Markdown extractor (D17).

#### 5.5.2 Graph enrichers (phase 6, D19)

An enricher adds to the graph of an indexed project what no single file
shows: edges a tool inferred across files, or concepts and documents.

- **Call.** `enrich(project_root, previous_state)` returns either
  `unchanged` or a contribution with a new state token. The token is
  opaque to the host and stored with the contribution, so an enricher can
  say quickly that its input (such as graphify's `graph.json`) has not
  changed.
- **Contribution.** Nodes of the enricher's own, each with a key, a kind,
  a name, a qualified name and optionally a file and line range; and edges
  with a kind, a confidence (`extracted` or `inferred`), an optional score
  between 0 and 1, and two endpoints. An endpoint is a node id, one of the
  enricher's own node keys, or a location (`path`, `line`): the host
  resolves a location to the innermost definition in that file containing
  the line, or to the file node when none does. Edges whose endpoints do
  not resolve are dropped and counted.
- **Storage.** A contribution is stored as a row of `files` with kind
  `enrichment` and the enricher's name as path, so it is replaced or
  removed as a whole like a file, and every node and edge records the
  enricher as origin. Edges point at node ids, which are stable across
  re-extraction of a file; an edge to a definition that no longer exists
  is not shown. Migration 5 adds `files.kind`, `nodes.path` (the
  file an enricher's node belongs to) and the optional `edges.score`.
- **When.** After every index run (the CLI's and the daemon's), each
  enabled enricher named in `graph.enrichers` runs once; an enricher that
  fails leaves its previous contribution in place and is reported in the
  index report and the error log.

#### 5.5.3 Process plugins (phase 6)

- **Protocol.** JSON-RPC 2.0, one message per line, on the child's
  standard input and output; standard error goes to the error log, one
  line per line written, cut at 1,000 characters. Methods mirror the WIT
  interfaces with snake_case fields: `initialize` (interface version,
  options, project root; answered with the plugin's interface), then
  `classify`, `select`, `evaluate`, `info`, `extract` or `enrich`, and
  `shutdown`.
- **Manifest.** `kind = "process"` and `command`, a list whose first
  element is the program and the rest its arguments; a relative program
  path with a separator is taken against the plugin directory, a bare name
  is looked up on `PATH` (so `["python3", "adapter.py"]` works). The
  plugin runs in its directory.
- **Lifecycle.** A process plugin is started on first use and kept
  running by the process that uses it: the daemon for hook work, the CLI
  for the length of a command such as `index`. Running plugins are kept
  per process by entry, command, options and project root, like loaded
  WASM components, so rebuilding a registry does not start another. A
  plugin must exit when its standard input closes, which is how it learns
  that its parent ended. Each call has a timeout: `process.call_timeout_ms`
  for the calls of hook work and extraction, `process.enrich_timeout_ms`
  for `enrich`, which may read a large graph; a plugin that times out,
  exits or answers out of protocol is killed and counts a failure. It is started again on
  its next use after a delay that doubles per consecutive failure, from
  `process.restart_delay_ms` up to a minute; a success resets the count.
  While it waits, its calls fail at once.
- **Hooks.** A hook answering in its own process never starts a process
  plugin: starting an interpreter costs more than a hook's budget, and
  nothing would keep it running. There a process classifier is left out
  of the chain, a process selector is replaced by `default`, a process
  policy has no opinion and a process extractor's language is not
  re-extracted on edit (the next index run catches up). A hook whose
  configuration names a process plugin in `hook.policies` leaves
  pass-through to the daemon, as for WASM policies (5.11).
- **Failures.** A failing call is an error of that call, as with WASM
  plugins (5.5.1): the hook passes the output unchanged and logs a line,
  and an indexer reports the file or enricher.
- **Extraction.** JSON carries no bytes, so `extract` gets the file as a
  UTF-8 string; a process extractor reports a file that is not UTF-8 as an
  error of that file.
- **Shared checks.** What a plugin returns is checked the same way whatever
  its kind (line numbers, ranges, node keys, scores); the checks live in
  `ctxgraph-core` and both hosts use them.
- **No sandbox.** A process plugin runs as the user with the user's
  permissions; `capabilities` do not apply to it, and `plugin check` says
  so.

#### 5.5.4 The graphify adapter (D20-D22)

A process enricher (`plugins/graphify/`, Python, standard library only).

- **Input.** The project's `graphify-out/graph.json` (option `graph` for
  another path). Its state token is the file's size and modification time,
  so an unchanged file is `unchanged` without being read. No file means an
  empty contribution, not an error.
- **Code nodes** (`file_type` `code` with a `source_location` `L<n>`)
  become location endpoints (`source_file`, line n); paths are taken
  relative to the project root.
- **Other nodes** (concept, document, rationale, paper, image, and code
  nodes without a line) become the adapter's own nodes, kind from
  `file_type`, name and qualified name from `label`, file from
  `source_file` when it has one.
- **Edges.** INFERRED and AMBIGUOUS edges are kept as inferred, with
  `confidence_score` as score. EXTRACTED edges are kept only when an
  endpoint is one of the adapter's own nodes: between code they repeat
  what the built-in extractors read from the syntax tree. `relation` names
  the edge kind (`calls`, `imports`, `references`, `inherits` map to the
  built-in kinds, others stay as they are). Hyperedges are not imported.
  Own nodes that no kept edge reaches are left out: a concept without
  edges gives nothing to navigate (my call).

### 5.6 Configuration

- Layered TOML: built-in defaults → `~/.config/ctxgraph/config.toml` →
  `<project>/.ctxgraph.toml` → environment variables `CTXGRAPH_*`.
- Contents: policies (rules matching tool name, command patterns, output
  size, path globs → action and budgets), classifier/selector order,
  enabled languages, plugin list and capabilities, storage location, log
  level, hook deadline.
- Per-implementation options: `[components.<kind>.<name>]` (kind is
  `chunker`, `classifier`, `selector`, `renderer`, `policy`, `store`, ...)
  is a free-form table handed unchanged to the implementation of that kind
  registered under `<name>` (built-in or plugin), so an implementation gains
  settings without a change to the core schema, and implementations of
  different kinds may share a name. A plugin entry carries its own
  `options` table the same way.
- Hook behavior: the ordered list of policies to ask (`hook.policies`, the
  built-in `rules` policy evaluates `[[policy]]`), and the commands and tool
  names exempt from trimming (`hook.exempt_commands` regexes,
  `hook.exempt_tools` globs) so ctxgraph's own retrieval output is never
  trimmed (A7).
- Retrieval hints: `[[output.retrieval]]` label and call templates with a
  `{source}` placeholder, rendered into every manifest.
- Declarative classifiers: `[[classifier]]` entries (name, regular
  expression, optional tool and command filters, signal kind, severity)
  become `SignalClassifier`s under their name and are ordered in
  `output.classifiers` like built-ins, so a new tool's output format needs no
  plugin.
- `ctxgraph config show` prints the effective merged configuration with the
  source of each value.

### 5.7 Interfaces

CLI (`ctxgraph`): `hook <host>`, `mcp`, `index`, `search`, `show
<source> [--lines a-b]`, `graph node|neighbors|path|outline|overview`,
`stats`, `purge`, `config show`, `plugin list|install|check`, `setup`,
`doctor`. Every command takes `--project <dir>` (so `index` needs no path
argument).

MCP tools: `output_search`, `output_show`, `graph_node`, `graph_neighbors`,
`graph_path`, `graph_outline`, `graph_overview`, `stats`.

Graph answers list each node as kind, qualified name and place. Its id is
printed only where it is not `<file>#<qualified name>` (an overload, a
file, an enricher's node), since the agent can write that id itself and
every line of a large answer would otherwise carry it twice.
*My call:* MCP via the official Rust SDK `rmcp`, over stdio.

- The CLI and the MCP server call the same operations
  (`ctxgraph_engine::ops`), which return the answer text, so a tool and its
  command never disagree.
- A tool's failure is a tool error with a message the model can act on
  (an ambiguous name lists the candidate ids), not a protocol error.
- Answers are cut at `mcp.max_output_bytes` (40,000 by default) at a line
  boundary with a note, below Claude Code's 50,000-character limit past
  which an MCP result is written to a file instead of shown.
- A name given where one definition is needed must match exactly one;
  definitions hide file nodes of the same name (`main` is the function,
  not `main.rs`). Name lookups sort file nodes last so a limit never drops
  a definition for a file.
- Graph answers given while an indexer runs start with its progress.
- An agent picks graph tools over grep only when the project's
  instructions tell it to, and then mainly on questions that follow
  several calls; there they saved 16 to 28% of tokens, while on one-hop
  questions the turn that loads deferred MCP tools cancels the saving
  (`docs/benchmarks.md`, 2026-12-18).
- The MCP server finds its project like the hook: `--project`, then
  `CLAUDE_PROJECT_DIR`, then the working directory.
- `ctxgraph setup` does not register the MCP server: Claude Code keeps MCP
  servers in its state file (`~/.claude.json`), which it rewrites while
  running; setup prints the `claude mcp add` command instead. The plugin
  declares the server in `.mcp.json`.

### 5.8 Packaging

- Claude Code plugin directory in `packaging/claude-code/` declaring hooks and
  the MCP server, plus `ctxgraph setup` that writes the same into Claude Code
  settings for users who don't use the plugin system. `ctxgraph setup
  --remove` undoes it from a saved backup.
- Both install the same hooks: `PostToolUse` and `SessionStart`; setup adds
  `PreToolUse` only with `--pre-tool-use`, which `DenyRedirect` policies
  need. A test compares the plugin's events with what setup installs.
- Single static-as-possible binary; Linux first, macOS and Windows kept
  buildable in CI.

### 5.9 Permission-checked runner (fallback only)

Built only if the phase 1 spike shows that the host cannot replace the output
of a built-in tool such as Bash.

- Exposed as `ctxgraph run` and the MCP tool `run`. It runs shell commands
  only, never code in other languages, and returns the same selection +
  manifest as the hook path.
- Before running, it evaluates the command against the host's own permission
  rules, read from the host's settings files (for Claude Code: user, project
  and local settings, deny/ask/allow for Bash). A command runs only if an
  allow rule matches and no deny or ask rule does. Otherwise the runner
  refuses and tells the agent to use the host's native tool, where the host
  can ask the user.
- Compound commands (`&&`, `;`, pipes, subshells, command substitution) are
  split and every part must pass; anything the parser cannot classify is
  refused.
- A `PreToolUse` `DenyRedirect` policy points the agent from the native tool
  to the runner only for commands the runner would accept, so a refused
  command always has a working path through the native tool.
- If any settings file fails to parse, the runner refuses everything and
  `ctxgraph doctor` names the file.

### 5.10 Data retention and risks

All tool output is stored as-is (decision D8): no excluded paths, no
redaction, no automatic expiry. Removal is manual through `ctxgraph purge`
(by source, session or project). The user documentation (`docs/security.md`,
written in phase 2 and linked from the README) states plainly:

- that outputs containing secrets (environment dumps, `.env` files, keys,
  tokens in logs) are stored in plain text in the database;
- where the database lives, its file permissions (created `0600`, directory
  `0700`), and that backups and sync tools may copy it;
- how to purge, and how to point storage at an encrypted location;
- that WASM and process plugins receive output content and what a plugin
  with granted capabilities could do with it.

### 5.11 Daemon (phase 4, D12)

A per-user process that answers hooks with warm state: compiled
classifiers and tags queries, open databases, and the parse trees of
recently edited files. The hook works without it, and every daemon failure
falls back to the hook doing the work itself (A2).

- **One per data home.** `ctxgraph daemon run` serves every project of the
  `CTXGRAPH_HOME` (or XDG) data home it was started for. A lock file
  (`daemon.lock`, held with the OS file lock, released when the process
  dies) admits one daemon; a second exits at once.
- **Transport.** A Unix socket `daemon.sock` in a 0700 directory under the
  state directory, or under the temporary directory, named by a hash of the
  data home, when that path is too long for a socket address. On Windows a
  named pipe `\\.\pipe\ctxgraph-<hash of the data home and user>`, created
  as the first instance and rejecting remote clients. Only the same user
  can connect on Unix; on Windows the pipe's default access lets other
  local users open it for reading only, which cannot send a request.
- **Protocol.** Frames of a 4-byte little-endian length and a body. An
  envelope is a JSON frame; a hook request's payload follows as a raw
  frame, so a large output is not escaped into JSON. A request carries the
  protocol version, the hook binary's identity,
  the host, the event, the payload, the `--project` value, the working
  directory and the environment variables configuration reads
  (`CTXGRAPH_*`, `CLAUDE_PROJECT_DIR`, `CLAUDE_CONFIG_DIR`). The answer is
  the text the hook prints, nothing (pass through), or a refusal.
- **Version handshake.** The binary's identity is its canonical path, size
  and modification time. A daemon refuses a request from another identity,
  and the hook does the work itself. If the daemon's own executable has
  changed on disk since it started (an upgrade), it also exits, so the
  next hook starts a daemon of the current build; a client from another
  installation does not end it.
- **Pass-through stays in the hook.** Before asking the daemon, the hook
  decodes the event and asks the configured policies what they would do,
  without side effects. When nothing would happen (no policy acts at this
  hook point, the tool is not one of `graph.update_tools`, the event is not
  a session start), the hook answers itself and never touches the socket:
  the round trip and the identity check cost about 0.3 ms, and the daemon
  has nothing warm to offer a call that does nothing (D14). Every other
  call, and any error in this check, goes to the daemon as before, so the
  daemon is started by the first call that has work to do. A payload larger
  than `output.trim_threshold_bytes` skips the check and goes to the
  daemon: it can carry an output to trim, and decoding a large payload
  twice costs more than the round trip; a smaller payload cannot hold an
  output above the threshold. When a plugin is among `hook.policies` the
  check is skipped too: loading the plugin in a fresh hook process costs
  about 7 ms (measured in phase 5), well over the round trip, while the
  daemon keeps it loaded (the section 8 rule for plugins).
- **Started on demand, exits when idle.** A hook that finds no daemon does
  the work itself and starts `ctxgraph daemon run` detached, in its own
  process group, for the next call (`daemon.enabled`), unless the daemon
  lock is held (a daemon is starting). The daemon exits after `daemon.idle_secs` without a
  request. `ctxgraph daemon status` and `ctxgraph daemon stop` inspect and
  end it.
- **Fallback.** The hook waits for the daemon's answer at most
  `daemon.reply_timeout_ms`, then does the work itself within what is left
  of `hook.deadline_ms`. A daemon that was only slow may still finish, so
  an output can then be stored twice (two sources; the manifest names the
  hook's); a graph update done twice is idempotent.
- **Warm state.** Per project: the loaded configuration (reloaded when a
  configuration file's modification time or the request's environment
  changes), a pool of engines with their compiled classifiers and open
  store, the graph store, and extractors whose compiled queries and
  retained parse trees (`daemon.retained_trees` files) let an edited file
  re-parse incrementally: the edit is the changed byte range between the
  retained and the new text, widened to whole UTF-8 characters (the parser
  reads characters, so a range ending inside one leaves a stale token
  reused), and the result is the same graph as a full
  parse (tested; when the re-parsed tree has a syntax error the file is
  parsed again in full, because error recovery depends on the reused
  nodes, and a tree with errors is not kept for the next edit, since its
  recovered nodes, reused, can give a tree without errors that a full
  parse does not). Session-start indexing runs in the daemon instead of a spawned
  process, under the same index lock, and the daemon does not exit for
  idleness while it runs.
- **Checkpoints after the answer.** SQLite copies its write-ahead log into
  the database on the commit that makes the log exceed a limit, and waits
  for the disk. On an NVMe disk this put the p95 of a 1 MB trim through the
  daemon at 90.8 ms with a median of 41.8 ms. The daemon therefore
  checkpoints on a thread of its own, once a request has left more than
  `checkpoint_wal_kib` in the log; its stores checkpoint on commit only at
  16 times that, should the thread fall behind. A hook without the daemon
  still pays for the checkpoint when it closes the database: skipping it
  lets the log grow without bound, and skipping the disk syncs can corrupt
  the database on a power loss.
- **Hook process.** A hook that answers itself does the work on its main
  thread; a watchdog thread ends the process at `hook.deadline_ms` (time
  spent asking the daemon counted) with one log line and nothing printed.
  Work on a fresh thread paid for a new allocator arena on every hook.
- **Detached children.** The daemon and the session-start indexer are
  started without standard streams, in their own process group, and on
  Windows after making the hook's own standard handles non-inheritable: a
  Windows child inherits every inheritable handle, and one holding the
  hook's stdout keeps the host waiting until it exits.
- **Measured** (`docs/benchmarks.md`): an edit through the daemon meets
  the 20 ms budget; a trim gains little, since the hook still starts and
  the trim itself is unchanged; a pass-through does not use the daemon.

### 5.12 Compaction journal (phase 7)

When the host compacts a conversation, the agent keeps a summary. It holds
the intent and the plan well, but loses the map of the work. In one measured
compaction of this project's own development (970k to 50k tokens) the agent
looked at 31 files in its next 60 tool calls; it had seen 26 of them before
and edited 17, and the summary named 8. The journal gives that map back.

**Source: the host's transcript, not a record of our own.** The hook payload
names the session's transcript file, which already holds every call and its
outcome. Reading it when a compaction happens costs nothing on other hook
calls, stores no further plain text, and covers sessions from before the
feature. Considered instead:

- Recording calls in `PostToolUse`: a documented payload, but a database
  write on calls that pass through today in 1.5 ms, a second plain-text
  copy of every command, and no failed calls, which Claude Code reports
  through another event.
- Journaling edits only: cheap, but blind to files changed by shell
  commands, and to checks and failures.

The price is that the transcript format is not a documented interface. The
reader takes only the fields it needs, skips entries it does not know, and
reports an error when a non-empty transcript has no recognizable assistant
message, or has tool calls none of which it can read, so a format change is
visible and never becomes a false "nothing was done". A fixture in the shape
of real transcripts pins the format.

**Delivery.** Measured on Claude Code 2.1.351: after a compaction
`SessionStart` runs with `source: "compact"` and the same session id, and
its `additionalContext` reaches the model. The text limit is 10,000
characters; longer text is replaced by a file reference, so the journal's
budget stays below it.

**Content**, newest first within each part:

1. Files edited, with the number of edits. A file named only in shell
   commands is listed separately as "named in commands", since whether the
   command changed it is not known. Only paths inside the project count.
2. Failures still open: the last run of a command failed. A fix checked
   with a different command line cannot be recognized, and the heading says
   only what is known: "failed and not repeated successfully".
3. The other commands, last ones first, with their outcome, one line each.
4. Stored outputs of the session (id, tool, command), ready for
   `output_show`.
5. Files read but not edited.

The anti-goal A1 applies: each shortened part says how many entries it
leaves out, and the journal ends with how to get the rest. Parts get their
share of the budget in the order above.

**Limits, stated in the journal's documentation.** Work done by subagents is
in transcripts of their own and is not included. Commands may contain
secrets; they come from the transcript, and the journal stores nothing.

**Shape.**

- Core: `SessionLog` (calls in order: tool, file or command, outcome),
  `Decision::AddContext { text }`, and the trait `Journal` (`SessionLog`
  plus stored outputs and budget to text), registered like other components
  with one built-in, `default`.
- `Host::session_log(event)` and `Host::find_session_log(session id)`, by
  default none; the Claude Code host implements them and encodes
  `AddContext` for `SessionStart`. A host without a transcript simply has
  no journal. Looking a session up by id searches every project directory
  under Claude Code's `projects`, since how it names them is not documented.
- `ctxgraph journal <session>` and the MCP tool `session_journal` give the
  whole journal on request; the injected journal ends with the calls in
  `journal.retrieval`, by default the CLI command, with the session's id.
- Configuration `[journal]`: `enabled` (true), `sources` (`["compact"]`;
  `resume` can be added), `budget_bytes` (6000), `implementation`
  (`"default"`), `retrieval` (the calls named at its end).
- Any failure means no journal and one line in the error log (A2). The
  index started by the same hook does not depend on it.

**Checks.** Fixture transcript with edits, a failure fixed later, a failure
left open and unknown entries; a property test that the text never exceeds
the budget and that shown plus omitted equals the total; a 20 MB transcript
within 300 ms; a live compaction in Claude Code.

**Measured.** For the compaction above the default journal names 26 of the
31 files; a budget over 6000 bytes names no more of them, 4000 bytes 15.
A 20.7 MB transcript takes 150 ms (p50, whole hook process).

### 5.13 Communities (phase 7)

The overview lists languages, sizes and most referenced definitions, but not
which parts a project consists of. Directories answer that only where the
project is laid out by subject. Communities are groups of files that use
each other more than the rest, found from the resolved graph.

**Evidence.** Seven projects (mostly C, C++, TypeScript or Rust; 109 to 412
files) were grouped and compared with their git history: files changed in
one commit should share a group. Lift is how much more often they do than
any two files; the second number counts only files in different
directories, where directories say nothing.

| Project | Directories | Louvain | Louvain, common targets damped |
|---|---|---|---|
| FTXUI | 2.2 | 2.3 / 2.2 | 2.8 / 2.5 |
| cgminer | 2.5 | 7.3 / 2.3 | 7.2 / 4.0 |
| ctxgraph | 5.3 | 2.8 / 2.7 | 2.9 / 2.8 |
| eebox | 0.8 | 1.7 / 1.8 | 2.2 / 2.4 |
| pulseview | 4.1 | 2.8 / 2.1 | 4.4 / 4.4 |
| simcpu | 0.9 | 2.1 / 2.2 | 2.5 / 2.7 |
| wiki | 2.4 | 2.2 / 2.1 | 3.5 / 3.5 |

- Communities add most where directories are flat (eebox, simcpu) and link
  files across directories everywhere. In a project split into small
  directories by subject (ctxgraph) directories remain the better guide,
  so communities are shown with their directories, not instead of them.
- Label propagation is rejected: in four of the seven projects it put
  about nine files in ten or more into one group.
- Removing 2% of the edges changes the grouping somewhat (adjusted Rand
  index 0.67 to 1.0), so a community has no lasting identity: it is named by
  its files, and its number is valid only within one answer.

**Method.** Nodes are files, since calls inside a file say nothing about
the project's parts. A resolved reference between two files weighs one over
its number of targets, divided by the square root of how often the target is
used, so that a helper used everywhere does not pull everything together;
other edges between files weigh one. Louvain is implemented here (petgraph
has none, a further dependency is not needed), in path order and without
randomness, so the same graph always gives the same answer.

**Interfaces.**

- `graph overview` gains a "Parts" list: per community its size, main
  directories, most central files and the communities it uses most. Groups
  under three files are counted, not listed; communities left out by the
  limit are counted too.
- `graph community <file>` (MCP `graph_community`) lists the files of one
  file's community, most central first: what to look at together with it.
- The trait `CommunityDetector` (weighted file graph to groups), registered
  like other components; configuration `graph.community_detector`
  (`"louvain"`), options `resolution` (1.0) in
  `[components.community.louvain]`.
- Computed when asked and not stored: nothing to migrate or invalidate.

**Checks.** A fixture with two clusters joined by one shared helper; a
property test that every file is in exactly one group and the answer does
not depend on the order of input; the table above, measured on a prototype,
reproduced by the Rust implementation within 10%; a graph of 1500 files
answered within 500 ms.

**Measured.** The implementation visits files in path order where the
prototype shuffled them, so the groups differ slightly, at the same
modularity (within 1.5%). Its lift, in the order of the table: 2.7 / 2.6,
7.2 / 4.0, 2.6 / 2.6, 2.4 / 2.5, 4.4 / 4.0, 2.7 / 2.8, 3.7 / 3.8. All are
within 10% of the prototype except ctxgraph's first number (2.6 for 2.9).
The overview of a project with 1472 files takes 302 ms (p50, whole
process), of one with 316 files 121 ms.

### 5.14 The language of a `.h` file

An extension names the extractor, except `.h`, which C and C++ share. Read
as C, a C++ class becomes a function named after a word in its body, and
its methods become calls, so the definitions, the links to them and the
parts of the project are wrong.

- Several extractors may claim an extension. The first one that recognizes
  the content takes the file (`Extractor::recognizes`, by default no);
  when none does, the first one listed in `graph.languages`. C and C++ both
  claim `.h`, and C++ recognizes C++. With only one of them configured, it
  takes every `.h`.
- C++ is recognized by what C cannot contain, outside comments, literals
  and macro definitions: `class` or `namespace` before a name, `template <`,
  `using` before a name, a name qualified with `::`, an access specifier, a
  reference to a constant (`const Type &`), an `enum` with a type (C23 has
  it too, but the C grammar does not read it), a standard header without
  extension (`<string>`). `extern "C"` and
  `__cplusplus` are no sign of it: they stand in headers written for C. A
  header for both languages with C++ in an `#ifdef __cplusplus` block counts
  as C++, whose grammar reads the C part too.
- The text is scanned, not parsed: the choice is made for every `.h` in
  every index run, before it is known whether the file changed. Parsing as
  both languages and comparing errors would cost two parses, and macros
  cause errors in both.
- The extractor's version is stored with the file, so headers indexed as
  the wrong language are extracted again by the next index run.

A C++ header with none of these signs (a plain `struct` with member
functions) is still read as C.

**Checks.** A test per sign and per construct that only looks like one;
the Rust result on C and C++ projects compared with which grammar parses
the header with fewer errors.

**Measured.** Of 781 `.h` files in seven projects, 528 of those read as C
and 3 of those read as C++ parse equally well in both grammars. Where one
grammar gives fewer errors, the choice agrees with it for 236 files and
differs for 14: one page of documentation read as C++, and 13 files read
as C, nearly all of them C whose macros the C grammar cannot read.

### 5.15 What is trimmed by default

Trimming pays only when the agent does not need what is hidden. Every tool
output of the author's recorded sessions (18,600 outputs, 26 MB) was
replayed through the hook. An output counts as harmed when trimming hid a
name from the code (an identifier, a path, a number) that the agent used in
its next 20 calls and had seen nowhere else. Names from unrelated sessions
match by chance in 0.3% of the cases.

Trimming everything over 8 KB harmed 229 of 421 trimmed outputs. The
reasons, and what follows from each:

- **Four of five large outputs were text the agent had chosen**: files and
  parts of files, matches, diffs. It often edits those very lines next. The
  rule `trim-large-output` excepts commands that print such text, also at
  the end of a pipe, where `tail` or `grep` already shortened the output.
  The exception is asked only for outputs over the threshold, since
  compiling its pattern would cost every other hook call a millisecond.
  `Read` follows the same principle: only a whole file the graph knows is
  replaced, by its outline. Documents, logs and line ranges pass
  (`keep-read-text`); trimming them harmed 23 of 37 such reads over 16 KB,
  and a range is what the outline itself tells the agent to read.
- **The selection stopped at a third of its budget** when an output had few
  signals: ten lines from each end and nothing more. What is left of the
  budget now extends both ends. With 6 KB this keeps 59% of the used names
  instead of 32%; plain head and tail of the same total size keep 64%, the
  difference being the manifest. Signal lines still come first, since a
  failure in the middle of a log is what both ends miss.
- **Claude Code cuts an output over 30,000 characters itself**, to a preview
  of 2 KB; in 22 of 46 cases the agent went back for the rest. The rule
  `trim-persisted-output` replaces the preview by a selection of 16 KB, also
  for text the agent asked for. It keeps 63% of the used names, the preview
  26%.
- **A trim that saves little is not worth hiding anything.** The threshold
  is 16 KB, so with the default budgets at least half is saved.

With these defaults 14 outputs are trimmed and 7 of them harmed: 3 of the 6
outlines and 4 of the other 8. Trimming saves 1.3% of all output bytes
instead of 20%, not counting the previews. In sessions like these, which
read far more than they build, trimming is a safeguard against single huge
outputs, not a way to save context across the board.

The sessions ran without ctxgraph, so "harmed" means that at least one
further call would have been needed, not that the work would have failed.

Test and build logs rarely reach the threshold in practice: agents bound
them with `tail` or `grep` themselves (all six runs of a failing-tests task
in `docs/benchmarks.md`, 2026-12-18). What gets trimmed is mostly printed
file text, which the rules above keep on purpose.

### 5.16 Where the graph stops knowing (partly built)

Four changes to the graph half (built: places that went stale, the
break report of a path and functions named as values), all following
the rule that an answer the graph cannot back is stated as such instead
of guessed or left out. The shapes come from spannercg (MIT;
`c-fnptr-synthesizer.ts`, `dynamic-boundaries.ts`,
`generated-detection.ts`, `source-provider.ts`).

- **Calls through C and C++ function pointers.** A struct field holding a
  function pointer (`int (*run)(int)`, or a field whose type is a typedef
  of one) is filled in one place and called in another, so `p->run(x)`
  resolves to nothing by name and the function stored there looks unused.
  Such calls link by the pair (struct type, field). The extractor records
  two things, the store resolves them when a call is asked about:
  - the fields of each struct or class body in order
    (`FileGraph::field_slots`, captured as `@slots` with `@slots.owner`,
    the struct's name or the typedef naming an anonymous struct): name,
    index (each declarator counts, `int a, b;` is two) and whether it is
    written as a function pointer;
  - registrations (`FileGraph::registrations`, captured as
    `@register.list` with `@register.type`, or `@register.field` with
    `@register.object` and `@register.value`): a function stored in a
    field by a positional initializer of a value or array of `S` (the
    field's index), a designated initializer `.field = f`, or an
    assignment `x.field = f` / `x->field = f`; or another field stored in
    it, `a->f = b->g`. A registration keeps the type written for an
    initializer and the object path for an assignment, whose type is found
    when it is resolved (the rules of section 5.4).
  A call `recv->field(...)` or `recv.field(...)` that no definition of its
  name links to, whose object path has type `S`, links to every function
  registered for `S.field`: each registered name is resolved where it was
  registered, as a `uses` reference there would be, and a field stored
  from another field adds what that one holds (two steps at most). When
  the object's type is unknown and only one struct has a field of that
  name written as a function pointer or registered, that struct is taken.
  Structs are matched by name, as written types are. The edges are
  INFERRED with the origin `function-pointer`, in every direction and
  answer (callers, paths, links between files); more than
  `graph.max_reference_candidates` functions for one field leaves the call
  ambiguous. A call through a field written as a function pointer that
  nothing registers is reported as a call through a field where a path
  breaks. Only names that some registration fills are tried, so calls of
  other fields cost nothing more. Not covered at first: tables built by
  macros, and nested initializers (`.ops = { .run = f }`). A function
  registered by passing it to another function (`set_handler(obj,
  on_click)`, the common shape in embedded C libraries) is a `uses` edge
  (below), not a call.
- **Callbacks stored through a parameter.** A
  library function often stores the callback it was given:
  `lv_timer_create(cb, ...)` does `timer->timer_cb = timer_xcb`, where
  `timer_xcb` is its parameter, so the functions in that field are the
  arguments its callers pass at that position. The extractor records:
  - a registration whose value names a parameter of the enclosing
    function as `RegisteredValue::Parameter{index}` (C and C++, the
    parameter's position from the function's parameter list), not as a
    function name that never resolves;
  - for every call, each argument that is a bare name, `&name` or a
    qualified name, with its position (`FileGraph::call_arguments`: the
    call's site and name, the position, the value).

  Resolution: the functions stored by a `Parameter{index}` registration in
  function `F` are, for every call that links to `F`, its argument at
  `index` resolved as a `uses` reference at that call's site. An argument
  that is itself a parameter of the calling function (a wrapper passing
  its callback on) is followed the same way, at most two steps, like field
  copies. As with other registrations, only fields some registration fills
  are tried, and the callers of `F` are resolved once per family and
  cached.

  Fan-out: such fields are filled by library dispatchers with many
  callers (genset-ctl calls `lv_timer_create` with about 30 callbacks).
  Neighbors, callers, file links and communities keep
  `graph.max_reference_candidates`: above it the call stays ambiguous,
  with the exact count (`30 functions stored in that field`). `graph path`
  alone may pass through such a call, up to `graph.max_path_fanout`
  (default 50) stored functions, and marks the step as one of several
  (`calls (inferred by function-pointer, one of 29 functions stored in
  timer_cb)`), so a path through a dispatcher is found and read as one
  possibility among many. Above that limit the path search does not pass,
  and the break report lists the call as today. The search asks
  `GraphStore::fanout_neighbors` of each node it reaches while following
  calls outward; one indexed query first tells whether the node calls a
  name some field carries, and the registrations by field are kept with
  the rest of what resolving read (section 5.4).

  Not covered at first: callbacks kept in Python or JavaScript attributes
  (`self.cb = cb`), arguments built by expressions (`cond ? f : g`, casts
  other than `&`), and callbacks a library outside the project stores.
- **Where a path breaks.** When `graph path` finds no path, it says where
  the search ended instead of only "No path": whether nodes at the step
  limit were left unsearched, so a longer path may exist, and the calls
  in the definitions it reached that link to nothing. Each carries its place and
  why it is unlinked (`GraphStore::unlinked_references`), most telling
  first: a call through a field of a project type (a function pointer or a
  stored callback); a call on a value of a project type that has no such
  member the graph knows; a name with more definitions than
  `graph.max_reference_candidates`. Within one reason, nearer definitions
  come first. Counted, not listed, since nearly all of them are calls of
  libraries or macros: calls on values of library types (a project type
  with a base the project does not define counts as one, as its member
  may be the base's; a type is matched with its written qualifiers, so
  `sigrok::HardwareDevice` is not `pv::devices::HardwareDevice`), calls
  qualified with a name no definition lies in, names library types have as
  methods called on values of unknown type, names the project defines only
  where the call cannot mean them (another kind, out of sight), and names
  the project does not define. The nearest
  200 definitions reached are examined and up to 20 calls listed, so a
  search that loaded thousands of nodes does not resolve them all again.
  Only a search that follows outgoing calls (the default) gets the list.
  Calls the graph cannot name (below) are listed first, with calls
  through a field. The graph itself is not changed by this and no edge is
  guessed.
- **Functions named as values.** A function or method named without
  being called is a reference of the kind `uses` (`EdgeKind::Uses`,
  captured as `@reference.uses`): passed as an argument
  (`lv_obj_add_event_cb(btn, on_click, ...)`,
  `srd_pd_output_callback_add(s, t, Signal::callback, this)`,
  `button.clicked.connect(self.on_click)`,
  `el.addEventListener("click", this.onClick)`), assigned
  (`x->fn = f`, `self.cb = f`), or written in an initializer, array, dict
  or object literal (`{ "add", cmd_add }`, `.fn = f`, `{"save": save}`,
  `{ onClick: handle }`), with `&` in front or not. It is resolved like a
  call by its name, qualifier or object, but links only to functions and
  methods, never to a constructor (an exception type given to a test
  macro names the type, not its constructor). As most names passed or
  assigned are variables and constants, a name written alone links only to
  a function in its own file or in a file it imports or includes, directly
  or not, or to the definitions of a prototype seen there; a qualified name or one on an object resolves as a call does. A
  name that is a variable, parameter or local array in scope
  (`@shadow.name`) is dropped as for calls; a name the project does not
  define as a function resolves to nothing, as most passed values do.
  `neighbors` and `path` follow `uses` edges like any other, so
  `graph path ui_init btn_start_cb` finds `ui_init --uses--> btn_start_cb`:
  the registration is the step the path takes. Edges of this kind count
  in "most referenced" and in the links of communities.
- **Calls the graph cannot name.** Three forms (`DynamicForm`): a call of
  a variable or parameter in scope (`cb(x)`, `handler(req)`, C's
  `(*fp)(x)`), which the extractor used to drop as not meaning a function
  of that name, and still drops where the parser left an error beside the
  name (tree-sitter-cpp reads `out.operator<<(v)` as a call of `out`); a call of a computed member (`handlers[key]()`,
  `obj[name]()`, `this[method]()`, `table[i](x)`; captured as
  `@dynamic.member`, only on a variable, field or `this`: a member of
  what a call returns is a C++ operator chain such as Catch's
  `Opt(x)["-l"]("--list")`); and Python's `getattr(obj, name)`, called or not
  (`@dynamic.getattr`). Each is stored in `dynamic_calls` (source
  definition, form, the variable or object as written, a key, line;
  `FileGraph::dynamic_calls`), not as a reference, so resolution never
  sees it. The key is kept only when it is a string literal (captured as
  `@dynamic.key`), so the agent can look for what is stored under it.
  `GraphStore::unlinked_references` returns them as `Unlinked::Dynamic`,
  and where a path breaks they are listed first, with calls through a
  field.
- **Generated files rank last.** A definition in a generated file is
  listed after the hand-written definitions of the same name, both in a
  name lookup (`graph node`) and in the ids an ambiguous name offers
  (`graph neighbors`, `path` and the like). It stays in the graph, is
  never dropped from an answer, and still counts in resolution. A file is
  generated when its path matches `graph.generated_files` (globs as for
  tools: one without `/` matches the file name; by default Qt's `moc_*`,
  `ui_*.h`, `qrc_*`, protobuf's `*.pb.*` and `*_pb2.py`, and `*.g.*`), or
  when one of its first 10 lines holds a marker of
  `graph.generated_markers`: a phrase found anywhere in the line, such as
  `DO NOT EDIT` or `@generated`, or, written with a leading `^`, one the
  line's text starts with after comment signs (`^Generated by`,
  `^Code generated`), so a comment on values generated by something is
  not taken for a notice. The indexer decides it for each file
  (`GeneratedFiles`, set by the engine from the configuration) and stores
  it with the file (`FileRecord::generated`); a file whose answer changes,
  by an edit or a new configuration, is extracted again at the next
  indexing. The four projects the graph is checked on hold almost no such
  files, since build output stays outside the tree; the gain is for
  projects that commit generated code.
- **Places that went stale.** Graph answers print line ranges from the
  index, which go stale when a file changes outside the agent's
  Edit/Write tools (a `git checkout`, `sed`, another editor) until the
  next indexing. Before answering, each file an answer names is hashed
  (blake3, as the indexer does) and compared with `files.content_hash`. A
  changed or missing file is brought up to date as after an edit
  (`Setup::file_changed`) and the answer is worked out again, starting
  with a line that names the files re-indexed first. When an indexer holds
  the lock, the file is queued for it instead and the answer marks it
  (`Changed since indexing, lines may be off`, with the reason); so does a
  failed re-extraction. This covers `graph node`, `neighbors`, `path`,
  `outline` and `overview`, which print line ranges (`path` without a path
  checks its two ends), and the outline a whole-file Read is replaced
  with, which is left out while an indexer has the file queued, as for a
  file the graph does not know. The cost grows with
  the files of one answer, not of the project; the extractors are built
  only when a file has changed. A change that adds a definition to a file
  the answer does not name is not seen until the next indexing.

## 6. The manifest (core requirement)

Every `Replace` includes a manifest. Required fields:

- Source id and how to retrieve: exact CLI and MCP calls for search and for a
  line range.
- Total size: lines and bytes; shown lines and bytes.
- Hidden signal counts by kind (errors, warnings, failures, panics, ...),
  each with the first and last occurrence line numbers and, within budget,
  the first hidden line text.
- Exit status / summary line when the tool provides one.
- Graph links: up to N resolved nodes mentioned in hidden signal lines.

The manifest has its own byte budget that the selection budget cannot
consume. If the manifest itself overflows, counts are kept and texts are
dropped, never the reverse.

Property tests assert anti-goal A1: for generated outputs, every signal in the
input is either shown or counted in the manifest.

## 7. Phases

1. **Feasibility spike (throwaway).** Confirm the Claude Code `PostToolUse`
   output-replacement field for Bash, Read, Grep and MCP tools on the
   installed Claude Code version, including outputs Claude Code has already
   persisted to a file. Outcome recorded in `docs/`. If replacement is not
   available for some tool, that tool is handled by `DenyRedirect` to the
   permission-checked runner (section 5.9), which then moves into phase 2.
2. **Output half (MVP).** Workspace skeleton, core traits, SQLite store,
   chunker, built-in classifiers, selector, manifest, Claude Code host,
   CLI `hook/search/show/stats/purge/config`, setup and packaging, CI.
3. **Graph half.** Extractors for the six languages, indexer with content
   hashing, incremental update on edits, Read outline action, mention
   resolution, graph CLI and MCP server.
4. **Daemon (D12).** Per-user daemon over a local socket that keeps
   compiled queries, classifiers and open databases, re-parses edited files
   incrementally from retained trees, and takes over background indexing;
   the hook delegates to it and falls back to doing the work itself.
5. **WASM plugins.** WIT package, wasmtime host, guest SDK, example plugins
   (a classifier and an extractor), compile cache, capability grants.
6. **Process plugins.** Process plugin host under the daemon, graphify
   adapter plugin.
7. **Later.** Community detection and overview, compaction/resume journal,
   further hosts (Codex, Gemini CLI), further languages (Java, Perl, shell).

Each phase ends with its tests and benchmarks green. No version bumps, tags
or releases without an explicit request.

## 8. Quality

- Lints: `clippy` with `-D warnings` and pedantic set selectively at the
  workspace level, `rustfmt`, `cargo-deny` (licenses, advisories, duplicate
  crates). `unsafe` forbidden outside crates that need it. The one use is
  in `ctxgraph-engine` (`detach.rs`, Windows only): `GetStdHandle` and
  `SetHandleInformation`, which std does not wrap, keep a detached child
  from inheriting the hook's standard handles (section 5.11). That crate
  denies unsafe code instead of forbidding it, with an allow on that
  module.
- Tests: unit tests per crate; integration tests per crate under `tests/`;
  end-to-end tests that run the `ctxgraph` binary on recorded hook payloads;
  snapshot tests (`insta`) for manifests, outlines and extractor output on
  fixtures; property tests (`proptest`) for chunker, selector and manifest
  completeness.
- Benchmarks (`criterion`) with budgets, *my call, adjustable*:

  | Operation | Budget |
  |---|---|
  | Hook pass-through (small output): p50 above the p50 of `ctxgraph --version` | ≤ 1.5 ms (D14) |
  | Trim of a 1 MB log incl. store and manifest, in process | ≤ 30 ms (D11) |
  | Same, cold hook process from start to exit | ≤ 50 ms (D11) |
  | Single-file graph update after an edit (≤ 2,000 lines) | ≤ 20 ms, through the daemon (D12) |
  | Full index of a 100k-line repository | ≤ 10 s |
  | FTS search returning 10 hits | ≤ 5 ms |

  Process-level timings measured with a bench harness that spawns the
  binary; CI tracks regressions.

  *My call:* the budgets apply with built-ins only. Each enabled WASM plugin
  has its own measured per-call cost reported by `ctxgraph plugin check`,
  and plugins with precompiled, cached modules are expected to add well
  under a millisecond each. If the WASM phase's benchmarks show the hook
  cannot stay within 2x the built-in budget with typical plugins enabled,
  the hook delegates plugin calls to the daemon, which exists by then (D12).
  Done in phase 5: a hook with a plugin among `hook.policies` leaves even
  pass-through to the daemon (5.11), and the rule is checked through the
  daemon (D18).
- CI: GitHub Actions, Linux required, macOS/Windows build and test.
- MSRV: the current stable at project start (1.100), recorded in
  `rust-version`.

## 9. Dependencies (approved, D10)

| Crate | Purpose |
|---|---|
| `rusqlite` (bundled, FTS5) | storage |
| `tree-sitter` + `tree-sitter-{c,cpp,python,typescript,javascript,rust}` | parsing |
| `petgraph` | graph algorithms |
| `wasmtime` (component model), `wasmtime-wasi` (granted capabilities, D15), `wit-bindgen` (SDK) | WASM plugins |
| `rmcp` | MCP server |
| `tokio` | MCP server, daemon, process plugins |
| `serde`, `serde_json`, `toml` | hook payloads, config |
| `clap` | CLI |
| `thiserror`, `anyhow` | errors (libraries / binary) |
| `tracing`, `tracing-subscriber` | logging |
| `ignore` | gitignore-aware file walking |
| `blake3` | content hashing for incremental indexing |
| `regex` | classifiers, mention resolution |
| `directories` | XDG paths |
| dev: `insta`, `proptest`, `criterion`, `tempfile`, `assert_cmd` | tests and benches |

## 10. My calls (not decided by the user)

- Claude Code only as implemented host at first; others via `Host` later.
- Default policy `Trim` via `PostToolUse`; `DenyRedirect` available, off.
- What is trimmed by default (section 5.15): its rules, the list of reading
  commands and the sizes.
- Runner admission rule: allow-match required, any deny/ask match refuses,
  unparseable commands and settings refuse (section 5.9).
- Database file permissions `0600`/`0700` (section 5.10).
- Daemon (section 5.11): one per data home; socket or named pipe; binary
  identity as path, size and modification time; idle exit; the defaults of
  `[daemon]`.
- Within D13: references only target definitions their kind can name
  (section 5.4), and the defaults `file`, `directory`, `project` and 3.
- Compaction journal (section 5.12): the transcript as source, on by
  default after a compaction only, its content and budget.
- Graph built with tree-sitter, deterministic; LLM enrichment only via plugin.
- Database location: XDG data dir, one database per project root, overridable.
- Performance budgets in section 8.
- Phase order in section 7.
- MCP through `rmcp`; plugin interfaces through the Component Model.
- Section 5.16: function-pointer edges keyed by (struct type, field) and
  marked INFERRED with origin `function-pointer`; a broken path lists its
  unlinked calls instead of guessing an edge; generated files rank last
  rather than being hidden; stale places found by hashing the answered
  files at query time. A function named alone as a value links only
  within its file and what it imports, never to a constructor; calls no
  name tells are stored apart from references; `static` is internal
  linkage anywhere but in a C++ class body; "most referenced" counts are
  worded as references, since `uses` is now an edge kind. Calls through
  function pointers match structs by name only, take the class of the
  enclosing method for `this->field()`, and report too many stored
  functions as their own kind of ambiguity (`Ambiguity::TooManyStored`).
  Generated-file markers are case sensitive and searched in the first 10
  lines; a generated file is ranked last in name lookups but never marked
  in answers. Callbacks stored through a parameter follow wrappers at
  most two steps, take only arguments that are a name, `&name` or a
  qualified name, and let `graph path` through at most 50 stored functions
  by default.

## 11. Left to the builder

Exact trait signatures, database schema, manifest wording, byte budgets'
default values, internal module structure of each crate, CLI flag names.
