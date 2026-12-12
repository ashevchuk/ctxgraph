//! Minimal glob matching for tool names and paths: `**` matches anything,
//! `*` anything but `/`, `?` one character but `/`.

use regex::Regex;

/// Common shapes are matched without a regular expression: compiling the
/// first regex in a process costs about a millisecond, a large share of a
/// hook's budget.
#[derive(Debug, Clone)]
enum Matcher {
    Any,
    Exact(String),
    /// `prefix*` where the prefix has no wildcard; `*` excludes `/`.
    Prefix(String),
    Pattern(Regex),
}

#[derive(Debug, Clone)]
pub struct Glob {
    pattern: String,
    matcher: Matcher,
}

impl Glob {
    pub fn new(pattern: &str) -> Result<Self, regex::Error> {
        let is_wild = |c: char| c == '*' || c == '?';
        let matcher = if pattern == "*" {
            Matcher::Any
        } else if !pattern.contains(is_wild) {
            Matcher::Exact(pattern.to_owned())
        } else if let Some(prefix) = pattern.strip_suffix('*')
            && !prefix.contains(is_wild)
        {
            Matcher::Prefix(prefix.to_owned())
        } else {
            Matcher::Pattern(Regex::new(&to_regex(pattern))?)
        };
        Ok(Self {
            pattern: pattern.to_owned(),
            matcher,
        })
    }

    pub fn is_match(&self, text: &str) -> bool {
        match &self.matcher {
            Matcher::Any => !text.contains('/'),
            Matcher::Exact(exact) => text == exact,
            Matcher::Prefix(prefix) => text
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| !rest.contains('/')),
            Matcher::Pattern(regex) => regex.is_match(text),
        }
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }
}

fn to_regex(pattern: &str) -> String {
    let mut out = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                out.push_str(".*");
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            other => out.push_str(&regex::escape(&other.to_string())),
        }
    }
    out.push('$');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        let cases = [
            ("*", "Bash", true),
            ("mcp__*", "mcp__ctxgraph__search", true),
            ("mcp__*_ctxgraph__*", "mcp__plugin_ctxgraph__search", true),
            ("mcp__*_ctxgraph__*", "mcp__other__search", false),
            ("src/*.rs", "src/main.rs", true),
            ("src/*.rs", "src/a/main.rs", false),
            ("src/**.rs", "src/a/main.rs", true),
            ("file?.txt", "file1.txt", true),
            ("a.b", "axb", false),
            ("*", "a/b", false),
            ("Bash", "Bash", true),
            ("Bash", "Bashful", false),
            ("mcp__*", "mcp__a/b", false),
            ("src/**", "src/a/b.rs", true),
        ];
        for (pattern, text, expected) in cases {
            assert_eq!(
                Glob::new(pattern).unwrap().is_match(text),
                expected,
                "{pattern} {text}"
            );
        }
    }
}
