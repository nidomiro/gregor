//! `gregor release` (§8.2): checks, file updates, release commit, annotated tag, atomic
//! push, and the GitHub Release. Finishes an interrupted release instead of planning a
//! new one, and undoes its local commit and tag when the push fails.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::civil::Date;

use crate::changelog::{self, Entry};
use crate::commits::{CommitId, RELEASE_TRAILER};
use crate::config::Config;
use crate::context::{Context, ContextError, NextRelease, TaggedRelease};
use crate::forge::{Forge, ForgeError, NewRelease};
use crate::git::{GitError, PushOutcome, PushRejection, Repo};
use crate::planner::ReleasePlan;
use crate::release::Release;
use crate::report::{FileDiff, ReleaseReport, ReleaseStatus, display_path};
use crate::updaters::{FileChange, FileUpdateError, plan_file_updates};
use crate::version::ReleaseVersion;

/// What `gregor release` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseOptions<'a> {
    pub channel: &'a str,
    pub release_as: Option<semver::Version>,
    /// Abort unless the release gets exactly this version.
    pub expect_version: Option<&'a str>,
    /// Abort unless `HEAD` is exactly this commit.
    pub expect_sha: Option<&'a str>,
    /// Remote to push to.
    pub remote: &'a str,
    /// Check everything, write nothing.
    pub dry_run: bool,
    /// Date of a new release's entry.
    pub date: Date,
}

#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    #[error(transparent)]
    Context(#[from] ContextError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Files(#[from] FileUpdateError),
    #[error(transparent)]
    Forge(#[from] ForgeError),
    #[error(
        "the working tree has uncommitted or untracked changes; gregor releases only from a \
         clean checkout"
    )]
    DirtyTree,
    #[error("HEAD is {head}, but --expect-sha is {expected}; the branch moved since the plan")]
    ShaMismatch { expected: String, head: String },
    #[error("--expect-version is {expected}, but {actual}")]
    VersionMismatch { expected: String, actual: String },
    #[error("cannot write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "branch or tag moved on the remote; rerun the release (the local release commit and \
         tag were removed)\n{message}"
    )]
    PushStale { message: String },
    #[error(
        "the remote refused the push (branch protection?); the local release commit and tag \
         were removed\n{message}"
    )]
    PushRefused { message: String },
    #[error("pushing the release failed; the local release commit and tag were removed: {0}")]
    Push(GitError),
    #[error(
        "HEAD's release tag `{tag}` is not on the remote `{remote}`; push it \
         (`git push {remote} refs/tags/{tag}`) or delete it (`git tag --delete {tag}`)"
    )]
    TagNotPushed { tag: String, remote: String },
    #[error("release tag `{tag}` points to {local} here but to {remote_commit} on `{remote}`")]
    TagDiffers {
        tag: String,
        local: String,
        remote: String,
        remote_commit: String,
    },
    #[error(
        "pushed `{tag}`, but creating its GitHub Release failed; rerun `gregor release` to \
         create it: {source}"
    )]
    Publish {
        tag: String,
        #[source]
        source: ForgeError,
    },
    #[error("{error}; undoing the local release changes failed as well: {undo}")]
    UndoFailed {
        error: Box<ReleaseError>,
        undo: Box<ReleaseError>,
    },
}

