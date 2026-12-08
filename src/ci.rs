//! CI integration: GitHub Actions step outputs (`$GITHUB_OUTPUT`) and the job summary
//! (`$GITHUB_STEP_SUMMARY`).

use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::report::{PlanReport, ReleaseReport};

#[derive(Debug, thiserror::Error)]
pub enum CiError {
    #[error("cannot write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("step output `{key}` must be a single line")]
    MultilineOutput { key: String },
}

/// The files GitHub Actions provides to a step. Both are absent outside GitHub Actions,
/// and then nothing is written.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitHubActions {
    output: Option<PathBuf>,
    step_summary: Option<PathBuf>,
}

impl GitHubActions {
    pub fn new(output: Option<PathBuf>, step_summary: Option<PathBuf>) -> Self {
        Self {
            output,
            step_summary,
        }
    }

    /// From `GITHUB_OUTPUT` and `GITHUB_STEP_SUMMARY`; empty values count as absent.
    pub fn from_env() -> Self {
        let path = |key: &str| {
            std::env::var_os(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Self::new(path("GITHUB_OUTPUT"), path("GITHUB_STEP_SUMMARY"))
    }

    /// Appends `key=value` lines to `$GITHUB_OUTPUT`.
    pub fn write_outputs(&self, outputs: &[(&str, String)]) -> Result<(), CiError> {
        let Some(path) = &self.output else {
            return Ok(());
        };
        let mut lines = String::new();
        for (key, value) in outputs {
            if value.contains(['\n', '\r']) {
                return Err(CiError::MultilineOutput {
                    key: (*key).to_owned(),
                });
            }
            lines.push_str(&format!("{key}={value}\n"));
        }
        append(path, &lines)
    }

    /// Appends Markdown to `$GITHUB_STEP_SUMMARY`.
    pub fn write_summary(&self, markdown: &str) -> Result<(), CiError> {
        match &self.step_summary {
            Some(path) => append(path, markdown),
            None => Ok(()),
        }
    }
}

/// Step outputs of `gregor plan`: `release_planned`, and for a planned release also
/// `version`, `tag`, and `sha` (the commit the release job must find at `HEAD`).
pub fn plan_outputs(report: &PlanReport) -> Vec<(&'static str, String)> {
    let mut outputs = vec![("release_planned", report.release_planned.to_string())];
    if let Some(release) = &report.release {
        outputs.push(("version", release.version.clone()));
        outputs.push(("tag", release.tag.clone()));
        outputs.push(("sha", report.sha.clone()));
    }
    outputs
}

/// Step outputs of `gregor release` (§8.4): `release_created` and `channel`, and when
/// there is a release also `version`, `tag`, `prerelease`, and `sha` (the tagged
/// commit).
pub fn release_outputs(report: &ReleaseReport) -> Vec<(&'static str, String)> {
    let mut outputs = vec![("release_created", report.release_created.to_string())];
    if let Some(version) = &report.version {
        outputs.push(("version", version.clone()));
    }
    if let Some(tag) = &report.tag {
        outputs.push(("tag", tag.clone()));
    }
    outputs.push(("channel", report.channel.clone()));
    if let Some(prerelease) = report.prerelease {
        outputs.push(("prerelease", prerelease.to_string()));
    }
    if let Some(sha) = &report.sha {
        outputs.push(("sha", sha.clone()));
    }
    outputs
}

fn append(path: &Path, content: &str) -> Result<(), CiError> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .and_then(|mut file| file.write_all(content.as_bytes()))
        .map_err(|source| CiError::Write {
            path: path.to_owned(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn appends_outputs_and_summary_to_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("output");
        let summary = dir.path().join("summary");
        std::fs::write(&output, "earlier=1\n").unwrap();
        std::fs::write(&summary, "# Earlier step\n").unwrap();
        let actions = GitHubActions::new(Some(output.clone()), Some(summary.clone()));

        actions
            .write_outputs(&[("version", "1.1.0".into()), ("tag", "v1.1.0".into())])
            .unwrap();
        actions.write_summary("# Release plan\n").unwrap();

        assert_eq!(
            (
                std::fs::read_to_string(&output).unwrap(),
                std::fs::read_to_string(&summary).unwrap()
            ),
            (
                "earlier=1\nversion=1.1.0\ntag=v1.1.0\n".to_owned(),
                "# Earlier step\n# Release plan\n".to_owned()
            )
        );
    }

    #[test]
    fn rejects_multiline_values_without_writing_anything() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("output");
        let actions = GitHubActions::new(Some(output.clone()), None);

        let result = actions.write_outputs(&[
            ("version", "1.1.0".into()),
            ("notes", "line 1\nline 2".into()),
        ]);

        assert_eq!(
            (result.map_err(|e| e.to_string()), output.exists()),
            (
                Err("step output `notes` must be a single line".to_owned()),
                false
            )
        );
    }

    #[test]
    fn without_github_actions_nothing_is_written() {
        let actions = GitHubActions::default();

        let result = (
            actions.write_outputs(&[("version", "1.1.0".into())]).ok(),
            actions.write_summary("# Release plan\n").ok(),
        );

        assert_eq!(result, (Some(()), Some(())));
    }
}
