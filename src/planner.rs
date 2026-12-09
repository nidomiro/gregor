//! Next-version computation (§3.3 of the plan): a pure function from releases, commits,
//! config, and the release request to a release plan. No git, no IO.

use std::fmt;

use crate::commits::{Change, CommitId, ParsedCommit, RELEASE_NOTE_TYPE, RawCommit, parse_commit};
use crate::config::Config;
use crate::release::Release;
use crate::version::{Bump, Channel, Channels, ReleaseVersion};

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseRequest {
    pub channel: Channel,
    /// `--release-as`; takes precedence over `Release-As` footers.
    pub release_as: Option<semver::Version>,
    /// `max-bump` of the branch being released from.
    pub max_bump: Option<Bump>,
}

/// The releases that delimit the commit ranges of a new release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchors {
    /// `S`: the highest reachable stable release. Commits in `S..HEAD` decide the bump.
    pub stable: Option<Release>,
    /// Highest reachable release whose channel ranks at least as high as the requested
    /// one. Commits in `baseline..HEAD` form the changelog.
    pub baseline: Option<Release>,
}

/// `S` and baseline (§3.2/§3.3) among the `releases` that are reachable from `HEAD`.
///
/// An unknown `channel` ranks below every channel, so its baseline is the highest
/// reachable release; [`plan`] rejects unknown channels.
pub fn anchors(releases: &[Release], channel: &Channel, channels: &Channels) -> Anchors {
    let rank = channels.rank(channel);
    let highest = |include: &dyn Fn(&Release) -> bool| {
        releases
            .iter()
            .filter(|release| release.reachable && include(release))
            .max_by(|a, b| a.version.cmp(&b.version))
            .cloned()
    };
    Anchors {
        stable: highest(&|r| r.version.is_stable()),
        baseline: highest(&|r| channels.rank(&r.version.channel()) >= rank),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanInput<'a> {
    pub config: &'a Config,
    /// All releases in the repository, `reachable` set relative to `HEAD`.
    pub releases: &'a [Release],
    pub request: &'a ReleaseRequest,
    /// Commits in `anchors().stable..HEAD` (whole history without `S`), newest first.
    pub since_stable: &'a [RawCommit],
    /// Commits in `anchors().baseline..HEAD` (whole history without baseline), newest first.
    pub since_baseline: &'a [RawCommit],
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "created once per run; boxing would only complicate matching"
)]
pub enum PlanOutcome {
    Release(ReleasePlan),
    NothingToRelease,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasePlan {
    pub version: ReleaseVersion,
    pub tag: String,
    pub previous_stable: Option<Release>,
    pub baseline: Option<Release>,
    /// Bump of the commits since `previous_stable`, also when `Release-As` set the version.
    pub bump: Bump,
    /// Conventional changes since `baseline`, newest first.
    pub changes: Vec<Change>,
    pub warnings: Vec<PlanWarning>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanWarning {
    /// A commit since the baseline that is left out of bump and changelog.
    NonConventional { commit: CommitId, subject: String },
    /// A `Release-As` footer since the baseline that is not a plain `major.minor.patch`
    /// version; the footer is ignored, the commit still counts.
    InvalidReleaseAs { commit: CommitId, value: String },
}

impl fmt::Display for PlanWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanWarning::NonConventional { commit, subject } => write!(
                f,
                "commit {} is not a Conventional Commit and is left out of version and \
                 changelog: {subject}",
                commit.short()
            ),
            PlanWarning::InvalidReleaseAs { commit, value } => write!(
                f,
                "commit {}: ignoring `Release-As: {value}`, which is not a plain \
                 `major.minor.patch` version",
                commit.short()
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("unknown release channel `{0}`")]
    UnknownChannel(Channel),
    #[error(
        "cannot release in channel `{requested}`: {existing} already exists; \
         channels only move up within a version line"
    )]
    ChannelDowngrade {
        requested: Channel,
        existing: ReleaseVersion,
    },
    #[error("the commits require a {bump} bump, but this branch allows at most {max}")]
    MaxBumpExceeded { bump: Bump, max: Bump },
    #[error("tag `{0}` already exists")]
    TagExists(String),
    #[error(
        "commit {commit} is the release commit of {version}, but no release {version} is \
         reachable; a branched release's release commit was cherry-picked or squash-merged"
    )]
    StrayReleaseCommit { commit: CommitId, version: String },
    #[error("Release-As {0} must be a plain `major.minor.patch` version")]
    ReleaseAsNotPlain(semver::Version),
    #[error("Release-As {version} must be greater than the latest reachable release {latest}")]
    ReleaseAsNotGreater {
        version: semver::Version,
        latest: ReleaseVersion,
    },
    #[error("Release-As {version} exceeds the {max} bump this branch allows")]
    ReleaseAsExceedsMaxBump { version: semver::Version, max: Bump },
}