/// Runs `gregor release` on the repository at `root`.
///
/// Before anything is written: a clean working tree, an allowed branch, `HEAD` equal to
/// `expect_sha`, and the version equal to `expect_version`. A release of the channel
/// that is already tagged at `HEAD` (or at `HEAD`'s release commit) takes precedence
/// over planning a new one ([`Context::next`]): its tag must be on the remote, and then
/// only its missing GitHub Release is created.
pub async fn release<R: Repo, F: Forge>(
    context: &Context<'_, R>,
    repo: &R,
    root: &Path,
    config: &Config,
    forge: &F,
    options: &ReleaseOptions<'_>,
) -> Result<ReleaseReport, ReleaseError> {
    if !repo.is_clean()? {
        return Err(ReleaseError::DirtyTree);
    }
    let head = context.head();
    if let Some(expected) = options.expect_sha
        && expected != head.0
    {
        return Err(ReleaseError::ShaMismatch {
            expected: expected.to_owned(),
            head: head.0.clone(),
        });
    }
    let mut warnings: Vec<String> = context.warnings().iter().map(ToString::to_string).collect();
    match context.next(options.channel, options.release_as.clone())? {
        NextRelease::Nothing => {
            if let Some(expected) = options.expect_version {
                return Err(ReleaseError::VersionMismatch {
                    expected: expected.to_owned(),
                    actual: format!(
                        "there is nothing to release in channel `{}`",
                        options.channel
                    ),
                });
            }
            Ok(ReleaseReport {
                release_created: false,
                dry_run: options.dry_run,
                status: ReleaseStatus::NothingToRelease,
                channel: options.channel.to_owned(),
                version: None,
                tag: None,
                prerelease: None,
                make_latest: None,
                sha: None,
                release_url: None,
                steps: Vec::new(),
                file_changes: Vec::new(),
                entry: None,
                warnings,
            })
        }
        NextRelease::Planned(plan) => {
            expect_version(options, &plan.version)?;
            warnings.extend(plan.warnings.iter().map(ToString::to_string));
            release_new(context, repo, root, config, forge, options, &plan, warnings).await
        }
        NextRelease::Tagged(tagged) => {
            expect_version(options, &tagged.release.version)?;
            resume(context, repo, forge, options, &tagged, warnings).await
        }
    }
}

/// File changes for `version`, reading the files from the working tree at `root`.
pub fn file_changes(
    root: &Path,
    config: &Config,
    version: &ReleaseVersion,
) -> Result<Vec<FileChange>, FileUpdateError> {
    plan_file_updates(&config.files, version, |path| {
        fs::read_to_string(root.join(path))
    })
}

/// Whether a release of `version` becomes GitHub's "latest" release (§8.3): only a
/// stable version that is not below any stable release in `releases`.
pub fn make_latest(releases: &[Release], version: &ReleaseVersion) -> bool {
    version.is_stable()
        && releases
            .iter()
            .filter(|release| release.version.is_stable())
            .all(|release| release.version <= *version)
}

