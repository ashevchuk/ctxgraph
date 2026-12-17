use std::path::{Path, PathBuf};

use ctxgraph_core::output::{
    Chunk, LineRange, NewSource, PurgeScope, SearchMode, SearchQuery, SourceId, SourceMeta,
};
use ctxgraph_core::signal::{LineSignal, Severity, Signal, SignalKind};
use ctxgraph_core::traits::OutputStore;
use ctxgraph_store::{SqliteOutputStore, StoreOptions, checkpoint, checkpoint_due};

const LOG: &str = "\
   Compiling demo v0.1.0
warning: unused variable: `count`
  --> src/main.rs:4:9
error[E0308]: mismatched types
  --> src/parser/tokenize.rs:17:5
The build failed while compiling dependencies
error: could not compile `demo`
";

fn open(dir: &Path) -> SqliteOutputStore {
    SqliteOutputStore::open(&dir.join("db/output.sqlite"), &StoreOptions::default()).unwrap()
}

fn meta(session: &str, project: &str) -> SourceMeta {
    SourceMeta {
        host: "claude-code".into(),
        session_id: session.into(),
        project_root: Some(PathBuf::from(project)),
        tool_name: "Bash".into(),
        tool_input: r#"{"command":"cargo build"}"#.into(),
        created_unix_ms: 1_700_000_000_000,
    }
}

/// Splits `text` into chunks of `lines_per_chunk` lines.
fn chunks(text: &str, lines_per_chunk: usize) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut line = 1u64;
    let all: Vec<&str> = text.split_inclusive('\n').collect();
    for (index, group) in all.chunks(lines_per_chunk).enumerate() {
        let len: usize = group.iter().map(|l| l.len()).sum();
        let count = group.len() as u64;
        chunks.push(Chunk {
            index: u32::try_from(index).unwrap(),
            lines: LineRange {
                first: line,
                last: line + count - 1,
            },
            bytes: start..start + len,
        });
        start += len;
        line += count;
    }
    chunks
}

fn put(store: &SqliteOutputStore, text: &str, session: &str, project: &str) -> SourceId {
    let chunks = chunks(text, 3);
    let signals = [LineSignal {
        line: 4,
        signal: Signal {
            kind: SignalKind::Error,
            severity: Severity::Error,
        },
    }];
    store
        .put(&NewSource {
            meta: meta(session, project),
            text,
            chunks: &chunks,
            signals: &signals,
        })
        .unwrap()
}

fn query(text: &str, mode: SearchMode) -> SearchQuery {
    SearchQuery {
        text: text.into(),
        mode,
        source: None,
        session_id: None,
        limit: 10,
    }
}

#[test]
fn opening_an_empty_location_migrates_to_the_current_schema() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let stats = store.stats().unwrap();
    assert_eq!((stats.sources, stats.chunks, stats.stored_bytes), (0, 0, 0));
    drop(store);

    let conn = rusqlite::Connection::open(dir.path().join("db/output.sqlite")).unwrap();
    let version: u32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert!(version >= 1);
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");

    // Reopening an up-to-date database applies nothing and keeps data.
    let store = open(dir.path());
    put(&store, LOG, "s1", "/p");
    drop(store);
    assert_eq!(open(dir.path()).stats().unwrap().sources, 1);
}

#[test]
fn a_database_from_a_newer_build_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(dir.path()));
    let path = dir.path().join("db/output.sqlite");
    rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 999)
        .unwrap();
    let err = SqliteOutputStore::open(&path, &StoreOptions::default()).unwrap_err();
    assert!(err.to_string().contains("newer"), "{err}");
}

