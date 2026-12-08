//! Format-preserving version updates in files.
//!
//! Every updater locates a byte span and replaces only that span; all other bytes of
//! the file stay unchanged.

mod json_pointer;
mod markers;
mod properties;
mod regex_group;
mod toml_key;
mod xml_path;

use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use crate::config::{FileConfig, Locator};
use crate::version::ReleaseVersion;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("{locator} not found")]
    NotFound { locator: String },
    #[error("cannot parse file: {message}")]
    Parse { message: String },
}

/// Replaces the version at the configured location in a file's content. Every byte
/// outside the replaced span stays unchanged.
pub trait FileUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError>;
}

pub fn updater_for(locator: &Locator) -> Box<dyn FileUpdater> {
    match locator {
        Locator::Properties { key } => Box::new(properties::PropertiesUpdater { key: key.clone() }),
        Locator::Toml { key } => Box::new(toml_key::TomlUpdater { key: key.clone() }),
        Locator::Json { pointer } => Box::new(json_pointer::JsonUpdater {
            pointer: pointer.clone(),
        }),
        Locator::Xml { path } => Box::new(xml_path::XmlUpdater { path: path.clone() }),
        Locator::Regex { pattern } => Box::new(regex_group::RegexUpdater {
            pattern: pattern.clone(),
        }),
        Locator::Markers => Box::new(markers::MarkersUpdater),
    }
}

/// Fills the placeholders of a [`FileConfig::format`]: `{version}` is the full version,
/// `{major}`, `{minor}`, `{patch}` its components, `{pre}` the pre-release (`rc.1`, empty
/// for stable), and `{channel}` the channel name (`rc` or `stable`).
pub fn render_format(format: &str, version: &ReleaseVersion) -> String {
    let base = version.base();
    let pre = version
        .pre_release()
        .map(|pre| format!("{}.{}", pre.channel, pre.counter))
        .unwrap_or_default();
    format
        .replace("{version}", &version.to_string())
        .replace("{major}", &base.major.to_string())
        .replace("{minor}", &base.minor.to_string())
        .replace("{patch}", &base.patch.to_string())
        .replace("{pre}", &pre)
        .replace("{channel}", &version.channel().to_string())
}

/// Whether a release of `version` updates `file` ([`FileConfig::channels`]; `None`
/// means all channels).
pub fn applies(file: &FileConfig, version: &ReleaseVersion) -> bool {
    file.channels.as_ref().is_none_or(|channels| {
        let channel = version.channel().to_string();
        channels.contains(&channel)
    })
}

/// New content of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: PathBuf,
    pub before: String,
    pub after: String,
}

#[derive(Debug, thiserror::Error)]
pub enum FileUpdateError {
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot update {}: {source}", path.display())]
    Update {
        path: PathBuf,
        #[source]
        source: UpdateError,
    },
}

/// Applies every file config that [`applies`] to `version`, in order. Configs for the
/// same path (after dropping `.` components, so `./a` and `a` are one file) work on the
/// content left by the previous one, so each path yields at most one [`FileChange`],
/// which carries the normalized path. A locator that matches nothing is skipped when
/// the config has `required = false`. Files whose content does not change are omitted.
pub fn plan_file_updates(
    files: &[FileConfig],
    version: &ReleaseVersion,
    read: impl Fn(&Path) -> io::Result<String>,
) -> Result<Vec<FileChange>, FileUpdateError> {
    let mut changes: Vec<FileChange> = Vec::new();
    for file in files.iter().filter(|file| applies(file, version)) {
        let path: PathBuf = file
            .path
            .components()
            .filter(|component| *component != Component::CurDir)
            .collect();
        let index = match changes.iter().position(|change| change.path == path) {
            Some(index) => index,
            None => {
                let content = read(&path).map_err(|source| FileUpdateError::Read {
                    path: file.path.clone(),
                    source,
                })?;
                changes.push(FileChange {
                    path,
                    before: content.clone(),
                    after: content,
                });
                changes.len() - 1
            }
        };
        let change = &mut changes[index];
        let replacement = render_format(&file.format, version);
        match updater_for(&file.locator).update(&change.after, &replacement) {
            Ok(updated) => change.after = updated,
            Err(UpdateError::NotFound { .. }) if !file.required => {}
            Err(source) => {
                return Err(FileUpdateError::Update {
                    path: file.path.clone(),
                    source,
                });
            }
        }
    }
    changes.retain(|change| change.before != change.after);
    Ok(changes)
}

