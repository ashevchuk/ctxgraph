//! Retrieval and graph operations shared by the CLI and the MCP server.
//! Each returns the text to show; both front ends print it unchanged.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ctxgraph_core::graph::{Ambiguity, Direction, EdgeKind, Node, NodeId, NodeKind};
use ctxgraph_core::journal::JournalInput;
use ctxgraph_core::output::{LineRange, SearchMode, SearchQuery, SourceId};
use ctxgraph_core::traits::{GraphStore, OutputStore};
use ctxgraph_core::{Error, Result};
use ctxgraph_graph::community::{Part, parts};
use ctxgraph_graph::index::relative_path;
use ctxgraph_graph::query::{GraphQueries, PathOptions};
use ctxgraph_store::SqliteGraphStore;

use crate::setup::Setup;

/// Most nodes listed when a name matches several.
const MAX_CANDIDATES: usize = 20;
/// Smaller groups of files are counted in the overview, not listed.
const MIN_PART_FILES: usize = 3;
/// Most directories, central files and used parts named per part.
const MAX_PART_DIRECTORIES: usize = 3;
const MAX_PART_FILES: usize = 4;
const MAX_PART_USES: usize = 3;

fn not_found(message: String) -> Error {
    Error::Other(message.into())
}

/// Parses `40-80` or `42` (1-based, inclusive).
pub fn parse_lines(text: &str) -> Result<LineRange> {
    let parse = |s: &str| -> Result<u64> {
        let n: u64 = s
            .trim()
            .parse()
            .map_err(|_| not_found(format!("invalid line number {s:?}")))?;
        if n == 0 {
            return Err(not_found("line numbers start at 1".to_owned()));
        }
        Ok(n)
    };
    let range = if let Some((first, last)) = text.split_once('-') {
        LineRange {
            first: parse(first)?,
            last: parse(last)?,
        }
    } else {
        let line = parse(text)?;
        LineRange {
            first: line,
            last: line,
        }
    };
    if range.last < range.first {
        return Err(not_found(format!(
            "line range {text:?} ends before it starts"
        )));
    }
    Ok(range)
}

pub fn search(
    setup: &Setup,
    text: &str,
    mode: SearchMode,
    source: Option<String>,
    session: Option<String>,
    limit: usize,
) -> Result<String> {
    let hits = setup.open_store()?.search(&SearchQuery {
        text: text.to_owned(),
        mode,
        source: source.map(SourceId),
        session_id: session,
        limit,
    })?;
    if hits.is_empty() {
        return Ok("No matches.\n".to_owned());
    }
    let mut out = String::new();
    for hit in hits {
        let _ = writeln!(
            out,
            "{}:{}  {}",
            hit.source.0,
            hit.lines.first,
            hit.snippet.replace('\n', " ")
        );
    }
    Ok(out)
}

/// Lines of a stored output; all of them when `range` is `None`.
pub fn show(
    setup: &Setup,
    source: &str,
    range: Option<LineRange>,
    numbered: bool,
) -> Result<String> {
    let store = setup.open_store()?;
    let id = SourceId(source.to_owned());
    if store.meta(&id)?.is_none() {
        return Err(not_found(format!("no stored output with id {source}")));
    }
    let range = range.unwrap_or(LineRange {
        first: 1,
        last: u64::MAX,
    });
    let mut out = String::new();
    for (number, line) in (range.first..).zip(store.lines(&id, range)?) {
        if numbered {
            let _ = writeln!(out, "{number:>6}  {line}");
        } else {
            let _ = writeln!(out, "{line}");
        }
    }
    Ok(out)
}

/// The whole journal of a session.
pub fn session_journal(setup: &Setup, host: &str, session: &str) -> Result<String> {
    let config = &setup.resolved.config;
    let registries = setup.registries()?;
    let log = registries
        .hosts
        .build(host, config)?
        .find_session_log(session)?
        .ok_or_else(|| not_found(format!("{host} has no transcript of session {session}")))?;
    let text = registries
        .journals
        .build(&config.journal.implementation, config)?
        .write(
            &JournalInput {
                log: &log,
                outputs: &setup.open_store()?.session_outputs(session)?,
                project_root: &setup.project_root,
                retrieval: &[],
            },
            usize::MAX,
        );
    Ok(if text.is_empty() {
        "Nothing to report: no edits, commands or reads in this project.\n".to_owned()
    } else {
        text
    })
}