#[test]
fn put_then_read_metadata_line_ranges_and_stats() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let id = put(&store, LOG, "s1", "/p");

    let meta = store.meta(&id).unwrap().unwrap();
    assert_eq!(meta.session_id, "s1");
    assert_eq!(meta.project_root, Some(PathBuf::from("/p")));
    assert_eq!(store.meta(&SourceId("12345".into())).unwrap(), None);

    // Range crossing a chunk boundary (chunks hold 3 lines).
    let lines = store.lines(&id, LineRange { first: 2, last: 5 }).unwrap();
    assert_eq!(
        lines,
        vec![
            "warning: unused variable: `count`",
            "  --> src/main.rs:4:9",
            "error[E0308]: mismatched types",
            "  --> src/parser/tokenize.rs:17:5",
        ]
    );
    // Ranges past the end are clamped.
    let tail = store
        .lines(
            &id,
            LineRange {
                first: 7,
                last: 100,
            },
        )
        .unwrap();
    assert_eq!(tail, vec!["error: could not compile `demo`"]);

    let stats = store.stats().unwrap();
    assert_eq!(stats.sources, 1);
    assert_eq!(stats.chunks, 3);
    assert_eq!(stats.stored_bytes, LOG.len() as u64);
}

#[test]
fn word_search_uses_stemming_and_reports_the_matching_line() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let id = put(&store, LOG, "s1", "/p");

    // "fails" matches "failed" only through the porter stemmer.
    let hits = store.search(&query("fails", SearchMode::Words)).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, id);
    assert_eq!(hits[0].lines, LineRange { first: 6, last: 6 });
    assert!(hits[0].snippet.contains("failed"), "{}", hits[0].snippet);

    // A substring inside a word is not a word match.
    assert_eq!(
        store.search(&query("okeniz", SearchMode::Words)).unwrap(),
        Vec::new()
    );
}

#[test]
fn substring_search_finds_paths_and_partial_identifiers() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    put(&store, LOG, "s1", "/p");

    let hits = store
        .search(&query("parser/tokeniz", SearchMode::Substring))
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].lines, LineRange { first: 5, last: 5 });

    // Too short for the trigram index.
    assert_eq!(
        store.search(&query("pa", SearchMode::Substring)).unwrap(),
        Vec::new()
    );
}

#[test]
fn auto_search_falls_back_to_substrings_and_does_not_duplicate_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    put(&store, LOG, "s1", "/p");

    let hits = store.search(&query("okeniz", SearchMode::Auto)).unwrap();
    assert_eq!(hits.len(), 1);

    // Matches in both indexes are reported once.
    let hits = store
        .search(&query("mismatched", SearchMode::Auto))
        .unwrap();
    assert_eq!(hits.len(), 1);
}

#[test]
fn fts_syntax_in_queries_is_taken_literally() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    put(&store, "a \"quoted\" AND NOT thing(x)\n", "s1", "/p");

    for text in ["\"quoted\"", "AND NOT", "thing(x)", "NEAR(", "*"] {
        let result = store.search(&query(text, SearchMode::Auto));
        assert!(result.is_ok(), "{text}: {result:?}");
    }
    assert_eq!(
        store
            .search(&query("thing(x)", SearchMode::Substring))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn search_filters_by_source_and_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let first = put(&store, LOG, "s1", "/p");
    put(&store, LOG, "s2", "/p");

    assert_eq!(
        store
            .search(&query("mismatched", SearchMode::Auto))
            .unwrap()
            .len(),
        2
    );

    let mut by_source = query("mismatched", SearchMode::Auto);
    by_source.source = Some(first.clone());
    let hits = store.search(&by_source).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, first);

    let mut by_session = query("mismatched", SearchMode::Auto);
    by_session.session_id = Some("s2".into());
    let hits = store.search(&by_session).unwrap();
    assert_eq!(hits.len(), 1);
    assert_ne!(hits[0].source, first);
}

