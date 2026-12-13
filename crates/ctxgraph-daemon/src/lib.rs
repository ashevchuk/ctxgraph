//! The ctxgraph daemon (design section 5.11): a per-user process that
//! answers hooks with warm state. Hooks work without it.

pub mod client;
pub mod delegate;
pub mod endpoint;
pub mod handler;
pub mod protocol;
pub mod server;
