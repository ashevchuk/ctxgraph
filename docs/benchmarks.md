# Benchmarks

Budgets come from design section 8. Measured on 2026-12-12: AMD FX-9590
(8 cores), Linux 7.3, Rust 1.100, release profile (LTO), machine load
average about 2.

## How to run

```sh
cargo bench -p ctxgraph-cli --bench hook_process   # process-level, fails over budget
cargo bench -p ctxgraph-engine --bench trim         # criterion
cargo bench -p ctxgraph-store --bench search        # criterion
cargo bench -p ctxgraph-graph --bench update        # criterion
cargo bench -p ctxgraph-cli --bench index_process   # process-level, fails over budget
CTXGRAPH_BENCH_CORPUS=/path/to/repo cargo bench -p ctxgraph-cli --bench index_process
```

`hook_process` spawns the release binary 200 times per case with a fresh
payload on stdin, first with `daemon.enabled = false` (every hook answers in
its own process) and then through a daemon started beforehand. It exits
non-zero when a pass-through p50 is more than 1.5 ms above the p50 of
`ctxgraph --version` from the same run (D14), a 1 MB trim p95 exceeds
50 ms in either mode, or the one-line edit through the daemon exceeds
20 ms. Its databases lie in the temporary directory; where that is in
memory, set `TMPDIR` to a directory on a disk to include the disk syncs. It then repeats pass-through and the 1 MB trim with two plugins
enabled, the example `go-test-classifier` in the classifier chain and the
test policy `probe-policy` first in `hook.policies`, and fails when,
through the daemon, either exceeds twice its built-in budget (section 8,
D18); the cold-process figures are printed, not budgeted. Last, it times
pass-through with a process policy (the Python test plugin) through the
daemon, under the same rule. It builds the
guest plugins first, so it needs the `wasm32-wasip2` target, and Python 3
for the process plugin. Criterion cannot time a child process from spawn to exit, so this
harness is plain Rust.

`index_process` runs `ctxgraph index` five times on an empty database and
five times with nothing changed, and exits non-zero when the median full
index exceeds 10 s. Its corpus is generated: 198 files of about 500 lines
in Rust, Python, TypeScript, JavaScript, C and C++, each calling the next
file's definitions. `CTXGRAPH_BENCH_CORPUS` indexes a given directory
instead.

## Results

### Agent tasks with and without ctxgraph, 2026-12-18

Headless Claude Code (Opus 5.5) answered questions about a C++/Python
project of about 240 source files, each task three times per arm, all
read-only. The arm without ctxgraph ran once (round 1); rounds 2 and 3 ran
only the arm with it. Tokens are input tokens per run (cache reads
included), mean of three, against the arm without ctxgraph.

| Task | Round 1 (7f8a21a) | Round 2 (54bf866) | Round 3 (54bf866) |
|---|---|---|---|
| Who calls a function (one hop) | +8% | -23% | +5% |
| Call chain from a handler to the database (several hops) | -16% | -4%, graph not used | -28% |
| What one large file defines | +19% | +19% | 0% |

Round 2 printed shorter graph answers (ids only where they cannot be
derived); round 3 used the same build with a project `CLAUDE.md` that
sends every question about calls to the graph. All answers of rounds 2
and 3 held every fact of the reference answer; in round 1 one run with
ctxgraph missed one caller. Three runs per arm leave a spread of about
±20% per task, so only the multi-hop result is clearly above noise.

- The graph pays on questions that follow several calls. On a one-hop
  question its saving is eaten by the turn that loads the deferred MCP
  tools and by greps the agent runs to check the graph's answer.
- Whether the agent uses the graph depends on the project's instructions:
  with the round 2 wording it took the graph for the one-hop question in
  all runs and for the chain in none; with the round 3 wording, for both.
- An outline never replaced a whole-file read: the agent greps first and
  then reads line ranges, which `keep-read-text` passes.

A second task had the agent find and fix a planted bug that failed 22 of
600 unit tests; the full `ctest --output-on-failure` output was 19 KB. All
six runs fixed it the same way, with 193k tokens with ctxgraph against
176k without. Trimming never ran: every agent piped `ctest` through
`tail` or `grep`, which left 1.4 to 3.1 KB. A planted bug must be
committed and not the newest commit, since Claude Code shows the agent
`git status` and the recent commits; as an uncommitted change or a fresh
commit it is found by `git diff` or `git show` without running the tests.

### Hooks in memory and on an NVMe disk, 2026-12-17

