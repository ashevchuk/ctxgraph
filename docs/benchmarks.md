# Benchmarks

Budgets come from design section 8. Measured on 2026-12-12: AMD FX-9590
(8 cores), Linux 7.3, Rust 1.100, release profile (LTO), machine load
average about 2.

## How to run

```sh
cargo bench -p ctxgraph-cli --bench hook_process   # process-level, fails over budget
cargo bench -p ctxgraph-engine --bench trim         # criterion
cargo bench -p ctxgraph-store --bench search        # criterion
```

`hook_process` spawns the release binary 200 times per case with a fresh
payload on stdin and exits non-zero when the pass-through p95 exceeds its
budget. Criterion cannot time a child process from spawn to exit, so this
harness is plain Rust.

## Results

| Operation | Measured | Budget | Status |
|---|---|---|---|
| Process baseline: `ctxgraph --version` | p50 2.4 ms, p95 3.7 ms | (reference) | |
| Hook pass-through, small output, start to exit | p50 2.9 ms, p95 4.6 to 5.1 ms over four runs | p95 ≤ 5 ms | at the limit |
| Trim 1 MB log incl. store and manifest, in process (`trim`) | 24.8 ms | ≤ 30 ms | met |
| Trim 1 MB log, cold process start to exit | p50 44.8 ms, p95 48.8 ms | (see below) | |
| FTS search, 10 hits, words (`search`) | 2.05 ms | ≤ 5 ms | met |
| FTS search, 10 hits, substring | 1.35 ms | ≤ 5 ms | met |
| FTS search, 10 hits, auto | 3.38 ms | ≤ 5 ms | met |

The search corpus is 200 stored outputs of about 47 KB each (9.5 MB, 6,400
chunks) built from `fixtures/logs/`.

The hook's own work above the process baseline is about 0.5 ms at p50; the
spread of the pass-through p95 around 5 ms comes from process start-up on a
loaded machine, which the baseline shows as well.

A cold 1 MB trim adds to the in-process figure the process start, reading
1 MB from stdin, opening the database and compiling the classifier patterns
(built in parallel, about 1 ms). Design section 8 does not say whether the
30 ms trim budget is per process or in process; the in-process figure meets
it, the cold-process one does not.

## What the hook does to stay within budget

- Pass-through never compiles a regular expression. The store, the
  registered classifiers and the exemption patterns are built on the first
  trim; tool-name globs of the forms `*`, `name` and `prefix*` are matched
  without a regex. Compiling the first regex of a process costs about a
  millisecond.
- Full-text indexing is deferred to the next search. Indexing 1 MB into the
  word and trigram FTS5 tables took about 400 ms.
- Signals are stored one row per output, kind and severity instead of one
  row per line (5,500 rows for a 1 MB cargo log took 7.5 ms).
- Each classifier's patterns form one `RegexSet`, and outputs of 4,096 lines
  or more are classified on several threads (`output.parallel_min_lines`,
  `output.max_threads`).
- Searches order by FTS5's own `rank` or by rowid, so no sorter runs and
  `highlight()` / `snippet()` run for the returned rows only.

Rejected after measurement: ASCII-only word boundaries in the built-in
patterns (no change in compile or match time) and stripping the binary (no
change in start-up time).
