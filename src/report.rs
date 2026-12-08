//! What `gregor plan` and `gregor bump` report: plain text for terminals, Markdown for
//! the GitHub Actions job summary, and JSON (via `serde`) for any other CI.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::changelog::{self, Entry};
use crate::planner::ReleasePlan;
use crate::release::Release;
use crate::updaters::FileChange;
use crate::version::Bump;

/// Result of `gregor plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanReport {
    pub release_planned: bool,
    /// The requested channel.
    pub channel: String,
    /// `HEAD`, the commit the release would be made from.
    pub sha: String,
    /// `None` when there is nothing to release.
    pub release: Option<PlannedRelease>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedRelease {
    pub version: String,
    pub tag: String,
    pub bump: Bump,
    pub previous_stable: Option<ReleaseRef>,
    pub baseline: Option<ReleaseRef>,
    pub file_changes: Vec<FileDiff>,
    pub entry: Entry,
}

impl PlannedRelease {
    pub fn new(plan: &ReleasePlan, entry: Entry, file_changes: &[FileChange]) -> Self {
        Self {
            version: plan.version.to_string(),
            tag: plan.tag.clone(),
            bump: plan.bump,
            previous_stable: plan.previous_stable.as_ref().map(ReleaseRef::from),
            baseline: plan.baseline.as_ref().map(ReleaseRef::from),
            file_changes: file_changes.iter().map(FileDiff::from).collect(),
            entry,
        }
    }
}

/// An existing release, as referenced by a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseRef {
    pub version: String,
    pub tag: String,
    pub commit: String,
}

impl From<&Release> for ReleaseRef {
    fn from(release: &Release) -> Self {
        Self {
            version: release.version.to_string(),
            tag: release.tag.clone(),
            commit: release.commit.0.clone(),
        }
    }
}

/// A planned file change as a unified diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileDiff {
    /// Relative to the repository root, `/`-separated.
    pub path: String,
    pub diff: String,
}

impl From<&FileChange> for FileDiff {
    fn from(change: &FileChange) -> Self {
        let path = display_path(&change.path);
        let diff = similar::TextDiff::from_lines(&change.before, &change.after)
            .unified_diff()
            .header(&format!("a/{path}"), &format!("b/{path}"))
            .to_string();
        Self { path, diff }
    }
}

/// `path` with `/` separators on every platform.
pub fn display_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Plan as plain text: summary lines, file diffs, then the release entry. Warnings are
/// not included; they go to stderr.
pub fn render_plan_text(report: &PlanReport) -> String {
    let Some(release) = &report.release else {
        return format!("Nothing to release in channel `{}`.\n", report.channel);
    };
    let mut out = String::new();
    let field = |out: &mut String, label: &str, value: &str| {
        let _ = writeln!(out, "{:<17}{value}", format!("{label}:"));
    };
    field(&mut out, "Version", &release.version);
    field(&mut out, "Tag", &release.tag);
    field(&mut out, "Channel", &report.channel);
    field(&mut out, "Bump", &release.bump.to_string());
    field(
        &mut out,
        "Previous stable",
        &text_ref(release.previous_stable.as_ref()),
    );
    field(&mut out, "Baseline", &text_ref(release.baseline.as_ref()));
    field(&mut out, "Commit", &report.sha);

    out.push_str("\nFile changes:\n");
    if release.file_changes.is_empty() {
        out.push_str("  none\n");
    }
    for change in &release.file_changes {
        out.push('\n');
        out.push_str(&change.diff);
    }

    out.push_str("\nRelease entry:\n\n");
    out.push_str(&changelog::render_markdown(std::slice::from_ref(
        &release.entry,
    )));
    out
}

fn text_ref(release: Option<&ReleaseRef>) -> String {
    match release {
        Some(release) => format!("{} ({})", release.version, release.tag),
        None => "none".into(),
    }
}

