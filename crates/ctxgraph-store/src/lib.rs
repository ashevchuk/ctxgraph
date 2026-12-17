//! SQLite storage for ctxgraph.

mod graph;
mod migrations;
mod open;
mod output;

pub use graph::SqliteGraphStore;
pub use open::{StoreOptions, checkpoint, checkpoint_due};
pub use output::SqliteOutputStore;

/// SQLite integers are `i64`; a larger count or line number (such as
/// `u64::MAX` for "to the end") means the same as the largest one.
fn sql_int(value: impl TryInto<i64>) -> i64 {
    value.try_into().unwrap_or(i64::MAX)
}

fn storage_error(err: impl Into<ctxgraph_core::BoxError>) -> ctxgraph_core::Error {
    ctxgraph_core::Error::Storage(err.into())
}
