//! Access to the git repository.

use std::path::PathBuf;

use crate::commits::{CommitId, RawCommit};

/// A tag and the commit it points to (annotated tags peeled).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub commit: CommitId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    Pushed,
    /// The remote rejected the push, e.g. because the branch moved (non-fast-forward).
    /// With `--atomic`, nothing was updated.
    Rejected {
        message: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("failed to run git: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("`git {args}` failed: {stderr}")]
    Command { args: String, stderr: String },
    #[error("unexpected output from `git {args}`: {message}")]
    Output { args: String, message: String },
}

/// Read and write access to a git repository.
pub trait Repo {
    fn head(&self) -> Result<CommitId, GitError>;

    /// Name of the checked-out branch, `None` when `HEAD` is detached.
    fn current_branch(&self) -> Result<Option<String>, GitError>;

    /// No staged, unstaged, or untracked changes.
    fn is_clean(&self) -> Result<bool, GitError>;

    /// All local tags.
    fn tags(&self) -> Result<Vec<Tag>, GitError>;

    /// Whether `ancestor` is reachable from `descendant`; a commit is its own ancestor.
    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool, GitError>;

    /// Commits reachable from `include` but not from `exclude` (`exclude..include`),
    /// newest first. `exclude = None` returns the whole history of `include`.
    fn commits(
        &self,
        exclude: Option<&CommitId>,
        include: &CommitId,
    ) -> Result<Vec<RawCommit>, GitError>;

    /// Stages `paths` (relative to the repository root) and commits them on the
    /// current branch.
    fn commit_paths(&self, paths: &[PathBuf], message: &str) -> Result<CommitId, GitError>;

    fn create_annotated_tag(
        &self,
        name: &str,
        commit: &CommitId,
        message: &str,
    ) -> Result<(), GitError>;

    /// `git push --atomic <remote> [HEAD:refs/heads/<branch>] refs/tags/<tag>`.
    /// Without `branch`, only the tag is pushed.
    fn push_atomic(
        &self,
        remote: &str,
        branch: Option<&str>,
        tag: &str,
    ) -> Result<PushOutcome, GitError>;

    /// Commit `tag` points to on `remote` (peeled), `None` if the remote lacks it.
    fn remote_tag(&self, remote: &str, tag: &str) -> Result<Option<CommitId>, GitError>;

    fn remote_url(&self, remote: &str) -> Result<String, GitError>;
}