/// Plan as Markdown, used for the GitHub Actions job summary.
pub fn render_plan_markdown(report: &PlanReport) -> String {
    let mut out = String::new();
    match &report.release {
        None => {
            let _ = writeln!(
                out,
                "# Release plan\n\nNothing to release in channel `{}`.",
                report.channel
            );
        }
        Some(release) => {
            let _ = writeln!(out, "# Release plan: {}\n", release.tag);
            out.push_str("| | |\n|---|---|\n");
            let row = |out: &mut String, label: &str, value: &str| {
                let _ = writeln!(out, "| {label} | {value} |");
            };
            row(&mut out, "Version", &format!("`{}`", release.version));
            row(&mut out, "Tag", &format!("`{}`", release.tag));
            row(&mut out, "Channel", &report.channel);
            row(&mut out, "Bump", &release.bump.to_string());
            row(
                &mut out,
                "Previous stable",
                &markdown_ref(release.previous_stable.as_ref()),
            );
            row(
                &mut out,
                "Baseline",
                &markdown_ref(release.baseline.as_ref()),
            );
            row(&mut out, "Commit", &format!("`{}`", report.sha));
        }
    }

    if !report.warnings.is_empty() {
        out.push_str("\n## Warnings\n\n");
        for warning in &report.warnings {
            let _ = writeln!(out, "* {}", changelog::escape_markdown(warning, &[]));
        }
    }

    let Some(release) = &report.release else {
        return out;
    };
    out.push_str("\n## File changes\n\n");
    if release.file_changes.is_empty() {
        out.push_str("None.\n");
    }
    for change in &release.file_changes {
        // A fence longer than any backtick run in the diff cannot be closed by it.
        let fence = "`".repeat(changelog::longest_backtick_run(&change.diff).max(2) + 1);
        let newline = if change.diff.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let _ = write!(out, "{fence}diff\n{}{newline}{fence}\n", change.diff);
    }

    out.push('\n');
    out.push_str(&changelog::render_markdown(std::slice::from_ref(
        &release.entry,
    )));
    out
}

fn markdown_ref(release: Option<&ReleaseRef>) -> String {
    match release {
        Some(release) => format!("`{}`", release.tag),
        None => "none".into(),
    }
}

/// Result of `gregor bump`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BumpReport {
    pub release_planned: bool,
    pub channel: String,
    pub version: Option<String>,
    pub tag: Option<String>,
    /// Files written, relative to the repository root, `/`-separated.
    pub files: Vec<String>,
}

