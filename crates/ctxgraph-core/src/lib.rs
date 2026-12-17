//! Domain types, traits, configuration model and errors for ctxgraph.
//!
//! This crate performs no I/O: callers read files and environment variables
//! and pass their contents in.

pub mod config;
pub mod error;
pub mod event;
pub mod graph;
pub mod journal;
pub mod output;
pub mod plugin;
pub mod signal;
pub mod traits;

pub use error::{BoxError, Error, Result};
