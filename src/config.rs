//! `gregor.toml`: model, defaults, and validation.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::commits::RELEASE_NOTE_TYPE;
use crate::release::TagTemplate;
use crate::version::{Bump, Channel, Channels, ReleaseVersion, STABLE};

pub const DEFAULT_PATH: &str = "gregor.toml";

/// Placeholders allowed in [`FileConfig::format`].
pub const FORMAT_PLACEHOLDERS: [&str; 6] = ["version", "major", "minor", "patch", "pre", "channel"];

/// Formats allowed for `kind = "markers"`. Markers find versions by their shape, so the
/// written text must look like a version again; extra text such as `v{major}` would
/// grow on every release.
pub const MARKERS_FORMATS: [&str; 3] = ["{version}", "{major}.{minor}.{patch}", "{major}.{minor}"];

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub release: ReleaseConfig,
    #[serde(default)]
    pub commits: CommitsConfig,
    #[serde(default)]
    pub changelog: ChangelogConfig,
    #[serde(default)]
    pub files: Vec<FileConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
pub struct ReleaseConfig {
    pub tag_template: String,
    /// Version used as the last stable release when there is none yet.
    pub initial_version: semver::Version,
    /// Pre-release channels, lowest rank first.
    pub pre_release_channels: Vec<String>,
    /// Channels whose GitHub Releases are marked as pre-release; all of
    /// `pre_release_channels` when unset. Stable never is.
    pub github_prerelease_channels: Option<Vec<String>>,
    /// Bump for breaking changes while the version is below `1.0.0`.
    pub breaking_below_1: Bump,
    /// Branches gregor may release from. The first matching pattern applies.
    pub branches: Vec<BranchConfig>,
}

