//! Versions, release channels, and bumps.

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Name of the implicit highest-ranked channel.
pub const STABLE: &str = "stable";

/// Size of a version increment. Ordered `None < Patch < Minor < Major`, so the bump of a
/// set of commits is the maximum of their bumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bump {
    None,
    Patch,
    Minor,
    Major,
}

impl Bump {
    /// Applies the bump to the `major.minor.patch` part of `base`. Pre-release and build
    /// metadata of `base` are dropped.
    pub fn apply(self, base: &semver::Version) -> semver::Version {
        let (major, minor, patch) = (base.major, base.minor, base.patch);
        match self {
            Bump::None => semver::Version::new(major, minor, patch),
            Bump::Patch => semver::Version::new(major, minor, patch + 1),
            Bump::Minor => semver::Version::new(major, minor + 1, 0),
            Bump::Major => semver::Version::new(major + 1, 0, 0),
        }
    }
}

impl fmt::Display for Bump {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Bump::None => "none",
            Bump::Patch => "patch",
            Bump::Minor => "minor",
            Bump::Major => "major",
        })
    }
}

/// Release channel: one of the configured pre-release channels, or stable.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Channel {
    Pre(String),
    Stable,
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Channel::Pre(name) => f.write_str(name),
            Channel::Stable => f.write_str(STABLE),
        }
    }
}

/// The configured pre-release channels in ascending rank. Stable always ranks highest.
///
/// Config validation guarantees that the ascending rank equals ascending SemVer
/// precedence, so comparing versions and comparing ranks never disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channels {
    ascending: Vec<String>,
}

impl Channels {
    pub fn new(ascending: Vec<String>) -> Self {
        Self { ascending }
    }

    /// Pre-release channel names, lowest rank first.
    pub fn pre_releases(&self) -> &[String] {
        &self.ascending
    }

    /// Rank of `channel`: its index among the pre-release channels, or the number of
    /// pre-release channels for stable. `None` for an unknown pre-release channel.
    pub fn rank(&self, channel: &Channel) -> Option<usize> {
        match channel {
            Channel::Stable => Some(self.ascending.len()),
            Channel::Pre(name) => self.ascending.iter().position(|known| known == name),
        }
    }

    /// Resolves a channel name as given on the command line or in config.
    pub fn parse(&self, name: &str) -> Option<Channel> {
        if name == STABLE {
            Some(Channel::Stable)
        } else if self.ascending.iter().any(|known| known == name) {
            Some(Channel::Pre(name.to_owned()))
        } else {
            None
        }
    }
}

/// Pre-release part of a [`ReleaseVersion`], e.g. `rc.2`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PreRelease {
    pub channel: String,
    pub counter: u64,
}

/// A version gregor can release: `major.minor.patch`, optionally followed by
/// `-<channel>.<counter>`. Never carries build metadata.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReleaseVersion {
    base: semver::Version,
    pre: Option<PreRelease>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VersionError {
    #[error("`{0}` has build metadata, which gregor does not use")]
    BuildMetadata(semver::Version),
    #[error("`{0}` has a pre-release that is not `<channel>.<counter>` with a configured channel")]
    UnknownPreRelease(semver::Version),
}

impl ReleaseVersion {
    /// Stable version from the `major.minor.patch` part of `base`.
    pub fn stable(base: &semver::Version) -> Self {
        Self {
            base: Bump::None.apply(base),
            pre: None,
        }
    }

    /// Pre-release version from the `major.minor.patch` part of `base`.
    pub fn pre(base: &semver::Version, channel: impl Into<String>, counter: u64) -> Self {
        Self {
            base: Bump::None.apply(base),
            pre: Some(PreRelease {
                channel: channel.into(),
                counter,
            }),
        }
    }

    /// Interprets a SemVer version. The pre-release, if any, must be
    /// `<channel>.<counter>` with a channel from `channels`.
    pub fn parse(version: &semver::Version, channels: &Channels) -> Result<Self, VersionError> {
        if !version.build.is_empty() {
            return Err(VersionError::BuildMetadata(version.clone()));
        }
        if version.pre.is_empty() {
            return Ok(Self::stable(version));
        }
        let unknown = || VersionError::UnknownPreRelease(version.clone());
        let (channel, counter) = version.pre.as_str().split_once('.').ok_or_else(unknown)?;
        if channels.parse(channel) != Some(Channel::Pre(channel.to_owned())) {
            return Err(unknown());
        }
        let counter = counter.parse::<u64>().map_err(|_| unknown())?;
        Ok(Self::pre(version, channel, counter))
    }

