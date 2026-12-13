//! Running the configured graph enrichers after an index run (design
//! 5.5.2).

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use ctxgraph_core::Result;
use ctxgraph_core::config::Config;
use ctxgraph_core::graph::{
    Contribution, Edge, Endpoint, Enrichment, FileGraph, Node, NodeId, Span,
};
use ctxgraph_core::traits::{Enricher, GraphStore};
use ctxgraph_graph::index::relative_path;

use crate::registry::Registries;

/// What one enricher did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnrichOutcome {
    /// Its input had not changed; the stored contribution stays.
    Unchanged,
    Replaced {
        nodes: usize,
        edges: usize,
        /// Edges left out because an endpoint did not resolve.
        dropped: usize,
    },
    /// It failed; its previous contribution, if any, stays.
    Failed(String),
}

impl fmt::Display for EnrichOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unchanged => f.write_str("unchanged"),
            Self::Replaced {
                nodes,
                edges,
                dropped,
            } => write!(
                f,
                "{nodes} nodes, {edges} edges, {dropped} edges dropped (unresolved endpoints)"
            ),
            Self::Failed(err) => write!(f, "failed: {err}"),
        }
    }
}

/// Runs every enricher in `graph.enrichers` and removes contributions of
/// enrichers no longer configured.
pub fn run_enrichers(
    config: &Config,
    registries: &Registries,
    store: &dyn GraphStore,
    project_root: &Path,
) -> Result<Vec<(String, EnrichOutcome)>> {
    for stored in store.enrichments()? {
        if !config.graph.enrichers.contains(&stored) {
            store.remove_enrichment(&stored)?;
        }
    }
    let mut outcomes = Vec::new();
    for name in &config.graph.enrichers {
        let outcome = registries
            .enrichers
            .build(name, config)
            .and_then(|enricher| enrich_one(name, enricher.as_ref(), store, project_root))
            .unwrap_or_else(|err| EnrichOutcome::Failed(err.to_string()));
        outcomes.push((name.clone(), outcome));
    }
    Ok(outcomes)
}

fn enrich_one(
    name: &str,
    enricher: &dyn Enricher,
    store: &dyn GraphStore,
    project_root: &Path,
) -> Result<EnrichOutcome> {
    let version = enricher.version().to_owned();
    let previous = store
        .enrichment(name)?
        .filter(|(stored_version, _)| *stored_version == version)
        .map(|(_, state)| state);
    match enricher.enrich(project_root, previous.as_deref())? {
        Enrichment::Unchanged if previous.is_some() => Ok(EnrichOutcome::Unchanged),
        // Nothing stored for this version: there is nothing to keep.
        Enrichment::Unchanged => Ok(EnrichOutcome::Failed(
            "answered unchanged with no stored contribution".to_owned(),
        )),
        Enrichment::Contribution(contribution) => {
            let (graph, dropped) = resolve(name, &contribution, store)?;
            store.replace_enrichment(name, &version, &contribution.state, &graph)?;
            Ok(EnrichOutcome::Replaced {
                nodes: graph.nodes.len(),
                edges: graph.edges.len(),
                dropped,
            })
        }
    }
}

/// `path` as the graph stores file paths: relative, parts joined by `/` on
/// every platform (the indexer's form), whatever separators a plugin used.
fn stored(path: &Path) -> PathBuf {
    relative_path(Path::new(""), path).unwrap_or_default()
}

/// The id of an enricher's own node.
pub fn own_node_id(enricher: &str, key: &str) -> NodeId {
    NodeId(format!("/enrichment/{enricher}#{key}"))
}

/// Gives an enricher's nodes ids and its edges' endpoints node ids; returns
/// the graph and how many edges were dropped for an endpoint that did not
/// resolve.
fn resolve(
    name: &str,
    contribution: &Contribution,
    store: &dyn GraphStore,
) -> Result<(FileGraph, usize)> {
    let mut graph = FileGraph::default();
    let mut own: HashMap<&str, NodeId> = HashMap::new();
    for node in &contribution.nodes {
        let id = own_node_id(name, &node.key);
        if own.insert(&node.key, id.clone()).is_some() {
            return Err(ctxgraph_core::Error::Plugin {
                name: name.to_owned(),
                message: format!("node key {:?} is used twice", node.key),
            });
        }
        let (path, start_line, end_line) = node
            .location
            .as_ref()
            .map_or_else(|| (PathBuf::new(), 0, 0), |(p, a, b)| (stored(p), *a, *b));
        graph.nodes.push(Node {
            id,
            kind: node.kind.clone(),
            name: node.name.clone(),
            qualified_name: node.qualified_name.clone(),
            path,
            span: Span {
                start_byte: 0,
                end_byte: 0,
                start_line,
                end_line,
            },
        });
    }
    // Many edges start or end on the same line of a file.
    let mut located: HashMap<(PathBuf, u64), Option<NodeId>> = HashMap::new();
    let mut endpoint = |end: &Endpoint| -> Result<Option<NodeId>> {
        Ok(match end {
            Endpoint::Node(id) => store.node(id)?.map(|n| n.id),
            Endpoint::Own(key) => own.get(key.as_str()).cloned(),
            Endpoint::At { path, line } => {
                let key = (stored(path), *line);
                if let Some(found) = located.get(&key) {
                    found.clone()
                } else {
                    let found = store.node_at(&key.0, *line)?;
                    located.insert(key, found.clone());
                    found
                }
            }
        })
    };
    let mut dropped = 0;
    for edge in &contribution.edges {
        match (endpoint(&edge.from)?, endpoint(&edge.to)?) {
            (Some(from), Some(to)) => graph.edges.push(Edge {
                from,
                to,
                kind: edge.kind.clone(),
                confidence: edge.confidence,
                score: edge.score,
                origin: Some(name.to_owned()),
            }),
            _ => dropped += 1,
        }
    }
    Ok((graph, dropped))
}
