//! What `gregor plan`, `gregor bump`, and `gregor release` report: plain text for
//! terminals, Markdown for the GitHub Actions job summary, and JSON (via `serde`) for
//! any other CI.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::changelog::{self, Entry};
use crate::context::TaggedRelease;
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
    /// The release of the channel tagged at `HEAD`, when its GitHub Release exists.
    pub already_released: Option<PublishedRef>,
    pub warnings: Vec<String>,
}

/// A release that is published on GitHub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublishedRef {
    pub version: String,
    pub tag: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedRelease {
    pub version: String,
    pub tag: String,
    /// `None` for a release that is tagged already.
    pub bump: Option<Bump>,
    pub previous_stable: Option<ReleaseRef>,
    pub baseline: Option<ReleaseRef>,
    /// The commit the tag already points to; `gregor release` then finishes that
    /// release instead of creating another one (§8.2 resume).
    pub tagged_commit: Option<String>,
    pub file_changes: Vec<FileDiff>,
    pub entry: Entry,
}

impl PlannedRelease {
    pub fn new(plan: &ReleasePlan, entry: Entry, file_changes: &[FileChange]) -> Self {
        Self {
            version: plan.version.to_string(),
            tag: plan.tag.clone(),
            bump: Some(plan.bump),
            previous_stable: plan.previous_stable.as_ref().map(ReleaseRef::from),
            baseline: plan.baseline.as_ref().map(ReleaseRef::from),
            tagged_commit: None,
            file_changes: file_changes.iter().map(FileDiff::from).collect(),
            entry,
        }
    }

