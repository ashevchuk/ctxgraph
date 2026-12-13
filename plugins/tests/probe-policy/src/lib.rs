//! Test plugin: on a call for the tool `Probe` it tries what its `options`
//! ask for (reading or writing a file, an environment variable, a network
//! connection, running forever, allocating, panicking) and reports each
//! outcome in a deny message. Other tools get no opinion.

use std::io::Write as _;

use ctxgraph_plugin_sdk::policy::{Action, Event, Guest, options};
use serde_json::Value;

struct Probe;

fn outcome<T>(result: std::io::Result<T>, ok: impl FnOnce(T) -> String) -> String {
    match result {
        Ok(value) => format!("ok:{}", ok(value)),
        Err(err) => format!("err:{:?}", err.kind()),
    }
}

impl Guest for Probe {
    fn evaluate(event: Event) -> Result<Option<Action>, String> {
        if event.tool_name.as_deref() != Some("Probe") {
            return Ok(None);
        }
        let options: Value = serde_json::from_str(&options()).map_err(|e| e.to_string())?;
        let text = |key: &str| options.get(key).and_then(Value::as_str);
        let mut report = Vec::new();
        if let Some(path) = text("read") {
            report.push(format!(
                "read={}",
                outcome(std::fs::read_to_string(path), |s| s.trim().to_owned())
            ));
        }
        if let Some(path) = text("write") {
            let written = std::fs::File::create(path).and_then(|mut f| f.write_all(b"probe"));
            report.push(format!("write={}", outcome(written, |()| String::new())));
        }
        if let Some(name) = text("env") {
            report.push(format!(
                "env={}",
                std::env::var(name).unwrap_or_else(|_| "unset".to_owned())
            ));
        }
        if let Some(address) = text("connect") {
            let connected = std::net::TcpStream::connect(address);
            report.push(format!("connect={}", outcome(connected, |_| String::new())));
        }
        if let Some(megabytes) = options.get("alloc_mb").and_then(Value::as_u64) {
            let block = vec![1u8; usize::try_from(megabytes).unwrap_or(usize::MAX) << 20];
            report.push(format!(
                "alloc={}",
                block.iter().map(|&b| u64::from(b)).sum::<u64>()
            ));
        }
        if options.get("spin").and_then(Value::as_bool) == Some(true) {
            let mut counter = 0u64;
            loop {
                counter = std::hint::black_box(counter.wrapping_add(1));
            }
        }
        assert!(
            options.get("panic").and_then(Value::as_bool) != Some(true),
            "probe asked to panic"
        );
        if let Some(message) = text("error") {
            return Err(message.to_owned());
        }
        report.push(format!(
            "event={}:{}:{}",
            event
                .output_bytes
                .map_or_else(|| "none".to_owned(), |b| b.to_string()),
            event.tool_input,
            event.project_root.unwrap_or_default()
        ));
        Ok(Some(Action::DenyRedirect(report.join(";"))))
    }
}

ctxgraph_plugin_sdk::policy::export_policy!(Probe);
