//! Retrieval and graph operations shared by the CLI and the MCP server.
//! Each returns the text to show; both front ends print it unchanged.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ctxgraph_core::graph::{
    Ambiguity, Direction, DynamicForm, EdgeKind, Node, NodeId, NodeKind, Unlinked,
    UnlinkedReference,
};
use ctxgraph_core::journal::JournalInput;
use ctxgraph_core::output::{LineRange, SearchMode, SearchQuery, SourceId};
use ctxgraph_core::traits::{GraphStore, OutputStore};
use ctxgraph_core::{Error, Result};
use ctxgraph_graph::community::{Part, parts};
use ctxgraph_graph::index::{EditOutcome, relative_path};
use ctxgraph_graph::query::{GraphQueries, OutlineEntry, PathOptions, PathSearch};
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
/// Most times an answer is worked out again after re-indexing the files it
/// named; a later answer can name further changed files.
const MAX_REFRESH_ROUNDS: usize = 3;
/// Definitions a path search that found nothing reached whose calls are
/// examined, nearest first; resolving them all again would cost as much as
/// the search.
const MAX_BREAK_NODES: usize = 200;
/// Most unlinked calls listed for a path search that found nothing.
const MAX_BREAKS_LISTED: usize = 20;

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

/// A graph answer and the indexed files whose lines it prints.
#[derive(Default)]
struct Answer {
    text: String,
    files: BTreeSet<PathBuf>,
}

impl Answer {
    /// [`describe`], remembering the node's file.
    fn describe(&mut self, node: &Node) -> String {
        self.files.insert(node.path.clone());
        describe(node)
    }
}

/// Files an answer named that changed since indexing and were not
/// re-indexed, with the reason.
#[derive(Default)]
struct StaleFiles {
    queued: Vec<PathBuf>,
    failed: Vec<(PathBuf, String)>,
}

/// Works out a graph answer, after first bringing up to date the files it
/// names that changed since they were indexed (outside the agent's edits,
/// such as a checkout), and says which files those were.
fn fresh_answer(
    setup: &Setup,
    work: impl Fn(&SqliteGraphStore) -> Result<Answer>,
) -> Result<String> {
    let store = setup.open_graph_store()?;
    let mut answer = work(&store)?;
    let mut attempted = BTreeSet::new();
    let mut reindexed = Vec::new();
    let mut stale = StaleFiles::default();
    let mut registries = None;
    for _ in 0..MAX_REFRESH_ROUNDS {
        let mut changed = Vec::new();
        for file in &answer.files {
            if !attempted.contains(file) && setup.changed_since_indexed(&store, file)? {
                changed.push(file.clone());
            }
        }
        if changed.is_empty() {
            break;
        }
        let mut applied = false;
        for file in changed {
            attempted.insert(file.clone());
            let outcome = match &registries {
                Some(registries) => Ok(registries),
                None => setup.registries().map(|built| &*registries.insert(built)),
            }
            .and_then(|registries| setup.file_changed(registries, &setup.project_root.join(&file)));
            match outcome {
                Ok(EditOutcome::Applied(_)) => {
                    applied = true;
                    reindexed.push(file);
                }
                Ok(EditOutcome::Queued) => stale.queued.push(file),
                Err(err) => stale.failed.push((file, err.to_string())),
            }
        }
        if !applied {
            break;
        }
        // An answer that fails now, such as a name whose file lost it, still
        // says what was re-indexed, or the failure reads as a missing index.
        answer = work(&store)
            .map_err(|err| not_found(format!("{}{err}", freshness_notes(&reindexed, &stale))))?;
    }
    let mut out = indexing_note(setup)?;
    out.push_str(&freshness_notes(&reindexed, &stale));
    out.push_str(&answer.text);
    Ok(out)
}

/// The lines naming the files an answer re-indexed first or found stale.
fn freshness_notes(reindexed: &[PathBuf], stale: &StaleFiles) -> String {
    let mut out = String::new();
    if !reindexed.is_empty() {
        let _ = writeln!(
            out,
            "Re-indexed first, changed since indexing: {}",
            path_list(reindexed)
        );
    }
    if !stale.queued.is_empty() {
        let _ = writeln!(
            out,
            "Changed since indexing, lines may be off (the running indexer re-indexes them): {}",
            path_list(&stale.queued)
        );
    }
    for (file, error) in &stale.failed {
        let _ = writeln!(
            out,
            "Changed since indexing, lines may be off (re-indexing failed: {error}): {}",
            file.display()
        );
    }
    out
}

fn path_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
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