Same machine, load average 2 to 3, 200 runs each, p95 unless stated. The
results below this section were all measured with the database in memory.

| Operation | Memory | NVMe (f2fs) | Budget | Status |
|---|---|---|---|---|
| Pass-through, own process | p50 0.83 ms above the baseline p50 (3.05 ms) | p50 0.96 ms above | p50 ≤ 1.5 ms above (D14) | met |
| Trim 1 MB, through the daemon | 42.7 ms | 44.2 ms | ≤ 50 ms (D11) | met |
| Trim 1 MB, own process | 47.0 ms | 70.4 ms | ≤ 50 ms (D11) | met in memory only |
| Edit, 2,000-line file, one line changed, through the daemon | 19.3 ms | 21.6 ms | ≤ 20 ms (D12) | met in memory only |
| Trim 1 MB, classifier plugin, through the daemon | 48.3 ms | 53.5 ms | ≤ 100 ms (D18) | met |

On the disk, a hook that does the work itself waits for four syncs when it
closes the database, about 16 ms. With the daemon, the default, this
happens on the first call, which starts it, and whenever it cannot answer.

What made the difference:

- The daemon checkpoints the database after its answer (design 5.11). On
  the commit, the syncs put the p95 of a 1 MB trim on NVMe at 90.8 ms.
- A classifier decides once per output whether it applies, and asks for a
  line's matches, which allocates, only when the line has any: a third fewer
  instructions for a whole trim.
- `graph.library_methods` defaults to the word `builtin`. Its 140 names, part
  of the configuration every hook loads, had doubled the instructions of a
  pass-through.
- The extractor remembers the way down to the last node whose parent it
  needed. tree-sitter's `Node::parent` searches from the root each time; with
  it, an edit of a 2,000-line file of real Rust took 27.1 ms at the median
  instead of 21.2 ms. The file of this benchmark is simpler and shows less.

### Hooks with the trimming rules of design 5.15, 2026-12-17

Same machine, load average about 4, 200 runs, with the hook code of commit
`6a6bcf8` and before the graph changes that followed.

| Operation | Own process | Through the daemon | Budget | Status |
|---|---|---|---|---|
| Pass-through, no plugins | 1.10 ms above the baseline p50 (2.93 ms) | 0.46 ms above | p50 ≤ 1.5 ms above the baseline (D14) | met |
| Trim 1 MB, no plugins | p95 51.2 ms | p95 48.2 ms | p95 ≤ 50 ms (D11) | missed by 1.2 ms in its own process |
| Edit, 2,000-line file, one line changed | p95 49.1 ms | p95 18.5 ms | p95 ≤ 20 ms through the daemon (D12) | met |

The pattern of `except_command` accounts for about 0.7 ms of a trim. The
rest of the difference from the previous run is not attributed.

### Process plugins, 2026-12-13 (phase 6)

Same machine, load average about 3, 200 runs. A process policy (the
Python test plugin) first in `hook.policies`: every hook, pass-through
included, goes to the daemon, which keeps the plugin running.

| Operation | Through the daemon | Budget | Status |
|---|---|---|---|
| Pass-through, process policy enabled | 1.51 ms above the baseline p50 (2.86 ms) | ≤ 3 ms above (2x, D18) | met |

The first call after the daemon starts also starts the interpreter (about
30 ms with Python here, the largest of the 200 runs); later calls cost a
round trip to the plugin. A hook without the daemon never starts a
process plugin (design 5.5.3).

### Hooks with plugins, 2026-12-13 (phase 5)

Same machine, load average about 3. Process start to exit, 200 runs each.

| Operation | Own process | Through the daemon | Budget | Status |
|---|---|---|---|---|
| Process baseline: `ctxgraph --version` | p50 2.91 ms, p95 4.62 ms | | (reference) | |
| Pass-through, no plugins | 0.85 ms above the baseline p50 | 0.59 ms above | p50 ≤ 1.5 ms above the baseline (D14) | met |
| Trim 1 MB, no plugins | p95 48.3 ms | p95 46.7 ms | p95 ≤ 50 ms (D11) | met |
| Edit, 2,000-line file, one line changed | p95 46.5 ms | p95 18.6 ms | p95 ≤ 20 ms through the daemon (D12) | met |
| Pass-through, policy plugin enabled | 7.01 ms above the baseline p50 | 1.57 ms above | ≤ 3 ms above through the daemon (2x, D18) | met through the daemon |
| Trim 1 MB, classifier plugin enabled | p95 63.4 ms | p95 51.4 ms | p95 ≤ 100 ms through the daemon (2x, D18) | met |