pub fn stats(setup: &Setup) -> Result<String> {
    let stats = setup.open_store()?.stats()?;
    let graph = setup.open_graph_store()?.stats()?;
    let mut out = String::new();
    let _ = writeln!(out, "database: {}", setup.database_path().display());
    let _ = writeln!(out, "sources:  {}", stats.sources);
    let _ = writeln!(out, "chunks:   {}", stats.chunks);
    let _ = writeln!(out, "bytes:    {}", stats.stored_bytes);
    let _ = writeln!(
        out,
        "graph:    {} files, {} nodes, {} edges, {} references",
        graph.files, graph.nodes, graph.edges, graph.references
    );
    if let Some(progress) = setup.lock_files().status()? {
        let _ = writeln!(
            out,
            "indexing: {} of {} files",
            progress.done, progress.total
        );
    }
    Ok(out)
}

/// Graph answers start with this while an indexer runs, so a partial graph
/// is never taken for a complete one.
fn indexing_note(setup: &Setup) -> Result<String> {
    Ok(match setup.lock_files().status()? {
        Some(p) => format!(
            "Indexing in progress ({} of {} files); results may be incomplete.\n",
            p.done, p.total
        ),
        None => String::new(),
    })
}

/// How an edge was established: its confidence, the score its source gave
/// and the plugin that contributed it, such as `inferred 0.80 by graphify`.
fn provenance(edge: &ctxgraph_core::graph::Edge) -> String {
    let mut text = edge.confidence.name().to_owned();
    if let Some(score) = edge.score {
        let _ = write!(text, " {score}");
    }
    if let Some(origin) = &edge.origin {
        let _ = write!(text, " by {origin}");
    }
    text
}

/// Kind, qualified name and place of a node, with its id only where the id
/// is not the file and qualified name joined by `#`, which a caller can
/// write itself: an overload's, a file's or an enricher's id. A file is
/// named by its path alone.
fn describe(node: &Node) -> String {
    if node.kind == NodeKind::File {
        return format!("file {}  id: {}", node.qualified_name, node.id.0);
    }
    let path = node.path.to_string_lossy().replace('\\', "/");
    if node.id.0 == format!("{path}#{}", node.qualified_name) {
        describe_place(node)
    } else {
        describe_with_id(node)
    }
}

fn describe_with_id(node: &Node) -> String {
    format!("{}  id: {}", describe_place(node), node.id.0)
}

fn describe_place(node: &Node) -> String {
    // Lines start at 1; an enricher's node without a place in a file has 0.
    let place = if node.span.start_line == 0 {
        node.path.display().to_string()
    } else {
        format!(
            "{}:{}-{}",
            node.path.display(),
            node.span.start_line,
            node.span.end_line
        )
    };
    format!("{} {}  {place}", node.kind, node.qualified_name)
}

/// A node given by id (contains `#`) or by name. A name matching several
/// nodes is an error listing their ids, since picking one would guess; a
/// declaration does not count beside a definition of its qualified name.
fn resolve_node(store: &SqliteGraphStore, given: &str) -> Result<Node> {
    if given.contains('#') {
        return store
            .node(&NodeId(given.to_owned()))?
            .ok_or_else(|| not_found(format!("no node with id {given}")));
    }
    let mut found = GraphQueries::new(store).find_definitions(given, MAX_CANDIDATES + 1)?;
    drop_defined_declarations(store, &mut found)?;
    match found.len() {
        0 => Err(not_found(format!(
            "no node named {given}; is the project indexed (ctxgraph index)?"
        ))),
        1 => Ok(found.remove(0)),
        n => {
            let count = if n > MAX_CANDIDATES {
                format!("More than {MAX_CANDIDATES}")
            } else {
                n.to_string()
            };
            let mut message = format!("{count} nodes are named {given}; pass one of these ids:");
            for node in found.iter().take(MAX_CANDIDATES) {
                let _ = write!(message, "\n  {}", describe_with_id(node));
            }
            Err(not_found(message))
        }
    }
}

/// Removes the declarations among `found` that a definition of the same
/// qualified name and kind among them stands for.
fn drop_defined_declarations(store: &SqliteGraphStore, found: &mut Vec<Node>) -> Result<()> {
    if found.len() < 2 {
        return Ok(());
    }
    let ids: Vec<NodeId> = found.iter().map(|n| n.id.clone()).collect();
    let declared = store.declarations_among(&ids)?;
    let defined: Vec<(NodeKind, String)> = found
        .iter()
        .filter(|n| !declared.contains(&n.id))
        .map(|n| (n.kind.clone(), n.qualified_name.clone()))
        .collect();
    found.retain(|n| {
        !declared.contains(&n.id) || !defined.contains(&(n.kind.clone(), n.qualified_name.clone()))
    });
    Ok(())
}