impl Default for ReleaseConfig {
    fn default() -> Self {
        Self {
            tag_template: "v{version}".into(),
            initial_version: semver::Version::new(0, 1, 0),
            pre_release_channels: vec!["alpha".into(), "beta".into(), "rc".into()],
            github_prerelease_channels: None,
            breaking_below_1: Bump::Minor,
            branches: vec![BranchConfig {
                pattern: "main".into(),
                max_bump: None,
            }],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct BranchConfig {
    /// Glob matched against the full branch name, e.g. `hotfix/*`.
    pub pattern: String,
    /// Largest bump a release from this branch may have; `None` means unlimited.
    #[serde(default)]
    pub max_bump: Option<Bump>,
}

/// Matcher for a [`BranchConfig::pattern`]. `*` and `?` do not match `/`, so `release/*`
/// matches `release/1.x` but not `release/a/b`; `**` matches across `/`.
pub fn branch_matcher(pattern: &str) -> Result<globset::GlobMatcher, globset::Error> {
    Ok(globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()?
        .compile_matcher())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
pub struct CommitsConfig {
    /// Commit type → bump. Unlisted types do not bump.
    pub bump: BTreeMap<String, Bump>,
}

impl Default for CommitsConfig {
    fn default() -> Self {
        Self {
            bump: BTreeMap::from([
                ("feat".into(), Bump::Minor),
                ("fix".into(), Bump::Patch),
                ("perf".into(), Bump::Patch),
            ]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
pub struct ChangelogConfig {
    /// Sections of a release entry in output order. A change goes into every matching
    /// section; commit types without a section are left out.
    pub sections: Vec<SectionConfig>,
    /// Regexes matched against commit subjects; matching commits are left out of the
    /// release notes. Versioning still counts them.
    pub exclude_commits: Vec<String>,
}

impl Default for ChangelogConfig {
    fn default() -> Self {
        let section = |title: &str, breaking: bool, types: &[&str]| SectionConfig {
            title: title.into(),
            breaking,
            types: types.iter().map(|t| (*t).into()).collect(),
        };
        Self {
            sections: vec![
                section("⚠ Breaking Changes", true, &[]),
                section("Features", false, &["feat"]),
                section("Bug Fixes", false, &["fix"]),
                section("Performance", false, &["perf"]),
            ],
            exclude_commits: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SectionConfig {
    pub title: String,
    /// Collects all breaking changes, whatever their type.
    #[serde(default)]
    pub breaking: bool,
    #[serde(default)]
    pub types: Vec<String>,
}

/// A file whose version gregor updates on release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawFileConfig")]
pub struct FileConfig {
    /// Relative to the repository root.
    pub path: PathBuf,
    pub locator: Locator,
    /// Channels whose releases update this file (`stable` or pre-release channel names);
    /// `None` means all channels.
    pub channels: Option<Vec<String>>,
    /// Text written in place of the version, with placeholders from
    /// [`FORMAT_PLACEHOLDERS`], e.g. `{major}.{minor}`.
    pub format: String,
    /// Fail when the locator matches nothing.
    pub required: bool,
}

/// Where in a file the version sits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Locator {
    /// `key=value` line of a Java properties file.
    Properties { key: String },
    /// Dotted key path in a TOML file, e.g. `package.version`.
    Toml { key: String },
    /// JSON pointer, e.g. `/version`.
    Json { pointer: String },
    /// Absolute element path, e.g. `/project/version`.
    Xml { path: String },
    /// Regex with a named group `version`.
    Regex { pattern: String },
    /// `gregor:version` line markers and `gregor:start`/`gregor:end` blocks.
    Markers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum FileKind {
    Properties,
    Toml,
    Json,
    Xml,
    Regex,
    Markers,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct RawFileConfig {
    path: PathBuf,
    kind: FileKind,
    key: Option<String>,
    pointer: Option<String>,
    xpath: Option<String>,
    pattern: Option<String>,
    channels: Option<Vec<String>>,
    #[serde(default = "default_format")]
    format: String,
    #[serde(default = "default_required")]
    required: bool,
}

fn default_format() -> String {
    "{version}".into()
}

fn default_required() -> bool {
    true
}

impl TryFrom<RawFileConfig> for FileConfig {
    type Error = String;

    fn try_from(raw: RawFileConfig) -> Result<Self, Self::Error> {
        let path = raw.path.display().to_string();
        let given = [
            ("key", raw.key.is_some()),
            ("pointer", raw.pointer.is_some()),
            ("xpath", raw.xpath.is_some()),
            ("pattern", raw.pattern.is_some()),
        ];
        let (kind, field) = match raw.kind {
            FileKind::Properties => ("properties", Some("key")),
            FileKind::Toml => ("toml", Some("key")),
            FileKind::Json => ("json", Some("pointer")),
            FileKind::Xml => ("xml", Some("xpath")),
            FileKind::Regex => ("regex", Some("pattern")),
            FileKind::Markers => ("markers", None),
        };
        if let Some((extra, _)) = given
            .iter()
            .find(|(name, set)| *set && Some(*name) != field)
        {
            return Err(format!(
                "file `{path}`: kind `{kind}` does not take `{extra}`"
            ));
        }
        let missing = |field: &str| format!("file `{path}`: kind `{kind}` requires `{field}`");
        let locator = match raw.kind {
            FileKind::Properties => Locator::Properties {
                key: raw.key.ok_or_else(|| missing("key"))?,
            },
            FileKind::Toml => Locator::Toml {
                key: raw.key.ok_or_else(|| missing("key"))?,
            },
            FileKind::Json => Locator::Json {
                pointer: raw.pointer.ok_or_else(|| missing("pointer"))?,
            },
            FileKind::Xml => Locator::Xml {
                path: raw.xpath.ok_or_else(|| missing("xpath"))?,
            },
            FileKind::Regex => Locator::Regex {
                pattern: raw.pattern.ok_or_else(|| missing("pattern"))?,
            },
            FileKind::Markers => Locator::Markers,
        };
        Ok(Self {
            path: raw.path,
            locator,
            channels: raw.channels,
            format: raw.format,
            required: raw.required,
        })
    }
}

/// A semantic problem in an otherwise well-formed config.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigProblem {
    #[error("release.tag-template must contain `{{version}}` exactly once, got `{0}`")]
    TagTemplate(String),
    #[error("release.initial-version must be a plain `major.minor.patch` version, got `{0}`")]
    InitialVersion(semver::Version),
    #[error(
        "release.pre-release-channels: `{0}` is not a valid channel name \
         (ASCII letters, digits, and hyphens; not only digits; not `stable`)"
    )]
    InvalidChannel(String),
    #[error("release.pre-release-channels: `{0}` is listed more than once")]
    DuplicateChannel(String),
    #[error(
        "release.pre-release-channels must be in ascending SemVer precedence: \
         `{lower}` sorts before `{higher}` but is listed after it"
    )]
    ChannelOrder { lower: String, higher: String },
    #[error(
        "release.github-prerelease-channels: `{0}` is not one of release.pre-release-channels \
         (stable is never a GitHub pre-release)"
    )]
    UnknownGithubPrereleaseChannel(String),
    #[error("release.breaking-below-1 must be `major` or `minor`, got `{0}`")]
    BreakingBelow1(Bump),
    #[error("release.branches must contain at least one pattern")]
    NoBranches,
    #[error("release.branches: invalid pattern `{pattern}`: {message}")]
    BranchPattern { pattern: String, message: String },
    #[error("release.branches: max-bump of `{0}` must not be `none`")]
    BranchMaxBumpNone(String),
    #[error("commits.bump: `release-note` never bumps the version and cannot be configured")]
    ReleaseNoteBump,
    #[error("changelog.sections: section `{0}` matches nothing; set `types` or `breaking = true`")]
    EmptySection(String),
    #[error("changelog.exclude-commits: invalid regex `{pattern}`: {message}")]
    InvalidExcludePattern { pattern: String, message: String },
    #[error("files: `{path}`: unknown channel `{channel}`")]
    UnknownFileChannel { path: String, channel: String },
    #[error("files: `{path}`: unknown placeholder `{{{placeholder}}}` in format")]
    UnknownPlaceholder { path: String, placeholder: String },
    #[error("files: `{path}`: invalid regex: {message}")]
    InvalidRegex { path: String, message: String },
    #[error("files: `{path}`: regex needs a named group `version`")]
    RegexWithoutVersionGroup { path: String },
    #[error(
        "files: `{path}`: xpath must be an absolute element path like `/project/version`, got `{xpath}`"
    )]
    InvalidXpath { path: String, xpath: String },
    #[error("files: `{path}`: JSON pointer must start with `/`, got `{pointer}`")]
    InvalidJsonPointer { path: String, pointer: String },
    #[error(
        "files: `{path}`: kind `markers` needs format `{{version}}`, `{{major}}.{{minor}}.{{patch}}`, \
         or `{{major}}.{{minor}}` so that the next release finds the version again, got `{format}`"
    )]
    MarkersFormat { path: String, format: String },
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid {}: {source}", path.display())]
    Toml {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid {}:\n{}", path.display(), ProblemList(problems))]
    Invalid {
        path: PathBuf,
        problems: Vec<ConfigProblem>,
    },
}

struct ProblemList<'a>(&'a [ConfigProblem]);

impl fmt::Display for ProblemList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, problem) in self.0.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            write!(f, "  - {problem}")?;
        }
        Ok(())
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let source = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&source, path)
    }

    /// Parses and validates `source`; `path` is only used in error messages.
    pub fn parse(source: &str, path: &Path) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(source).map_err(|source| ConfigError::Toml {
            path: path.to_owned(),
            source,
        })?;
        let problems = config.problems();
        if problems.is_empty() {
            Ok(config)
        } else {
            Err(ConfigError::Invalid {
                path: path.to_owned(),
                problems,
            })
        }
    }

    pub fn channels(&self) -> Channels {
        Channels::new(self.release.pre_release_channels.clone())
    }

    /// Validated by [`Config::parse`], so this cannot fail on a loaded config.
    pub fn tag_template(&self) -> TagTemplate {
        TagTemplate::new(&self.release.tag_template).expect("validated by Config::parse")
    }

    /// Whether the GitHub Release of `version` is marked as pre-release, which is also
    /// the `prerelease` CI output: a version of a channel in
    /// `release.github-prerelease-channels` (by default every pre-release channel).
    /// Version precedence is unaffected.
    pub fn is_github_prerelease(&self, version: &ReleaseVersion) -> bool {
        match version.channel() {
            Channel::Stable => false,
            Channel::Pre(name) => self
                .release
                .github_prerelease_channels
                .as_ref()
                .is_none_or(|channels| channels.contains(&name)),
        }
    }

    fn problems(&self) -> Vec<ConfigProblem> {
        let mut problems = Vec::new();
        self.release_problems(&mut problems);
        if self.commits.bump.contains_key(RELEASE_NOTE_TYPE) {
            problems.push(ConfigProblem::ReleaseNoteBump);
        }
        for section in &self.changelog.sections {
            if !section.breaking && section.types.is_empty() {
                problems.push(ConfigProblem::EmptySection(section.title.clone()));
            }
        }
        for pattern in &self.changelog.exclude_commits {
            if let Err(error) = regex::Regex::new(pattern) {
                problems.push(ConfigProblem::InvalidExcludePattern {
                    pattern: pattern.clone(),
                    message: error.to_string(),
                });
            }
        }
        for file in &self.files {
            self.file_problems(file, &mut problems);
        }
        problems
    }

    fn release_problems(&self, problems: &mut Vec<ConfigProblem>) {
        let release = &self.release;
        if TagTemplate::new(&release.tag_template).is_err() {
            problems.push(ConfigProblem::TagTemplate(release.tag_template.clone()));
        }
        let initial = &release.initial_version;
        if !initial.pre.is_empty() || !initial.build.is_empty() {
            problems.push(ConfigProblem::InitialVersion(initial.clone()));
        }

        let mut seen = HashSet::new();
        for channel in &release.pre_release_channels {
            if !is_valid_channel_name(channel) {
                problems.push(ConfigProblem::InvalidChannel(channel.clone()));
            } else if !seen.insert(channel) {
                problems.push(ConfigProblem::DuplicateChannel(channel.clone()));
            }
        }
        // SemVer compares alphanumeric pre-release identifiers in ASCII order. Requiring
        // that order keeps channel ranks and version precedence identical.
        for pair in release.pre_release_channels.windows(2) {
            if pair[0] > pair[1] {
                problems.push(ConfigProblem::ChannelOrder {
                    lower: pair[1].clone(),
                    higher: pair[0].clone(),
                });
            }
        }
        for channel in release.github_prerelease_channels.iter().flatten() {
            if !release.pre_release_channels.contains(channel) {
                problems.push(ConfigProblem::UnknownGithubPrereleaseChannel(
                    channel.clone(),
                ));
            }
        }

        if !matches!(release.breaking_below_1, Bump::Major | Bump::Minor) {
            problems.push(ConfigProblem::BreakingBelow1(release.breaking_below_1));
        }
        if release.branches.is_empty() {
            problems.push(ConfigProblem::NoBranches);
        }
        for branch in &release.branches {
            if let Err(error) = branch_matcher(&branch.pattern) {
                problems.push(ConfigProblem::BranchPattern {
                    pattern: branch.pattern.clone(),
                    message: error.kind().to_string(),
                });
            }
            if branch.max_bump == Some(Bump::None) {
                problems.push(ConfigProblem::BranchMaxBumpNone(branch.pattern.clone()));
            }
        }
    }

    fn file_problems(&self, file: &FileConfig, problems: &mut Vec<ConfigProblem>) {
        let path = file.path.display().to_string();
        let known_channels = self.channels();
        for channel in file.channels.iter().flatten() {
            if known_channels.parse(channel).is_none() {
                problems.push(ConfigProblem::UnknownFileChannel {
                    path: path.clone(),
                    channel: channel.clone(),
                });
            }
        }
        for placeholder in placeholders(&file.format) {
            if !FORMAT_PLACEHOLDERS.contains(&placeholder) {
                problems.push(ConfigProblem::UnknownPlaceholder {
                    path: path.clone(),
                    placeholder: placeholder.to_owned(),
                });
            }
        }
        match &file.locator {
            Locator::Regex { pattern } => match regex::Regex::new(pattern) {
                Err(error) => problems.push(ConfigProblem::InvalidRegex {
                    path,
                    message: error.to_string(),
                }),
                Ok(regex) if !regex.capture_names().any(|name| name == Some("version")) => {
                    problems.push(ConfigProblem::RegexWithoutVersionGroup { path });
                }
                Ok(_) => {}
            },
            Locator::Xml { path: xpath } => {
                let valid = xpath
                    .strip_prefix('/')
                    .is_some_and(|rest| rest.split('/').all(is_xml_name));
                if !valid {
                    problems.push(ConfigProblem::InvalidXpath {
                        path,
                        xpath: xpath.clone(),
                    });
                }
            }
            Locator::Json { pointer } if !pointer.starts_with('/') => {
                problems.push(ConfigProblem::InvalidJsonPointer {
                    path,
                    pointer: pointer.clone(),
                });
            }
            Locator::Markers if !MARKERS_FORMATS.contains(&file.format.as_str()) => {
                problems.push(ConfigProblem::MarkersFormat {
                    path,
                    format: file.format.clone(),
                });
            }
            Locator::Json { .. }
            | Locator::Properties { .. }
            | Locator::Toml { .. }
            | Locator::Markers => {}
        }
    }
}

