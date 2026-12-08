//! Everything gregor knows about a repository: its releases, the release branch, and
//! the commits around them. Connects [`Repo`] to the pure planner and to release
//! entries; prints nothing.

use std::collections::HashSet;
use std::fmt;

use jiff::civil::Date;

use crate::changelog::{self, Entry, EntryRelease};
use crate::commits::{Change, CommitId, ParsedCommit, RawCommit, parse_commit};
use crate::config::{Config, branch_matcher};
use crate::forge::github::RepoSlug;
use crate::git::{GitError, Repo};
use crate::planner::{self, PlanError, PlanInput, PlanOutcome, ReleasePlan, ReleaseRequest};
use crate::release::{Release, TagParseError};
use crate::version::{Bump, Channel, Channels};

/// Remote whose URL decides the GitHub repository for links.
const REMOTE: &str = "origin";

/// Something gregor skipped or found suspicious while reading the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextWarning {
    /// A tag that matches the tag template but carries no release version.
    InvalidTag { tag: String, version: String },
    /// Release tags exist, but none is reachable from `HEAD`, so versioning starts over
    /// from `release.initial-version`.
    NoReachableRelease { count: usize },
}

impl fmt::Display for ContextWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContextWarning::InvalidTag { tag, version } => write!(
                f,
                "ignoring tag `{tag}`: it matches the tag template, but `{version}` is not \
                 `major.minor.patch` or `major.minor.patch-<channel>.<n>` with a configured channel"
            ),
            ContextWarning::NoReachableRelease { count } => write!(
                f,
                "{count} tag(s) match the tag template, but none is reachable from HEAD; \
                 versions start over at release.initial-version"
            ),
        }
    }
}

/// The branch `HEAD` is on and the `release.branches` entry it matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseBranch {
    pub name: String,
    pub max_bump: Option<Bump>,
}

/// What `gregor plan` and `gregor release` act on, see [`Context::next`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextRelease {
    /// A release of the channel already exists at `HEAD`; it is finished, not repeated.
    Tagged(TaggedRelease),
    Planned(ReleasePlan),
    Nothing,
}

/// An existing release tagged at `HEAD`, or at `HEAD`'s release commit: a gregor
/// release commit for that version whose only parent is `HEAD`. The latter is what a
/// rerun finds when CI checks out the commit the release was planned for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaggedRelease {
    pub release: Release,
    /// Tagged at `HEAD`'s release commit rather than at `HEAD`.
    pub on_release_commit: bool,
    /// Highest stable release below it in its history.
    pub previous_stable: Option<Release>,
    /// Its §3.2 baseline.
    pub baseline: Option<Release>,
}

#[derive(Debug, thiserror::Error)]
pub enum ContextError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(
        "the repository is a shallow clone; gregor needs the full history and all tags \
         (run `git fetch --unshallow --tags`, or use `actions/checkout` with `fetch-depth: 0`)"
    )]
    ShallowClone,
    #[error(
        "HEAD is detached; releases are only made from a branch matching release.branches ({})",
        Patterns(.patterns)
    )]
    DetachedHead { patterns: Vec<String> },
    #[error(
        "branch `{branch}` does not match any of release.branches ({})",
        Patterns(.patterns)
    )]
    BranchNotAllowed {
        branch: String,
        patterns: Vec<String>,
    },
    #[error("release.branches: invalid pattern: {0}")]
    BranchPattern(#[from] globset::Error),
    #[error("unknown channel `{name}`; configured channels: {}", .known.join(", "))]
    UnknownChannel { name: String, known: Vec<String> },
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error("tag `{0}` does not exist")]
    TagNotFound(String),
    #[error("tag `{tag}` is not a release: it does not match the tag template `{template}`")]
    TagNotRelease { tag: String, template: String },
    #[error("release tag `{0}` is not reachable from HEAD")]
    UnreachableTag(String),
}

/// `` `main`, `hotfix/*` ``
struct Patterns<'a>(&'a [String]);

impl fmt::Display for Patterns<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, pattern) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "`{pattern}`")?;
        }
        Ok(())
    }
}