/// Nodes named `name` (or with that qualified name, or that id).
pub fn graph_node(setup: &Setup, name: &str, limit: usize) -> Result<String> {
    let store = setup.open_graph_store()?;
    let mut out = indexing_note(setup)?;
    let nodes = if name.contains('#') {
        store.node(&NodeId(name.to_owned()))?.into_iter().collect()
    } else {
        store.find_by_name(name, limit.max(1))?
    };
    if nodes.is_empty() {
        let _ = writeln!(out, "No node named {name}.");
    }
    for node in nodes {
        let _ = writeln!(out, "{}", describe(&node));
    }
    Ok(out)
}

pub fn graph_neighbors(
    setup: &Setup,
    node: &str,
    direction: Direction,
    kinds: &[EdgeKind],
    limit: usize,
) -> Result<String> {
    let store = setup.open_graph_store()?;
    let center = resolve_node(&store, node)?;
    let mut out = indexing_note(setup)?;
    let _ = writeln!(out, "{}", describe(&center));
    let neighbors = GraphQueries::new(&store).neighbors(&center.id, direction, kinds)?;
    if neighbors.is_empty() {
        out.push_str("  (no neighbors)\n");
    }
    for (edge, other) in neighbors.iter().take(limit) {
        let arrow = if edge.from == center.id { "->" } else { "<-" };
        let _ = writeln!(
            out,
            "  {arrow} {} ({}) {}",
            edge.kind,
            provenance(edge),
            describe(other)
        );
    }
    if neighbors.len() > limit {
        let _ = writeln!(out, "  … {} more", neighbors.len() - limit);
    }
    if direction != Direction::Incoming {
        let max = setup.resolved.config.graph.max_reference_candidates;
        for reference in store.ambiguous_references(&center.id)? {
            if kinds.is_empty() || kinds.contains(&reference.kind) {
                let reason = match reference.reason {
                    Ambiguity::TooManyDefinitions => format!("more than {max}"),
                    Ambiguity::LibraryMethod => {
                        "called on a value, and library types have such a method too".to_owned()
                    }
                };
                let _ = writeln!(
                    out,
                    "  -> {} {}: ambiguous, {} definitions of that name ({reason}); not linked",
                    reference.kind, reference.name, reference.candidates
                );
            }
        }
    }
    Ok(out)
}

pub fn graph_path(setup: &Setup, from: &str, to: &str, options: &PathOptions) -> Result<String> {
    let store = setup.open_graph_store()?;
    let start = resolve_node(&store, from)?;
    let goal = resolve_node(&store, to)?;
    let mut out = indexing_note(setup)?;
    match GraphQueries::new(&store).path(&start.id, &goal.id, options)? {
        None => {
            let _ = writeln!(
                out,
                "No path from {} to {} within {} steps.",
                start.qualified_name, goal.qualified_name, options.max_depth
            );
        }
        Some(steps) => {
            for step in steps {
                if let Some(edge) = &step.via {
                    let _ = writeln!(out, "  --{} ({})-->", edge.kind, provenance(edge));
                }
                let _ = writeln!(out, "{}", describe(&step.node));
            }
        }
    }
    Ok(out)
}

/// Definitions of one file (absolute or relative to the project root).
pub fn graph_outline(setup: &Setup, path: &Path) -> Result<String> {
    let relative = relative_path(&setup.project_root, path)
        .ok_or_else(|| not_found(format!("{} is outside the project", path.display())))?;
    let store = setup.open_graph_store()?;
    let entries = GraphQueries::new(&store).outline(&relative)?;
    let mut out = indexing_note(setup)?;
    if entries.is_empty() {
        let _ = writeln!(
            out,
            "No definitions known for {}; is it indexed (ctxgraph index)?",
            relative.display()
        );
    }
    for entry in entries {
        let span = &entry.node.span;
        let _ = writeln!(
            out,
            "L{}-{}  {}{} {}",
            span.start_line,
            span.end_line,
            "  ".repeat(entry.depth),
            entry.node.kind,
            entry.node.qualified_name
        );
    }
    Ok(out)
}

