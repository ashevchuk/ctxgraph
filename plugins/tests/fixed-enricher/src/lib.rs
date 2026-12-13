//! Test plugin: contributes one concept node `idea` and edges to it from
//! the location and node its `options` name, plus one edge to a file that
//! does not exist (which the host drops). Its state is `options.state`; it
//! answers unchanged when called with that state, and fails when
//! `options.fail` is set.

use ctxgraph_plugin_sdk::enricher::{
    Confidence, Contribution, Edge, Endpoint, Enrichment, Guest, Location, Node, options,
};
use serde_json::Value;

struct Fixed;

fn location(path: &str, line: u64) -> Endpoint {
    Endpoint::At(Location {
        path: path.to_owned(),
        line,
    })
}

impl Guest for Fixed {
    fn version() -> String {
        "1".to_owned()
    }

    fn enrich(_project_root: String, previous_state: Option<String>) -> Result<Enrichment, String> {
        let options: Value = serde_json::from_str(&options()).map_err(|e| e.to_string())?;
        let text = |key: &str| options.get(key).and_then(Value::as_str).unwrap_or_default();
        if let Some(message) = options.get("fail").and_then(Value::as_str) {
            return Err(message.to_owned());
        }
        let state = text("state").to_owned();
        if previous_state.as_deref() == Some(state.as_str()) {
            return Ok(Enrichment::Unchanged);
        }
        let idea = || Endpoint::Own("idea".to_owned());
        let mut edges = vec![
            Edge {
                from: location(
                    text("path"),
                    options.get("line").and_then(Value::as_u64).unwrap_or(1),
                ),
                to: idea(),
                kind: "relates_to".to_owned(),
                confidence: Confidence::Inferred,
                score: options.get("score").and_then(Value::as_f64),
            },
            Edge {
                from: idea(),
                to: location("missing.rs", 1),
                kind: "relates_to".to_owned(),
                confidence: Confidence::Inferred,
                score: None,
            },
        ];
        if let Some(id) = options.get("node").and_then(Value::as_str) {
            edges.push(Edge {
                from: Endpoint::Node(id.to_owned()),
                to: idea(),
                kind: "rationale_for".to_owned(),
                confidence: Confidence::Extracted,
                score: None,
            });
        }
        Ok(Enrichment::Contribution(Contribution {
            state,
            nodes: vec![Node {
                key: "idea".to_owned(),
                kind: "concept".to_owned(),
                name: "idea".to_owned(),
                qualified_name: "The idea".to_owned(),
                span: None,
            }],
            edges,
        }))
    }
}

ctxgraph_plugin_sdk::enricher::export_enricher!(Fixed);