#[test]
fn purge_by_source_session_project_and_all_removes_search_entries() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let a = put(&store, LOG, "s1", "/p1");
    put(&store, LOG, "s1", "/p1");
    put(&store, LOG, "s2", "/p1");
    put(&store, LOG, "s3", "/p2");
    put(&store, LOG, "s4", "/p3");
    let count = |store: &SqliteOutputStore| {
        store
            .search(&query("mismatched", SearchMode::Auto))
            .unwrap()
            .len()
    };
    assert_eq!(count(&store), 5);

    assert_eq!(store.purge(&PurgeScope::Source(a.clone())).unwrap(), 1);
    assert_eq!(store.meta(&a).unwrap(), None);
    assert_eq!(
        store.lines(&a, LineRange { first: 1, last: 9 }).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(count(&store), 4);

    assert_eq!(store.purge(&PurgeScope::Session("s1".into())).unwrap(), 1);
    assert_eq!(count(&store), 3);

    assert_eq!(store.purge(&PurgeScope::Project("/p1".into())).unwrap(), 1);
    assert_eq!(count(&store), 2);

    assert_eq!(store.purge(&PurgeScope::All).unwrap(), 2);
    assert_eq!(count(&store), 0);
    let stats = store.stats().unwrap();
    assert_eq!((stats.sources, stats.chunks), (0, 0));
}

#[test]
fn chunk_with_invalid_byte_range_is_rejected_without_partial_write() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let bad = [Chunk {
        index: 0,
        lines: LineRange { first: 1, last: 1 },
        bytes: 0..10_000,
    }];
    let result = store.put(&NewSource {
        meta: meta("s1", "/p"),
        text: "short\n",
        chunks: &bad,
        signals: &[],
    });
    assert!(result.is_err());
    assert_eq!(store.stats().unwrap().sources, 0);
}

#[test]
fn invalid_source_id_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    assert!(store.meta(&SourceId("abc".into())).is_err());
}

#[cfg(unix)]
#[test]
fn created_directory_and_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    put(&store, LOG, "s1", "/p");

    let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dir.path().join("db")), 0o700);
    assert_eq!(mode(dir.path().join("db/output.sqlite")), 0o600);
    assert_eq!(mode(dir.path().join("db/output.sqlite-wal")), 0o600);
    assert_eq!(mode(dir.path().join("db/output.sqlite-shm")), 0o600);
}

#[cfg(unix)]
#[test]
fn existing_directory_permissions_are_left_alone() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    SqliteOutputStore::open(&dir.path().join("output.sqlite"), &StoreOptions::default()).unwrap();
    let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
}

fn fts_integrity_ok(db: &Path) -> bool {
    let conn = rusqlite::Connection::open(db).unwrap();
    ["chunks_words", "chunks_trigram"].iter().all(|table| {
        conn.execute(
            &format!("INSERT INTO {table} ({table}, rank) VALUES ('integrity-check', 1)"),
            [],
        )
        .is_ok()
    })
}

#[test]
fn purging_unindexed_outputs_keeps_the_indexes_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db/output.sqlite");
    let store = open(dir.path());
    let indexed = put(&store, LOG, "s1", "/p");
    store
        .search(&query("mismatched", SearchMode::Auto))
        .unwrap();
    let unindexed = put(&store, LOG, "s2", "/p");

    assert_eq!(store.purge(&PurgeScope::Source(unindexed)).unwrap(), 1);
    assert!(fts_integrity_ok(&db));
    let hits = store
        .search(&query("mismatched", SearchMode::Auto))
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, indexed);
    assert!(fts_integrity_ok(&db));
}

#[test]
fn outputs_are_indexed_by_the_next_search_unless_configured_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let deferred = open(dir.path());
    put(&deferred, LOG, "s1", "/p");
    assert_eq!(deferred.index_pending().unwrap(), 3);
    assert_eq!(deferred.index_pending().unwrap(), 0);

    let eager_dir = tempfile::tempdir().unwrap();
    let eager = SqliteOutputStore::open(
        &eager_dir.path().join("db.sqlite"),
        &StoreOptions {
            index_on_write: true,
            ..StoreOptions::default()
        },
    )
    .unwrap();
    put(&eager, LOG, "s1", "/p");
    assert_eq!(eager.index_pending().unwrap(), 0);
    assert_eq!(
        eager
            .search(&query("mismatched", SearchMode::Words))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn substring_search_returns_the_newest_output_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    put(&store, LOG, "s1", "/p");
    let newest = put(&store, LOG, "s2", "/p");
    let hits = store
        .search(&query("parser/tokeniz", SearchMode::Substring))
        .unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].source, newest);
}

