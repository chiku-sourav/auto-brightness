use thiserror::Error;

pub type Result<T> = std::result::Result<T, DisplayError>;

#[derive(Debug, Error)]
pub enum DisplayError {
    #[error("display '{0}' not found")]
    NotFound(String),

    #[error("display topology changed (generation mismatch for '{0}')")]
    StaleTopology(String),

    #[error("permission denied controlling display '{0}': {1}")]
    PermissionDenied(String, String),

    #[error("display feature unsupported for '{0}': {1}")]
    Unsupported(String, String),

    #[error("display I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("display backend error: {0}")]
    Backend(String),
}