/// A repository as seen from `HEAD`.
#[derive(Debug)]
pub struct Context<'a, R> {
    repo: &'a R,
    config: &'a Config,
    channels: Channels,
    head: CommitId,
    /// Names of all tags, release or not.
    tag_names: HashSet<String>,
    releases: Vec<Release>,
    warnings: Vec<ContextWarning>,
    github: Option<RepoSlug>,
}

impl<'a, R: Repo> Context<'a, R> {
    /// Reads `HEAD`, all releases (tags matching the tag template, `reachable` relative
    /// to `HEAD`), and the GitHub repository of the `origin` remote. Fails on a
    /// repository without commits and on a shallow clone. Tags that do not match the
    /// template and floating tags (`v1`, `v1.2`) are ignored; matching tags with an
    /// invalid version become warnings. A missing or non-GitHub `origin` only means
    /// entries carry no links.
    pub fn load(repo: &'a R, config: &'a Config) -> Result<Self, ContextError> {
        let head = repo.head()?;
        if repo.is_shallow()? {
            return Err(ContextError::ShallowClone);
        }
        let template = config.tag_template();
        let channels = config.channels();
        let reachable = repo.tags_merged_into(&head)?;
        let mut tag_names = HashSet::new();
        let mut releases = Vec::new();
        let mut warnings = Vec::new();
        for tag in repo.tags()? {
            match template.parse(&tag.name, &channels) {
                Ok(version) => releases.push(Release {
                    reachable: reachable.contains(&tag.name),
                    tag: tag.name.clone(),
                    version,
                    commit: tag.commit,
                }),
                Err(TagParseError::NoMatch) => {}
                Err(TagParseError::InvalidVersion { tag, version }) => {
                    warnings.push(ContextWarning::InvalidTag { tag, version });
                }
            }
            tag_names.insert(tag.name);
        }
        if !releases.is_empty() && !releases.iter().any(|release| release.reachable) {
            warnings.push(ContextWarning::NoReachableRelease {
                count: releases.len(),
            });
        }
        let github = repo
            .remote_url(REMOTE)?
            .and_then(|url| RepoSlug::from_remote_url(&url).ok());
        Ok(Self {
            repo,
            config,
            channels,
            head,
            tag_names,
            releases,
            warnings,
            github,
        })
    }

    pub fn head(&self) -> &CommitId {
        &self.head
    }

    /// All releases in the repository, in tag order.
    pub fn releases(&self) -> &[Release] {
        &self.releases
    }

    pub fn warnings(&self) -> &[ContextWarning] {
        &self.warnings
    }

    /// GitHub repository of the `origin` remote, if it is one.
    pub fn github(&self) -> Option<&RepoSlug> {
        self.github.as_ref()
    }

    /// The checked-out branch and the first `release.branches` entry matching it.
    pub fn release_branch(&self) -> Result<ReleaseBranch, ContextError> {
        let branches = &self.config.release.branches;
        let patterns = || branches.iter().map(|b| b.pattern.clone()).collect();
        let Some(name) = self.repo.current_branch()? else {
            return Err(ContextError::DetachedHead {
                patterns: patterns(),
            });
        };
        for branch in branches {
            if branch_matcher(&branch.pattern)?.is_match(&name) {
                return Ok(ReleaseBranch {
                    name,
                    max_bump: branch.max_bump,
                });
            }
        }
        Err(ContextError::BranchNotAllowed {
            branch: name,
            patterns: patterns(),
        })
    }

    /// What `plan` and `release` act on in the channel named `channel` (§8.2): a release
    /// of that channel that is already tagged at `HEAD` or at `HEAD`'s release commit
    /// (see [`TaggedRelease`]) takes precedence, so an interrupted release is finished
    /// instead of planning another one on the same commit. With `release_as`, only a
    /// tagged release of that version counts. Otherwise the next release is planned.
    pub fn next(
        &self,
        channel: &str,
        release_as: Option<semver::Version>,
    ) -> Result<NextRelease, ContextError> {
        let channel = self.channel(channel)?;
        let branch = self.release_branch()?;
        if let Some(tagged) = self.tagged_release(&channel, release_as.as_ref())? {
            return Ok(NextRelease::Tagged(tagged));
        }
        Ok(match self.plan_channel(channel, release_as, &branch)? {
            PlanOutcome::Release(plan) => NextRelease::Planned(plan),
            PlanOutcome::NothingToRelease => NextRelease::Nothing,
        })
    }

