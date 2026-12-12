//! SQLite storage for ctxgraph.

mod migrations;
mod open;
mod output;

pub use open::StoreOptions;
pub use output::SqliteOutputStore;

fn storage_error(err: impl Into<ctxgraph_core::BoxError>) -> ctxgraph_core::Error {
    ctxgraph_core::Error::Storage(err.into())
}
