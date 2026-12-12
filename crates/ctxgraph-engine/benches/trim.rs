//! Design section 8: trimming a 1 MB log, including storing it and
//! rendering the manifest, within 30 ms.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ctxgraph_core::config::Config;
use ctxgraph_core::event::HookKind;
use ctxgraph_core::traits::OutputStore;
use ctxgraph_engine::{Engine, HookContext, Registries};
use ctxgraph_store::{SqliteOutputStore, StoreOptions};

const TARGET_BYTES: usize = 1024 * 1024;

fn one_megabyte_log() -> String {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/logs/cargo-test.log");
    let log = std::fs::read_to_string(path).unwrap();
    log.repeat(TARGET_BYTES / log.len() + 1)
}

fn trim_one_megabyte(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("bench.sqlite");
    let engine = Engine::assemble(
        &Config::default(),
        Registries::with_builtins(),
        "claude-code",
        Box::new(move || {
            Ok(
                Box::new(SqliteOutputStore::open(&db, &StoreOptions::default())?)
                    as Box<dyn OutputStore>,
            )
        }),
    )
    .unwrap();
    engine.prepare().unwrap();
    let payload = serde_json::json!({
        "session_id": "bench", "cwd": "/work", "tool_name": "Bash",
        "tool_input": {"command": "cargo test", "description": "Run tests"},
        "tool_response": {"stdout": one_megabyte_log(), "stderr": "", "interrupted": false, "isImage": false}
    })
    .to_string()
    .into_bytes();

    let mut group = c.benchmark_group("trim");
    group.sample_size(30);
    group.bench_function(
        "1 MB cargo log: decode, classify, store, select, render",
        |b| {
            b.iter(|| {
                let out = engine
                    .handle(
                        HookKind::PostToolUse,
                        black_box(&payload),
                        &HookContext::default(),
                    )
                    .unwrap();
                assert!(out.is_some());
            });
        },
    );
    group.finish();
}

criterion_group!(benches, trim_one_megabyte);
criterion_main!(benches);