/// The outline of one file without the declarations defined in the same
/// file: the definition's range is the one to read.
pub(crate) fn file_outline(store: &SqliteGraphStore, relative: &Path) -> Result<Vec<OutlineEntry>> {
    let mut entries = GraphQueries::new(store).outline(relative)?;
    let ids: Vec<NodeId> = entries.iter().map(|e| e.node.id.clone()).collect();
    let declared = store.declarations_among(&ids)?;
    if declared.is_empty() {
        return Ok(entries);
    }
    let defined: HashSet<(NodeKind, String)> = entries
        .iter()
        .filter(|e| !declared.contains(&e.node.id))
        .map(|e| (e.node.kind.clone(), e.node.qualified_name.clone()))
        .collect();
    entries.retain(|e| {
        !declared.contains(&e.node.id)
            || !defined.contains(&(e.node.kind.clone(), e.node.qualified_name.clone()))
    });
    Ok(entries)
}

/// Nodes named `name` (or with that qualified name, or that id).
pub fn graph_node(setup: &Setup, name: &str, limit: usize) -> Result<String> {
    fresh_answer(setup, |store| {
        let mut answer = Answer::default();
        let nodes = if name.contains('#') {
            store.node(&NodeId(name.to_owned()))?.into_iter().collect()
        } else {
            store.find_by_name(name, limit.max(1))?
        };
        if nodes.is_empty() {
            let _ = writeln!(answer.text, "No node named {name}.");
        }
        for node in nodes {
            let line = answer.describe(&node);
            let _ = writeln!(answer.text, "{line}");
        }
        Ok(answer)
    })
}

pub fn graph_neighbors(
    setup: &Setup,
    node: &str,
    direction: Direction,
    kinds: &[EdgeKind],
    limit: usize,
) -> Result<String> {
    fresh_answer(setup, |store| {
        let center = resolve_node(store, node)?;
        let mut answer = Answer::default();
        let line = answer.describe(&center);
        let _ = writeln!(answer.text, "{line}");
        let neighbors = GraphQueries::new(store).neighbors(&center.id, direction, kinds)?;
        if neighbors.is_empty() {
            answer.text.push_str("  (no neighbors)\n");
        }
        for (edge, other) in neighbors.iter().take(limit) {
            let arrow = if edge.from == center.id { "->" } else { "<-" };
            let other = answer.describe(other);
            let _ = writeln!(
                answer.text,
                "  {arrow} {} ({}) {other}",
                edge.kind,
                provenance(edge)
            );
        }
        if neighbors.len() > limit {
            let _ = writeln!(answer.text, "  … {} more", neighbors.len() - limit);
        }
        if direction != Direction::Incoming {
            let max = setup.resolved.config.graph.max_reference_candidates;
            for reference in store.ambiguous_references(&center.id)? {
                if kinds.is_empty() || kinds.contains(&reference.kind) {
                    let reason = ambiguity_reason(reference.reason, max);
                    let among = ambiguous_among(reference.reason, reference.candidates);
                    let _ = writeln!(
                        answer.text,
                        "  -> {} {}: ambiguous, {among} ({reason}); not linked",
                        reference.kind, reference.name
                    );
                }
            }
        }
        Ok(answer)
    })
}

