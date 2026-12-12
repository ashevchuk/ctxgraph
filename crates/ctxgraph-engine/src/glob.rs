//! Minimal glob matching for tool names and paths: `**` matches anything,
//! `*` anything but `/`, `?` one character but `/`.

use regex::Regex;

#[derive(Debug, Clone)]
pub struct Glob {
    pattern: String,
    regex: Regex,
}

impl Glob {
    pub fn new(pattern: &str) -> Result<Self, regex::Error> {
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
        Ok(Self {
            pattern: pattern.to_owned(),
            regex: Regex::new(&out)?,
        })
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.regex.is_match(text)
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }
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
