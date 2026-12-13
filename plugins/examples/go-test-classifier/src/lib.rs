//! Signals in `go test` output: failed tests, failed packages, panics,
//! assertion messages and the per-package summary lines.

use ctxgraph_plugin_sdk::classifier::{Context, Guest, LineSignal, Severity, Signal};

struct GoTest;

fn signal(kind: &str, severity: Severity) -> Signal {
    Signal {
        kind: kind.to_owned(),
        severity,
    }
}

/// `    parser_test.go:42: want 3, got 4`, as printed by `t.Errorf`.
fn is_test_message(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("    ") else {
        return false;
    };
    let Some((file, after)) = rest.split_once(".go:") else {
        return false;
    };
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    !file.contains(' ') && digits > 0 && after[digits..].starts_with(": ")
}

fn classify_line(line: &str) -> Option<Signal> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("--- FAIL:") {
        Some(signal("failure", Severity::Error))
    } else if line == "FAIL" || line.starts_with("FAIL\t") {
        Some(signal("summary", Severity::Error))
    } else if line.starts_with("panic: ") {
        Some(signal("panic", Severity::Fatal))
    } else if line.starts_with("ok  \t") || line == "PASS" {
        Some(signal("test-summary", Severity::Info))
    } else if is_test_message(line) {
        Some(signal("error", Severity::Error))
    } else {
        None
    }
}

impl Guest for GoTest {
    fn is_fallback() -> bool {
        false
    }

    fn classify(_context: Context, lines: Vec<String>) -> Vec<LineSignal> {
        (1u64..)
            .zip(&lines)
            .filter_map(|(line, text)| {
                classify_line(text).map(|signal| LineSignal { line, signal })
            })
            .collect()
    }
}

ctxgraph_plugin_sdk::classifier::export_classifier!(GoTest);
