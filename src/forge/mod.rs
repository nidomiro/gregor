//! Code hosting platforms: creating releases.

pub mod github;

/// A release to publish on the forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRelease {
    /// Existing tag the release belongs to.
    pub tag: String,
    pub name: String,
    /// Markdown release notes.
    pub body: String,
    pub prerelease: bool,
    /// Whether the forge should mark this release as the latest one.
    pub make_latest: bool,
}

/// A release that exists on the forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedRelease {
    pub tag: String,
    /// Web URL of the release page.
    pub url: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    #[error("unsupported remote URL `{0}`")]
    UnsupportedRemote(String),
    #[error("API request failed: {message}")]
    Api { message: String },
}

pub trait Forge {
    /// The release for `tag`, `None` if there is none.
    fn find_release(
        &self,
        tag: &str,
    ) -> impl Future<Output = Result<Option<PublishedRelease>, ForgeError>> + Send;

    fn create_release(
        &self,
        release: &NewRelease,
    ) -> impl Future<Output = Result<PublishedRelease, ForgeError>> + Send;
}
