//! [`GraphStore`] on SQLite, in the same database file as the outputs.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ctxgraph_core::graph::{
    Confidence, Direction, Edge, EdgeKind, FileGraph, FileRecord, GraphStats, Node, NodeId,
    NodeKind, Span,
};
use ctxgraph_core::traits::GraphStore;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::open::{StoreOptions, open_database};
use crate::storage_error;

const NODE_COLUMNS: &str = "n.id, n.kind, n.name, n.qualified_name, f.path, \
     n.start_byte, n.end_byte, n.start_line, n.end_line";

/// Code graph storage in one SQLite database file.
#[derive(Debug)]
pub struct SqliteGraphStore {
    conn: Connection,
}

impl SqliteGraphStore {
    pub fn open(path: &Path, options: &StoreOptions) -> ctxgraph_core::Result<Self> {
        Ok(Self {
            conn: open_database(path, options)?,
        })
    }

    fn query_nodes(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> ctxgraph_core::Result<Vec<Node>> {
        let mut stmt = self.conn.prepare_cached(sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params, node_from_row)
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    /// Adjacent nodes in one direction, with the edges leading to them.
    fn adjacent(&self, id: &NodeId, outgoing: bool) -> ctxgraph_core::Result<Vec<(Edge, Node)>> {
        let (edge_sql, ref_sql) = if outgoing {
            (
                format!(
                    "SELECT {NODE_COLUMNS}, e.kind, e.confidence, e.origin
                     FROM edges e JOIN nodes n ON n.id = e.dst JOIN files f ON f.id = n.file_id
                     WHERE e.src = ?1"
                ),
                format!(
                    "SELECT DISTINCT {NODE_COLUMNS}, r.kind
                     FROM refs r JOIN nodes n ON n.name = r.name JOIN files f ON f.id = n.file_id
                     WHERE r.src = ?1"
                ),
            )
        } else {
            (
                format!(
                    "SELECT {NODE_COLUMNS}, e.kind, e.confidence, e.origin
                     FROM edges e JOIN nodes n ON n.id = e.src JOIN files f ON f.id = n.file_id
                     WHERE e.dst = ?1"
                ),
                format!(
                    "SELECT DISTINCT {NODE_COLUMNS}, r.kind
                     FROM refs r JOIN nodes n ON n.id = r.src JOIN files f ON f.id = n.file_id
                     WHERE r.name = (SELECT name FROM nodes WHERE id = ?1)"
                ),
            )
        };
        let edge = |other: &NodeId, kind: EdgeKind, confidence, origin| {
            let (from, to) = if outgoing {
                (id.clone(), other.clone())
            } else {
                (other.clone(), id.clone())
            };
            Edge {
                from,
                to,
                kind,
                confidence,
                origin,
            }
        };

        let mut out = Vec::new();
        let mut stmt = self.conn.prepare_cached(&edge_sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([&id.0], |row| {
                let node = node_from_row(row)?;
                let kind = EdgeKind::from_name(&row.get::<_, String>(9)?);
                let confidence = Confidence::from_name(&row.get::<_, String>(10)?);
                let origin: Option<String> = row.get(11)?;
                Ok((node, kind, confidence, origin))
            })
            .map_err(storage_error)?;
        for row in rows {
            let (node, kind, confidence, origin) = row.map_err(storage_error)?;
            out.push((edge(&node.id, kind, confidence, origin), node));
        }

        let mut stmt = self.conn.prepare_cached(&ref_sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([&id.0], |row| {
                Ok((
                    node_from_row(row)?,
                    EdgeKind::from_name(&row.get::<_, String>(9)?),
                ))
            })
            .map_err(storage_error)?;
        for row in rows {
            let (node, kind) = row.map_err(storage_error)?;
            if node.id != *id {
                out.push((edge(&node.id, kind, Confidence::Inferred, None), node));
            }
        }
        Ok(out)
    }
}

impl GraphStore for SqliteGraphStore {
    fn replace_file(&self, file: &FileRecord, graph: &FileGraph) -> ctxgraph_core::Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(storage_error)?;
        let path = path_text(&file.path);
        tx.execute("DELETE FROM files WHERE path = ?1", [&path])
            .map_err(storage_error)?;
        tx.execute(
            "INSERT INTO files (path, content_hash, language, extractor_version)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                path,
                file.content_hash,
                file.language,
                file.extractor_version
            ],
        )
        .map_err(storage_error)?;
        let file_id = tx.last_insert_rowid();
        {
            let mut insert_node = tx
                .prepare_cached(
                    "INSERT INTO nodes (id, file_id, kind, name, qualified_name,
                                        start_byte, end_byte, start_line, end_line)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .map_err(storage_error)?;
            for node in &graph.nodes {
                insert_node
                    .execute(params![
                        node.id.0,
                        file_id,
                        node.kind.to_string(),
                        node.name,
                        node.qualified_name,
                        node.span.start_byte,
                        node.span.end_byte,
                        node.span.start_line,
                        node.span.end_line,
                    ])
                    .map_err(storage_error)?;
            }
            let mut insert_edge = tx
                .prepare_cached(
                    "INSERT INTO edges (src, dst, kind, confidence, origin, file_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(storage_error)?;
            for edge in &graph.edges {
                insert_edge
                    .execute(params![
                        edge.from.0,
                        edge.to.0,
                        edge.kind.to_string(),
                        edge.confidence.name(),
                        edge.origin,
                        file_id,
                    ])
                    .map_err(storage_error)?;
            }
            let mut insert_ref = tx
                .prepare_cached(
                    "INSERT INTO refs (src, name, kind, line, file_id) VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(storage_error)?;
            for reference in &graph.references {
                insert_ref
                    .execute(params![
                        reference.from.0,
                        reference.name,
                        reference.kind.to_string(),
                        reference.line,
                        file_id,
                    ])
                    .map_err(storage_error)?;
            }
        }
        tx.commit().map_err(storage_error)
    }

    fn remove_file(&self, path: &Path) -> ctxgraph_core::Result<()> {
        self.conn
            .execute("DELETE FROM files WHERE path = ?1", [path_text(path)])
            .map(|_| ())
            .map_err(storage_error)
    }

    fn file(&self, path: &Path) -> ctxgraph_core::Result<Option<FileRecord>> {
        self.conn
            .query_row(
                "SELECT path, content_hash, language, extractor_version FROM files WHERE path = ?1",
                [path_text(path)],
                |row| {
                    Ok(FileRecord {
                        path: PathBuf::from(row.get::<_, String>(0)?),
                        content_hash: row.get(1)?,
                        language: row.get(2)?,
                        extractor_version: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(storage_error)
    }

    fn file_paths(&self) -> ctxgraph_core::Result<Vec<PathBuf>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT path FROM files ORDER BY path")
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| Ok(PathBuf::from(row.get::<_, String>(0)?)))
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    fn node(&self, id: &NodeId) -> ctxgraph_core::Result<Option<Node>> {
        Ok(self
            .query_nodes(
                &format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n JOIN files f ON f.id = n.file_id
                     WHERE n.id = ?1"
                ),
                [&id.0],
            )?
            .pop())
    }

    fn find_by_name(&self, name: &str, limit: usize) -> ctxgraph_core::Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "SELECT {NODE_COLUMNS} FROM nodes n JOIN files f ON f.id = n.file_id
                 WHERE n.name = ?1 OR n.qualified_name = ?1
                 ORDER BY n.qualified_name, f.path
                 LIMIT ?2"
            ),
            params![name, limit],
        )
    }

    fn nodes_in_file(&self, path: &Path) -> ctxgraph_core::Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "SELECT {NODE_COLUMNS} FROM nodes n JOIN files f ON f.id = n.file_id
                 WHERE f.path = ?1
                 ORDER BY n.start_line, n.start_byte, n.end_byte DESC"
            ),
            [path_text(path)],
        )
    }

