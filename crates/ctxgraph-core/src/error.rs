//! Error type shared by all trait implementations.

/// A boxed error from an implementation crate.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Result alias using [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors crossing trait boundaries.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid configuration from {origin}: {message}")]
    Config { origin: String, message: String },

    #[error("cannot decode {host} hook payload: {message}")]
    Decode { host: String, message: String },
    #[error("cannot read {host} transcript: {message}")]
    Transcript { host: String, message: String },

    #[error("cannot encode {host} hook response: {message}")]
    Encode { host: String, message: String },

    #[error("storage error: {0}")]
    Storage(#[source] BoxError),

    #[error("plugin {name}: {message}")]
    Plugin { name: String, message: String },

    #[error(transparent)]
    Other(BoxError),
}
