//! Finding references to code in tool output and resolving them to nodes.

use std::path::{Path, PathBuf};

use ctxgraph_core::Result;
use ctxgraph_core::graph::{Mention, NodeId, NodeKind};
use ctxgraph_core::traits::{GraphStore, MentionResolver};
use regex::Regex;

use crate::query::prefer_definitions;

/// Most definitions a symbol may match and still be resolved: a name shared
/// by several says nothing about which one is meant.
const UNIQUE_SYMBOL: usize = 1;

/// Nodes fetched to decide whether a symbol is unique. File nodes sort last
/// and are dropped, so this only needs room for one more definition.
const SYMBOL_PROBE: usize = UNIQUE_SYMBOL + 1;

/// Recognizes `path:line[:col]` (rustc `-->`, gcc, eslint, Node stacks),
/// `path(line,col)` (tsc), `File "path", line N` (Python) and names in
/// backticks (`` `parse` ``, `` `Lexer::next` ``). Registered as `default`.
#[derive(Debug, Clone)]
pub struct DefaultMentionResolver {
    location: Regex,
    paren_location: Regex,
    python: Regex,
    symbol: Regex,
}

impl DefaultMentionResolver {
    pub const NAME: &'static str = "default";

    /// Recognizes paths whose extension is one of `extensions`.
    pub fn new(extensions: &[&str]) -> std::result::Result<Self, regex::Error> {
        let mut extensions: Vec<String> = extensions.iter().map(|e| regex::escape(e)).collect();
        // Longer first so `.tsx` is not cut to `.ts`.
        extensions.sort_by_key(|e| std::cmp::Reverse(e.len()));
        let ext = extensions.join("|");
        let path = format!(r"(?P<path>(?:[A-Za-z]:)?[\w.@~/\\-]*\.(?:{ext}))");
        Ok(Self {
            location: Regex::new(&format!(r"{path}:(?P<line>\d+)(?::(?P<col>\d+))?"))?,
            paren_location: Regex::new(&format!(r"{path}\((?P<line>\d+),(?P<col>\d+)\)"))?,
            python: Regex::new(r#"File "(?P<path>[^"]+)", line (?P<line>\d+)"#)?,
            symbol: Regex::new(
                r"`(?P<sym>[A-Za-z_][A-Za-z0-9_]*(?:(?:::|\.)[A-Za-z_][A-Za-z0-9_]*)*)`",
            )?,
        })
    }
}

fn location(captures: &regex::Captures<'_>) -> Option<Mention> {
    Some(Mention::Location {
        path: PathBuf::from(captures.name("path")?.as_str()),
        line: captures.name("line")?.as_str().parse().ok()?,
        column: captures.name("col").and_then(|c| c.as_str().parse().ok()),
    })
}

impl MentionResolver for DefaultMentionResolver {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn find_mentions(&self, line: &str) -> Vec<Mention> {
        let mut found: Vec<Mention> = Vec::new();
        for regex in [&self.paren_location, &self.location, &self.python] {
            found.extend(regex.captures_iter(line).filter_map(|c| location(&c)));
        }
        found.extend(
            self.symbol
                .captures_iter(line)
                .filter_map(|c| c.name("sym"))
                .map(|m| Mention::Symbol(m.as_str().to_owned())),
        );
        found.dedup();
        found
    }

    fn resolve(
        &self,
        mention: &Mention,
        graph: &dyn GraphStore,
        project_root: &Path,
    ) -> Result<Option<NodeId>> {
        match mention {
            Mention::Location { path, line, .. } => {
                let Some(file) = stored_path(graph, path, project_root)? else {
                    return Ok(None);
                };
                // The innermost definition whose lines contain the line.
                Ok(graph
                    .nodes_in_file(&file)?
                    .into_iter()
                    .filter(|n| n.kind != NodeKind::File)
                    .filter(|n| n.span.start_line <= *line && *line <= n.span.end_line)
                    .min_by_key(|n| n.span.end_line - n.span.start_line)
                    .map(|n| n.id))
            }
            Mention::Symbol(name) => {
                let found = prefer_definitions(graph.find_by_name(name, SYMBOL_PROBE)?);
                Ok((found.len() == UNIQUE_SYMBOL)
                    .then(|| found.into_iter().next().map(|n| n.id))
                    .flatten())
            }
        }
    }
}

/// The graph's path for a path printed in output: absolute paths are made
/// relative to the root; a relative path is tried as is and then without
/// its leading directories, since tools print paths relative to where they
/// ran.
fn stored_path(graph: &dyn GraphStore, printed: &Path, root: &Path) -> Result<Option<PathBuf>> {
    let text = printed.to_string_lossy().replace('\\', "/");
    let text = text.trim_start_matches("./");
    let relative = if Path::new(text).is_absolute() || text.chars().nth(1) == Some(':') {
        let root_text = root.to_string_lossy().replace('\\', "/");
        match text.strip_prefix(&format!("{}/", root_text.trim_end_matches('/'))) {
            Some(rest) => rest.to_owned(),
            None => return Ok(None),
        }
    } else {
        text.to_owned()
    };
    let parts: Vec<&str> = relative.split('/').filter(|p| !p.is_empty()).collect();
    for skip in 0..parts.len() {
        let candidate = PathBuf::from(parts[skip..].join("/"));
        if graph.file(&candidate)?.is_some() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver() -> DefaultMentionResolver {
        DefaultMentionResolver::new(&["rs", "c", "h", "py", "ts", "tsx", "js"]).unwrap()
    }

    fn locations(line: &str) -> Vec<(String, u64, Option<u64>)> {
        resolver()
            .find_mentions(line)
            .into_iter()
            .filter_map(|m| match m {
                Mention::Location { path, line, column } => {
                    Some((path.to_string_lossy().into_owned(), line, column))
                }
                Mention::Symbol(_) => None,
            })
            .collect()
    }

    #[test]
    fn locations_in_common_tool_formats() {
        assert_eq!(
            locations(" --> src/parser.rs:4:32"),
            [("src/parser.rs".into(), 4, Some(32))]
        );
        assert_eq!(
            locations("util.c:5:26: error: passing"),
            [("util.c".into(), 5, Some(26))]
        );
        assert_eq!(
            locations("src/model.ts(7,27): error TS2551"),
            [("src/model.ts".into(), 7, Some(27))]
        );
        assert_eq!(
            locations(r#"  File "/w/py/calc.py", line 5, in load"#),
            [("/w/py/calc.py".into(), 5, None)]
        );
        assert_eq!(
            locations("    at loadUsers (/w/js/app.js:5:32)"),
            [("/w/js/app.js".into(), 5, Some(32))]
        );
        assert_eq!(
            locations("src/view.tsx:3:1"),
            [("src/view.tsx".into(), 3, Some(1))]
        );
        assert_eq!(locations("version 1.2.3 released"), Vec::new());
    }

    #[test]
    fn symbols_in_backticks() {
        let symbols: Vec<Mention> = resolver()
            .find_mentions("error: cannot find `parse` in `crate::tok`")
            .into_iter()
            .filter(|m| matches!(m, Mention::Symbol(_)))
            .collect();
        assert_eq!(
            symbols,
            [
                Mention::Symbol("parse".into()),
                Mention::Symbol("crate::tok".into())
            ]
        );
    }
}
