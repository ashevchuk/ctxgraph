//! Design section 8: a full-text search returning 10 hits within 5 ms.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ctxgraph_core::output::{Chunk, LineRange, NewSource, SearchMode, SearchQuery, SourceMeta};
use ctxgraph_core::traits::OutputStore;
use ctxgraph_store::{SqliteOutputStore, StoreOptions};

const SOURCES: usize = 200;
const CHUNK_LINES: usize = 40;

fn chunks(text: &str) -> Vec<Chunk> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = Vec::new();
    let (mut byte, mut line) = (0usize, 1u64);
    for (index, group) in (0u32..).zip(lines.chunks(CHUNK_LINES)) {
        let len: usize = group.iter().map(|l| l.len()).sum();
        let count = group.len() as u64;
        out.push(Chunk {
            index,
            lines: LineRange {
                first: line,
                last: line + count - 1,
            },
            bytes: byte..byte + len,
        });
        byte += len;
        line += count;
    }
    out
}

fn filled_store(dir: &std::path::Path) -> SqliteOutputStore {
    let store =
        SqliteOutputStore::open(&dir.join("bench.sqlite"), &StoreOptions::default()).unwrap();
    let logs_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/logs");
    let mut logs: Vec<String> = std::fs::read_dir(&logs_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "log"))
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect();
    logs.sort();
    let corpus = logs.concat().repeat(4);
    let chunked = chunks(&corpus);
    for i in 0..SOURCES {
        store
            .put(&NewSource {
                meta: SourceMeta {
                    host: "claude-code".into(),
                    session_id: format!("s{}", i % 10),
                    project_root: None,
                    tool_name: "Bash".into(),
                    tool_input: "{}".into(),
                    created_unix_ms: 0,
                },
                text: &corpus,
                chunks: &chunked,
                signals: &[],
            })
            .unwrap();
    }
    store
}

fn search(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let store = filled_store(dir.path());
    let stats = store.stats().unwrap();
    eprintln!(
        "corpus: {} sources, {} chunks, {} bytes",
        stats.sources, stats.chunks, stats.stored_bytes
    );

    let mut group = c.benchmark_group("search");
    for (name, text, mode) in [
        ("words, 10 hits", "cannot add", SearchMode::Words),
        ("substring, 10 hits", "src/parser.rs", SearchMode::Substring),
        ("auto, 10 hits", "assertion failed", SearchMode::Auto),
    ] {
        let query = SearchQuery {
            text: text.into(),
            mode,
            source: None,
            session_id: None,
            limit: 10,
        };
        assert_eq!(store.search(&query).unwrap().len(), 10, "{name}");
        group.bench_function(name, |b| {
            b.iter(|| store.search(black_box(&query)).unwrap());
        });
    }
    group.finish();
}

criterion_group!(benches, search);
criterion_main!(benches);