Loading a plugin in a fresh hook process costs about 7 ms: the wasmtime
engine, reading the compiled component from the cache and linking it. A
hook answering in its own process pays it for each plugin its work uses;
the daemon keeps plugins loaded. A hook with a plugin among
`hook.policies` therefore asks the daemon even for a pass-through, which
it would otherwise answer itself (design 5.11). Per call, the example
classifier adds about 15 ms to a 1 MB trim in its own process (most of
it the load) and about 2.5 ms through the daemon, where each call still
gets a fresh instance and copies the output's lines into it.

Linking wasmtime doubled the binary (19.9 to 37.7 MB) and added about
0.4 ms to a pass-through in its own process even with no plugin
configured, measured against the phase 4 binary run interleaved with it.
The hook's own instructions grew by about 5%; the rest is spent in the
kernel and in memory access to the larger image. D14's budget was raised
from 1 to 1.5 ms for it.

### Hooks, 2026-12-13 (phase 4)

Same machine, load average about 2. Process start to exit, 200 runs each.

| Operation | Own process | Through the daemon | Budget (p95 unless stated) | Status |
|---|---|---|---|---|
| Process baseline: `ctxgraph --version` | p50 2.75 ms, p95 4.26 ms | | (reference) | |
| Pass-through, small output | p50 3.31 ms, p95 5.46 ms | p50 2.91 ms, p95 4.53 ms | p50 ≤ 1 ms above the baseline p50 (D14, before phase 5) | met: 0.73 ms and 0.32 ms above the baseline's p50 of 2.58 ms in the same run |
| Trim 1 MB log | p50 43.7 ms, p95 47.7 ms | p50 40.8 ms, p95 46.5 ms | ≤ 50 ms (D11) | met |
| Edit, 2,000-line file unchanged | p50 4.7 ms, p95 6.8 ms | p50 4.3 ms, p95 6.0 ms | (none) | |
| Edit, 2,000-line file, one line changed | p50 42.7 ms, p95 45.6 ms | p50 15.4 ms, p95 17.0 ms | ≤ 20 ms through the daemon (D12) | met |
| Full index, generated 100,419 lines | median 1.28 s | | ≤ 10 s | met |

The daemon pays off where warm state replaces work: an edit re-parses
from the retained tree with compiled queries and an open store (42.7 to
15.4 ms). A pass-through does not ask the daemon at all (design 5.11):
the hook sees from the policies that nothing would happen and answers with
an engine that has no graph or store, which is also why it is cheaper
than a hook answering in its own process. Before that, asking the daemon
put a pass-through at 0.99 ms above the baseline. A 1 MB trim gains about
3 ms: the payload
still crosses the socket and the trim itself (classification, store,
manifest) is the same work. D11 expected the daemon to bring the cold trim
under 30 ms; measured, it does not.

Found and fixed while measuring phase 4 (all from step 3.6, which had not
been re-measured):

- Every hook compiled the mention resolver's patterns when the engine was
  built, about 3.5 ms; they are now compiled on the first trim that looks
  for links.
- Link search ran over every hidden signal line and the three after it
  (about 18,000 lines for a 1 MB cargo log) and resolved each path against
  the graph, which added 230 ms to a 1 MB trim. It now skips an empty
  graph, resolves each distinct mention once, and searches at most
  `graph.max_mention_lines` (1,000) lines, the most severe signals first.
- Hook work ran on a fresh thread so a deadline could abandon it; the
  first allocations of a new thread (a new allocator arena, cold memory)
  made building and dropping the engine 0.36 and 0.17 ms instead of 0.03
  and 0.02 ms. The hook process now works on its main thread and a
  watchdog thread ends the process at the deadline.
- Daemon requests carried the payload as an escaped JSON string and the
  client exchanged messages on a fresh thread; the payload is now a raw
  frame and, on Unix, the client uses socket timeouts toward one deadline.

### Earlier results, 2026-12-12

