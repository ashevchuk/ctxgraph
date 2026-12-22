//! Composition root: registries, policy evaluation and the hook pipeline.

pub mod detach;
pub mod enrich;
pub mod failopen;
pub mod generated;
pub mod glob;
pub mod hook;
pub mod journal;
pub mod ops;
pub mod pipeline;
pub mod plugins;
pub mod registry;
pub mod rules;
pub mod setup;

pub use failopen::{ErrorSink, FileErrorLog, run_fail_open};
pub use pipeline::{
    Engine, GraphLookup, GraphUpdate, HookContext, SessionStartAction, StoreFactory, Triage,
};
pub use registry::{Registries, Registry};
pub use setup::{IndexRun, Paths, Setup};
