//! Questions about the code graph: outlines, neighborhoods, paths and an
//! overview. Paths run on `petgraph` over the part of the graph a
//! breadth-first walk from the start loads, so a query never reads the
//! whole graph.

use std::collections::{HashMap, VecDeque};
use std::path::Path;

use ctxgraph_core::Result;
use ctxgraph_core::graph::{Direction, Edge, EdgeKind, GraphOverview, Node, NodeId, NodeKind};
use ctxgraph_core::traits::GraphStore;
use petgraph::graph::{DiGraph, NodeIndex};

/// One line of a file outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    pub node: Node,
    /// Nesting depth: 0 for top-level definitions.
    pub depth: usize,
}

/// One step of a path: the node reached and the edge used to reach it
/// (`None` for the start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStep {
    pub node: Node,
    pub via: Option<Edge>,
}

/// Limits of a path search.
#[derive(Debug, Clone)]
pub struct PathOptions {
    pub direction: Direction,
    /// Edge kinds to follow; empty follows all.
    pub kinds: Vec<EdgeKind>,
    /// Longest path, in edges.
    pub max_depth: usize,
    /// Most nodes loaded before the search gives up.
    pub max_nodes: usize,
}

impl Default for PathOptions {
    fn default() -> Self {
        Self {
            direction: Direction::Outgoing,
            kinds: Vec::new(),
            max_depth: 6,
            max_nodes: 10_000,
        }
    }
}

/// Separators before the last segment of a qualified name: `::` for
/// C, C++ and Rust, `.` for Python, JavaScript and TypeScript.
fn qualified_depth(qualified: &str) -> usize {
    match qualified.matches("::").count() {
        0 => qualified.matches('.').count(),
        separators => separators,
    }
}

/// Drops file nodes when any other node is present.
pub fn prefer_definitions(nodes: Vec<Node>) -> Vec<Node> {
    if nodes.iter().all(|n| n.kind == NodeKind::File) {
        return nodes;
    }
    nodes
        .into_iter()
        .filter(|n| n.kind != NodeKind::File)
        .collect()
}

/// Graph queries over a store.
pub struct GraphQueries<'a> {
    store: &'a dyn GraphStore,
}

impl std::fmt::Debug for GraphQueries<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphQueries").finish_non_exhaustive()
    }
}

impl<'a> GraphQueries<'a> {
    pub fn new(store: &'a dyn GraphStore) -> Self {
        Self { store }
    }

    pub fn node(&self, id: &NodeId) -> Result<Option<Node>> {
        self.store.node(id)
    }

    /// Nodes named `name` (or with that qualified name).
    pub fn find(&self, name: &str, limit: usize) -> Result<Vec<Node>> {
        self.store.find_by_name(name, limit)
    }

    /// Like [`Self::find`], but a definition hides a file node of the same
    /// name: `main` means the function, not `main.rs`, unless only the file
    /// matches.
    pub fn find_definitions(&self, name: &str, limit: usize) -> Result<Vec<Node>> {
        Ok(prefer_definitions(self.store.find_by_name(name, limit)?))
    }

    pub fn neighbors(
        &self,
        id: &NodeId,
        direction: Direction,
        kinds: &[EdgeKind],
    ) -> Result<Vec<(Edge, Node)>> {
        self.store.neighbors(id, direction, kinds)
    }

    /// The definitions of one file in source order, each with its logical
    /// nesting depth. Depth comes from the qualified name, not from spans:
    /// Rust methods sit in an `impl` block outside their type's span but
    /// are still the type's members.
    pub fn outline(&self, path: &Path) -> Result<Vec<OutlineEntry>> {
        Ok(self
            .store
            .nodes_in_file(path)?
            .into_iter()
            .filter(|n| n.kind != NodeKind::File)
            .map(|node| {
                let depth = qualified_depth(&node.qualified_name);
                OutlineEntry { node, depth }
            })
            .collect())
    }

    /// A shortest path from `from` to `to`, or `None` if there is none
    /// within the limits.
    pub fn path(
        &self,
        from: &NodeId,
        to: &NodeId,
        options: &PathOptions,
    ) -> Result<Option<Vec<PathStep>>> {
        let Some(start) = self.store.node(from)? else {
            return Ok(None);
        };
        let mut graph: DiGraph<Node, Edge> = DiGraph::new();
        let mut index: HashMap<NodeId, NodeIndex> = HashMap::new();
        let start_index = graph.add_node(start);
        index.insert(from.clone(), start_index);

        let mut frontier = VecDeque::from([(start_index, 0usize)]);
        let mut goal = (from == to).then_some(start_index);
        while let Some((current, depth)) = frontier.pop_front() {
            if goal.is_some() || depth >= options.max_depth || index.len() >= options.max_nodes {
                break;
            }
            let id = graph[current].id.clone();
            for (edge, neighbor) in self
                .store
                .neighbors(&id, options.direction, &options.kinds)?
            {
                let neighbor_id = neighbor.id.clone();
                let next = *index.entry(neighbor_id.clone()).or_insert_with(|| {
                    let added = graph.add_node(neighbor);
                    frontier.push_back((added, depth + 1));
                    added
                });
                graph.add_edge(current, next, edge);
                if &neighbor_id == to {
                    goal = Some(next);
                }
            }
        }
        let Some(goal) = goal else {
            return Ok(None);
        };
        let Some((_, route)) =
            petgraph::algo::astar(&graph, start_index, |n| n == goal, |_| 1u32, |_| 0)
        else {
            return Ok(None);
        };
        let steps = route
            .iter()
            .enumerate()
            .map(|(i, &n)| PathStep {
                node: graph[n].clone(),
                via: (i > 0)
                    .then(|| graph.find_edge(route[i - 1], n))
                    .flatten()
                    .map(|e| graph[e].clone()),
            })
            .collect();
        Ok(Some(steps))
    }

    pub fn overview(&self, limit: usize) -> Result<GraphOverview> {
        self.store.overview(limit)
    }
}