/// A SemVer alphanumeric identifier that is not reserved.
fn is_valid_channel_name(name: &str) -> bool {
    !name.is_empty()
        && name != STABLE
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !name.chars().all(|c| c.is_ascii_digit())
}

fn is_xml_name(segment: &str) -> bool {
    let mut chars = segment.chars();
    chars
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

/// Names inside `{…}` in a format string.
fn placeholders(format: &str) -> impl Iterator<Item = &str> {
    format
        .split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn parse(source: &str) -> Result<Config, ConfigError> {
        Config::parse(source, Path::new(DEFAULT_PATH))
    }

    fn problems(source: &str) -> Vec<ConfigProblem> {
        match parse(source) {
            Err(ConfigError::Invalid { problems, .. }) => problems,
            other => panic!("expected validation problems, got {other:?}"),
        }
    }

    #[test]
    fn empty_config_uses_defaults() {
        assert_eq!(parse("").unwrap(), Config::default());
    }

    #[test]
    fn parses_a_full_config() {
        let config = parse(
            r#"
            [release]
            tag-template = "release-{version}"
            initial-version = "1.0.0"
            pre-release-channels = ["beta", "rc"]
            github-prerelease-channels = ["beta"]
            breaking-below-1 = "major"

            [[release.branches]]
            pattern = "main"

            [[release.branches]]
            pattern = "hotfix/*"
            max-bump = "patch"

            [commits]
            bump = { feat = "minor", fix = "patch", deps = "patch" }

            [changelog]
            sections = [
              { title = "Breaking", breaking = true },
              { title = "Fixes", types = ["fix", "deps"] },
            ]
            exclude-commits = ['^chore\(release\):', 'WIP']

            [[files]]
            path = "pom.xml"
            kind = "xml"
            xpath = "/project/version"

            [[files]]
            path = "README.md"
            kind = "markers"
            channels = ["stable"]
            format = "{major}.{minor}"
            required = false
            "#,
        )
        .unwrap();

        assert_eq!(
            config,
            Config {
                release: ReleaseConfig {
                    tag_template: "release-{version}".into(),
                    initial_version: semver::Version::new(1, 0, 0),
                    pre_release_channels: vec!["beta".into(), "rc".into()],
                    github_prerelease_channels: Some(vec!["beta".into()]),
                    breaking_below_1: Bump::Major,
                    branches: vec![
                        BranchConfig {
                            pattern: "main".into(),
                            max_bump: None,
                        },
                        BranchConfig {
                            pattern: "hotfix/*".into(),
                            max_bump: Some(Bump::Patch),
                        },
                    ],
                },
                commits: CommitsConfig {
                    bump: BTreeMap::from([
                        ("deps".into(), Bump::Patch),
                        ("feat".into(), Bump::Minor),
                        ("fix".into(), Bump::Patch),
                    ]),
                },
                changelog: ChangelogConfig {
                    sections: vec![
                        SectionConfig {
                            title: "Breaking".into(),
                            breaking: true,
                            types: vec![],
                        },
                        SectionConfig {
                            title: "Fixes".into(),
                            breaking: false,
                            types: vec!["fix".into(), "deps".into()],
                        },
                    ],
                    exclude_commits: vec![r"^chore\(release\):".into(), "WIP".into()],
                },
                files: vec![
                    FileConfig {
                        path: "pom.xml".into(),
                        locator: Locator::Xml {
                            path: "/project/version".into(),
                        },
                        channels: None,
                        format: "{version}".into(),
                        required: true,
                    },
                    FileConfig {
                        path: "README.md".into(),
                        locator: Locator::Markers,
                        channels: Some(vec!["stable".into()]),
                        format: "{major}.{minor}".into(),
                        required: false,
                    },
                ],
            }
        );
    }

    #[test]
    fn rejects_unknown_keys() {
        let error = parse("[release]\ntag-templat = \"v{version}\"\n").unwrap_err();
        assert!(
            error.to_string().contains("unknown field `tag-templat`"),
            "{error}"
        );
    }

    #[test]
    fn file_kind_needs_its_locator_and_nothing_else() {
        let missing = parse("[[files]]\npath = \"pom.xml\"\nkind = \"xml\"\n").unwrap_err();
        let extra =
            parse("[[files]]\npath = \"a.md\"\nkind = \"markers\"\nkey = \"x\"\n").unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("file `pom.xml`: kind `xml` requires `xpath`"),
            "{missing}"
        );
        assert!(
            extra
                .to_string()
                .contains("file `a.md`: kind `markers` does not take `key`"),
            "{extra}"
        );
    }

    #[test]
    fn reports_all_release_problems_at_once() {
        assert_eq!(
            problems(
                r#"
                [release]
                tag-template = "v"
                initial-version = "1.0.0-rc.1"
                pre-release-channels = ["rc", "beta", "rc", "stable", "1"]
                breaking-below-1 = "patch"
                branches = [{ pattern = "hotfix/[" }, { pattern = "main", max-bump = "none" }]

                [commits]
                bump = { release-note = "patch" }

                [changelog]
                sections = [{ title = "Misc" }]
                exclude-commits = ['^chore(', 'ok']
                "#
            ),
            vec![
                ConfigProblem::TagTemplate("v".into()),
                ConfigProblem::InitialVersion(semver::Version::parse("1.0.0-rc.1").unwrap()),
                ConfigProblem::DuplicateChannel("rc".into()),
                ConfigProblem::InvalidChannel("stable".into()),
                ConfigProblem::InvalidChannel("1".into()),
                ConfigProblem::ChannelOrder {
                    lower: "beta".into(),
                    higher: "rc".into(),
                },
                ConfigProblem::ChannelOrder {
                    lower: "1".into(),
                    higher: "stable".into(),
                },
                ConfigProblem::BreakingBelow1(Bump::Patch),
                ConfigProblem::BranchPattern {
                    pattern: "hotfix/[".into(),
                    message: "unclosed character class; missing ']'".into(),
                },
                ConfigProblem::BranchMaxBumpNone("main".into()),
                ConfigProblem::ReleaseNoteBump,
                ConfigProblem::EmptySection("Misc".into()),
                ConfigProblem::InvalidExcludePattern {
                    pattern: "^chore(".into(),
                    message: regex::Regex::new(&String::from("^chore("))
                        .unwrap_err()
                        .to_string(),
                },
            ]
        );
    }

    #[test]
    fn reports_file_problems() {
        assert_eq!(
            problems(
                r#"
                [[files]]
                path = "README.md"
                kind = "markers"
                channels = ["stable", "nightly"]
                format = "{major}.{minr}"

                [[files]]
                path = "build.gradle.kts"
                kind = "regex"
                pattern = 'version = "(\d+\.\d+\.\d+)"'

                [[files]]
                path = "broken.txt"
                kind = "regex"
                pattern = "(?P<version>"

                [[files]]
                path = "pom.xml"
                kind = "xml"
                xpath = "project/version"

                [[files]]
                path = "package.json"
                kind = "json"
                pointer = "version"
                "#
            ),
            vec![
                ConfigProblem::UnknownFileChannel {
                    path: "README.md".into(),
                    channel: "nightly".into(),
                },
                ConfigProblem::UnknownPlaceholder {
                    path: "README.md".into(),
                    placeholder: "minr".into(),
                },
                ConfigProblem::MarkersFormat {
                    path: "README.md".into(),
                    format: "{major}.{minr}".into(),
                },
                ConfigProblem::RegexWithoutVersionGroup {
                    path: "build.gradle.kts".into(),
                },
                ConfigProblem::InvalidRegex {
                    path: "broken.txt".into(),
                    message: regex::Regex::new(&String::from("(?P<version>"))
                        .unwrap_err()
                        .to_string(),
                },
                ConfigProblem::InvalidXpath {
                    path: "pom.xml".into(),
                    xpath: "project/version".into(),
                },
                ConfigProblem::InvalidJsonPointer {
                    path: "package.json".into(),
                    pointer: "version".into(),
                },
            ]
        );
    }

    #[test]
    fn markers_accept_only_formats_that_look_like_a_version() {
        let config = |format: &str| {
            format!("[[files]]\npath = \"README.md\"\nkind = \"markers\"\nformat = \"{format}\"\n")
        };
        let cases = [
            ("{version}", vec![]),
            ("{major}.{minor}.{patch}", vec![]),
            ("{major}.{minor}", vec![]),
            (
                "v{major}.{minor}",
                vec![ConfigProblem::MarkersFormat {
                    path: "README.md".into(),
                    format: "v{major}.{minor}".into(),
                }],
            ),
            (
                "{major}",
                vec![ConfigProblem::MarkersFormat {
                    path: "README.md".into(),
                    format: "{major}".into(),
                }],
            ),
        ];
        let results = cases
            .clone()
            .map(|(format, _)| match parse(&config(format)) {
                Ok(_) => vec![],
                Err(ConfigError::Invalid { problems, .. }) => problems,
                Err(other) => panic!("unexpected error {other}"),
            });
        assert_eq!(results, cases.map(|(_, expected)| expected));
    }

    #[test]
    fn github_prerelease_channels_must_be_pre_release_channels() {
        assert_eq!(
            problems(
                r#"
                [release]
                pre-release-channels = ["beta", "rc"]
                github-prerelease-channels = ["alpha", "beta", "stable"]
                "#
            ),
            vec![
                ConfigProblem::UnknownGithubPrereleaseChannel("alpha".into()),
                ConfigProblem::UnknownGithubPrereleaseChannel("stable".into()),
            ]
        );
    }

    #[test]
    fn github_prerelease_channels_select_the_releases_marked_as_pre_release() {
        let configs = [
            "",
            "[release]\ngithub-prerelease-channels = [\"alpha\", \"beta\"]\n",
            "[release]\ngithub-prerelease-channels = []\n",
        ];
        let versions = ["1.0.0", "1.1.0-alpha.1", "1.1.0-beta.1", "1.1.0-rc.1"];

        let results = configs.map(|source| {
            let config = parse(source).unwrap();
            versions.map(|version| {
                let version = ReleaseVersion::parse(
                    &semver::Version::parse(version).unwrap(),
                    &config.channels(),
                )
                .unwrap();
                config.is_github_prerelease(&version)
            })
        });

        assert_eq!(
            results,
            [
                [false, true, true, true],
                [false, true, true, false],
                [false, false, false, false],
            ]
        );
    }

    #[test]
    fn branch_patterns_do_not_match_across_slashes() {
        let cases = [
            ("release/*", "release/1.x", true),
            ("release/*", "release/a/b", false),
            ("release/**", "release/a/b", true),
            ("*", "main", true),
            ("*", "feature/x", false),
            ("*.x", "1.x", true),
        ];

        let results =
            cases.map(|(pattern, branch, _)| branch_matcher(pattern).unwrap().is_match(branch));

        assert_eq!(results, cases.map(|(_, _, expected)| expected));
    }
}
