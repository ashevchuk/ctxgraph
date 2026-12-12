//! Signals: lines that matter in tool output, such as errors and test summaries.

use std::fmt;

use serde::{Deserialize, Serialize};

/// What a signal line reports.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SignalKind {
    Error,
    Warning,
    Failure,
    Panic,
    TestSummary,
    /// A build or tool summary line, such as a count of errors.
    Summary,
    /// A kind contributed by a plugin or configuration.
    Custom(String),
}

impl SignalKind {
    /// Parses a kind name; names that are not built in become `Custom`.
    pub fn from_name(name: &str) -> Self {
        match name {
            "error" => Self::Error,
            "warning" => Self::Warning,
            "failure" => Self::Failure,
            "panic" => Self::Panic,
            "test-summary" => Self::TestSummary,
            "summary" => Self::Summary,
            other => Self::Custom(other.to_owned()),
        }
    }
}

impl fmt::Display for SignalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => f.write_str("error"),
            Self::Warning => f.write_str("warning"),
            Self::Failure => f.write_str("failure"),
            Self::Panic => f.write_str("panic"),
            Self::TestSummary => f.write_str("test-summary"),
            Self::Summary => f.write_str("summary"),
            Self::Custom(name) => f.write_str(name),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Error,
    Fatal,
}

/// One classification of a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    pub kind: SignalKind,
    pub severity: Severity,
}

/// A signal attached to a 1-based line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineSignal {
    pub line: u64,
    pub signal: Signal,
}

/// What a classifier knows about the tool call that produced a line.
#[derive(Debug, Clone, Copy)]
pub struct ClassifyContext<'a> {
    pub tool_name: &'a str,
    /// The shell command, for tools that run one.
    pub command: Option<&'a str>,
}
