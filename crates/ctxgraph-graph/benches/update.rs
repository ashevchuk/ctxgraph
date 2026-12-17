//! Design section 8: updating the graph for one edited file of up to 2,000
//! lines within 20 ms (extraction plus store write).

use std::fmt::Write as _;
use std::hint::black_box;
use std::path::Path;

use criterion::{Criterion, criterion_group, criterion_main};
use ctxgraph_core::traits::Extractor;
use ctxgraph_graph::builtin;
use ctxgraph_graph::index::{FileOutcome, IndexOptions, Indexer};
use ctxgraph_store::{SqliteGraphStore, StoreOptions};

/// A Rust file of `lines` lines: a struct with methods and free functions
/// that call each other, like ordinary application code.
pub fn rust_source(lines: usize, variant: usize) -> String {
    let mut out = String::from(
        "use crate::util::helper;\n\npub struct Engine {\n    count: usize,\n}\n\nimpl Engine {\n",
    );
    let mut i = 0;
    while out.lines().count() < lines / 2 {
        writeln!(out, "    pub fn step_{i}(&mut self, value: usize) -> usize {{\n        self.count += value + {variant};\n        helper(self.count);\n        self.count\n    }}\n").unwrap();
        i += 1;
    }
    out.push_str("}\n\n");
    let mut j = 0;
    while out.lines().count() < lines {
        writeln!(out, "pub fn free_{j}(input: &str) -> usize {{\n    let parts: Vec<&str> = input.split(',').collect();\n    free_{}(input) + parts.len()\n}}\n", j + 1).unwrap();
        j += 1;
    }
    out
}

fn update_one_file(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let file = root.join("src/engine.rs");
    let versions = [rust_source(2000, 0), rust_source(2000, 1)];
    assert!(versions[0].lines().count() >= 2000);

    let store =
        SqliteGraphStore::open(&dir.path().join("graph.sqlite"), &StoreOptions::default()).unwrap();
    let extractor: Box<dyn Extractor> = Box::new(builtin("rust").unwrap().unwrap());
    let indexer = Indexer::new(
        &root,
        &store,
        vec![extractor],
        IndexOptions {
            max_file_bytes: 1 << 20,
            max_mean_line_bytes: 500,
        },
    );
    std::fs::write(&file, &versions[0]).unwrap();
    assert_eq!(indexer.update_file(&file).unwrap(), FileOutcome::Extracted);

    let mut turn = 0usize;
    let mut group = c.benchmark_group("update");
    group.sample_size(50);
    group.bench_function("2,000-line Rust file: read, hash, extract, replace", |b| {
        b.iter(|| {
            turn += 1;
            std::fs::write(&file, &versions[turn % 2]).unwrap();
            let outcome = indexer
                .update_file(black_box(Path::new("src/engine.rs")))
                .unwrap();
            assert_eq!(outcome, FileOutcome::Extracted);
        });
    });
    group.finish();
}

criterion_group!(benches, update_one_file);
criterion_main!(benches);
