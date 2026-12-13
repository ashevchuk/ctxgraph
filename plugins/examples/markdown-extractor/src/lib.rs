//! Markdown sections as graph nodes: every ATX heading (`#` to `######`)
//! outside fenced code is a node nested under the nearest enclosing heading,
//! and links to a section (`[text](#anchor)`, `[text](other.md#anchor)`)
//! are references to it by its anchor.

use ctxgraph_plugin_sdk::extractor::{FileGraph, Guest, LanguageInfo, Node, Reference, Span};

struct Markdown;

/// A heading's anchor as GitHub renders it: lowercase, spaces to hyphens,
/// punctuation other than `-` and `_` dropped.
fn anchor(text: &str) -> String {
    text.trim()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c if c.is_alphanumeric() => Some(c.to_lowercase().next().unwrap_or(c)),
            _ => None,
        })
        .collect()
}

/// Level and text of an ATX heading line.
fn heading(line: &str) -> Option<(usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let level = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let text = &rest[level..];
    if !text.is_empty() && !text.starts_with([' ', '\t']) {
        return None;
    }
    Some((level, text.trim().trim_end_matches('#').trim_end()))
}

fn is_fence(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

/// Anchors named by section links in `line`.
fn linked_anchors(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find("](") {
        let after = &rest[open + 2..];
        let Some(close) = after.find(')') else { break };
        let target = &after[..close];
        if let Some((_, fragment)) = target.split_once('#')
            && !fragment.is_empty()
        {
            found.push(fragment.to_owned());
        }
        rest = &after[close..];
    }
    found
}

struct Section {
    level: usize,
    key: String,
    node: usize,
}

impl Guest for Markdown {
    fn info() -> LanguageInfo {
        LanguageInfo {
            version: "1".to_owned(),
            extensions: vec!["md".to_owned(), "markdown".to_owned()],
        }
    }

    fn extract(_path: String, source: Vec<u8>) -> Result<FileGraph, String> {
        let text = String::from_utf8_lossy(&source);
        let mut nodes: Vec<Node> = Vec::new();
        let mut references = Vec::new();
        let mut open: Vec<Section> = Vec::new();
        let mut used_keys = std::collections::HashSet::new();
        let mut in_fence = false;
        let mut offset = 0u64;
        let mut line_number = 0u64;

        let close_until = |open: &mut Vec<Section>,
                           nodes: &mut Vec<Node>,
                           level: usize,
                           end_byte: u64,
                           end_line: u64| {
            while open.last().is_some_and(|s| s.level >= level) {
                let section = open.pop().expect("checked above");
                let span = &mut nodes[section.node].span;
                span.end_byte = end_byte;
                span.end_line = end_line.max(span.start_line);
            }
        };

        for line in text.split_inclusive('\n') {
            line_number += 1;
            let start = offset;
            offset += line.len() as u64;
            let content = line.trim_end_matches(['\n', '\r']);
            if is_fence(content) {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            if let Some((level, title)) = heading(content) {
                close_until(&mut open, &mut nodes, level, start, line_number - 1);
                let name = anchor(title);
                let parent = open.last().map(|s| s.key.clone());
                let path_key = match &parent {
                    Some(parent) => format!("{parent}/{name}"),
                    None => name.clone(),
                };
                let key = if used_keys.insert(path_key.clone()) {
                    path_key
                } else {
                    format!("{path_key}@{line_number}")
                };
                used_keys.insert(key.clone());
                let qualified_name = match parent.as_ref().and_then(|p| {
                    nodes
                        .iter()
                        .find(|n| &n.key == p)
                        .map(|n| n.qualified_name.clone())
                }) {
                    Some(outer) => format!("{outer} > {title}"),
                    None => title.to_owned(),
                };
                open.push(Section {
                    level,
                    key: key.clone(),
                    node: nodes.len(),
                });
                nodes.push(Node {
                    key,
                    parent,
                    kind: "section".to_owned(),
                    name,
                    qualified_name,
                    span: Span {
                        start_byte: start,
                        end_byte: offset,
                        start_line: line_number,
                        end_line: line_number,
                    },
                });
                continue;
            }
            let from = open.last().map_or_else(String::new, |s| s.key.clone());
            for name in linked_anchors(content) {
                references.push(Reference {
                    from: from.clone(),
                    name,
                    kind: "references".to_owned(),
                    line: line_number,
                });
            }
        }
        close_until(&mut open, &mut nodes, 0, offset, line_number);
        Ok(FileGraph {
            nodes,
            edges: Vec::new(),
            references,
        })
    }
}

ctxgraph_plugin_sdk::extractor::export_extractor!(Markdown);