    /// A release that is tagged already; its files are released already.
    pub fn tagged(tagged: &TaggedRelease, entry: Entry) -> Self {
        Self {
            version: tagged.release.version.to_string(),
            tag: tagged.release.tag.clone(),
            bump: None,
            previous_stable: tagged.previous_stable.as_ref().map(ReleaseRef::from),
            baseline: tagged.baseline.as_ref().map(ReleaseRef::from),
            tagged_commit: Some(tagged.release.commit.0.clone()),
            file_changes: Vec::new(),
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
        return format!("{}\n", nothing_planned(report, false));
    };
    let mut out = String::new();
    let field = |out: &mut String, label: &str, value: &str| {
        let _ = writeln!(out, "{:<17}{value}", format!("{label}:"));
    };
    field(&mut out, "Version", &release.version);
    field(&mut out, "Tag", &release.tag);
    field(&mut out, "Channel", &report.channel);
    if let Some(bump) = release.bump {
        field(&mut out, "Bump", &bump.to_string());
    }
    field(
        &mut out,
        "Previous stable",
        &text_ref(release.previous_stable.as_ref()),
    );
    field(&mut out, "Baseline", &text_ref(release.baseline.as_ref()));
    field(&mut out, "Commit", &report.sha);
    if let Some(commit) = &release.tagged_commit {
        field(&mut out, "Tagged", &format!("{commit} ({TAGGED_NOTE})"));
    }

    out.push_str("\nFile changes:\n");
    text_file_changes(&mut out, &release.file_changes);

    out.push_str("\nRelease entry:\n\n");
    out.push_str(&changelog::render_markdown(std::slice::from_ref(
        &release.entry,
    )));
    out
}

/// Note for a planned release whose tag exists already.
const TAGGED_NOTE: &str =
    "the tag exists already; `gregor release` publishes its GitHub Release if missing";

fn text_file_changes(out: &mut String, changes: &[FileDiff]) {
    if changes.is_empty() {
        out.push_str("  none\n");
    }
    for change in changes {
        out.push('\n');
        out.push_str(&change.diff);
    }
}

/// Why a plan has no release: nothing to release, or already released (with `markdown`
/// the release is linked).
fn nothing_planned(report: &PlanReport, markdown: bool) -> String {
    match &report.already_released {
        Some(released) if markdown => format!(
            "Already released in channel `{}`: [{}]({}).",
            report.channel, released.tag, released.url
        ),
        Some(released) => format!(
            "Already released in channel `{}`: {} ({}).",
            report.channel, released.tag, released.url
        ),
        None => format!("Nothing to release in channel `{}`.", report.channel),
    }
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
            let _ = writeln!(out, "# Release plan\n\n{}", nothing_planned(report, true));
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
            if let Some(bump) = release.bump {
                row(&mut out, "Bump", &bump.to_string());
            }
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
            if let Some(commit) = &release.tagged_commit {
                row(&mut out, "Tagged", &format!("`{commit}` ({TAGGED_NOTE})"));
            }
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
    markdown_file_changes(&mut out, &release.file_changes);

    out.push('\n');
    out.push_str(&changelog::render_markdown(std::slice::from_ref(
        &release.entry,
    )));
    out
}

fn markdown_file_changes(out: &mut String, changes: &[FileDiff]) {
    if changes.is_empty() {
        out.push_str("None.\n");
    }
    for change in changes {
        // A fence longer than any backtick run in the diff cannot be closed by it.
        let fence = "`".repeat(changelog::longest_backtick_run(&change.diff).max(2) + 1);
        let newline = if change.diff.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let _ = write!(out, "{fence}diff\n{}{newline}{fence}\n", change.diff);
    }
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

/// What `gregor release` did, or in a dry run would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseStatus {
    /// A new release: file updates and commit (if any), tag, push, GitHub Release.
    Released,
    /// A release that was tagged before: pushed if it was not, and its missing GitHub
    /// Release created.
    Resumed,
    /// Tag and GitHub Release exist already; nothing was done.
    AlreadyReleased,
    /// Pushed, but creating the GitHub Release failed.
    PublishFailed,
    NothingToRelease,
}

impl ReleaseStatus {
    fn describe(self, dry_run: bool) -> &'static str {
        match (self, dry_run) {
            (ReleaseStatus::Released, false) => "released",
            (ReleaseStatus::Released, true) => "would release",
            (ReleaseStatus::Resumed, false) => "finished the interrupted release",
            (ReleaseStatus::Resumed, true) => "would finish the interrupted release",
            (ReleaseStatus::AlreadyReleased, _) => "already released",
            (ReleaseStatus::PublishFailed, _) => "pushed, but creating the GitHub Release failed",
            (ReleaseStatus::NothingToRelease, _) => "nothing to release",
        }
    }

    /// Whether this run changed the version files.
    fn changed_files(self) -> bool {
        matches!(self, ReleaseStatus::Released | ReleaseStatus::PublishFailed)
    }
}

/// Result of `gregor release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseReport {
    /// Whether this run created a GitHub Release; never in a dry run.
    pub release_created: bool,
    pub dry_run: bool,
    pub status: ReleaseStatus,
    /// The requested channel.
    pub channel: String,
    pub version: Option<String>,
    pub tag: Option<String>,
    pub prerelease: Option<bool>,
    /// Whether the GitHub Release is (or would be) marked as the latest release.
    pub make_latest: Option<bool>,
    /// The tagged commit; `None` in a dry run that would create a release commit.
    pub sha: Option<String>,
    pub release_url: Option<String>,
    /// What was done, or in a dry run what would be done, in order.
    pub steps: Vec<String>,
    pub file_changes: Vec<FileDiff>,
    /// The release entry, also the GitHub Release body.
    pub entry: Option<Entry>,
    pub warnings: Vec<String>,
}

const DRY_RUN_NOTE: &str = "Dry run: nothing was written.";

