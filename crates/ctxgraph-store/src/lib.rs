//! SQLite storage for ctxgraph.

mod graph;
mod migrations;
mod open;
mod output;

pub use graph::SqliteGraphStore;
pub use open::StoreOptions;
pub use output::SqliteOutputStore;

fn storage_error(err: impl Into<ctxgraph_core::BoxError>) -> ctxgraph_core::Error {
    ctxgraph_core::Error::Storage(err.into())
}