pub fn graph_overview(setup: &Setup, limit: usize) -> Result<String> {
    let store = setup.open_graph_store()?;
    let overview = GraphQueries::new(&store).overview(limit)?;
    let mut out = indexing_note(setup)?;
    let s = overview.stats;
    let _ = writeln!(
        out,
        "{} files, {} nodes, {} edges, {} references",
        s.files, s.nodes, s.edges, s.references
    );
    out.push_str("Files by language:\n");
    for (language, count) in &overview.languages {
        let _ = writeln!(out, "  {language}: {count}");
    }
    out.push_str("Definitions by kind:\n");
    for (kind, count) in &overview.kinds {
        let _ = writeln!(out, "  {kind}: {count}");
    }
    out.push_str("Largest files:\n");
    for (path, count) in &overview.largest_files {
        let noun = if *count == 1 {
            "definition"
        } else {
            "definitions"
        };
        let _ = writeln!(out, "  {} ({count} {noun})", path.display());
    }
    out.push_str("Most referenced:\n");
    for (node, uses) in &overview.most_referenced {
        let _ = writeln!(out, "  {uses} uses  {}", describe(node));
    }
    write_parts(&mut out, &project_parts(setup, &store)?, limit);
    Ok(out)
}

/// The project's files in groups that use each other, the largest first.
fn project_parts(setup: &Setup, store: &SqliteGraphStore) -> Result<Vec<Part>> {
    let config = &setup.resolved.config;
    let detector = setup
        .registries()?
        .communities
        .build(&config.graph.community_detector, config)?;
    Ok(parts(&store.file_links()?, detector.as_ref()))
}

fn write_parts(out: &mut String, parts: &[Part], limit: usize) {
    let listed = parts
        .iter()
        .filter(|part| part.files.len() >= MIN_PART_FILES)
        .count();
    out.push_str("Parts (files that use each other most):\n");
    for (number, part) in (1..).zip(&parts[..listed.min(limit)]) {
        let _ = writeln!(
            out,
            "  {number}. {} files in {}",
            part.files.len(),
            directories(part)
        );
        let central: Vec<String> = part
            .files
            .iter()
            .take(MAX_PART_FILES)
            .map(|file| file.display().to_string())
            .collect();
        let _ = writeln!(out, "     central: {}", central.join(", "));
        let uses: Vec<String> = part
            .uses
            .iter()
            .filter(|&&used| used < listed)
            .take(MAX_PART_USES)
            .map(|used| (used + 1).to_string())
            .collect();
        if !uses.is_empty() {
            let _ = writeln!(out, "     uses most: {}", uses.join(", "));
        }
    }
    if listed > limit {
        let _ = writeln!(out, "  … {} more parts", listed - limit);
    }
    let ungrouped: usize = parts[listed..].iter().map(|part| part.files.len()).sum();
    if ungrouped > 0 {
        let _ = writeln!(
            out,
            "  {ungrouped} files in groups of fewer than {MIN_PART_FILES}, not listed"
        );
    }
}

/// The directories holding most of a part, with their number of files.
fn directories(part: &Part) -> String {
    let mut counts: BTreeMap<&Path, usize> = BTreeMap::new();
    for file in &part.files {
        let directory = file
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        *counts.entry(directory).or_default() += 1;
    }
    let mut counts: Vec<(&Path, usize)> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut text = counts
        .iter()
        .take(MAX_PART_DIRECTORIES)
        .map(|(directory, files)| format!("{} ({files})", directory.display()))
        .collect::<Vec<_>>()
        .join(", ");
    if counts.len() > MAX_PART_DIRECTORIES {
        let _ = write!(text, ", {} more", counts.len() - MAX_PART_DIRECTORIES);
    }
    text
}

/// The files that belong together with one file.
pub fn graph_community(setup: &Setup, path: &Path, limit: usize) -> Result<String> {
    let relative = relative_path(&setup.project_root, path)
        .ok_or_else(|| not_found(format!("{} is outside the project", path.display())))?;
    let store = setup.open_graph_store()?;
    let part = project_parts(setup, &store)?
        .into_iter()
        .find(|part| part.files.contains(&relative))
        .ok_or_else(|| {
            not_found(format!(
                "{} is not in the graph; is the project indexed (ctxgraph index)?",
                relative.display()
            ))
        })?;
    let mut out = indexing_note(setup)?;
    let others: Vec<&PathBuf> = part.files.iter().filter(|f| **f != relative).collect();
    if others.is_empty() {
        let _ = writeln!(
            out,
            "{} belongs together with no other file.",
            relative.display()
        );
        return Ok(out);
    }
    let _ = writeln!(
        out,
        "{} belongs together with {}, the closest tied to the group first:",
        relative.display(),
        match others.len() {
            1 => "1 other file".to_owned(),
            n => format!("{n} other files"),
        }
    );
    for file in others.iter().take(limit) {
        let _ = writeln!(out, "  {}", file.display());
    }
    if others.len() > limit {
        let _ = writeln!(out, "  … {} more", others.len() - limit);
    }
    Ok(out)
}