/// `content` with `span` replaced by `replacement`.
fn splice(content: &str, span: Range<usize>, replacement: &str) -> String {
    let mut out = String::with_capacity(content.len() - span.len() + replacement.len());
    out.push_str(&content[..span.start]);
    out.push_str(replacement);
    out.push_str(&content[span.end..]);
    out
}

/// Escapes `value` for the inside of a double-quoted JSON or TOML basic string.
fn escape_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use pretty_assertions::assert_eq;

    use super::*;

    fn semver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    fn file(path: &str, locator: Locator) -> FileConfig {
        FileConfig {
            path: path.into(),
            locator,
            channels: None,
            format: "{version}".into(),
            required: true,
        }
    }

    fn read_from(files: &[(&str, &str)]) -> impl Fn(&Path) -> io::Result<String> {
        let files: HashMap<PathBuf, String> = files
            .iter()
            .map(|(path, content)| (PathBuf::from(path), (*content).to_owned()))
            .collect();
        move |path| {
            files
                .get(path)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
        }
    }

    #[test]
    fn renders_every_placeholder() {
        let rc = ReleaseVersion::pre(&semver("1.2.3"), "rc", 4);
        let stable = ReleaseVersion::stable(&semver("1.2.3"));
        let all = "{version}|{major}|{minor}|{patch}|{pre}|{channel}";
        let cases = [
            (all, &rc, "1.2.3-rc.4|1|2|3|rc.4|rc"),
            (all, &stable, "1.2.3|1|2|3||stable"),
            ("v{major}.{minor}", &stable, "v1.2"),
        ];
        let results = cases.map(|(format, version, _)| render_format(format, version));
        assert_eq!(results, cases.map(|(_, _, expected)| expected.to_owned()));
    }

    #[test]
    fn applies_to_configured_channels_only() {
        let all = file("a", Locator::Markers);
        let stable_only = FileConfig {
            channels: Some(vec!["stable".into()]),
            ..file("a", Locator::Markers)
        };
        let rc = ReleaseVersion::pre(&semver("1.0.0"), "rc", 1);
        let stable = ReleaseVersion::stable(&semver("1.0.0"));
        let cases = [
            (&all, &rc, true),
            (&all, &stable, true),
            (&stable_only, &rc, false),
            (&stable_only, &stable, true),
        ];
        let results = cases.map(|(file, version, _)| applies(file, version));
        assert_eq!(results, cases.map(|(_, _, expected)| expected));
    }

    #[test]
    fn plans_one_change_per_updated_file() {
        let files = [
            file(
                "gradle.properties",
                Locator::Properties {
                    key: "version".into(),
                },
            ),
            file(
                "package.json",
                Locator::Json {
                    pointer: "/version".into(),
                },
            ),
        ];
        let read = read_from(&[
            ("gradle.properties", "# demo\nversion=1.0.0\n"),
            ("package.json", "{\n  \"version\": \"1.0.0\"\n}\n"),
        ]);
        assert_eq!(
            plan_file_updates(
                &files,
                &ReleaseVersion::pre(&semver("1.1.0"), "rc", 1),
                read
            )
            .unwrap(),
            vec![
                FileChange {
                    path: "gradle.properties".into(),
                    before: "# demo\nversion=1.0.0\n".into(),
                    after: "# demo\nversion=1.1.0-rc.1\n".into(),
                },
                FileChange {
                    path: "package.json".into(),
                    before: "{\n  \"version\": \"1.0.0\"\n}\n".into(),
                    after: "{\n  \"version\": \"1.1.0-rc.1\"\n}\n".into(),
                },
            ]
        );
    }

    #[test]
    fn skips_files_restricted_to_other_channels() {
        let files = [FileConfig {
            channels: Some(vec!["stable".into()]),
            ..file("README.md", Locator::Markers)
        }];
        // Reading README.md would fail: a skipped file is not even read.
        assert_eq!(
            plan_file_updates(
                &files,
                &ReleaseVersion::pre(&semver("1.1.0"), "rc", 1),
                read_from(&[])
            )
            .unwrap(),
            vec![]
        );
    }

    #[test]
    fn skips_optional_files_whose_locator_matches_nothing() {
        let files = [FileConfig {
            required: false,
            ..file(
                "Cargo.toml",
                Locator::Toml {
                    key: "package.version".into(),
                },
            )
        }];
        assert_eq!(
            plan_file_updates(
                &files,
                &ReleaseVersion::stable(&semver("1.1.0")),
                read_from(&[("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n")])
            )
            .unwrap(),
            vec![]
        );
    }

    #[test]
    fn omits_files_that_already_have_the_version() {
        let files = [file(
            "gradle.properties",
            Locator::Properties {
                key: "version".into(),
            },
        )];
        assert_eq!(
            plan_file_updates(
                &files,
                &ReleaseVersion::stable(&semver("1.1.0")),
                read_from(&[("gradle.properties", "version=1.1.0\n")])
            )
            .unwrap(),
            vec![]
        );
    }

    #[test]
    fn applies_several_configs_for_one_path_in_order() {
        let pom = "<project>\n  <version>1.0.0</version>\n  <properties><app.version>1.0.0</app.version></properties>\n</project>\n";
        let files = [
            file(
                "pom.xml",
                Locator::Xml {
                    path: "/project/version".into(),
                },
            ),
            FileConfig {
                format: "{major}.{minor}".into(),
                ..file(
                    "pom.xml",
                    Locator::Regex {
                        pattern: r"<app\.version>(?<version>[^<]+)</app\.version>".into(),
                    },
                )
            },
        ];
        assert_eq!(
            plan_file_updates(
                &files,
                &ReleaseVersion::stable(&semver("2.1.0")),
                read_from(&[("pom.xml", pom)])
            )
            .unwrap(),
            vec![FileChange {
                path: "pom.xml".into(),
                before: pom.into(),
                after: "<project>\n  <version>2.1.0</version>\n  <properties><app.version>2.1</app.version></properties>\n</project>\n".into(),
            }]
        );
    }

    #[test]
    fn treats_dot_prefixed_paths_as_the_same_file() {
        let files = [
            file(
                "gradle.properties",
                Locator::Properties {
                    key: "version".into(),
                },
            ),
            file(
                "./gradle.properties",
                Locator::Properties {
                    key: "appVersion".into(),
                },
            ),
        ];
        assert_eq!(
            plan_file_updates(
                &files,
                &ReleaseVersion::stable(&semver("2.0.0")),
                read_from(&[("gradle.properties", "version=1.0.0\nappVersion=1.0.0\n")])
            )
            .unwrap(),
            vec![FileChange {
                path: "gradle.properties".into(),
                before: "version=1.0.0\nappVersion=1.0.0\n".into(),
                after: "version=2.0.0\nappVersion=2.0.0\n".into(),
            }]
        );
    }

    #[test]
    fn fails_when_a_required_locator_matches_nothing() {
        let result = plan_file_updates(
            &[file("README.md", Locator::Markers)],
            &ReleaseVersion::stable(&semver("2.0.0")),
            read_from(&[("README.md", "no markers\n")]),
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "cannot update README.md: `gregor:version` or `gregor:start` marker not found"
        );
    }

    #[test]
    fn fails_on_parse_errors_even_for_optional_files() {
        let files = [FileConfig {
            required: false,
            ..file(
                "gradle.properties",
                Locator::Properties {
                    key: "version".into(),
                },
            )
        }];
        let result = plan_file_updates(
            &files,
            &ReleaseVersion::stable(&semver("2.0.0")),
            read_from(&[("gradle.properties", "version=1.0.0\nversion=1.0.0\n")]),
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "cannot update gradle.properties: cannot parse file: property `version` is assigned more than once (lines 1 and 2)"
        );
    }

    #[test]
    fn fails_when_a_file_cannot_be_read() {
        let result = plan_file_updates(
            &[file("missing.md", Locator::Markers)],
            &ReleaseVersion::stable(&semver("2.0.0")),
            read_from(&[]),
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "cannot read missing.md: no such file"
        );
    }
}