pub fn render_bump_text(report: &BumpReport) -> String {
    let Some(version) = &report.version else {
        return format!("Nothing to release in channel `{}`.\n", report.channel);
    };
    if report.files.is_empty() {
        return format!("No files to update for {version}.\n");
    }
    let mut out = format!("Updated files to {version}:\n");
    for file in &report.files {
        let _ = writeln!(out, "  {file}");
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;

    use super::*;

    fn entry() -> Entry {
        Entry {
            version: "1.1.0-rc.1".into(),
            tag: "v1.1.0-rc.1".into(),
            date: jiff::civil::date(2024, 5, 1),
            prerelease: true,
            compare_url: None,
            release_notes: vec![],
            sections: vec![],
        }
    }

    fn planned() -> PlanReport {
        PlanReport {
            release_planned: true,
            channel: "rc".into(),
            sha: "0123456789abcdef".into(),
            release: Some(PlannedRelease {
                version: "1.1.0-rc.1".into(),
                tag: "v1.1.0-rc.1".into(),
                bump: Bump::Minor,
                previous_stable: Some(ReleaseRef {
                    version: "1.0.0".into(),
                    tag: "v1.0.0".into(),
                    commit: "abc".into(),
                }),
                baseline: None,
                file_changes: vec![FileDiff::from(&FileChange {
                    path: PathBuf::from("gradle.properties"),
                    before: "group=x\nversion=1.0.0\n".into(),
                    after: "group=x\nversion=1.1.0-rc.1\n".into(),
                })],
                entry: entry(),
            }),
            warnings: vec!["commit 1234567 is not a Conventional Commit".into()],
        }
    }

    #[test]
    fn file_diff_is_a_unified_diff_with_git_style_paths() {
        let diff = FileDiff::from(&FileChange {
            path: PathBuf::from("app").join("gradle.properties"),
            before: "group=x\nversion=1.0.0\n".into(),
            after: "group=x\nversion=1.1.0\n".into(),
        });

        assert_eq!(
            diff,
            FileDiff {
                path: "app/gradle.properties".into(),
                diff: "--- a/app/gradle.properties\n+++ b/app/gradle.properties\n\
                       @@ -1,2 +1,2 @@\n group=x\n-version=1.0.0\n+version=1.1.0\n"
                    .into(),
            }
        );
    }

    #[test]
    fn plan_text() {
        insta::assert_snapshot!(render_plan_text(&planned()), @r"
        Version:         1.1.0-rc.1
        Tag:             v1.1.0-rc.1
        Channel:         rc
        Bump:            minor
        Previous stable: 1.0.0 (v1.0.0)
        Baseline:        none
        Commit:          0123456789abcdef

        File changes:

        --- a/gradle.properties
        +++ b/gradle.properties
        @@ -1,2 +1,2 @@
         group=x
        -version=1.0.0
        +version=1.1.0-rc.1

        Release entry:

        ## 1.1.0-rc.1 (2024-05-01)

        No notable changes.
        ");
    }

    #[test]
    fn plan_markdown() {
        insta::assert_snapshot!(render_plan_markdown(&planned()), @r"
        # Release plan: v1.1.0-rc.1

        | | |
        |---|---|
        | Version | `1.1.0-rc.1` |
        | Tag | `v1.1.0-rc.1` |
        | Channel | rc |
        | Bump | minor |
        | Previous stable | `v1.0.0` |
        | Baseline | none |
        | Commit | `0123456789abcdef` |

        ## Warnings

        * commit 1234567 is not a Conventional Commit

        ## File changes

        ```diff
        --- a/gradle.properties
        +++ b/gradle.properties
        @@ -1,2 +1,2 @@
         group=x
        -version=1.0.0
        +version=1.1.0-rc.1
        ```

        ## 1.1.0-rc.1 (2024-05-01)

        No notable changes.
        ");
    }

    #[test]
    fn nothing_to_release() {
        let report = PlanReport {
            release_planned: false,
            channel: "stable".into(),
            sha: "0123456789abcdef".into(),
            release: None,
            warnings: vec![],
        };

        assert_eq!(
            (render_plan_text(&report), render_plan_markdown(&report)),
            (
                "Nothing to release in channel `stable`.\n".to_owned(),
                "# Release plan\n\nNothing to release in channel `stable`.\n".to_owned()
            )
        );
    }

    #[test]
    fn summary_shows_escaped_warnings_also_when_nothing_is_planned() {
        let report = PlanReport {
            release_planned: false,
            channel: "stable".into(),
            sha: "0123456789abcdef".into(),
            release: None,
            warnings: vec![
                "commit 1234567 is not a Conventional Commit and is left out of version and \
                 changelog: <b>WIP</b>"
                    .into(),
            ],
        };

        insta::assert_snapshot!(render_plan_markdown(&report), @r"
        # Release plan

        Nothing to release in channel `stable`.

        ## Warnings

        * commit 1234567 is not a Conventional Commit and is left out of version and changelog: \<b\>WIP\</b\>
        ");
    }

    #[test]
    fn summary_diff_fence_is_longer_than_backtick_runs_in_the_diff() {
        let mut report = planned();
        if let Some(release) = &mut report.release {
            release.file_changes = vec![FileDiff::from(&FileChange {
                path: PathBuf::from("README.md"),
                before: "````kotlin\nwidget:1.0.0\n````\n".into(),
                after: "````kotlin\nwidget:1.1.0\n````\n".into(),
            })];
        }

        let summary = render_plan_markdown(&report);

        let start = summary.find("## File changes").unwrap();
        let end = summary.find("## 1.1.0-rc.1").unwrap();
        assert_eq!(
            &summary[start..end],
            "## File changes\n\n\
             `````diff\n\
             --- a/README.md\n\
             +++ b/README.md\n\
             @@ -1,3 +1,3 @@\n \
             ````kotlin\n\
             -widget:1.0.0\n\
             +widget:1.1.0\n \
             ````\n\
             `````\n\n"
        );
    }

    #[test]
    fn bump_text() {
        let report = |version: Option<&str>, files: &[&str]| BumpReport {
            release_planned: version.is_some(),
            channel: "stable".into(),
            version: version.map(Into::into),
            tag: version.map(|v| format!("v{v}")),
            files: files.iter().map(|f| (*f).to_owned()).collect(),
        };

        assert_eq!(
            [
                render_bump_text(&report(Some("1.1.0"), &["gradle.properties", "README.md"])),
                render_bump_text(&report(Some("1.1.0"), &[])),
                render_bump_text(&report(None, &[])),
            ],
            [
                "Updated files to 1.1.0:\n  gradle.properties\n  README.md\n".to_owned(),
                "No files to update for 1.1.0.\n".to_owned(),
                "Nothing to release in channel `stable`.\n".to_owned(),
            ]
        );
    }
}