    /// Plans the next release in the channel named `channel` from the current branch
    /// (§3.3).
    pub fn plan(
        &self,
        channel: &str,
        release_as: Option<semver::Version>,
    ) -> Result<PlanOutcome, ContextError> {
        let channel = self.channel(channel)?;
        let branch = self.release_branch()?;
        self.plan_channel(channel, release_as, &branch)
    }

    fn channel(&self, name: &str) -> Result<Channel, ContextError> {
        self.channels
            .parse(name)
            .ok_or_else(|| ContextError::UnknownChannel {
                name: name.to_owned(),
                known: self
                    .channels
                    .pre_releases()
                    .iter()
                    .cloned()
                    .chain([Channel::Stable.to_string()])
                    .collect(),
            })
    }

    fn plan_channel(
        &self,
        channel: Channel,
        release_as: Option<semver::Version>,
        branch: &ReleaseBranch,
    ) -> Result<PlanOutcome, ContextError> {
        let anchors = planner::anchors(&self.releases, &channel, &self.channels);
        let since_stable = self.commits_since(anchors.stable.as_ref(), &self.head)?;
        let since_baseline = if anchors.baseline == anchors.stable {
            since_stable.clone()
        } else {
            self.commits_since(anchors.baseline.as_ref(), &self.head)?
        };
        let request = ReleaseRequest {
            channel,
            release_as,
            max_bump: branch.max_bump,
        };
        Ok(planner::plan(&PlanInput {
            config: self.config,
            releases: &self.releases,
            request: &request,
            since_stable: &since_stable,
            since_baseline: &since_baseline,
        })?)
    }

    /// The highest release of `channel` (and of version `release_as`) tagged at `HEAD`,
    /// else one tagged at `HEAD`'s release commit.
    fn tagged_release(
        &self,
        channel: &Channel,
        release_as: Option<&semver::Version>,
    ) -> Result<Option<TaggedRelease>, ContextError> {
        let mut candidates: Vec<&Release> = self
            .releases
            .iter()
            .filter(|release| {
                release.version.channel() == *channel
                    && release_as.is_none_or(|version| release.version.base() == version)
            })
            .collect();
        candidates.sort_by(|a, b| b.version.cmp(&a.version));
        let mut found = candidates
            .iter()
            .find(|release| release.commit == self.head)
            .map(|release| (*release, false));
        if found.is_none() {
            for release in candidates.iter().filter(|release| !release.reachable) {
                if self.is_release_commit_on(&self.head, release)? {
                    found = Some((*release, true));
                    break;
                }
            }
        }
        let Some((release, on_release_commit)) = found else {
            return Ok(None);
        };
        let stable_rank = self.channels.rank(&Channel::Stable);
        Ok(Some(TaggedRelease {
            release: release.clone(),
            on_release_commit,
            previous_stable: self.highest_ancestor_below(release, stable_rank)?.cloned(),
            baseline: self.baseline_of(release)?.cloned(),
        }))
    }

    /// Whether `release` is tagged at a gregor release commit for its version whose only
    /// parent is `parent`.
    pub fn is_release_commit_on(
        &self,
        parent: &CommitId,
        release: &Release,
    ) -> Result<bool, ContextError> {
        if !self.repo.is_ancestor(parent, &release.commit)? {
            return Ok(false);
        }
        // With `parent` an ancestor, a single commit in `parent..commit` has it as parent.
        let commits = self.repo.commits(Some(parent), &release.commit)?;
        Ok(match &commits[..] {
            [commit] => matches!(
                parse_commit(commit),
                ParsedCommit::ReleaseCommit { version, .. }
                    if version == release.version.to_string()
            ),
            _ => false,
        })
    }