/// Computes the next release (§3.3).
///
/// `release-note` changes never bump the version and never trigger a release on their own:
/// without any other change since the baseline there is nothing to release. An explicit
/// `request.release_as` always releases, even without any change.
pub fn plan(input: &PlanInput) -> Result<PlanOutcome, PlanError> {
    let PlanInput {
        config,
        releases,
        request,
        since_stable,
        since_baseline,
    } = *input;
    let channels = config.channels();
    let rank = channels
        .rank(&request.channel)
        .ok_or_else(|| PlanError::UnknownChannel(request.channel.clone()))?;
    let anchors = anchors(releases, &request.channel, &channels);
    let stable_base = anchors.stable.as_ref().map(|s| s.version.base().clone());

    let breaking_bump = match &stable_base {
        Some(base) if base.major == 0 => config.release.breaking_below_1,
        None if config.release.initial_version.major == 0 => config.release.breaking_below_1,
        _ => Bump::Major,
    };
    let mut bump = Bump::None;
    let mut footer_release_as = None;
    for parsed in since_stable.iter().map(parse_commit) {
        match parsed {
            ParsedCommit::Change(change) => {
                let change_bump = if change.kind == RELEASE_NOTE_TYPE {
                    Bump::None
                } else if change.breaking {
                    breaking_bump
                } else {
                    config
                        .commits
                        .bump
                        .get(&change.kind)
                        .copied()
                        .unwrap_or(Bump::None)
                };
                bump = bump.max(change_bump);
                if footer_release_as.is_none() {
                    footer_release_as = change.release_as;
                }
            }
            ParsedCommit::ReleaseCommit { commit, version } => {
                let released = releases
                    .iter()
                    .any(|r| r.reachable && r.version.to_string() == version);
                if !released {
                    return Err(PlanError::StrayReleaseCommit { commit, version });
                }
            }
            ParsedCommit::Merge(_) | ParsedCommit::NonConventional { .. } => {}
        }
    }

    if let Some(max) = request.max_bump
        && bump > max
    {
        return Err(PlanError::MaxBumpExceeded { bump, max });
    }

    let release_as = request.release_as.clone().or(footer_release_as);
    if let Some(version) = &release_as {
        if !version.pre.is_empty() || !version.build.is_empty() {
            return Err(PlanError::ReleaseAsNotPlain(version.clone()));
        }
        // A plain version above the latest reachable release is above `S` and at least the
        // base of the pre-release line above `S`.
        let latest = releases
            .iter()
            .filter(|r| r.reachable)
            .max_by(|a, b| a.version.cmp(&b.version));
        if let Some(latest) = latest
            && *version <= latest.version.to_semver()
        {
            return Err(PlanError::ReleaseAsNotGreater {
                version: version.clone(),
                latest: latest.version.clone(),
            });
        }
        if let Some(max) = request.max_bump {
            let limit = match &stable_base {
                Some(stable) => max.apply(stable),
                None => config.release.initial_version.clone(),
            };
            if *version > limit {
                return Err(PlanError::ReleaseAsExceedsMaxBump {
                    version: version.clone(),
                    max,
                });
            }
        }
    }

    let mut changes = Vec::new();
    let mut warnings = Vec::new();
    for parsed in since_baseline.iter().map(parse_commit) {
        match parsed {
            ParsedCommit::Change(change) => {
                if let Some(value) = &change.invalid_release_as {
                    warnings.push(PlanWarning::InvalidReleaseAs {
                        commit: change.commit.clone(),
                        value: value.clone(),
                    });
                }
                changes.push(change);
            }
            ParsedCommit::NonConventional { commit, subject } => {
                warnings.push(PlanWarning::NonConventional { commit, subject });
            }
            ParsedCommit::ReleaseCommit { .. } | ParsedCommit::Merge(_) => {}
        }
    }
    let triggers_release = changes.iter().any(|c| c.kind != RELEASE_NOTE_TYPE);
    let nothing_changed = (bump == Bump::None && release_as.is_none()) || !triggers_release;
    if nothing_changed && request.release_as.is_none() {
        return Ok(PlanOutcome::NothingToRelease);
    }

    let base = match release_as {
        Some(version) => version,
        None => {
            let bumped = match &stable_base {
                Some(stable) => bump.apply(stable),
                None => config.release.initial_version.clone(),
            };
            let pre_release_line = releases
                .iter()
                .filter(|r| r.reachable && !r.version.is_stable())
                .filter(|r| {
                    anchors
                        .stable
                        .as_ref()
                        .is_none_or(|s| r.version > s.version)
                })
                .map(|r| r.version.base().clone())
                .max();
            match pre_release_line {
                Some(line) => bumped.max(line),
                None => bumped,
            }
        }
    };

    let version = match &request.channel {
        Channel::Stable => ReleaseVersion::stable(&base),
        Channel::Pre(name) => {
            let same_base = || releases.iter().filter(|r| *r.version.base() == base);
            let higher = same_base()
                .filter(|r| channels.rank(&r.version.channel()) > Some(rank))
                .max_by(|a, b| a.version.cmp(&b.version));
            if let Some(existing) = higher {
                return Err(PlanError::ChannelDowngrade {
                    requested: request.channel.clone(),
                    existing: existing.version.clone(),
                });
            }
            let counter = same_base()
                .filter_map(|r| r.version.pre_release())
                .filter(|pre| pre.channel == *name)
                .map(|pre| pre.counter)
                .max()
                .unwrap_or(0);
            ReleaseVersion::pre(&base, name.clone(), counter + 1)
        }
    };

    let tag = config.tag_template().format(&version);
    if releases.iter().any(|r| r.tag == tag) {
        return Err(PlanError::TagExists(tag));
    }

    Ok(PlanOutcome::Release(ReleasePlan {
        version,
        tag,
        previous_stable: anchors.stable,
        baseline: anchors.baseline,
        bump,
        changes,
        warnings,
    }))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::release::TagTemplate;

    fn release(tag: &str, commit: &str, reachable: bool) -> Release {
        let channels = Config::default().channels();
        Release {
            tag: tag.into(),
            version: TagTemplate::new("v{version}")
                .unwrap()
                .parse(tag, &channels)
                .unwrap(),
            commit: CommitId(commit.into()),
            reachable,
        }
    }

    fn commit(id: &str, message: &str) -> RawCommit {
        RawCommit {
            id: CommitId(id.into()),
            message: message.into(),
            parent_count: 1,
        }
    }

    fn change(id: &str, kind: &str, description: &str) -> Change {
        Change {
            commit: CommitId(id.into()),
            kind: kind.into(),
            subject: format!("{kind}: {description}"),
            scope: None,
            description: description.into(),
            body: None,
            breaking: false,
            breaking_description: None,
            pull_request: None,
            release_as: None,
            invalid_release_as: None,
        }
    }

    fn request(channel: Channel) -> ReleaseRequest {
        ReleaseRequest {
            channel,
            release_as: None,
            max_bump: None,
        }
    }

    fn pre(name: &str) -> Channel {
        Channel::Pre(name.into())
    }

    fn semver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    /// Tag, baseline tag, and change commit ids of a planned release.
    fn summary(outcome: Result<PlanOutcome, PlanError>) -> (String, Option<String>, Vec<String>) {
        match outcome {
            Ok(PlanOutcome::Release(plan)) => (
                plan.tag,
                plan.baseline.map(|b| b.tag),
                plan.changes.into_iter().map(|c| c.commit.0).collect(),
            ),
            other => panic!("expected a release, got {other:?}"),
        }
    }

    /// Tag of a planned release, or the error.
    fn tag(outcome: Result<PlanOutcome, PlanError>) -> Result<String, PlanError> {
        match outcome? {
            PlanOutcome::Release(plan) => Ok(plan.tag),
            PlanOutcome::NothingToRelease => panic!("expected a release"),
        }
    }

    #[test]
    fn walks_a_version_line_from_beta_to_stable_to_alpha() {
        let config = Config::default();
        let c1 = commit("c1", "feat: search");
        let r1 = commit(
            "r1",
            "chore(release): 1.1.0-beta.1\n\nGregor-Release: 1.1.0-beta.1",
        );
        let c2 = commit("c2", "fix: crash on empty query");
        let r2 = commit(
            "r2",
            "chore(release): 1.1.0-beta.2\n\nGregor-Release: 1.1.0-beta.2",
        );
        let c3 = commit("c3", "release-note: Search is here\n\nLong text.");
        let r3 = commit(
            "r3",
            "chore(release): 1.1.0-rc.1\n\nGregor-Release: 1.1.0-rc.1",
        );
        let c4 = commit("c4", "feat: export");

        let v100 = release("v1.0.0", "c0", true);
        let beta1 = release("v1.1.0-beta.1", "r1", true);
        let beta2 = release("v1.1.0-beta.2", "r2", true);
        let rc1 = release("v1.1.0-rc.1", "r3", true);
        let v110 = release("v1.1.0", "r4", true);

        let all_since_100 = [
            r3.clone(),
            c3.clone(),
            r2.clone(),
            c2.clone(),
            r1.clone(),
            c1.clone(),
        ];
        let steps = [
            (
                pre("beta"),
                vec![v100.clone()],
                vec![c1.clone()],
                vec![c1.clone()],
            ),
            (
                pre("beta"),
                vec![v100.clone(), beta1.clone()],
                vec![c2.clone(), r1.clone(), c1.clone()],
                vec![c2.clone()],
            ),
            (
                pre("rc"),
                vec![v100.clone(), beta1.clone(), beta2.clone()],
                all_since_100[1..].to_vec(),
                all_since_100[1..].to_vec(),
            ),
            (
                Channel::Stable,
                vec![v100.clone(), beta1.clone(), beta2.clone(), rc1.clone()],
                all_since_100.to_vec(),
                all_since_100.to_vec(),
            ),
            (
                pre("alpha"),
                vec![v100, beta1, beta2, rc1, v110],
                vec![c4.clone()],
                vec![c4],
            ),
        ];

        let outcomes = steps.map(|(channel, releases, since_stable, since_baseline)| {
            summary(plan(&PlanInput {
                config: &config,
                releases: &releases,
                request: &request(channel),
                since_stable: &since_stable,
                since_baseline: &since_baseline,
            }))
        });

        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(
            outcomes,
            [
                ("v1.1.0-beta.1".into(), Some("v1.0.0".into()), ids(&["c1"])),
                (
                    "v1.1.0-beta.2".into(),
                    Some("v1.1.0-beta.1".into()),
                    ids(&["c2"])
                ),
                (
                    "v1.1.0-rc.1".into(),
                    Some("v1.0.0".into()),
                    ids(&["c3", "c2", "c1"])
                ),
                (
                    "v1.1.0".into(),
                    Some("v1.0.0".into()),
                    ids(&["c3", "c2", "c1"])
                ),
                ("v1.2.0-alpha.1".into(), Some("v1.1.0".into()), ids(&["c4"])),
            ]
        );
    }

    #[test]
    fn breaking_change_during_beta_starts_the_next_major_line() {
        let config = Config::default();
        let releases = [
            release("v1.0.0", "c0", true),
            release("v1.1.0-beta.1", "r1", true),
        ];
        let since_baseline = [commit("c2", "feat(api)!: remove v1 endpoints (#12)")];
        let since_stable = [
            commit("c2", "feat(api)!: remove v1 endpoints (#12)"),
            commit(
                "r1",
                "chore(release): 1.1.0-beta.1\n\nGregor-Release: 1.1.0-beta.1",
            ),
            commit("c1", "feat: search"),
        ];

        let outcome = plan(&PlanInput {
            config: &config,
            releases: &releases,
            request: &request(pre("beta")),
            since_stable: &since_stable,
            since_baseline: &since_baseline,
        });

        assert_eq!(
            outcome,
            Ok(PlanOutcome::Release(ReleasePlan {
                version: ReleaseVersion::pre(&semver("2.0.0"), "beta", 1),
                tag: "v2.0.0-beta.1".into(),
                previous_stable: Some(release("v1.0.0", "c0", true)),
                baseline: Some(release("v1.1.0-beta.1", "r1", true)),
                bump: Bump::Major,
                changes: vec![Change {
                    scope: Some("api".into()),
                    subject: "feat(api)!: remove v1 endpoints (#12)".into(),
                    breaking: true,
                    pull_request: Some(12),
                    ..change("c2", "feat", "remove v1 endpoints")
                }],
                warnings: vec![],
            }))
        );
    }

    #[test]
    fn breaking_change_below_1_follows_config() {
        let cases = [
            (Bump::Minor, vec![release("v0.3.0", "c0", true)], "v0.4.0"),
            (Bump::Major, vec![release("v0.3.0", "c0", true)], "v1.0.0"),
            (Bump::Major, vec![release("v1.3.0", "c0", true)], "v2.0.0"),
            (Bump::Minor, vec![], "v0.1.0"),
            (Bump::Major, vec![], "v0.1.0"),
        ];
        let commits = [commit("c1", "feat!: new storage format")];

        let tags = cases.clone().map(|(breaking_below_1, releases, _)| {
            let mut config = Config::default();
            config.release.breaking_below_1 = breaking_below_1;
            tag(plan(&PlanInput {
                config: &config,
                releases: &releases,
                request: &request(Channel::Stable),
                since_stable: &commits,
                since_baseline: &commits,
            }))
        });

        assert_eq!(tags, cases.map(|(_, _, expected)| Ok(expected.to_string())));
    }

    #[test]
    fn refuses_to_move_a_version_line_down_a_channel() {
        let config = Config::default();
        let since_stable = [
            commit("c2", "fix: crash"),
            commit(
                "r1",
                "chore(release): 1.1.0-rc.1\n\nGregor-Release: 1.1.0-rc.1",
            ),
            commit("c1", "feat: search"),
        ];
        let reachable_rc = [
            release("v1.0.0", "c0", true),
            release("v1.1.0-rc.1", "r1", true),
        ];
        // rc.1 on another branch: HEAD never saw it, but the line 1.1.0 is already at rc.
        let unreachable_rc = [
            release("v1.0.0", "c0", true),
            release("v1.1.0-rc.1", "x1", false),
        ];
        let feat_only = [commit("c3", "feat: export")];

        let outcomes = [
            (&reachable_rc[..], &since_stable[..], &since_stable[..1]),
            (&unreachable_rc[..], &feat_only[..], &feat_only[..]),
        ]
        .map(|(releases, since_stable, since_baseline)| {
            plan(&PlanInput {
                config: &config,
                releases,
                request: &request(pre("beta")),
                since_stable,
                since_baseline,
            })
        });

        let downgrade = Err(PlanError::ChannelDowngrade {
            requested: pre("beta"),
            existing: ReleaseVersion::pre(&semver("1.1.0"), "rc", 1),
        });
        assert_eq!(outcomes, [downgrade.clone(), downgrade]);
    }

    #[test]
    fn promotes_to_stable_without_new_commits() {
        let config = Config::default();
        let releases = [
            release("v1.0.0", "c0", true),
            release("v1.1.0-rc.1", "r1", true),
        ];
        let commits = [
            commit(
                "r1",
                "chore(release): 1.1.0-rc.1\n\nGregor-Release: 1.1.0-rc.1",
            ),
            commit("c1", "feat: search"),
        ];

        let outcome = plan(&PlanInput {
            config: &config,
            releases: &releases,
            request: &request(Channel::Stable),
            since_stable: &commits,
            since_baseline: &commits,
        });

        assert_eq!(
            outcome,
            Ok(PlanOutcome::Release(ReleasePlan {
                version: ReleaseVersion::stable(&semver("1.1.0")),
                tag: "v1.1.0".into(),
                previous_stable: Some(release("v1.0.0", "c0", true)),
                baseline: Some(release("v1.0.0", "c0", true)),
                bump: Bump::Minor,
                changes: vec![change("c1", "feat", "search")],
                warnings: vec![],
            }))
        );
    }

    #[test]
    fn release_as_sets_the_version() {
        let config = Config::default();
        let releases = [release("v1.0.0", "c0", true)];
        let fix = commit("c1", "fix: crash");
        let docs = commit("c1", "docs: typo");
        let footer = commit("c2", "chore: prepare 2.0\n\nRelease-As: 2.0.0");
        let newer_footer = commit("c3", "chore: prepare 3.0\n\nRelease-As: 3.0.0");
        let cases = [
            (
                Channel::Stable,
                Some("3.0.0"),
                vec![fix.clone()],
                Ok("v3.0.0"),
            ),
            (
                Channel::Stable,
                Some("3.0.0"),
                vec![docs.clone()],
                Ok("v3.0.0"),
            ),
            (Channel::Stable, Some("3.0.0"), vec![], Ok("v3.0.0")),
            (
                pre("rc"),
                Some("3.0.0"),
                vec![commit("c3", "release-note: Big rewrite")],
                Ok("v3.0.0-rc.1"),
            ),
            (
                Channel::Stable,
                Some("2.0.0-rc.1"),
                vec![],
                Err(PlanError::ReleaseAsNotPlain(semver("2.0.0-rc.1"))),
            ),
            (
                Channel::Stable,
                None,
                vec![footer.clone(), fix.clone()],
                Ok("v2.0.0"),
            ),
            (
                pre("rc"),
                None,
                vec![fix.clone(), footer.clone()],
                Ok("v2.0.0-rc.1"),
            ),
            (
                Channel::Stable,
                None,
                vec![newer_footer.clone(), fix.clone(), footer.clone()],
                Ok("v3.0.0"),
            ),
            (
                Channel::Stable,
                None,
                vec![footer.clone(), fix.clone(), newer_footer],
                Ok("v2.0.0"),
            ),
            (
                Channel::Stable,
                Some("3.0.0"),
                vec![footer, fix.clone()],
                Ok("v3.0.0"),
            ),
            (
                Channel::Stable,
                Some("1.0.0"),
                vec![fix],
                Err(PlanError::ReleaseAsNotGreater {
                    version: semver("1.0.0"),
                    latest: ReleaseVersion::stable(&semver("1.0.0")),
                }),
            ),
        ];

        let outcomes = cases.clone().map(|(channel, release_as, commits, _)| {
            tag(plan(&PlanInput {
                config: &config,
                releases: &releases,
                request: &ReleaseRequest {
                    channel,
                    release_as: release_as.map(semver),
                    max_bump: None,
                },
                since_stable: &commits,
                since_baseline: &commits,
            }))
        });

        assert_eq!(
            outcomes,
            cases.map(|(_, _, _, expected)| expected.map(str::to_owned))
        );
    }

    #[test]
    fn release_as_must_not_go_below_the_pre_release_line() {
        let config = Config::default();
        let releases = [
            release("v1.0.0", "c0", true),
            release("v2.0.0-rc.1", "r1", true),
        ];
        let commits = [
            commit("c2", "fix: crash"),
            commit(
                "r1",
                "chore(release): 2.0.0-rc.1\n\nGregor-Release: 2.0.0-rc.1",
            ),
            commit("c1", "feat!: new storage"),
        ];
        let cases = [
            (
                Channel::Stable,
                "1.5.0",
                Err(PlanError::ReleaseAsNotGreater {
                    version: semver("1.5.0"),
                    latest: ReleaseVersion::pre(&semver("2.0.0"), "rc", 1),
                }),
            ),
            (Channel::Stable, "2.0.0", Ok("v2.0.0".to_owned())),
            (pre("rc"), "2.0.0", Ok("v2.0.0-rc.2".to_owned())),
        ];

        let outcomes = cases.clone().map(|(channel, release_as, _)| {
            tag(plan(&PlanInput {
                config: &config,
                releases: &releases,
                request: &ReleaseRequest {
                    channel,
                    release_as: Some(semver(release_as)),
                    max_bump: None,
                },
                since_stable: &commits,
                since_baseline: &commits[..1],
            }))
        });

        assert_eq!(outcomes, cases.map(|(_, _, expected)| expected));
    }

    #[test]
    fn warns_about_invalid_release_as_footer_and_keeps_the_commit() {
        let config = Config::default();
        let releases = [release("v1.0.0", "c0", true)];
        let commits = [commit("c1", "feat: search\n\nRelease-As: 2.0.0-rc.1")];

        let outcome = plan(&PlanInput {
            config: &config,
            releases: &releases,
            request: &request(Channel::Stable),
            since_stable: &commits,
            since_baseline: &commits,
        });

        assert_eq!(
            outcome,
            Ok(PlanOutcome::Release(ReleasePlan {
                version: ReleaseVersion::stable(&semver("1.1.0")),
                tag: "v1.1.0".into(),
                previous_stable: Some(release("v1.0.0", "c0", true)),
                baseline: Some(release("v1.0.0", "c0", true)),
                bump: Bump::Minor,
                changes: vec![Change {
                    invalid_release_as: Some("2.0.0-rc.1".into()),
                    ..change("c1", "feat", "search")
                }],
                warnings: vec![PlanWarning::InvalidReleaseAs {
                    commit: CommitId("c1".into()),
                    value: "2.0.0-rc.1".into(),
                }],
            }))
        );
    }

    #[test]
    fn max_bump_keeps_a_hotfix_branch_in_its_line() {
        let config = Config::default();
        // hotfix/1.0 branched from v1.0.0; main is already at 1.1.0-rc.2.
        let releases = [
            release("v1.0.0", "c0", true),
            release("v1.1.0-rc.2", "m1", false),
        ];
        let cases = [
            (commit("h1", "fix: crash"), None, Ok("v1.0.1".to_owned())),
            (
                commit("h1", "feat: search"),
                None,
                Err(PlanError::MaxBumpExceeded {
                    bump: Bump::Minor,
                    max: Bump::Patch,
                }),
            ),
            (
                commit("h1", "fix!: stricter input"),
                None,
                Err(PlanError::MaxBumpExceeded {
                    bump: Bump::Major,
                    max: Bump::Patch,
                }),
            ),
            (
                commit("h1", "fix: crash"),
                Some("1.0.1"),
                Ok("v1.0.1".to_owned()),
            ),
            (
                commit("h1", "fix: crash"),
                Some("1.0.2"),
                Err(PlanError::ReleaseAsExceedsMaxBump {
                    version: semver("1.0.2"),
                    max: Bump::Patch,
                }),
            ),
            (
                commit("h1", "fix: crash\n\nRelease-As: 1.1.0"),
                None,
                Err(PlanError::ReleaseAsExceedsMaxBump {
                    version: semver("1.1.0"),
                    max: Bump::Patch,
                }),
            ),
        ];

        let outcomes = cases.clone().map(|(commit, release_as, _)| {
            let commits = [commit];
            tag(plan(&PlanInput {
                config: &config,
                releases: &releases,
                request: &ReleaseRequest {
                    channel: Channel::Stable,
                    release_as: release_as.map(semver),
                    max_bump: Some(Bump::Patch),
                },
                since_stable: &commits,
                since_baseline: &commits,
            }))
        });

        assert_eq!(outcomes, cases.map(|(_, _, expected)| expected));
    }

    #[test]
    fn hotfix_merged_back_below_a_higher_pre_release_line() {
        let config = Config::default();
        // main released 1.0.0, then 1.1.0-rc.2; hotfix/1.0 released 1.0.1 and was merged
        // back with a merge commit, so S is 1.0.1 but the rc line 1.1.0 continues.
        let releases = [
            release("v1.0.0", "c0", true),
            release("v1.1.0-rc.1", "r1", true),
            release("v1.1.0-rc.2", "r2", true),
            release("v1.0.1", "h2", true),
        ];
        let merge = RawCommit {
            id: CommitId("m1".into()),
            message: "Merge branch 'hotfix/1.0'".into(),
            parent_count: 2,
        };
        let r2 = commit(
            "r2",
            "chore(release): 1.1.0-rc.2\n\nGregor-Release: 1.1.0-rc.2",
        );
        let r1 = commit(
            "r1",
            "chore(release): 1.1.0-rc.1\n\nGregor-Release: 1.1.0-rc.1",
        );
        let c1 = commit("c1", "feat: search");
        let h1 = commit("h1", "fix: crash");
        let h2 = commit("h2", "chore(release): 1.0.1\n\nGregor-Release: 1.0.1");
        // 1.0.1..HEAD: main's commits since the branch point, without the hotfix commits.
        let since_hotfix = [merge.clone(), r2, r1, c1];
        let cases = [
            // rc.2..HEAD: the merge and the hotfix commits.
            (pre("rc"), vec![merge, h2, h1]),
            (Channel::Stable, since_hotfix.to_vec()),
        ];

        let outcomes = cases.map(|(channel, since_baseline)| {
            summary(plan(&PlanInput {
                config: &config,
                releases: &releases,
                request: &request(channel),
                since_stable: &since_hotfix,
                since_baseline: &since_baseline,
            }))
        });

        assert_eq!(
            outcomes,
            [
                (
                    "v1.1.0-rc.3".into(),
                    Some("v1.1.0-rc.2".into()),
                    vec!["h1".to_owned()]
                ),
                (
                    "v1.1.0".into(),
                    Some("v1.0.1".into()),
                    vec!["c1".to_owned()]
                ),
            ]
        );
    }

    #[test]
    fn checks_counters_and_tags_against_unreachable_releases() {
        let config = Config::default();
        let feat = [commit("c1", "feat: search")];
        let fix = [commit("c1", "fix: crash")];
        let cases = [
            (
                pre("beta"),
                vec![
                    release("v1.0.0", "c0", true),
                    release("v1.1.0-beta.1", "x1", false),
                    release("v1.1.0-beta.2", "x2", false),
                ],
                &feat,
            ),
            (
                Channel::Stable,
                vec![
                    release("v1.0.0", "c0", true),
                    release("v1.0.1", "h1", false),
                ],
                &fix,
            ),
        ];

        let outcomes = cases.map(|(channel, releases, commits)| {
            tag(plan(&PlanInput {
                config: &config,
                releases: &releases,
                request: &request(channel),
                since_stable: commits,
                since_baseline: commits,
            }))
        });

        assert_eq!(
            outcomes,
            [
                Ok("v1.1.0-beta.3".to_owned()),
                Err(PlanError::TagExists("v1.0.1".into())),
            ]
        );
    }

    #[test]
    fn rejects_cherry_picked_release_commit() {
        let config = Config::default();
        let releases = [
            release("v1.0.0", "c0", true),
            release("v1.0.1", "h2", false),
        ];
        let commits = [
            commit("p2", "chore(release): 1.0.1\n\nGregor-Release: 1.0.1"),
            commit("p1", "fix: crash"),
        ];

        let outcome = plan(&PlanInput {
            config: &config,
            releases: &releases,
            request: &request(Channel::Stable),
            since_stable: &commits,
            since_baseline: &commits,
        });

        assert_eq!(
            outcome,
            Err(PlanError::StrayReleaseCommit {
                commit: CommitId("p2".into()),
                version: "1.0.1".into(),
            })
        );
    }

    #[test]
    fn reports_nothing_to_release() {
        let config = Config::default();
        let v100 = release("v1.0.0", "c0", true);
        let beta1 = release("v1.1.0-beta.1", "r1", true);
        let r1 = commit(
            "r1",
            "chore(release): 1.1.0-beta.1\n\nGregor-Release: 1.1.0-beta.1",
        );
        let feat = commit("c1", "feat: search");
        let cases = [
            // No commits since the last stable release.
            (Channel::Stable, vec![v100.clone()], vec![], vec![]),
            // Only commits that do not bump.
            (
                Channel::Stable,
                vec![v100.clone()],
                vec![commit("c1", "docs: typo"), commit("c2", "Update README.md")],
                vec![commit("c1", "docs: typo"), commit("c2", "Update README.md")],
            ),
            // Nothing new since beta.1.
            (
                pre("beta"),
                vec![v100.clone(), beta1.clone()],
                vec![r1.clone(), feat.clone()],
                vec![],
            ),
            // A release note alone does not trigger a release.
            (
                pre("beta"),
                vec![v100, beta1],
                vec![commit("c2", "release-note: Search"), r1, feat],
                vec![commit("c2", "release-note: Search")],
            ),
        ];

        let outcomes = cases.map(|(channel, releases, since_stable, since_baseline)| {
            plan(&PlanInput {
                config: &config,
                releases: &releases,
                request: &request(channel),
                since_stable: &since_stable,
                since_baseline: &since_baseline,
            })
        });

        assert_eq!(outcomes, [const { Ok(PlanOutcome::NothingToRelease) }; 4]);
    }

    #[test]
    fn first_release_is_the_initial_version() {
        let config = Config::default();
        let commits = [
            commit("c2", "fix: crash"),
            commit("c1", "feat: search"),
            commit("c0", "Initial commit"),
        ];

        let outcome = plan(&PlanInput {
            config: &config,
            releases: &[],
            request: &request(Channel::Stable),
            since_stable: &commits,
            since_baseline: &commits,
        });

        assert_eq!(
            outcome,
            Ok(PlanOutcome::Release(ReleasePlan {
                version: ReleaseVersion::stable(&semver("0.1.0")),
                tag: "v0.1.0".into(),
                previous_stable: None,
                baseline: None,
                bump: Bump::Minor,
                changes: vec![change("c2", "fix", "crash"), change("c1", "feat", "search")],
                warnings: vec![PlanWarning::NonConventional {
                    commit: CommitId("c0".into()),
                    subject: "Initial commit".into(),
                }],
            }))
        );
    }

    #[test]
    fn rejects_unknown_channel() {
        let config = Config::default();
        let commits = [commit("c1", "feat: search")];

        let outcome = plan(&PlanInput {
            config: &config,
            releases: &[],
            request: &request(pre("nightly")),
            since_stable: &commits,
            since_baseline: &commits,
        });

        assert_eq!(outcome, Err(PlanError::UnknownChannel(pre("nightly"))));
    }

    #[test]
    fn anchors_use_highest_reachable_releases() {
        let channels = Config::default().channels();
        // hotfix 1.0.1 merged back into main after 1.1.0; rc.1 exists only on another branch.
        let releases = [
            release("v1.0.0", "c0", true),
            release("v1.1.0", "c1", true),
            release("v1.0.1", "h1", true),
            release("v1.2.0-beta.1", "c2", true),
            release("v1.2.0-rc.1", "x1", false),
        ];

        let anchors = [Channel::Stable, pre("rc"), pre("beta"), pre("alpha")]
            .map(|channel| anchors(&releases, &channel, &channels));

        let stable = Some(release("v1.1.0", "c1", true));
        assert_eq!(
            anchors,
            [
                Anchors {
                    stable: stable.clone(),
                    baseline: stable.clone()
                },
                Anchors {
                    stable: stable.clone(),
                    baseline: stable.clone()
                },
                Anchors {
                    stable: stable.clone(),
                    baseline: Some(release("v1.2.0-beta.1", "c2", true)),
                },
                Anchors {
                    stable,
                    baseline: Some(release("v1.2.0-beta.1", "c2", true)),
                },
            ]
        );
    }
}
