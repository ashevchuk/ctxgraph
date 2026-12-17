//! [`OutputStore`] on SQLite.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ctxgraph_core::output::{
    LineRange, NewSource, PurgeScope, SearchHit, SearchMode, SearchQuery, SourceId, SourceMeta,
    StoreStats, StoredOutput,
};
use ctxgraph_core::signal::Severity;
use ctxgraph_core::traits::OutputStore;
use rusqlite::{Connection, OptionalExtension, params};

use crate::open::{StoreOptions, open_database};
use crate::{sql_int, storage_error};

/// The trigram tokenizer cannot match anything shorter.
const MIN_SUBSTRING_CHARS: usize = 3;
const SNIPPET_TOKENS: u32 = 16;
/// Marks the start of a match in `highlight()` output; a control character
/// that does not occur in normal tool output.
const MATCH_MARK: char = '\u{1}';

#[derive(Debug, Clone, Copy)]
enum FtsTable {
    Words,
    Trigram,
}

impl FtsTable {
    fn name(self) -> &'static str {
        match self {
            Self::Words => "chunks_words",
            Self::Trigram => "chunks_trigram",
        }
    }
}

/// Output storage in one SQLite database file.
#[derive(Debug)]
pub struct SqliteOutputStore {
    conn: Connection,
    index_on_write: bool,
}

impl SqliteOutputStore {
    pub fn open(path: &Path, options: &StoreOptions) -> ctxgraph_core::Result<Self> {
        Ok(Self {
            conn: open_database(path, options)?,
            index_on_write: options.index_on_write,
        })
    }

    /// Adds chunks stored since the last call to the full-text indexes and
    /// returns how many there were.
    pub fn index_pending(&self) -> ctxgraph_core::Result<u64> {
        let pending: bool = self
            .conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM chunks WHERE indexed = 0)",
                [],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        if !pending {
            return Ok(0);
        }
        let tx = self.conn.unchecked_transaction().map_err(storage_error)?;
        let indexed = index_unindexed(&tx)?;
        tx.commit().map_err(storage_error)?;
        Ok(indexed)
    }

    fn fts_search(
        &self,
        table: FtsTable,
        fts_query: &str,
        query: &SearchQuery,
        limit: usize,
    ) -> ctxgraph_core::Result<Vec<(i64, SearchHit)>> {
        let name = table.name();
        // Words rank by bm25 (`rank`, lower is better); substrings return
        // the newest matches. Both orders are produced by FTS5 itself, so no
        // sorter runs, the scan stops at the limit, and highlight() and
        // snippet() run for the returned rows only.
        let (order, score) = match table {
            FtsTable::Words => (format!("{name}.rank"), format!("-{name}.rank")),
            FtsTable::Trigram => (format!("{name}.rowid DESC"), format!("{name}.rowid")),
        };
        let sql = format!(
            "SELECT c.id, c.source_id, c.first_line,
                    highlight({name}, 0, char(1), ''),
                    snippet({name}, 0, '', '', '…', {SNIPPET_TOKENS}), {score}
             FROM {name}
             JOIN chunks c ON c.id = {name}.rowid
             JOIN sources s ON s.id = c.source_id
             WHERE {name} MATCH ?1
               AND (?2 IS NULL OR c.source_id = ?2)
               AND (?3 IS NULL OR s.session_id = ?3)
             ORDER BY {order}
             LIMIT ?4"
        );
        let source = query.source.as_ref().map(parse_source_id).transpose()?;
        let limit = sql_int(limit);
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params![fts_query, source, query.session_id, limit], |row| {
                let chunk_id: i64 = row.get(0)?;
                let source_id: i64 = row.get(1)?;
                let first_line: u64 = row.get(2)?;
                let text: String = row.get(3)?;
                let snippet: String = row.get(4)?;
                let score: f64 = row.get(5)?;
                Ok((chunk_id, source_id, first_line, text, snippet, score))
            })
            .map_err(storage_error)?;
        rows.map(|row| {
            let (chunk_id, source_id, first_line, highlighted, snippet, score) =
                row.map_err(storage_error)?;
            let line = first_matching_line(&highlighted, first_line);
            Ok((
                chunk_id,
                SearchHit {
                    source: SourceId(source_id.to_string()),
                    lines: LineRange {
                        first: line,
                        last: line,
                    },
                    snippet,
                    score,
                },
            ))
        })
        .collect()
    }
}

