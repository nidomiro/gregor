//! Commits as read from git and their Conventional Commit interpretation.

use std::fmt;

/// Trailer gregor adds to its own release commits: `Gregor-Release: 1.1.0-rc.1`.
pub const RELEASE_TRAILER: &str = "Gregor-Release";

/// Built-in commit type for hand-written release notes. Never bumps the version.
pub const RELEASE_NOTE_TYPE: &str = "release-note";

/// Full commit hash.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitId(pub String);

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A commit as read from git, before Conventional Commit parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawCommit {
    pub id: CommitId,
    /// Full message: subject, body, and trailers.
    pub message: String,
    pub parent_count: usize,
}

/// A Conventional Commit that is relevant for versioning or release notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub commit: CommitId,
    /// Conventional Commit type, e.g. `feat` or `release-note`.
    pub kind: String,
    pub scope: Option<String>,
    /// Subject after `type(scope)!: `, without a trailing ` (#N)` added by GitHub.
    pub description: String,
    /// Body without the footer block.
    pub body: Option<String>,
    /// `!` after type/scope, or a `BREAKING CHANGE` footer.
    pub breaking: bool,
    /// Text of the `BREAKING CHANGE` footer, if present.
    pub breaking_description: Option<String>,
    /// Pull request number from a trailing ` (#N)` in the subject.
    pub pull_request: Option<u64>,
    /// Version from a `Release-As` footer.
    pub release_as: Option<semver::Version>,
}
