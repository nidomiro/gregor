//! `gregor release` (§8.2): checks, file updates, release commit, annotated tag, atomic
//! push, and the GitHub Release. Finishes an interrupted release instead of planning a
//! new one, and undoes its local commit and tag when the push definitely failed.

use std::fmt::Write as _;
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
    /// Abort unless `HEAD` is exactly this commit, or the release commit made from it.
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
    #[error("branch or tag moved on the remote; rerun the release\n{message}")]
    PushStale { message: String },
    #[error("the remote refused the push (branch protection?)\n{message}")]
    PushRefused { message: String },
    #[error("pushing the release failed: {0}")]
    Push(GitError),
    #[error(
        "pushing `{tag}` failed, and whether `{remote}` received it is unknown: {push}\n\
         Looking it up failed as well: {lookup}\n\
         The local release was kept: rerun `gregor release` to push it, or drop it with {drop}."
    )]
    PushUnknown {
        tag: String,
        remote: String,
        push: Box<GitError>,
        lookup: Box<GitError>,
        /// Commands that undo the local release.
        drop: String,
    },
    #[error("{error}\nThe local release changes were undone.")]
    Undone { error: Box<ReleaseError> },
    #[error("{error}\nUndoing the local release changes failed: {}", join(.undo))]
    UndoFailed {
        error: Box<ReleaseError>,
        undo: Vec<ReleaseError>,
    },
    #[error(
        "release tag `{tag}` is at HEAD but not on `{remote}`, and HEAD is neither `{remote}`'s \
         `{branch}` nor a release commit directly on top of it, so gregor cannot finish it. \
         Push it yourself (`git push --atomic {remote} HEAD:refs/heads/{branch} \
         refs/tags/{tag}`) or drop it (`git tag --delete {tag}`, plus `git reset --keep \
         HEAD~1` if HEAD is its release commit)"
    )]
    TagNotPushed {
        tag: String,
        remote: String,
        branch: String,
    },
    #[error(
        "release tag `{tag}` is at the release commit {commit} on top of HEAD, but not on \
         `{remote}`. Switch to it (`git reset --keep {tag}`) and rerun `gregor release` to \
         push it, or drop it (`git tag --delete {tag}`)"
    )]
    ReleaseCommitNotPushed {
        tag: String,
        commit: String,
        remote: String,
    },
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
        /// What was done: everything but the GitHub Release.
        report: Box<ReleaseReport>,
    },
}

/// `errors` as `a; b; c`.
fn join(errors: &[ReleaseError]) -> String {
    let mut out = String::new();
    for (index, error) in errors.iter().enumerate() {
        if index > 0 {
            out.push_str("; ");
        }
        let _ = write!(out, "{error}");
    }
    out
}