/// Reads the first six columns of a query in the order of [`SourceMeta`].
fn source_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<SourceMeta> {
    Ok(SourceMeta {
        host: row.get(0)?,
        session_id: row.get(1)?,
        project_root: row.get::<_, Option<String>>(2)?.map(PathBuf::from),
        tool_name: row.get(3)?,
        tool_input: row.get(4)?,
        created_unix_ms: row.get(5)?,
    })
}

impl OutputStore for SqliteOutputStore {
    fn put(&self, source: &NewSource<'_>) -> ctxgraph_core::Result<SourceId> {
        let tx = self.conn.unchecked_transaction().map_err(storage_error)?;
        let meta = &source.meta;
        tx.execute(
            "INSERT INTO sources (host, session_id, project_root, tool_name, tool_input,
                                  created_unix_ms, total_lines, total_bytes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                meta.host,
                meta.session_id,
                meta.project_root.as_deref().map(path_text),
                meta.tool_name,
                meta.tool_input,
                meta.created_unix_ms,
                source.text.lines().count(),
                source.text.len(),
            ],
        )
        .map_err(storage_error)?;
        let id = tx.last_insert_rowid();

        {
            let mut insert_chunk = tx
                .prepare_cached(
                    "INSERT INTO chunks (source_id, idx, first_line, last_line, text, indexed)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0)",
                )
                .map_err(storage_error)?;
            for chunk in source.chunks {
                let text = source.text.get(chunk.bytes.clone()).ok_or_else(|| {
                    storage_error(format!(
                        "chunk {} byte range {:?} is not valid for the text",
                        chunk.index, chunk.bytes
                    ))
                })?;
                insert_chunk
                    .execute(params![
                        id,
                        chunk.index,
                        chunk.lines.first,
                        chunk.lines.last,
                        text
                    ])
                    .map_err(storage_error)?;
            }

            let mut groups: BTreeMap<(String, &'static str), Vec<u64>> = BTreeMap::new();
            for signal in source.signals {
                groups
                    .entry((
                        signal.signal.kind.to_string(),
                        severity_name(signal.signal.severity),
                    ))
                    .or_default()
                    .push(signal.line);
            }
            let mut insert_group = tx
                .prepare_cached(
                    "INSERT INTO signal_lines (source_id, kind, severity, lines, count)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(storage_error)?;
            for ((kind, severity), mut lines) in groups {
                lines.sort_unstable();
                let list = lines
                    .iter()
                    .map(u64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                insert_group
                    .execute(params![id, kind, severity, list, lines.len()])
                    .map_err(storage_error)?;
            }
        }

        if self.index_on_write {
            index_unindexed(&tx)?;
        }
        tx.commit().map_err(storage_error)?;
        Ok(SourceId(id.to_string()))
    }

    fn meta(&self, source: &SourceId) -> ctxgraph_core::Result<Option<SourceMeta>> {
        let id = parse_source_id(source)?;
        self.conn
            .query_row(
                "SELECT host, session_id, project_root, tool_name, tool_input, created_unix_ms
                 FROM sources WHERE id = ?1",
                [id],
                source_meta,
            )
            .optional()
            .map_err(storage_error)
    }

    fn session_outputs(&self, session_id: &str) -> ctxgraph_core::Result<Vec<StoredOutput>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT host, session_id, project_root, tool_name, tool_input, created_unix_ms,
                        id, total_lines, total_bytes
                 FROM sources WHERE session_id = ?1 ORDER BY id DESC",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([session_id], |row| {
                Ok(StoredOutput {
                    id: SourceId(row.get::<_, i64>(6)?.to_string()),
                    meta: source_meta(row)?,
                    total_lines: row.get(7)?,
                    total_bytes: row.get(8)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    fn search(&self, query: &SearchQuery) -> ctxgraph_core::Result<Vec<SearchHit>> {
        self.index_pending()?;
        let words = words_query(&query.text);
        let substring = substring_query(&query.text);
        let mut hits: Vec<(i64, SearchHit)> = Vec::new();

        if matches!(query.mode, SearchMode::Auto | SearchMode::Words)
            && let Some(fts) = &words
        {
            hits = self.fts_search(FtsTable::Words, fts, query, query.limit)?;
        }
        if matches!(query.mode, SearchMode::Auto | SearchMode::Substring)
            && hits.len() < query.limit
            && let Some(fts) = &substring
        {
            let more = self.fts_search(FtsTable::Trigram, fts, query, query.limit)?;
            for (chunk_id, hit) in more {
                if hits.len() == query.limit {
                    break;
                }
                if hits.iter().all(|(seen, _)| *seen != chunk_id) {
                    hits.push((chunk_id, hit));
                }
            }
        }
        Ok(hits.into_iter().map(|(_, hit)| hit).collect())
    }

    fn lines(&self, source: &SourceId, range: LineRange) -> ctxgraph_core::Result<Vec<String>> {
        let id = parse_source_id(source)?;
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT first_line, text FROM chunks
                 WHERE source_id = ?1 AND last_line >= ?2 AND first_line <= ?3
                 ORDER BY first_line",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map(
                params![id, sql_int(range.first), sql_int(range.last)],
                |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(storage_error)?;
        let mut lines = Vec::new();
        for row in rows {
            let (first_line, text) = row.map_err(storage_error)?;
            lines.extend(
                (first_line..)
                    .zip(text.lines())
                    .filter(|(number, _)| (range.first..=range.last).contains(number))
                    .map(|(_, line)| line.to_owned()),
            );
        }
        Ok(lines)
    }

    fn stats(&self) -> ctxgraph_core::Result<StoreStats> {
        self.conn
            .query_row(
                "SELECT (SELECT count(*) FROM sources),
                        (SELECT count(*) FROM chunks),
                        (SELECT coalesce(sum(length(CAST(text AS BLOB))), 0) FROM chunks)",
                [],
                |row| {
                    Ok(StoreStats {
                        sources: row.get(0)?,
                        chunks: row.get(1)?,
                        stored_bytes: row.get(2)?,
                    })
                },
            )
            .map_err(storage_error)
    }

    fn purge(&self, scope: &PurgeScope) -> ctxgraph_core::Result<u64> {
        let removed = match scope {
            PurgeScope::Source(source) => self.conn.execute(
                "DELETE FROM sources WHERE id = ?1",
                [parse_source_id(source)?],
            ),
            PurgeScope::Session(session) => self
                .conn
                .execute("DELETE FROM sources WHERE session_id = ?1", [session]),
            PurgeScope::Project(root) => self.conn.execute(
                "DELETE FROM sources WHERE project_root = ?1",
                [path_text(root)],
            ),
            PurgeScope::All => self.conn.execute("DELETE FROM sources", []),
        }
        .map_err(storage_error)?;
        Ok(removed as u64)
    }
}

/// Indexes every unindexed chunk; the caller holds the transaction.
fn index_unindexed(conn: &Connection) -> ctxgraph_core::Result<u64> {
    conn.execute_batch(
        "INSERT INTO chunks_words (rowid, text) SELECT id, text FROM chunks WHERE indexed = 0;
         INSERT INTO chunks_trigram (rowid, text) SELECT id, text FROM chunks WHERE indexed = 0;",
    )
    .map_err(storage_error)?;
    let updated = conn
        .execute("UPDATE chunks SET indexed = 1 WHERE indexed = 0", [])
        .map_err(storage_error)?;
    Ok(updated as u64)
}

fn parse_source_id(source: &SourceId) -> ctxgraph_core::Result<i64> {
    source
        .0
        .parse()
        .map_err(|_| storage_error(format!("invalid source id {:?}", source.0)))
}

/// Paths are stored as text; non-UTF-8 bytes are replaced.
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Error => "error",
        Severity::Fatal => "fatal",
    }
}

/// Every word must occur. Each word is quoted so FTS5 operators in user text
/// are taken literally.
fn words_query(text: &str) -> Option<String> {
    let words: Vec<String> = text.split_whitespace().map(quote_fts).collect();
    (!words.is_empty()).then(|| words.join(" "))
}

fn substring_query(text: &str) -> Option<String> {
    let text = text.trim();
    (text.chars().count() >= MIN_SUBSTRING_CHARS).then(|| quote_fts(text))
}

fn quote_fts(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

/// Line number of the first match marked by `highlight()`.
fn first_matching_line(highlighted: &str, first_line: u64) -> u64 {
    (first_line..)
        .zip(highlighted.lines())
        .find(|(_, line)| line.contains(MATCH_MARK))
        .map_or(first_line, |(number, _)| number)
}