#[test]
fn signals_are_stored_grouped_by_kind_and_severity() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let chunks = chunks(LOG, 3);
    let signal = |line, kind, severity| LineSignal {
        line,
        signal: Signal { kind, severity },
    };
    let signals = [
        signal(6, SignalKind::Error, Severity::Error),
        signal(4, SignalKind::Error, Severity::Error),
        signal(2, SignalKind::Warning, Severity::Warning),
    ];
    store
        .put(&NewSource {
            meta: meta("s1", "/p"),
            text: LOG,
            chunks: &chunks,
            signals: &signals,
        })
        .unwrap();
    drop(store);
    let conn = rusqlite::Connection::open(dir.path().join("db/output.sqlite")).unwrap();
    let rows: Vec<(String, String, String, i64)> = conn
        .prepare("SELECT kind, severity, lines, count FROM signal_lines ORDER BY kind")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        rows,
        vec![
            ("error".into(), "error".into(), "4,6".into(), 2),
            ("warning".into(), "warning".into(), "2".into(), 1),
        ]
    );
}

/// Hooks for parallel tool calls can open a new database at the same time;
/// each must see the schema migrated exactly once.
#[test]
fn concurrent_first_opens_migrate_once() {
    for _ in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db/output.sqlite");
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        SqliteOutputStore::open(&path, &StoreOptions::default()).map(|_| ())
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap().unwrap();
            }
        });
    }
}

#[test]
fn a_range_open_to_the_largest_line_number_reads_to_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let id = put(&store, LOG, "s1", "/p");
    let all = store
        .lines(
            &id,
            LineRange {
                first: 1,
                last: u64::MAX,
            },
        )
        .unwrap();
    assert_eq!(all, LOG.lines().collect::<Vec<_>>());
    let past_the_end = store
        .lines(
            &id,
            LineRange {
                first: u64::MAX,
                last: u64::MAX,
            },
        )
        .unwrap();
    assert_eq!(past_the_end, Vec::<String>::new());
}

#[test]
fn outputs_of_a_session_come_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let first = put(&store, LOG, "s1", "/p");
    put(&store, LOG, "s2", "/p");
    let second = put(&store, "one line\n", "s1", "/p");
    let outputs = store.session_outputs("s1").unwrap();
    let summary: Vec<_> = outputs
        .iter()
        .map(|o| (&o.id, o.total_lines, o.total_bytes))
        .collect();
    assert_eq!(summary, [(&second, 1, 9), (&first, 7, LOG.len() as u64)]);
    assert_eq!(outputs[0].meta, meta("s1", "/p"));
    assert_eq!(store.session_outputs("s3").unwrap(), Vec::new());
}

#[test]
fn a_checkpoint_lets_the_log_start_anew() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db/output.sqlite");
    let log_bytes = || {
        std::fs::metadata(dir.path().join("db/output.sqlite-wal"))
            .unwrap()
            .len()
    };
    let store = open(dir.path());
    let small = StoreOptions {
        checkpoint_wal_kib: 64,
        ..StoreOptions::default()
    };
    assert!(!checkpoint_due(&dir.path().join("missing.sqlite"), &small));
    while !checkpoint_due(&path, &small) {
        put(&store, LOG, "s1", "/p");
    }
    let before = log_bytes();
    checkpoint(&path, &small).unwrap();
    put(&store, LOG, "s1", "/p");
    assert!(log_bytes() < before, "{} of {before}", log_bytes());
    assert!(!checkpoint_due(&path, &small));
}