    /// Entry of a planned release, dated `date`.
    pub fn planned_entry(&self, plan: &ReleasePlan, date: Date) -> Entry {
        changelog::build_entry(
            &EntryRelease {
                version: &plan.version,
                tag: &plan.tag,
                date,
                previous_tag: plan.baseline.as_ref().map(|b| b.tag.as_str()),
                prerelease: self.config.is_github_prerelease(&plan.version),
            },
            &plan.changes,
            &self.config.changelog.sections,
            self.github.as_ref(),
        )
    }

    /// Entries of the released versions reachable from `HEAD`, highest first, collapsed
    /// (§7.3). With `since`, releases contained in that tag's history (the tag itself
    /// included) are left out, so a hotfix merged after the tag still shows up. Entries
    /// without release notes and section items are left out.
    pub fn released_entries(&self, since: Option<&str>) -> Result<Vec<Entry>, ContextError> {
        let excluded = match since {
            None => HashSet::new(),
            Some(tag) => {
                let since = self.since_release(tag)?;
                self.repo.tags_merged_into(&since.commit)?
            }
        };
        let mut entries = Vec::new();
        for release in changelog::select(&self.releases, &excluded) {
            let entry = self.released_entry(release)?;
            if !entry.is_empty() {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    /// Entry of an existing release: the commits of its own §3.2 range, dated by the
    /// tagged commit.
    pub fn released_entry(&self, release: &Release) -> Result<Entry, ContextError> {
        let baseline = self.baseline_of(release)?;
        let commits = self.commits_since(baseline, &release.commit)?;
        Ok(changelog::build_entry(
            &EntryRelease {
                version: &release.version,
                tag: &release.tag,
                date: self.repo.commit_date(&release.commit)?,
                previous_tag: baseline.map(|b| b.tag.as_str()),
                prerelease: self.config.is_github_prerelease(&release.version),
            },
            &changes(&commits),
            &self.config.changelog.sections,
            self.github.as_ref(),
        ))
    }

    /// The reachable release tagged `tag`.
    fn since_release(&self, tag: &str) -> Result<&Release, ContextError> {
        let Some(release) = self.releases.iter().find(|release| release.tag == tag) else {
            return Err(if self.tag_names.contains(tag) {
                ContextError::TagNotRelease {
                    tag: tag.to_owned(),
                    template: self.config.release.tag_template.clone(),
                }
            } else {
                ContextError::TagNotFound(tag.to_owned())
            });
        };
        if !release.reachable {
            return Err(ContextError::UnreachableTag(tag.to_owned()));
        }
        Ok(release)
    }

    /// Baseline of an existing release (§3.2 applied at its commit): the highest lower
    /// release reachable from its commit whose channel ranks at least as high.
    fn baseline_of(&self, release: &Release) -> Result<Option<&Release>, ContextError> {
        self.highest_ancestor_below(release, self.channels.rank(&release.version.channel()))
    }

    /// The highest release below `release`, reachable from `HEAD` and from its commit,
    /// whose channel ranks at least `rank`.
    fn highest_ancestor_below(
        &self,
        release: &Release,
        rank: Option<usize>,
    ) -> Result<Option<&Release>, ContextError> {
        let mut candidates: Vec<&Release> = self
            .releases
            .iter()
            .filter(|other| {
                other.reachable
                    && other.version < release.version
                    && self.channels.rank(&other.version.channel()) >= rank
            })
            .collect();
        candidates.sort_by(|a, b| b.version.cmp(&a.version));
        // Usually the highest candidate is an ancestor, so this stops after one check.
        for candidate in candidates {
            if self.repo.is_ancestor(&candidate.commit, &release.commit)? {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }

    fn commits_since(
        &self,
        exclude: Option<&Release>,
        include: &CommitId,
    ) -> Result<Vec<RawCommit>, ContextError> {
        Ok(self
            .repo
            .commits(exclude.map(|release| &release.commit), include)?)
    }
}

/// The conventional changes among `commits`, in their order.
fn changes(commits: &[RawCommit]) -> Vec<Change> {
    commits
        .iter()
        .filter_map(|commit| match parse_commit(commit) {
            ParsedCommit::Change(change) => Some(change),
            ParsedCommit::ReleaseCommit { .. }
            | ParsedCommit::Merge(_)
            | ParsedCommit::NonConventional { .. } => None,
        })
        .collect()
}
