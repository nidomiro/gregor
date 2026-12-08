//! Format-preserving version updates in files.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("{locator} not found")]
    NotFound { locator: String },
    #[error("cannot parse file: {message}")]
    Parse { message: String },
}

/// Replaces the version at the configured location in a file's content. Every byte
/// outside the replaced span stays unchanged.
pub trait FileUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError>;
}
