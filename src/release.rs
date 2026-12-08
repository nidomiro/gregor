//! Released versions and the tags that mark them.

use crate::commits::CommitId;
use crate::version::{Channels, ReleaseVersion};

/// Placeholder in [`TagTemplate`] strings.
const VERSION_PLACEHOLDER: &str = "{version}";

/// A release found in the repository: a tag matching the tag template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: ReleaseVersion,
    /// Commit the tag points to (annotated tags peeled).
    pub commit: CommitId,
    /// Whether the commit is an ancestor of (or equal to) the commit being released.
    pub reachable: bool,
}

/// Maps versions to tag names and back, e.g. `v{version}` ↔ `v1.1.0-rc.1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagTemplate {
    prefix: String,
    suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("tag template must contain `{{version}}` exactly once, got `{0}`")]
pub struct TagTemplateError(pub String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TagParseError {
    /// Prefix or suffix differ, or the version part is a floating `<major>` or
    /// `<major>.<minor>` (e.g. `v1` for GitHub Actions): not one of gregor's tags.
    #[error("tag does not match the tag template")]
    NoMatch,
    /// Prefix and suffix match, but the version part is not a release version.
    #[error("tag `{tag}` matches the tag template, but `{version}` is not a release version")]
    InvalidVersion { tag: String, version: String },
}

impl TagTemplate {
    pub fn new(template: &str) -> Result<Self, TagTemplateError> {
        match template.split(VERSION_PLACEHOLDER).collect::<Vec<_>>()[..] {
            [prefix, suffix] => Ok(Self {
                prefix: prefix.to_owned(),
                suffix: suffix.to_owned(),
            }),
            _ => Err(TagTemplateError(template.to_owned())),
        }
    }

    pub fn format(&self, version: &ReleaseVersion) -> String {
        format!("{}{version}{}", self.prefix, self.suffix)
    }

    pub fn parse(&self, tag: &str, channels: &Channels) -> Result<ReleaseVersion, TagParseError> {
        let version = tag
            .strip_prefix(&self.prefix)
            .and_then(|rest| rest.strip_suffix(&self.suffix))
            .filter(|version| !is_floating(version))
            .ok_or(TagParseError::NoMatch)?;
        let invalid = || TagParseError::InvalidVersion {
            tag: tag.to_owned(),
            version: version.to_owned(),
        };
        let semver = semver::Version::parse(version).map_err(|_| invalid())?;
        ReleaseVersion::parse(&semver, channels).map_err(|_| invalid())
    }
}

/// `<major>` or `<major>.<minor>`, digits only: a tag that moves along a version line.
fn is_floating(version: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    match version.split_once('.') {
        Some((major, minor)) => number(major) && number(minor),
        None => number(version),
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
    fn requires_exactly_one_version_placeholder() {
        assert_eq!(
            [
                "v{version}",
                "release-{version}-final",
                "v",
                "{version}{version}"
            ]
            .map(TagTemplate::new),
            [
                Ok(TagTemplate {
                    prefix: "v".into(),
                    suffix: "".into()
                }),
                Ok(TagTemplate {
                    prefix: "release-".into(),
                    suffix: "-final".into()
                }),
                Err(TagTemplateError("v".into())),
                Err(TagTemplateError("{version}{version}".into())),
            ]
        );
    }

    #[test]
    fn formats_and_parses_tags() {
        let template = TagTemplate::new("v{version}").unwrap();
        let version = ReleaseVersion::pre(&semver("1.1.0"), "rc", 1);
        let tag = template.format(&version);
        assert_eq!(
            (tag.as_str(), template.parse(&tag, &channels())),
            ("v1.1.0-rc.1", Ok(version))
        );
    }

    #[test]
    fn distinguishes_foreign_and_floating_tags_from_invalid_versions() {
        let template = TagTemplate::new("v{version}").unwrap();
        assert_eq!(
            ["latest", "v1", "v1.0", "v1.x", "v1.", "v1.0.0-SNAPSHOT"]
                .map(|tag| template.parse(tag, &channels())),
            [
                Err(TagParseError::NoMatch),
                Err(TagParseError::NoMatch),
                Err(TagParseError::NoMatch),
                Err(TagParseError::InvalidVersion {
                    tag: "v1.x".into(),
                    version: "1.x".into()
                }),
                Err(TagParseError::InvalidVersion {
                    tag: "v1.".into(),
                    version: "1.".into()
                }),
                Err(TagParseError::InvalidVersion {
                    tag: "v1.0.0-SNAPSHOT".into(),
                    version: "1.0.0-SNAPSHOT".into()
                }),
            ]
        );
    }
}