pub fn graph_path(setup: &Setup, from: &str, to: &str, options: &PathOptions) -> Result<String> {
    let options = &PathOptions {
        max_fanout: setup.resolved.config.graph.max_path_fanout,
        ..options.clone()
    };
    fresh_answer(setup, |store| {
        let start = resolve_node(store, from)?;
        let goal = resolve_node(store, to)?;
        let mut answer = Answer::default();
        match GraphQueries::new(store).path_search(&start.id, &goal.id, options)? {
            PathSearch::NotFound {
                reached,
                stopped,
                depth_cut,
            } => {
                // Neither end's lines are printed, but a stale file can be
                // why the path is missing.
                answer.files.insert(start.path.clone());
                answer.files.insert(goal.path.clone());
                let _ = writeln!(
                    answer.text,
                    "No path from {} to {} within {} steps.",
                    start.qualified_name, goal.qualified_name, options.max_depth
                );
                if stopped {
                    let _ = writeln!(
                        answer.text,
                        "The search stopped after loading {} nodes.",
                        options.max_nodes
                    );
                } else if depth_cut {
                    let _ = writeln!(
                        answer.text,
                        "Nodes {} steps away were not searched further; a longer path may \
                         exist (raise the step limit, max depth).",
                        options.max_depth
                    );
                }
                let follows_calls = options.direction != Direction::Incoming
                    && (options.kinds.is_empty() || options.kinds.contains(&EdgeKind::Calls));
                if follows_calls {
                    let max = setup.resolved.config.graph.max_reference_candidates;
                    write_breaks(&mut answer, store, &reached, max)?;
                }
            }
            PathSearch::Found(steps) => {
                for step in steps {
                    if let Some(edge) = &step.via {
                        let _ =
                            writeln!(answer.text, "  --{} ({})-->", edge.kind, provenance(edge));
                    }
                    let line = answer.describe(&step.node);
                    let _ = writeln!(answer.text, "{line}");
                }
            }
        }
        Ok(answer)
    })
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn dynamic_reason(form: DynamicForm, key: Option<&str>) -> String {
    match (form, key) {
        (DynamicForm::Variable, _) => {
            "a call of a variable or parameter, whose value the graph does not know".to_owned()
        }
        (DynamicForm::Member, Some(key)) => {
            format!("a call of the member stored under \"{key}\", which no name tells")
        }
        (DynamicForm::Member, None) => "a call of a member chosen at run time".to_owned(),
        (DynamicForm::Getattr, Some(key)) => {
            format!("getattr of \"{key}\", a method looked up by its name at run time")
        }
        (DynamicForm::Getattr, None) => "getattr of a name chosen at run time".to_owned(),
    }
}

/// What an ambiguous reference has too many of.
fn ambiguous_among(reason: Ambiguity, candidates: usize) -> String {
    match reason {
        Ambiguity::TooManyStored => count(
            candidates,
            "function stored in that field",
            "functions stored in that field",
        ),
        Ambiguity::TooManyDefinitions | Ambiguity::LibraryMethod => {
            format!(
                "{} of that name",
                count(candidates, "definition", "definitions")
            )
        }
    }
}

fn ambiguity_reason(reason: Ambiguity, max_candidates: usize) -> String {
    match reason {
        Ambiguity::TooManyDefinitions | Ambiguity::TooManyStored => {
            format!("more than {max_candidates}")
        }
        Ambiguity::LibraryMethod => {
            "called on a value, and library types have such a method too".to_owned()
        }
    }
}

/// Where a path search that found nothing may have broken off: the calls
/// in the definitions it reached that link to nothing, the most telling
/// reasons first. Calls of library code are only counted.
fn write_breaks(
    answer: &mut Answer,
    store: &SqliteGraphStore,
    reached: &[Node],
    max_candidates: usize,
) -> Result<()> {
    let examined = &reached[..reached.len().min(MAX_BREAK_NODES)];
    let mut breaks: Vec<(u8, usize, &Node, UnlinkedReference, String)> = Vec::new();
    let mut counted = [0usize; 3];
    for (nearness, node) in examined.iter().enumerate() {
        for reference in store.unlinked_references(&node.id)? {
            if reference.kind != EdgeKind::Calls {
                continue;
            }
            match break_reason(&reference.why, max_candidates) {
                Listed::Rank(rank, why) => breaks.push((rank, nearness, node, reference, why)),
                Listed::Counted(bucket) => counted[bucket as usize] += 1,
            }
        }
    }
    breaks.sort_by_key(|(rank, nearness, _, reference, _)| (*rank, *nearness, reference.line));
    // A start known only from its declaration has no calls to follow,
    // which would otherwise read as every call being linked.
    if let Some(start) = examined.first()
        && store
            .declarations_among(std::slice::from_ref(&start.id))?
            .contains(&start.id)
    {
        let line = answer.describe(start);
        let _ = writeln!(
            answer.text,
            "Known only from a declaration, with no body to search: {line}"
        );
        if examined.len() == 1 && breaks.is_empty() && counted.iter().all(|&n| n == 0) {
            return Ok(());
        }
    }
    let scope = match (examined.len(), reached.len()) {
        (1, 1) => "the one definition the search reached".to_owned(),
        (examined, reached) if examined < reached => {
            format!("the nearest {examined} of the {reached} definitions the search reached")
        }
        (examined, _) => format!("the {examined} definitions the search reached"),
    };
    if breaks.is_empty() && counted.iter().all(|&n| n == 0) {
        let _ = writeln!(answer.text, "Every call in {scope} is linked.");
        return Ok(());
    }
    let _ = writeln!(answer.text, "Calls that link to nothing in {scope}:");
    for (_, _, node, reference, why) in breaks.iter().take(MAX_BREAKS_LISTED) {
        answer.files.insert(node.path.clone());
        let _ = writeln!(
            answer.text,
            "  {}:{}  {} in {}: {why}",
            node.path.display(),
            reference.line,
            reference.name,
            node.qualified_name
        );
    }
    if breaks.len() > MAX_BREAKS_LISTED {
        let _ = writeln!(answer.text, "  … {} more", breaks.len() - MAX_BREAKS_LISTED);
    }
    if counted.iter().any(|&n| n > 0) {
        let [of_libraries, out_of_reach, undefined] = counted.map(|n| count(n, "call", "calls"));
        let _ = writeln!(
            answer.text,
            "  Not listed, as they look like calls of libraries or macros: {of_libraries} on \
             values of library types or by library names, {out_of_reach} of names the project \
             defines only where they cannot be meant, {undefined} of names the project does \
             not define."
        );
    }
    Ok(())
}

/// Whether an unlinked call is listed where a path breaks, or only counted.
enum Listed {
    /// Listed with its rank (the most telling first) and reason.
    Rank(u8, String),
    Counted(LibraryLike),
}

/// Unlinked calls that look like calls of libraries or macros.
#[derive(Clone, Copy)]
enum LibraryLike {
    /// On a value of a library type, qualified with a library's name, or
    /// by a name library types have as a method.
    Library = 0,
    /// Of a name the project defines only where the call cannot mean it.
    OutOfReach = 1,
    /// Of a name the project does not define.
    Undefined = 2,
}

fn break_reason(why: &Unlinked, max_candidates: usize) -> Listed {
    match why {
        Unlinked::ThroughField { owner } => Listed::Rank(
            0,
            format!("through a field of {owner} (a function pointer or a stored callback)"),
        ),
        Unlinked::Dynamic { form, key } => Listed::Rank(0, dynamic_reason(*form, key.as_deref())),
        Unlinked::NoMember(owner) => Listed::Rank(
            1,
            format!("{owner} has no member of that name the graph knows"),
        ),
        Unlinked::Ambiguous {
            candidates,
            reason: reason @ (Ambiguity::TooManyDefinitions | Ambiguity::TooManyStored),
        } => Listed::Rank(
            2,
            format!(
                "ambiguous, {} ({})",
                ambiguous_among(*reason, *candidates),
                ambiguity_reason(*reason, max_candidates)
            ),
        ),
        Unlinked::LibraryType(_)
        | Unlinked::OutsideQualifier(_)
        | Unlinked::Ambiguous {
            reason: Ambiguity::LibraryMethod,
            ..
        } => Listed::Counted(LibraryLike::Library),
        Unlinked::OutOfReach => Listed::Counted(LibraryLike::OutOfReach),
        Unlinked::NoDefinition => Listed::Counted(LibraryLike::Undefined),
    }
}

/// Definitions of one file (absolute or relative to the project root).
pub fn graph_outline(setup: &Setup, path: &Path) -> Result<String> {
    let relative = relative_path(&setup.project_root, path)
        .ok_or_else(|| not_found(format!("{} is outside the project", path.display())))?;
    fresh_answer(setup, |store| {
        let mut answer = Answer::default();
        answer.files.insert(relative.clone());
        let entries = file_outline(store, &relative)?;
        if entries.is_empty() {
            let _ = writeln!(
                answer.text,
                "No definitions known for {}; is it indexed (ctxgraph index)?",
                relative.display()
            );
        }
        for entry in entries {
            let span = &entry.node.span;
            let _ = writeln!(
                answer.text,
                "L{}-{}  {}{} {}",
                span.start_line,
                span.end_line,
                "  ".repeat(entry.depth),
                entry.node.kind,
                entry.node.qualified_name
            );
        }
        Ok(answer)
    })
}

pub fn graph_overview(setup: &Setup, limit: usize) -> Result<String> {
    fresh_answer(setup, |store| {
        let overview = GraphQueries::new(store).overview(limit)?;
        let mut answer = Answer::default();
        let s = overview.stats;
        let _ = writeln!(
            answer.text,
            "{} files, {} nodes, {} edges, {} references",
            s.files, s.nodes, s.edges, s.references
        );
        answer.text.push_str("Files by language:\n");
        for (language, count) in &overview.languages {
            let _ = writeln!(answer.text, "  {language}: {count}");
        }
        answer.text.push_str("Definitions by kind:\n");
        for (kind, count) in &overview.kinds {
            let _ = writeln!(answer.text, "  {kind}: {count}");
        }
        answer.text.push_str("Largest files:\n");
        for (path, count) in &overview.largest_files {
            let noun = if *count == 1 {
                "definition"
            } else {
                "definitions"
            };
            let _ = writeln!(answer.text, "  {} ({count} {noun})", path.display());
        }
        answer.text.push_str("Most referenced:\n");
        for (node, references) in &overview.most_referenced {
            let line = answer.describe(node);
            let noun = if *references == 1 {
                "reference"
            } else {
                "references"
            };
            let _ = writeln!(answer.text, "  {references} {noun}  {line}");
        }
        write_parts(&mut answer.text, &project_parts(setup, store)?, limit);
        Ok(answer)
    })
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
