//! MCP server exposing ctxgraph engine operations: stored-output retrieval
//! and code-graph queries. Every tool answers with the same text as the
//! matching CLI command.

use std::fmt::Write as _;
use std::sync::Arc;

use ctxgraph_core::graph::{Direction, EdgeKind};
use ctxgraph_core::output::SearchMode;
use ctxgraph_engine::hook::CLAUDE_CODE_HOST;
use ctxgraph_engine::ops;
use ctxgraph_engine::setup::Setup;
use ctxgraph_graph::query::PathOptions;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData, ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;

const INSTRUCTIONS: &str = "ctxgraph keeps the full text of tool outputs it trimmed and a code \
graph of the project. Use output_search and output_show to read what a trim manifest says was \
hidden; use the graph tools to find definitions, callers, callees and file outlines instead of \
reading whole files.";

const DEFAULT_SEARCH_LIMIT: usize = 10;
const DEFAULT_NODE_LIMIT: usize = 20;
const DEFAULT_NEIGHBOR_LIMIT: usize = 50;
const DEFAULT_OVERVIEW_LIMIT: usize = 10;
const DEFAULT_COMMUNITY_LIMIT: usize = 50;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SearchParams {
    /// Words to find, or a path or identifier fragment.
    pub text: String,
    /// Only this stored output (its id from a manifest).
    pub source: Option<String>,
    /// Only outputs from this agent session.
    pub session: Option<String>,
    /// "words" (stemmed, all must occur), "substring" (fragments of 3+
    /// characters) or "auto" (words, then substrings); default auto.
    pub mode: Option<String>,
    /// Most hits; default 10.
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ShowParams {
    /// Id of the stored output, as named in the manifest.
    pub source: String,
    /// Line range such as "40-80", or a single line; default all lines.
    pub lines: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct NodeParams {
    /// A name, a qualified name such as `Parser::parse`, or a node id.
    pub name: String,
    /// Most nodes; default 20.
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct NeighborsParams {
    /// A unique name, a qualified name or a node id.
    pub node: String,
    /// "out" (what it uses), "in" (what uses it) or "both"; default both.
    pub direction: Option<String>,
    /// Edge kinds to follow, such as `calls` or `imports`; default all.
    pub kinds: Option<Vec<String>>,
    /// Most neighbors; default 50.
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct PathParams {
    /// Start: a unique name, a qualified name or a node id.
    pub from: String,
    /// Goal: a unique name, a qualified name or a node id.
    pub to: String,
    /// "out", "in" or "both"; default out.
    pub direction: Option<String>,
    /// Edge kinds to follow; default all.
    pub kinds: Option<Vec<String>>,
    /// Longest path in edges; default 6.
    pub max_depth: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct OutlineParams {
    /// File path, absolute or relative to the project root.
    pub path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CommunityParams {
    /// File path, absolute or relative to the project root.
    pub path: String,
    /// Most files to list; default 50.
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct OverviewParams {
    /// Entries per list; default 10.
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct JournalParams {
    /// Session id, as named in the journal added after a compaction.
    pub session: String,
}

/// The ctxgraph MCP server for one project.
#[derive(Clone)]
pub struct CtxgraphServer {
    setup: Arc<Setup>,
    max_output_bytes: usize,
    tool_router: ToolRouter<Self>,
}

impl std::fmt::Debug for CtxgraphServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CtxgraphServer")
            .field("project_root", &self.setup.project_root)
            .field("max_output_bytes", &self.max_output_bytes)
            .finish_non_exhaustive()
    }
}

/// Serves MCP over stdin and stdout until the client disconnects.
pub async fn serve_stdio(setup: Setup) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let running = CtxgraphServer::new(setup)
        .serve(rmcp::transport::stdio())
        .await?;
    running.waiting().await?;
    Ok(())
}

fn parse_direction(text: Option<&str>, default: Direction) -> Result<Direction, String> {
    match text {
        None => Ok(default),
        Some("out" | "outgoing") => Ok(Direction::Outgoing),
        Some("in" | "incoming") => Ok(Direction::Incoming),
        Some("both") => Ok(Direction::Both),
        Some(other) => Err(format!(
            "unknown direction {other:?}; use \"out\", \"in\" or \"both\""
        )),
    }
}

fn parse_mode(text: Option<&str>) -> Result<SearchMode, String> {
    match text {
        None | Some("auto") => Ok(SearchMode::Auto),
        Some("words") => Ok(SearchMode::Words),
        Some("substring") => Ok(SearchMode::Substring),
        Some(other) => Err(format!(
            "unknown mode {other:?}; use \"auto\", \"words\" or \"substring\""
        )),
    }
}

fn edge_kinds(kinds: Option<Vec<String>>) -> Vec<EdgeKind> {
    kinds
        .unwrap_or_default()
        .iter()
        .map(|k| EdgeKind::from_name(k))
        .collect()
}

/// Cuts `text` at a line boundary to at most `max` bytes and says so.
fn limit_output(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let total = text.len();
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(newline) = text[..cut].rfind('\n') {
        cut = newline + 1;
    }
    text.truncate(cut);
    let _ = writeln!(
        text,
        "[ctxgraph] Answer cut at {cut} of {total} bytes; narrow the request \
         (a line range, a lower limit or a more specific name)."
    );
    text
}

#[tool_router]
impl CtxgraphServer {
    pub fn new(setup: Setup) -> Self {
        let max_output_bytes = setup.resolved.config.mcp.max_output_bytes;
        Self {
            setup: Arc::new(setup),
            max_output_bytes,
            tool_router: Self::tool_router(),
        }
    }

    /// Runs a blocking operation off the async runtime. Failures of the
    /// operation are tool errors the model reads, not protocol errors.
    async fn answer<F>(&self, op: F) -> Result<CallToolResult, ErrorData>
    where
        F: FnOnce(&Setup) -> Result<String, String> + Send + 'static,
    {
        let setup = Arc::clone(&self.setup);
        let max = self.max_output_bytes;
        let result = tokio::task::spawn_blocking(move || op(&setup))
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;
        Ok(match result {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(limit_output(text, max))]),
            Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
        })
    }

    #[tool(
        description = "Search the full text of tool outputs ctxgraph stored when it trimmed them. \
Returns `source:line  snippet` per hit."
    )]
    async fn output_search(
        &self,
        Parameters(p): Parameters<SearchParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            let mode = parse_mode(p.mode.as_deref())?;
            ops::search(
                setup,
                &p.text,
                mode,
                p.source,
                p.session,
                p.limit.unwrap_or(DEFAULT_SEARCH_LIMIT),
            )
            .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "Print numbered lines of a stored output, e.g. the hidden lines a trim \
manifest names."
    )]
    async fn output_show(
        &self,
        Parameters(p): Parameters<ShowParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            let range = p
                .lines
                .as_deref()
                .map(ops::parse_lines)
                .transpose()
                .map_err(|e| e.to_string())?;
            ops::show(setup, &p.source, range, true).map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "What an agent session did in this project: files edited, commands with \
their outcome, failures left open, stored outputs and files read. Use it after the conversation \
was compacted."
    )]
    async fn session_journal(
        &self,
        Parameters(p): Parameters<JournalParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            ops::session_journal(setup, CLAUDE_CODE_HOST, &p.session).map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "Find code definitions by name, qualified name or id: kind, file, line \
range and node id."
    )]
    async fn graph_node(
        &self,
        Parameters(p): Parameters<NodeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            ops::graph_node(setup, &p.name, p.limit.unwrap_or(DEFAULT_NODE_LIMIT))
                .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "Definitions connected to one definition: what it calls, names as a \
value (uses), imports, contains or inherits (out) and what does that to it (in)."
    )]
    async fn graph_neighbors(
        &self,
        Parameters(p): Parameters<NeighborsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            let direction = parse_direction(p.direction.as_deref(), Direction::Both)?;
            ops::graph_neighbors(
                setup,
                &p.node,
                direction,
                &edge_kinds(p.kinds),
                p.limit.unwrap_or(DEFAULT_NEIGHBOR_LIMIT),
            )
            .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "Shortest chain of edges from one definition to another, e.g. how a \
handler reaches a database call. It passes a C or C++ call through a field holding many \
callbacks and marks that step as one of them."
    )]
    async fn graph_path(
        &self,
        Parameters(p): Parameters<PathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            let defaults = PathOptions::default();
            let options = PathOptions {
                direction: parse_direction(p.direction.as_deref(), defaults.direction)?,
                kinds: edge_kinds(p.kinds),
                max_depth: p.max_depth.unwrap_or(defaults.max_depth),
                ..defaults
            };
            ops::graph_path(setup, &p.from, &p.to, &options).map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "Definitions in one file with their line ranges, nested by containment; \
read only the ranges you need."
    )]
    async fn graph_outline(
        &self,
        Parameters(p): Parameters<OutlineParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            ops::graph_outline(setup, std::path::Path::new(&p.path)).map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "Files that belong together with one file, judged by their uses of each \
other across directories; what to look at before changing it."
    )]
    async fn graph_community(
        &self,
        Parameters(p): Parameters<CommunityParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            ops::graph_community(
                setup,
                std::path::Path::new(&p.path),
                p.limit.unwrap_or(DEFAULT_COMMUNITY_LIMIT),
            )
            .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "Summary of the project's code graph: languages, definition kinds, \
largest files, most referenced definitions and the parts the project consists of."
    )]
    async fn graph_overview(
        &self,
        Parameters(p): Parameters<OverviewParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.answer(move |setup| {
            ops::graph_overview(setup, p.limit.unwrap_or(DEFAULT_OVERVIEW_LIMIT))
                .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        description = "What ctxgraph holds for this project: stored outputs and bytes, graph \
size, and indexing progress while an indexer runs."
    )]
    async fn stats(&self) -> Result<CallToolResult, ErrorData> {
        self.answer(|setup| ops::stats(setup).map_err(|e| e.to_string()))
            .await
    }
}

// The macro generates async handlers that need no await.
#[allow(clippy::unused_async_trait_impl)]
#[tool_handler(router = self.tool_router)]
impl ServerHandler for CtxgraphServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("ctxgraph", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_answers_are_cut_at_a_line_and_say_so() {
        let text = "0123456789\n".repeat(10);
        let cut = limit_output(text.clone(), 35);
        assert!(
            cut.starts_with(
                "0123456789\n0123456789\n0123456789\n[ctxgraph] Answer cut at 33 of 110 bytes"
            ),
            "{cut}"
        );
        assert_eq!(limit_output(text.clone(), 110), text);
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        let cut = limit_output("ééééé".to_owned(), 3);
        assert!(cut.starts_with("é[ctxgraph]"), "{cut}");
    }
}