/// Runs `gregor release` on the repository at `root`.
///
/// Before anything is written: a clean working tree, an allowed branch, `HEAD` equal to
/// `expect_sha`, and the version equal to `expect_version`. A release of the channel
/// that is already tagged at `HEAD` (or at `HEAD`'s release commit) takes precedence
/// over planning a new one ([`Context::next`]): it is pushed if it was not, and its
/// missing GitHub Release is created.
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
    let next = context.next(options.channel, options.release_as.clone())?;
    if let Some(expected) = options.expect_sha {
        expect_sha(context, &next, expected)?;
    }
    let mut warnings: Vec<String> = context.warnings().iter().map(ToString::to_string).collect();
    match next {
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
            resume(context, repo, config, forge, options, &tagged, warnings).await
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
/// version not marked as pre-release ([`Config::is_github_prerelease`]) that is not
/// below any release in `releases` that is not marked as pre-release either.
pub fn make_latest(config: &Config, releases: &[Release], version: &ReleaseVersion) -> bool {
    !config.is_github_prerelease(version)
        && releases
            .iter()
            .filter(|release| !config.is_github_prerelease(&release.version))
            .all(|release| release.version <= *version)
}

/// `HEAD` must be the planned commit. A release job that checks out the branch and
/// reruns after the release commit was pushed finds that commit at `HEAD` instead; its
/// parent is the planned commit.
fn expect_sha<R: Repo>(
    context: &Context<'_, R>,
    next: &NextRelease,
    expected: &str,
) -> Result<(), ReleaseError> {
    let head = context.head();
    if expected == head.0 {
        return Ok(());
    }
    if let NextRelease::Tagged(tagged) = next
        && !tagged.on_release_commit
        // An `expected` that is no commit at all is a mismatch, not a git error.
        && matches!(
            context.is_release_commit_on(&CommitId(expected.to_owned()), &tagged.release),
            Ok(true)
        )
    {
        return Ok(());
    }
    Err(ReleaseError::ShaMismatch {
        expected: expected.to_owned(),
        head: head.0.clone(),
    })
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
    let prerelease = config.is_github_prerelease(&plan.version);
    let latest = make_latest(config, context.releases(), &plan.version);
    let message = format!(
        "chore(release): {}\n\n{RELEASE_TRAILER}: {}",
        plan.tag, plan.version
    );
    let head = context.head();
    let with_commit = !changes.is_empty();

    let mut steps = Vec::new();
    if with_commit {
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
    } else {
        steps.push(format!("tag {} as `{}`", head.short(), plan.tag));
    }
    steps.push(push_step(
        with_commit.then_some(branch.as_str()),
        &plan.tag,
        options.remote,
    ));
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
        sha: (!with_commit).then(|| head.0.clone()),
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
    let tagged = if with_commit {
        let paths: Vec<PathBuf> = changes.iter().map(|change| change.path.clone()).collect();
        let commit = match repo.commit_paths(&paths, &message) {
            Ok(commit) => commit,
            Err(error) => return Err(undo.fail(repo, root, error.into())),
        };
        undo.uncommitted.clear();
        undo.committed = true;
        commit
    } else {
        head.clone()
    };
    if let Err(error) = repo.create_annotated_tag(&plan.tag, &tagged, &plan.tag) {
        return Err(undo.fail(repo, root, error.into()));
    }
    undo.tag = Some(plan.tag.clone());

    let pushed_branch = with_commit.then_some(branch.as_str());
    match push(repo, options.remote, pushed_branch, &plan.tag, &tagged) {
        Pushed::Yes => {}
        Pushed::No(error) => return Err(undo.fail(repo, root, error)),
        Pushed::Unknown { push, lookup } => {
            return Err(ReleaseError::PushUnknown {
                tag: plan.tag.clone(),
                remote: options.remote.to_owned(),
                push: Box::new(push),
                lookup: Box::new(lookup),
                drop: undo.commands(),
            });
        }
    }

    report.sha = Some(tagged.0);
    let new_release = NewRelease {
        tag: plan.tag.clone(),
        name: plan.tag.clone(),
        body,
        prerelease,
        make_latest: latest,
    };
    publish(forge, report, &new_release).await
}

/// Finishes a release that is tagged already: pushes the tag (and its release commit)
/// if the remote lacks them, then creates a missing GitHub Release.
async fn resume<R: Repo, F: Forge>(
    context: &Context<'_, R>,
    repo: &R,
    config: &Config,
    forge: &F,
    options: &ReleaseOptions<'_>,
    tagged: &TaggedRelease,
    warnings: Vec<String>,
) -> Result<ReleaseReport, ReleaseError> {
    let release = &tagged.release;
    let branch = context.release_branch()?.name;
    // `Some(with_branch)` when the remote lacks the release and it is to be pushed.
    let mut push_with_branch = None;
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
        None if tagged.on_release_commit => {
            return Err(ReleaseError::ReleaseCommitNotPushed {
                tag: release.tag.clone(),
                commit: release.commit.short().to_owned(),
                remote: options.remote.to_owned(),
            });
        }
        // Interrupted between tagging and pushing: HEAD is the tagged commit.
        None => match repo.remote_branch(options.remote, &branch)? {
            Some(tip) if tip == release.commit => push_with_branch = Some(false),
            Some(tip) if context.is_release_commit_on(&tip, release)? => {
                push_with_branch = Some(true);
            }
            _ => {
                return Err(ReleaseError::TagNotPushed {
                    tag: release.tag.clone(),
                    remote: options.remote.to_owned(),
                    branch,
                });
            }
        },
    }
    let prerelease = config.is_github_prerelease(&release.version);
    let latest = make_latest(config, context.releases(), &release.version);
    let entry = context.released_entry(release)?;
    let body = render_body(&entry);
    let existing = match push_with_branch {
        // A release cannot exist for a tag GitHub does not have.
        Some(_) => None,
        None => forge.find_release(&release.tag).await?,
    };

    let mut steps = Vec::new();
    if existing.is_none() {
        if tagged.on_release_commit {
            steps.push(format!(
                "move `{branch}` to the release commit {}",
                release.commit.short()
            ));
        }
        if let Some(with_branch) = push_with_branch {
            steps.push(push_step(
                with_branch.then_some(branch.as_str()),
                &release.tag,
                options.remote,
            ));
        }
        steps.push(create_step(&release.tag, prerelease, latest));
    }
    let report = ReleaseReport {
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
    if let Some(with_branch) = push_with_branch {
        let pushed_branch = with_branch.then_some(branch.as_str());
        match push(
            repo,
            options.remote,
            pushed_branch,
            &release.tag,
            &release.commit,
        ) {
            Pushed::Yes => {}
            // The local release predates this run; it stays as it is.
            Pushed::No(error) => return Err(error),
            Pushed::Unknown { push, lookup } => {
                return Err(ReleaseError::PushUnknown {
                    tag: release.tag.clone(),
                    remote: options.remote.to_owned(),
                    push: Box::new(push),
                    lookup: Box::new(lookup),
                    drop: drop_commands(&release.tag, with_branch.then_some("HEAD~1")),
                });
            }
        }
    }
    let new_release = NewRelease {
        tag: release.tag.clone(),
        name: release.tag.clone(),
        body,
        prerelease,
        make_latest: latest,
    };
    publish(forge, report, &new_release).await
}

/// Creates `release` on the forge; on failure the error carries `report` with
/// everything but the GitHub Release done.
async fn publish<F: Forge>(
    forge: &F,
    mut report: ReleaseReport,
    release: &NewRelease,
) -> Result<ReleaseReport, ReleaseError> {
    match forge.create_release(release).await {
        Ok(published) => {
            report.release_created = true;
            report.release_url = Some(published.url);
            Ok(report)
        }
        Err(source) => {
            report.status = ReleaseStatus::PublishFailed;
            Err(ReleaseError::Publish {
                tag: release.tag.clone(),
                source,
                report: Box::new(report),
            })
        }
    }
}

/// Whether a push reached the remote.
#[derive(Debug)]
enum Pushed {
    Yes,
    /// The remote is unchanged.
    No(ReleaseError),
    /// `git push` failed without saying why, and looking at the remote failed too.
    Unknown {
        push: GitError,
        lookup: GitError,
    },
}

fn push<R: Repo>(
    repo: &R,
    remote: &str,
    branch: Option<&str>,
    tag: &str,
    tagged: &CommitId,
) -> Pushed {
    match repo.push_atomic(remote, branch, tag) {
        Ok(PushOutcome::Pushed) => Pushed::Yes,
        Ok(PushOutcome::Rejected {
            reason: PushRejection::Stale,
            message,
        }) => Pushed::No(ReleaseError::PushStale { message }),
        Ok(PushOutcome::Rejected {
            reason: PushRejection::Remote,
            message,
        }) => Pushed::No(ReleaseError::PushRefused { message }),
        Err(error) => after_push_error(error, repo.remote_tag(remote, tag), tagged),
    }
}

/// After `git push` failed without a per-ref verdict (e.g. the connection dropped, or a
/// second push URL failed). The push is atomic, so the tag on the remote tells whether
/// it went through: at `tagged` it did, otherwise nothing changed.
fn after_push_error(
    push: GitError,
    lookup: Result<Option<CommitId>, GitError>,
    tagged: &CommitId,
) -> Pushed {
    match lookup {
        Ok(Some(commit)) if commit == *tagged => Pushed::Yes,
        Ok(_) => Pushed::No(ReleaseError::Push(push)),
        Err(lookup) => Pushed::Unknown { push, lookup },
    }
}

fn push_step(branch: Option<&str>, tag: &str, remote: &str) -> String {
    match branch {
        Some(branch) => format!("push `{branch}` and `{tag}` to `{remote}` atomically"),
        None => format!("push `{tag}` to `{remote}`"),
    }
}

fn create_step(tag: &str, prerelease: bool, latest: bool) -> String {
    format!(
        "create GitHub Release `{tag}` ({}, {})",
        if prerelease { "prerelease" } else { "stable" },
        if latest { "latest" } else { "not latest" }
    )
}

/// Shell commands that drop a local release: delete `tag`, and move the branch back to
/// `reset_to` if a release commit was made.
fn drop_commands(tag: &str, reset_to: Option<&str>) -> String {
    match reset_to {
        Some(commit) => format!("`git tag --delete {tag} && git reset --keep {commit}`"),
        None => format!("`git tag --delete {tag}`"),
    }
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
    /// Undoes everything and returns `error`, wrapped to say so.
    fn fail<R: Repo>(&self, repo: &R, root: &Path, error: ReleaseError) -> ReleaseError {
        let undo = self.run(repo, root);
        if undo.is_empty() {
            ReleaseError::Undone {
                error: Box::new(error),
            }
        } else {
            ReleaseError::UndoFailed {
                error: Box::new(error),
                undo,
            }
        }
    }

    /// Runs every step, also after one failed; returns the failures.
    fn run<R: Repo>(&self, repo: &R, root: &Path) -> Vec<ReleaseError> {
        let mut errors = Vec::new();
        if let Some(tag) = &self.tag
            && let Err(error) = repo.delete_tag(tag)
        {
            errors.push(error.into());
        }
        // Also unstages files whose commit failed.
        if (self.committed || !self.uncommitted.is_empty())
            && let Err(error) = repo.reset_keep(&self.original)
        {
            errors.push(error.into());
        }
        for change in &self.uncommitted {
            let path = root.join(&change.path);
            if let Err(source) = fs::write(&path, &change.before) {
                errors.push(ReleaseError::Write { path, source });
            }
        }
        errors
    }

    /// Commands that undo the local release by hand.
    fn commands(&self) -> String {
        let tag = self.tag.as_deref().unwrap_or_default();
        drop_commands(tag, self.committed.then_some(self.original.0.as_str()))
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

    fn config(github_prerelease_channels: Option<Vec<String>>) -> Config {
        let mut config = Config::default();
        config.release.pre_release_channels = vec!["beta".into(), "rc".into()];
        config.release.github_prerelease_channels = github_prerelease_channels;
        config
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
            .map(|tag| make_latest(&config(None), &releases, &release(tag).version));

        assert_eq!(latest, [false, true, true, false, true]);
    }

    #[test]
    fn the_highest_version_not_marked_as_pre_release_becomes_latest() {
        let config = config(Some(vec!["beta".into()]));
        let releases = [
            release("v1.0.0"),
            release("v1.1.0-rc.1"),
            release("v1.2.0-beta.1"),
        ];

        let latest = [
            "v1.0.1",
            "v1.1.0-rc.2",
            "v1.0.1-rc.1",
            "v1.2.0-beta.2",
            "v1.1.0",
        ]
        .map(|tag| make_latest(&config, &releases, &release(tag).version));

        assert_eq!(latest, [false, true, false, false, true]);
    }

    fn git_error(message: &str) -> GitError {
        GitError::Command {
            args: "push".into(),
            stderr: message.into(),
        }
    }

    #[test]
    fn a_failed_push_counts_as_pushed_only_when_the_remote_has_the_tag_at_the_commit() {
        let tagged = CommitId("aaaa".into());
        let lookups = [
            Ok(Some(CommitId("aaaa".into()))),
            Ok(Some(CommitId("bbbb".into()))),
            Ok(None),
            Err(git_error("cannot reach the remote")),
        ];

        let outcomes: Vec<String> = lookups
            .into_iter()
            .map(
                |lookup| match after_push_error(git_error("timeout"), lookup, &tagged) {
                    Pushed::Yes => "pushed".to_owned(),
                    Pushed::No(error) => format!("not pushed: {error}"),
                    Pushed::Unknown { push, lookup } => format!("unknown: {push}; {lookup}"),
                },
            )
            .collect();

        assert_eq!(
            outcomes,
            [
                "pushed",
                "not pushed: pushing the release failed: `git push` failed: timeout",
                "not pushed: pushing the release failed: `git push` failed: timeout",
                "unknown: `git push` failed: timeout; `git push` failed: cannot reach the remote",
            ]
        );
    }

    #[test]
    fn a_failed_undo_reports_every_failure() {
        let error = ReleaseError::UndoFailed {
            error: Box::new(ReleaseError::PushRefused {
                message: "HEAD:refs/heads/main [remote rejected]".into(),
            }),
            undo: vec![
                ReleaseError::Git(git_error("tag busy")),
                ReleaseError::Write {
                    path: PathBuf::from("gradle.properties"),
                    source: io::Error::other("disk full"),
                },
            ],
        };

        assert_eq!(
            error.to_string(),
            "the remote refused the push (branch protection?)\n\
             HEAD:refs/heads/main [remote rejected]\n\
             Undoing the local release changes failed: `git push` failed: tag busy; cannot \
             write gradle.properties: disk full"
        );
    }
}