    fn neighbors(
        &self,
        id: &NodeId,
        direction: Direction,
        kinds: &[EdgeKind],
    ) -> ctxgraph_core::Result<Vec<(Edge, Node)>> {
        let mut found = Vec::new();
        if matches!(direction, Direction::Outgoing | Direction::Both) {
            found.extend(self.adjacent(id, true)?);
        }
        if matches!(direction, Direction::Incoming | Direction::Both) {
            found.extend(self.adjacent(id, false)?);
        }
        found.retain(|(edge, _)| kinds.is_empty() || kinds.contains(&edge.kind));
        // The same neighbor can be reached by an extracted edge and by a
        // reference with the same kind; keep the first, extracted ones come
        // first.
        let mut seen = BTreeSet::new();
        found.retain(|(edge, _)| {
            seen.insert((edge.from.clone(), edge.to.clone(), edge.kind.to_string()))
        });
        Ok(found)
    }

    fn stats(&self) -> ctxgraph_core::Result<GraphStats> {
        self.conn
            .query_row(
                "SELECT (SELECT count(*) FROM files), (SELECT count(*) FROM nodes),
                        (SELECT count(*) FROM edges), (SELECT count(*) FROM refs)",
                [],
                |row| {
                    Ok(GraphStats {
                        files: row.get(0)?,
                        nodes: row.get(1)?,
                        edges: row.get(2)?,
                        references: row.get(3)?,
                    })
                },
            )
            .map_err(storage_error)
    }
}

fn node_from_row(row: &Row<'_>) -> rusqlite::Result<Node> {
    Ok(Node {
        id: NodeId(row.get(0)?),
        kind: NodeKind::from_name(&row.get::<_, String>(1)?),
        name: row.get(2)?,
        qualified_name: row.get(3)?,
        path: PathBuf::from(row.get::<_, String>(4)?),
        span: Span {
            start_byte: row.get(5)?,
            end_byte: row.get(6)?,
            start_line: row.get(7)?,
            end_line: row.get(8)?,
        },
    })
}

/// Paths are stored as text; non-UTF-8 bytes are replaced.
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