| Operation | Measured | Budget | Status |
|---|---|---|---|
| Process baseline: `ctxgraph --version` | p50 2.4 ms, p95 3.7 ms | (reference) | |
| Hook pass-through, small output, start to exit | p50 2.8 to 3.0 ms, p95 4.6 to 5.2 ms over six runs | p95 ≤ 5 ms | at the limit; the harness fails on it in some runs |
| Trim 1 MB log incl. store and manifest, in process (`trim`) | 27.7 ms | ≤ 30 ms (D11) | met |
| Trim 1 MB log, cold process start to exit | p50 43.4 ms, p95 47.1 ms over two runs | p95 ≤ 50 ms (D11) | met |
| FTS search, 10 hits, words (`search`) | 2.05 ms | ≤ 5 ms | met |
| FTS search, 10 hits, substring | 1.35 ms | ≤ 5 ms | met |
| FTS search, 10 hits, auto | 3.38 ms | ≤ 5 ms | met |
| Graph update of one edited 2,000-line Rust file, in process (`update`) | 25.4 ms | ≤ 20 ms | not met; to be met through the daemon (phase 4, D12) |
| Edit hook, 2,000-line file changed, cold process | p50 45.2 ms, p95 48.5 ms | (none yet) | |
| Edit hook, file unchanged, cold process | p50 5.3 ms, p95 7.6 ms | (none yet) | |
| Full index, generated corpus: 100,419 lines, 198 files, six languages, cold process (`index_process`) | median 1.27 s, max 1.29 s | ≤ 10 s | met |
| Full index, real code: 132,558 lines, 285 files (below), cold process | median 1.35 s, max 1.36 s | ≤ 10 s | met |
| Re-index with nothing changed, the same two corpora | median 12 ms and 19 ms | (none) | |

The search corpus is 200 stored outputs of about 47 KB each (9.5 MB, 6,400
chunks) built from `fixtures/logs/`.

The hook's own work above the process baseline is about 0.5 ms at p50; the
spread of the pass-through p95 around 5 ms comes from process start-up on a
loaded machine, which the baseline shows as well.

A cold 1 MB trim adds to the in-process figure the process start, reading
1 MB from stdin, opening the database and compiling the classifier patterns
(built in parallel, about 1 ms). Both budgets are set by design decision
D11; the phase 4 daemon (D12), which keeps classifiers compiled and the database
open, is expected to bring the cold figure under 30 ms.

Results of 2026-12-13 for the full index. The real-code corpus was the
`src` directory of the `regex-automata` 0.4.19 crate (72 Rust files),
Python 3.14's `asyncio` and `email` packages (64 files), npm's `lib`
directory (135 JavaScript files) and 14 C headers (`sqlite3.h`, `zlib.h`,
curl's); it produced 6,439 nodes, 6,154 edges and 16,469 references.

### Graph update of one file

In process, the 25.4 ms split as tree-sitter parsing about 10.5 ms, query
matching about 6 ms, the graph write about 6 ms and the rest (reading,
hashing, building the graph) about 2 ms. A cold edit hook also compiles
the language's tags query, which costs (in ms) C 10.8, C++ 69.9, Python
9.0, TypeScript 85.1, TSX 83.9, JavaScript 28.8, Rust 17.6. Most of that
comes from the query's patterns: a one-pattern query compiles in 1 to
12 ms per grammar.

## What the hook does to stay within budget

- Pass-through never compiles a regular expression. The store, the
  registered classifiers and the exemption patterns are built on the first
  trim, and a rule's `except_command` on the first output over the
  threshold; tool-name globs of the forms `*`, `name` and `prefix*` are matched
  without a regex. Compiling the first regex of a process costs about a
  millisecond.
- Full-text indexing is deferred to the next search. Indexing 1 MB into the
  word and trigram FTS5 tables took about 400 ms.
- Signals are stored one row per output, kind and severity instead of one
  row per line (5,500 rows for a 1 MB cargo log took 7.5 ms).
- Each classifier's patterns form one `RegexSet`. Outputs of 4,096 lines or
  more are classified on several threads (`output.parallel_min_lines`,
  `output.max_threads`), with classifiers rather than line ranges spread
  over the threads: each automaton then warms its caches once. Splitting by
  line ranges was 3 ms faster in process but slower in a cold process,
  which is what a hook runs in. The classifiers are compiled in parallel.
- Searches order by FTS5's own `rank` or by rowid, so no sorter runs and
  `highlight()` / `snippet()` run for the returned rows only.

- Tags queries compile on first use; their version comes from the query
  text, so a file whose hash is unchanged is skipped without compiling
  (a cold edit hook on an unchanged file went from 25 ms to 5 ms), and an
  edit hook builds only the edited file's extractor.
- Graph building finds parents and owners with sorted sweeps and maps
  instead of nested scans (output verified identical).

Rejected after measurement: ASCII-only word boundaries in the built-in
patterns (no change in compile or match time), stripping the binary (no
change in start-up time), and skipping SQLite's checkpoint when the
connection closes (the WAL then grows without bound; a cold 1 MB trim rose
to 220 ms).