fn expect_version(options: &ReleaseOptions, version: &ReleaseVersion) -> Result<(), ReleaseError> {
    match options.expect_version {
        Some(expected) if expected != version.to_string() => Err(ReleaseError::VersionMismatch {
            expected: expected.to_owned(),
            actual: format!("the release would be {version}"),
        }),
        _ => Ok(()),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the parts of one release run; a struct would only rename them"
)]
async fn release_new<R: Repo, F: Forge>(
    context: &Context<'_, R>,
    repo: &R,
    root: &Path,
    config: &Config,
    forge: &F,
    options: &ReleaseOptions<'_>,
    plan: &ReleasePlan,
    warnings: Vec<String>,
) -> Result<ReleaseReport, ReleaseError> {
    let branch = context.release_branch()?.name;
    let changes = file_changes(root, config, &plan.version)?;
    let entry = context.planned_entry(plan, options.date);
    let body = render_body(&entry);
    let prerelease = !plan.version.is_stable();
    let latest = make_latest(context.releases(), &plan.version);
    let message = format!(
        "chore(release): {}\n\n{RELEASE_TRAILER}: {}",
        plan.tag, plan.version
    );
    let head = context.head();

    let mut steps = Vec::new();
    if !changes.is_empty() {
        let paths: Vec<String> = changes
            .iter()
            .map(|change| format!("`{}`", display_path(&change.path)))
            .collect();
        steps.push(format!("update {}", paths.join(", ")));
        steps.push(format!(
            "commit `chore(release): {}` on `{branch}`",
            plan.tag
        ));
        steps.push(format!("tag the release commit as `{}`", plan.tag));
        steps.push(format!(
            "push `{branch}` and `{}` to `{}` atomically",
            plan.tag, options.remote
        ));
    } else {
        steps.push(format!("tag {} as `{}`", head.short(), plan.tag));
        steps.push(format!("push `{}` to `{}`", plan.tag, options.remote));
    }
    steps.push(create_step(&plan.tag, prerelease, latest));

    let mut report = ReleaseReport {
        release_created: false,
        dry_run: options.dry_run,
        status: ReleaseStatus::Released,
        channel: options.channel.to_owned(),
        version: Some(plan.version.to_string()),
        tag: Some(plan.tag.clone()),
        prerelease: Some(prerelease),
        make_latest: Some(latest),
        sha: changes.is_empty().then(|| head.0.clone()),
        release_url: None,
        steps,
        file_changes: changes.iter().map(FileDiff::from).collect(),
        entry: Some(entry),
        warnings,
    };
    if options.dry_run {
        return Ok(report);
    }

    let mut undo = Undo {
        original: head.clone(),
        uncommitted: Vec::new(),
        committed: false,
        tag: None,
    };
    for change in &changes {
        let path = root.join(&change.path);
        undo.uncommitted.push(change);
        if let Err(source) = fs::write(&path, &change.after) {
            return Err(undo.fail(repo, root, ReleaseError::Write { path, source }));
        }
    }
    let tagged = if changes.is_empty() {
        head.clone()
    } else {
        let paths: Vec<PathBuf> = changes.iter().map(|change| change.path.clone()).collect();
        let commit = match repo.commit_paths(&paths, &message) {
            Ok(commit) => commit,
            Err(error) => return Err(undo.fail(repo, root, error.into())),
        };
        undo.uncommitted.clear();
        undo.committed = true;
        commit
    };
    if let Err(error) = repo.create_annotated_tag(&plan.tag, &tagged, &plan.tag) {
        return Err(undo.fail(repo, root, error.into()));
    }
    undo.tag = Some(plan.tag.clone());

    let pushed_branch = undo.committed.then_some(branch.as_str());
    let error = match repo.push_atomic(options.remote, pushed_branch, &plan.tag) {
        Ok(PushOutcome::Pushed) => None,
        Ok(PushOutcome::Rejected {
            reason: PushRejection::Stale,
            message,
        }) => Some(ReleaseError::PushStale { message }),
        Ok(PushOutcome::Rejected {
            reason: PushRejection::Remote,
            message,
        }) => Some(ReleaseError::PushRefused { message }),
        Err(error) => Some(ReleaseError::Push(error)),
    };
    if let Some(error) = error {
        return Err(undo.fail(repo, root, error));
    }

    let published = forge
        .create_release(&NewRelease {
            tag: plan.tag.clone(),
            name: plan.tag.clone(),
            body,
            prerelease,
            make_latest: latest,
        })
        .await
        .map_err(|source| ReleaseError::Publish {
            tag: plan.tag.clone(),
            source,
        })?;
    report.release_created = true;
    report.sha = Some(tagged.0);
    report.release_url = Some(published.url);
    Ok(report)
}

