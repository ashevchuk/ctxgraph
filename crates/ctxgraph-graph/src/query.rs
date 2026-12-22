//! Questions about the code graph: outlines, neighborhoods, paths and an
//! overview. Paths run on `petgraph` over the part of the graph a
//! breadth-first walk from the start loads, so a query never reads the
//! whole graph.

use std::collections::{HashMap, VecDeque};
use std::path::Path;

use ctxgraph_core::Result;
use ctxgraph_core::graph::{
    DEFAULT_MAX_PATH_FANOUT, Direction, Edge, EdgeKind, GraphOverview, Node, NodeId, NodeKind,
};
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
    /// Most functions a call through a field may hold for the search to
    /// pass through it to each of them; 0 passes none (design 5.16).
    pub max_fanout: usize,
}

/// What a path search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSearch {
    Found(Vec<PathStep>),
    /// No path: the nodes the search reached, nearest first, whether it
    /// stopped at [`PathOptions::max_nodes`] instead of running out of
    /// edges or depth, and whether nodes at [`PathOptions::max_depth`] were
    /// left unsearched.
    NotFound {
        reached: Vec<Node>,
        stopped: bool,
        depth_cut: bool,
    },
}

impl Default for PathOptions {
    fn default() -> Self {
        Self {
            direction: Direction::Outgoing,
            kinds: Vec::new(),
            max_depth: 6,
            max_nodes: 10_000,
            max_fanout: DEFAULT_MAX_PATH_FANOUT,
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
        Ok(match self.path_search(from, to, options)? {
            PathSearch::Found(steps) => Some(steps),
            PathSearch::NotFound { .. } => None,
        })
    }

    /// [`Self::path`], telling where a search that found nothing went.
    pub fn path_search(
        &self,
        from: &NodeId,
        to: &NodeId,
        options: &PathOptions,
    ) -> Result<PathSearch> {
        let Some(start) = self.store.node(from)? else {
            return Ok(PathSearch::NotFound {
                reached: Vec::new(),
                stopped: false,
                depth_cut: false,
            });
        };
        let mut graph: DiGraph<Node, Edge> = DiGraph::new();
        let mut index: HashMap<NodeId, NodeIndex> = HashMap::new();
        let start_index = graph.add_node(start);
        index.insert(from.clone(), start_index);
        let mut order = vec![start_index];

        let mut frontier = VecDeque::from([(start_index, 0usize)]);
        let mut goal = (from == to).then_some(start_index);
        let mut depth_cut = false;
        while let Some((current, depth)) = frontier.pop_front() {
            if goal.is_some() || index.len() >= options.max_nodes {
                break;
            }
            if depth >= options.max_depth {
                depth_cut = true;
                break;
            }
            let id = graph[current].id.clone();
            let mut adjacent = self
                .store
                .neighbors(&id, options.direction, &options.kinds)?;
            let follows_calls = options.direction != Direction::Incoming
                && (options.kinds.is_empty() || options.kinds.contains(&EdgeKind::Calls));
            if follows_calls && options.max_fanout > 0 {
                adjacent.extend(self.store.fanout_neighbors(&id, options.max_fanout)?);
            }
            for (edge, neighbor) in adjacent {
                let neighbor_id = neighbor.id.clone();
                let next = *index.entry(neighbor_id.clone()).or_insert_with(|| {
                    let added = graph.add_node(neighbor);
                    frontier.push_back((added, depth + 1));
                    order.push(added);
                    added
                });
                graph.add_edge(current, next, edge);
                if &neighbor_id == to {
                    goal = Some(next);
                }
            }
        }
        let not_found = |graph: DiGraph<Node, Edge>| {
            let stopped = index.len() >= options.max_nodes;
            let mut nodes: Vec<Option<Node>> = graph
                .into_nodes_edges()
                .0
                .into_iter()
                .map(|n| Some(n.weight))
                .collect();
            let reached = order
                .iter()
                .filter_map(|n| nodes[n.index()].take())
                .collect();
            PathSearch::NotFound {
                reached,
                stopped,
                depth_cut,
            }
        };
        let Some(goal) = goal else {
            return Ok(not_found(graph));
        };
        let Some((_, route)) =
            petgraph::algo::astar(&graph, start_index, |n| n == goal, |_| 1u32, |_| 0)
        else {
            return Ok(not_found(graph));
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
        Ok(PathSearch::Found(steps))
    }

    pub fn overview(&self, limit: usize) -> Result<GraphOverview> {
        self.store.overview(limit)
    }
}
