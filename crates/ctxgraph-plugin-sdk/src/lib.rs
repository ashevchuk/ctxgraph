//! Guest-side SDK for writing ctxgraph WASM plugins (design section 5.5.1).
//!
//! Enable the feature of the one world the plugin implements, implement the
//! world's `Guest` trait and export it:
//!
//! ```ignore
//! use ctxgraph_plugin_sdk::classifier::{Context, Guest, LineSignal};
//!
//! struct Lint;
//!
//! impl Guest for Lint {
//!     fn is_fallback() -> bool {
//!         false
//!     }
//!
//!     fn classify(context: Context, lines: Vec<String>) -> Vec<LineSignal> {
//!         Vec::new()
//!     }
//! }
//!
//! ctxgraph_plugin_sdk::classifier::export_classifier!(Lint);
//! ```
//!
//! Build with `cargo build --release --target wasm32-wasip2`.

// The modules below are wit-bindgen output, which rebuilds lists from raw
// parts with equal length and capacity by design.
#![allow(clippy::same_length_and_capacity)]

// The bindings name runtime paths through this crate, so that plugins need
// no direct dependency on wit-bindgen; inside the crate that name is itself.
extern crate self as ctxgraph_plugin_sdk;

#[doc(hidden)]
pub use wit_bindgen;

#[cfg(feature = "classifier")]
pub mod classifier {
    wit_bindgen::generate!({
        path: "../../wit",
        world: "classifier-plugin",
        export_macro_name: "export_classifier",
        pub_export_macro: true,
        default_bindings_module: "ctxgraph_plugin_sdk::classifier",
        runtime_path: "ctxgraph_plugin_sdk::wit_bindgen::rt",
    });

    pub use self::ctxgraph::plugin::host::options;
    pub use self::ctxgraph::plugin::types::{LineSignal, Severity, Signal};
    pub use self::exports::ctxgraph::plugin::classifier::{Context, Guest};
}

#[cfg(feature = "selector")]
pub mod selector {
    wit_bindgen::generate!({
        path: "../../wit",
        world: "selector-plugin",
        export_macro_name: "export_selector",
        pub_export_macro: true,
        default_bindings_module: "ctxgraph_plugin_sdk::selector",
        runtime_path: "ctxgraph_plugin_sdk::wit_bindgen::rt",
    });

    pub use self::ctxgraph::plugin::host::options;
    pub use self::ctxgraph::plugin::types::{LineRange, LineSignal, Severity, Signal};
    pub use self::exports::ctxgraph::plugin::selector::{Guest, Input};
}

#[cfg(feature = "policy")]
pub mod policy {
    wit_bindgen::generate!({
        path: "../../wit",
        world: "policy-plugin",
        export_macro_name: "export_policy",
        pub_export_macro: true,
        default_bindings_module: "ctxgraph_plugin_sdk::policy",
        runtime_path: "ctxgraph_plugin_sdk::wit_bindgen::rt",
    });

    pub use self::ctxgraph::plugin::host::options;
    pub use self::exports::ctxgraph::plugin::policy::{Action, Budget, Event, Guest, HookKind};
}

#[cfg(feature = "extractor")]
pub mod extractor {
    wit_bindgen::generate!({
        path: "../../wit",
        world: "extractor-plugin",
        export_macro_name: "export_extractor",
        pub_export_macro: true,
        default_bindings_module: "ctxgraph_plugin_sdk::extractor",
        runtime_path: "ctxgraph_plugin_sdk::wit_bindgen::rt",
    });

    pub use self::ctxgraph::plugin::host::options;
    pub use self::exports::ctxgraph::plugin::extractor::{
        Confidence, Edge, FileGraph, Guest, LanguageInfo, Node, Reference, Span,
    };
}

#[cfg(feature = "enricher")]
pub mod enricher {
    wit_bindgen::generate!({
        path: "../../wit",
        world: "enricher-plugin",
        export_macro_name: "export_enricher",
        pub_export_macro: true,
        default_bindings_module: "ctxgraph_plugin_sdk::enricher",
        runtime_path: "ctxgraph_plugin_sdk::wit_bindgen::rt",
    });

    pub use self::ctxgraph::plugin::host::options;
    pub use self::exports::ctxgraph::plugin::enricher::{
        Confidence, Contribution, Edge, Endpoint, Enrichment, Guest, Location, Node, Span,
    };
}