/// Release result as plain text: summary lines, steps, file diffs, and the release
/// entry. Warnings are not included; they go to stderr.
pub fn render_release_text(report: &ReleaseReport) -> String {
    let mut out = String::new();
    if report.dry_run {
        let _ = writeln!(out, "{DRY_RUN_NOTE}\n");
    }
    let Some(version) = &report.version else {
        let _ = writeln!(out, "Nothing to release in channel `{}`.", report.channel);
        return out;
    };
    let field = |out: &mut String, label: &str, value: &str| {
        let _ = writeln!(out, "{:<17}{value}", format!("{label}:"));
    };
    field(&mut out, "Status", report.status.describe(report.dry_run));
    field(&mut out, "Version", version);
    field(&mut out, "Tag", report.tag.as_deref().unwrap_or_default());
    field(&mut out, "Channel", &report.channel);
    field(&mut out, "Prerelease", yes_no(report.prerelease));
    field(&mut out, "Latest", yes_no(report.make_latest));
    if let Some(sha) = &report.sha {
        field(&mut out, "Commit", sha);
    }
    if let Some(url) = &report.release_url {
        field(&mut out, "GitHub Release", url);
    }

    if !report.steps.is_empty() {
        out.push_str("\nSteps:\n");
    }
    for (index, step) in report.steps.iter().enumerate() {
        let _ = writeln!(out, "  {}. {step}", index + 1);
    }
    if let Some(entry) = &report.entry {
        if report.status.changed_files() {
            out.push_str("\nFile changes:\n");
            text_file_changes(&mut out, &report.file_changes);
        }
        out.push_str("\nRelease entry:\n\n");
        out.push_str(&changelog::render_markdown(std::slice::from_ref(entry)));
    }
    out
}

fn yes_no(value: Option<bool>) -> &'static str {
    if value == Some(true) { "yes" } else { "no" }
}

