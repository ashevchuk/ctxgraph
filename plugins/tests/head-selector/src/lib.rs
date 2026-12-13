//! Test plugin: shows the first `lines` lines (option, default 3) and every
//! line with a signal.

use ctxgraph_plugin_sdk::selector::{Guest, Input, LineRange, options};
use serde_json::Value;

struct Head;

impl Guest for Head {
    fn select(input: Input) -> Vec<LineRange> {
        let head = serde_json::from_str::<Value>(&options())
            .ok()
            .and_then(|o| o.get("lines").and_then(Value::as_u64))
            .unwrap_or(3);
        let total = input.lines.len() as u64;
        let mut shown: Vec<LineRange> = Vec::new();
        if total > 0 && head > 0 {
            shown.push(LineRange {
                first: 1,
                last: head.min(total),
            });
        }
        for signal in &input.signals {
            let line = signal.line;
            match shown.last_mut() {
                Some(last) if line <= last.last + 1 => last.last = last.last.max(line),
                _ => shown.push(LineRange {
                    first: line,
                    last: line,
                }),
            }
        }
        shown
    }
}

ctxgraph_plugin_sdk::selector::export_selector!(Head);