/// Finishes a release that is tagged already: its tag must be on the remote at the same
/// commit; then only a missing GitHub Release is created.
async fn resume<R: Repo, F: Forge>(
    context: &Context<'_, R>,
    repo: &R,
    forge: &F,
    options: &ReleaseOptions<'_>,
    tagged: &TaggedRelease,
    warnings: Vec<String>,
) -> Result<ReleaseReport, ReleaseError> {
    let release = &tagged.release;
    match repo.remote_tag(options.remote, &release.tag)? {
        Some(commit) if commit == release.commit => {}
        Some(commit) => {
            return Err(ReleaseError::TagDiffers {
                tag: release.tag.clone(),
                local: release.commit.0.clone(),
                remote: options.remote.to_owned(),
                remote_commit: commit.0,
            });
        }
        None => {
            return Err(ReleaseError::TagNotPushed {
                tag: release.tag.clone(),
                remote: options.remote.to_owned(),
            });
        }
    }
    let prerelease = !release.version.is_stable();
    let latest = make_latest(context.releases(), &release.version);
    let entry = context.released_entry(release)?;
    let body = render_body(&entry);
    let existing = forge.find_release(&release.tag).await?;

    let mut steps = Vec::new();
    if existing.is_none() {
        if tagged.on_release_commit {
            let branch = context.release_branch()?.name;
            steps.push(format!(
                "move `{branch}` to the release commit {}",
                release.commit.short()
            ));
        }
        steps.push(create_step(&release.tag, prerelease, latest));
    }
    let mut report = ReleaseReport {
        release_created: false,
        dry_run: options.dry_run,
        status: if existing.is_some() {
            ReleaseStatus::AlreadyReleased
        } else {
            ReleaseStatus::Resumed
        },
        channel: options.channel.to_owned(),
        version: Some(release.version.to_string()),
        tag: Some(release.tag.clone()),
        prerelease: Some(prerelease),
        make_latest: Some(latest),
        sha: Some(release.commit.0.clone()),
        release_url: existing.map(|published| published.url),
        steps,
        file_changes: Vec::new(),
        entry: Some(entry),
        warnings,
    };
    if report.status == ReleaseStatus::AlreadyReleased || options.dry_run {
        return Ok(report);
    }

    // Leave the checkout where a release run that went through leaves it.
    if tagged.on_release_commit {
        repo.reset_keep(&release.commit)?;
    }
    let published = forge
        .create_release(&NewRelease {
            tag: release.tag.clone(),
            name: release.tag.clone(),
            body,
            prerelease,
            make_latest: latest,
        })
        .await
        .map_err(|source| ReleaseError::Publish {
            tag: release.tag.clone(),
            source,
        })?;
    report.release_created = true;
    report.release_url = Some(published.url);
    Ok(report)
}

fn create_step(tag: &str, prerelease: bool, latest: bool) -> String {
    format!(
        "create GitHub Release `{tag}` ({}, {})",
        if prerelease { "prerelease" } else { "stable" },
        if latest { "latest" } else { "not latest" }
    )
}

/// The GitHub Release body: the rendered release entry, as in `gregor plan`.
fn render_body(entry: &Entry) -> String {
    changelog::render_markdown(std::slice::from_ref(entry))
}

/// The local changes a release made so far, undone when it cannot be completed.
struct Undo<'a> {
    original: CommitId,
    /// Files written but not committed.
    uncommitted: Vec<&'a FileChange>,
    committed: bool,
    tag: Option<String>,
}

impl Undo<'_> {
    /// Undoes everything and returns `error`, or [`ReleaseError::UndoFailed`].
    fn fail<R: Repo>(&self, repo: &R, root: &Path, error: ReleaseError) -> ReleaseError {
        match self.run(repo, root) {
            Ok(()) => error,
            Err(undo) => ReleaseError::UndoFailed {
                error: Box::new(error),
                undo: Box::new(undo),
            },
        }
    }

    fn run<R: Repo>(&self, repo: &R, root: &Path) -> Result<(), ReleaseError> {
        if let Some(tag) = &self.tag {
            repo.delete_tag(tag)?;
        }
        // Also unstages files whose commit failed.
        if self.committed || !self.uncommitted.is_empty() {
            repo.reset_keep(&self.original)?;
        }
        for change in &self.uncommitted {
            let path = root.join(&change.path);
            fs::write(&path, &change.before)
                .map_err(|source| ReleaseError::Write { path, source })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::release::TagTemplate;
    use crate::version::Channels;

    fn release(tag: &str) -> Release {
        let channels = Channels::new(vec!["beta".into(), "rc".into()]);
        Release {
            tag: tag.into(),
            version: TagTemplate::new("v{version}")
                .unwrap()
                .parse(tag, &channels)
                .unwrap(),
            commit: CommitId(format!("commit-of-{tag}")),
            reachable: true,
        }
    }

    #[test]
    fn only_the_highest_stable_version_becomes_latest() {
        let releases = [
            release("v1.0.0"),
            release("v1.1.0"),
            release("v1.2.0-rc.1"),
            release("v1.0.1"),
        ];

        let latest = ["v1.0.1", "v1.1.0", "v1.1.1", "v1.2.0-rc.1", "v1.2.0"]
            .map(|tag| make_latest(&releases, &release(tag).version));

        assert_eq!(latest, [false, true, true, false, true]);
    }
}