/// Release result as Markdown, used for the GitHub Actions job summary.
pub fn render_release_markdown(report: &ReleaseReport) -> String {
    let mut out = String::new();
    let dry_run = if report.dry_run { " (dry run)" } else { "" };
    match (&report.version, &report.tag) {
        (Some(version), Some(tag)) => {
            let _ = writeln!(out, "# Release{dry_run}: {tag}\n");
            if report.dry_run {
                let _ = writeln!(out, "{DRY_RUN_NOTE}\n");
            }
            out.push_str("| | |\n|---|---|\n");
            let row = |out: &mut String, label: &str, value: &str| {
                let _ = writeln!(out, "| {label} | {value} |");
            };
            row(&mut out, "Status", report.status.describe(report.dry_run));
            row(&mut out, "Version", &format!("`{version}`"));
            row(&mut out, "Tag", &format!("`{tag}`"));
            row(&mut out, "Channel", &report.channel);
            row(&mut out, "Prerelease", yes_no(report.prerelease));
            row(&mut out, "Latest", yes_no(report.make_latest));
            if let Some(sha) = &report.sha {
                row(&mut out, "Commit", &format!("`{sha}`"));
            }
            if let Some(url) = &report.release_url {
                row(&mut out, "GitHub Release", url);
            }
            if !report.steps.is_empty() {
                out.push_str("\n## Steps\n\n");
            }
            for (index, step) in report.steps.iter().enumerate() {
                let _ = writeln!(out, "{}. {step}", index + 1);
            }
        }
        _ => {
            let _ = writeln!(
                out,
                "# Release{dry_run}\n\nNothing to release in channel `{}`.",
                report.channel
            );
        }
    }

    if !report.warnings.is_empty() {
        out.push_str("\n## Warnings\n\n");
        for warning in &report.warnings {
            let _ = writeln!(out, "* {}", changelog::escape_markdown(warning, &[]));
        }
    }

    if let Some(entry) = &report.entry {
        if report.status.changed_files() {
            out.push_str("\n## File changes\n\n");
            markdown_file_changes(&mut out, &report.file_changes);
        }
        out.push('\n');
        out.push_str(&changelog::render_markdown(std::slice::from_ref(entry)));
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
                bump: Some(Bump::Minor),
                previous_stable: Some(ReleaseRef {
                    version: "1.0.0".into(),
                    tag: "v1.0.0".into(),
                    commit: "abc".into(),
                }),
                baseline: None,
                tagged_commit: None,
                file_changes: vec![FileDiff::from(&FileChange {
                    path: PathBuf::from("gradle.properties"),
                    before: "group=x\nversion=1.0.0\n".into(),
                    after: "group=x\nversion=1.1.0-rc.1\n".into(),
                })],
                entry: entry(),
            }),
            already_released: None,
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
            already_released: None,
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
    fn already_released() {
        let report = PlanReport {
            release_planned: false,
            channel: "stable".into(),
            sha: "0123456789abcdef".into(),
            release: None,
            already_released: Some(PublishedRef {
                version: "1.1.0".into(),
                tag: "v1.1.0".into(),
                url: "https://github.com/acme/widget/releases/tag/v1.1.0".into(),
            }),
            warnings: vec![],
        };

        assert_eq!(
            (render_plan_text(&report), render_plan_markdown(&report)),
            (
                "Already released in channel `stable`: v1.1.0 \
                 (https://github.com/acme/widget/releases/tag/v1.1.0).\n"
                    .to_owned(),
                "# Release plan\n\nAlready released in channel `stable`: \
                 [v1.1.0](https://github.com/acme/widget/releases/tag/v1.1.0).\n"
                    .to_owned()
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
            already_released: None,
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

    fn released() -> ReleaseReport {
        ReleaseReport {
            release_created: true,
            dry_run: false,
            status: ReleaseStatus::Released,
            channel: "rc".into(),
            version: Some("1.1.0-rc.1".into()),
            tag: Some("v1.1.0-rc.1".into()),
            prerelease: Some(true),
            make_latest: Some(false),
            sha: Some("0123456789abcdef".into()),
            release_url: Some("https://github.com/acme/widget/releases/tag/v1.1.0-rc.1".into()),
            steps: vec![
                "tag 0123456 as `v1.1.0-rc.1`".into(),
                "push `v1.1.0-rc.1` to `origin`".into(),
            ],
            file_changes: vec![],
            entry: Some(entry()),
            warnings: vec!["commit 1234567 is not a Conventional Commit".into()],
        }
    }

    #[test]
    fn release_markdown() {
        insta::assert_snapshot!(render_release_markdown(&released()), @r"
        # Release: v1.1.0-rc.1

        | | |
        |---|---|
        | Status | released |
        | Version | `1.1.0-rc.1` |
        | Tag | `v1.1.0-rc.1` |
        | Channel | rc |
        | Prerelease | yes |
        | Latest | no |
        | Commit | `0123456789abcdef` |
        | GitHub Release | https://github.com/acme/widget/releases/tag/v1.1.0-rc.1 |

        ## Steps

        1. tag 0123456 as `v1.1.0-rc.1`
        2. push `v1.1.0-rc.1` to `origin`

        ## Warnings

        * commit 1234567 is not a Conventional Commit

        ## File changes

        None.

        ## 1.1.0-rc.1 (2024-05-01)

        No notable changes.
        ");
    }

    #[test]
    fn release_markdown_and_text_without_a_release() {
        let report = ReleaseReport {
            release_created: false,
            dry_run: true,
            status: ReleaseStatus::NothingToRelease,
            channel: "stable".into(),
            version: None,
            tag: None,
            prerelease: None,
            make_latest: None,
            sha: None,
            release_url: None,
            steps: vec![],
            file_changes: vec![],
            entry: None,
            warnings: vec![],
        };

        assert_eq!(
            (
                render_release_markdown(&report),
                render_release_text(&report)
            ),
            (
                "# Release (dry run)\n\nNothing to release in channel `stable`.\n".to_owned(),
                "Dry run: nothing was written.\n\nNothing to release in channel `stable`.\n"
                    .to_owned()
            )
        );
    }
}