    /// The `major.minor.patch` part, without pre-release.
    pub fn base(&self) -> &semver::Version {
        &self.base
    }

    pub fn pre_release(&self) -> Option<&PreRelease> {
        self.pre.as_ref()
    }

    pub fn channel(&self) -> Channel {
        match &self.pre {
            Some(pre) => Channel::Pre(pre.channel.clone()),
            None => Channel::Stable,
        }
    }

    pub fn is_stable(&self) -> bool {
        self.pre.is_none()
    }

    pub fn to_semver(&self) -> semver::Version {
        let mut version = self.base.clone();
        if let Some(pre) = &self.pre {
            version.pre = semver::Prerelease::new(&format!("{}.{}", pre.channel, pre.counter))
                .expect("channel names are validated SemVer identifiers");
        }
        version
    }
}

impl fmt::Display for ReleaseVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.to_semver().fmt(f)
    }
}

/// SemVer precedence.
impl Ord for ReleaseVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.to_semver().cmp(&other.to_semver())
    }
}

impl PartialOrd for ReleaseVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn channels() -> Channels {
        Channels::new(vec!["alpha".into(), "beta".into(), "rc".into()])
    }

    fn semver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    #[test]
    fn bump_resets_lower_components() {
        let base = semver("1.2.3-rc.1");
        assert_eq!(
            [
                Bump::None.apply(&base),
                Bump::Patch.apply(&base),
                Bump::Minor.apply(&base),
                Bump::Major.apply(&base),
            ],
            [
                semver("1.2.3"),
                semver("1.2.4"),
                semver("1.3.0"),
                semver("2.0.0")
            ]
        );
    }

    #[test]
    fn ranks_follow_config_order_with_stable_highest() {
        let channels = channels();
        assert_eq!(
            [
                channels.rank(&Channel::Pre("alpha".into())),
                channels.rank(&Channel::Pre("rc".into())),
                channels.rank(&Channel::Stable),
                channels.rank(&Channel::Pre("nightly".into())),
            ],
            [Some(0), Some(2), Some(3), None]
        );
    }

    #[test]
    fn parses_stable_and_pre_release_versions() {
        let channels = channels();
        assert_eq!(
            [
                ReleaseVersion::parse(&semver("1.1.0"), &channels),
                ReleaseVersion::parse(&semver("1.1.0-beta.2"), &channels),
            ],
            [
                Ok(ReleaseVersion::stable(&semver("1.1.0"))),
                Ok(ReleaseVersion::pre(&semver("1.1.0"), "beta", 2)),
            ]
        );
    }

    #[test]
    fn rejects_versions_outside_the_release_scheme() {
        let channels = channels();
        let rejected = [
            "1.0.0-nightly.1",
            "1.0.0-beta",
            "1.0.0-beta.x",
            "1.0.0-beta.1.2",
            "1.0.0+build.5",
        ]
        .map(|v| ReleaseVersion::parse(&semver(v), &channels));
        assert_eq!(
            rejected,
            [
                Err(VersionError::UnknownPreRelease(semver("1.0.0-nightly.1"))),
                Err(VersionError::UnknownPreRelease(semver("1.0.0-beta"))),
                Err(VersionError::UnknownPreRelease(semver("1.0.0-beta.x"))),
                Err(VersionError::UnknownPreRelease(semver("1.0.0-beta.1.2"))),
                Err(VersionError::BuildMetadata(semver("1.0.0+build.5"))),
            ]
        );
    }

    #[test]
    fn orders_by_semver_precedence() {
        let mut versions = [
            ReleaseVersion::stable(&semver("1.1.0")),
            ReleaseVersion::pre(&semver("1.1.0"), "rc", 1),
            ReleaseVersion::stable(&semver("1.0.0")),
            ReleaseVersion::pre(&semver("1.1.0"), "beta", 10),
            ReleaseVersion::pre(&semver("1.1.0"), "beta", 2),
        ];
        versions.sort();
        assert_eq!(
            versions.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [
                "1.0.0",
                "1.1.0-beta.2",
                "1.1.0-beta.10",
                "1.1.0-rc.1",
                "1.1.0"
            ]
        );
    }
}
