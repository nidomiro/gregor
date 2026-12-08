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
use std::path::{Path, PathBuf};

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
/// same path work on the content left by the previous one, so each path yields at most
/// one [`FileChange`]. A locator that matches nothing is skipped when the config has
/// `required = false`. Files whose content does not change are omitted.
pub fn plan_file_updates(
    files: &[FileConfig],
    version: &ReleaseVersion,
    read: impl Fn(&Path) -> io::Result<String>,
) -> Result<Vec<FileChange>, FileUpdateError> {
    let mut changes: Vec<FileChange> = Vec::new();
    for file in files.iter().filter(|file| applies(file, version)) {
        let index = match changes.iter().position(|change| change.path == file.path) {
            Some(index) => index,
            None => {
                let content = read(&file.path).map_err(|source| FileUpdateError::Read {
                    path: file.path.clone(),
                    source,
                })?;
                changes.push(FileChange {
                    path: file.path.clone(),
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
        let format = "{version}|{major}|{minor}|{patch}|{pre}|{channel}";
        assert_eq!(
            [
                render_format(format, &ReleaseVersion::pre(&semver("1.2.3"), "rc", 4)),
                render_format(format, &ReleaseVersion::stable(&semver("1.2.3"))),
                render_format(
                    "v{major}.{minor}",
                    &ReleaseVersion::stable(&semver("1.2.3"))
                ),
            ],
            [
                "1.2.3-rc.4|1|2|3|rc.4|rc".to_owned(),
                "1.2.3|1|2|3||stable".to_owned(),
                "v1.2".to_owned(),
            ]
        );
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
        assert_eq!(
            [
                applies(&all, &rc),
                applies(&all, &stable),
                applies(&stable_only, &rc),
                applies(&stable_only, &stable),
            ],
            [true, true, false, true]
        );
    }

    #[test]
    fn plans_changes_for_all_applicable_files() {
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
            FileConfig {
                channels: Some(vec!["stable".into()]),
                ..file("README.md", Locator::Markers)
            },
            FileConfig {
                required: false,
                ..file(
                    "Cargo.toml",
                    Locator::Toml {
                        key: "package.version".into(),
                    },
                )
            },
            file(
                "unchanged.properties",
                Locator::Properties {
                    key: "version".into(),
                },
            ),
        ];
        let read = read_from(&[
            ("gradle.properties", "# demo\nversion=1.0.0\n"),
            ("package.json", "{\n  \"version\": \"1.0.0\"\n}\n"),
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("unchanged.properties", "version=1.1.0-rc.1\n"),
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
    fn fails_on_required_locators_and_unreadable_files() {
        let stable = ReleaseVersion::stable(&semver("2.0.0"));
        let not_found = plan_file_updates(
            &[file("README.md", Locator::Markers)],
            &stable,
            read_from(&[("README.md", "no markers\n")]),
        );
        let unreadable = plan_file_updates(
            &[file("missing.md", Locator::Markers)],
            &stable,
            read_from(&[]),
        );
        assert_eq!(
            [
                not_found.unwrap_err().to_string(),
                unreadable.unwrap_err().to_string(),
            ],
            [
                "cannot update README.md: `gregor:version` or `gregor:start` marker not found",
                "cannot read missing.md: no such file",
            ]
        );
    }
}
