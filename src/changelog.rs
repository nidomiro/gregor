//! Release entries (§7.1 of the plan): what one release contains, which releases
//! `gregor changelog --all/--since` shows (§7.3), and the Markdown and JSON renderers.

use std::collections::HashSet;
use std::fmt::Write as _;

use jiff::civil::Date;
use regex::RegexSet;
use serde::Serialize;

use crate::commits::{Change, RELEASE_NOTE_TYPE, short_hash};
use crate::config::ChangelogConfig;
use crate::forge::github::RepoSlug;
use crate::release::Release;
use crate::version::ReleaseVersion;

/// ASCII characters that start inline Markdown or HTML (emphasis, links, autolinks,
/// raw HTML, entities, strikethrough) or escape them. Backticks are handled separately.
const INLINE_METACHARACTERS: [char; 9] = ['\\', '*', '_', '[', ']', '<', '>', '&', '~'];

/// The release an entry describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRelease<'a> {
    pub version: &'a ReleaseVersion,
    pub tag: &'a str,
    pub date: Date,
    /// Tag of the release the entry's commit range starts at (its §3.2 baseline).
    pub previous_tag: Option<&'a str>,
    /// Whether the release is marked as pre-release ([`Config::is_github_prerelease`]).
    ///
    /// [`Config::is_github_prerelease`]: crate::config::Config::is_github_prerelease
    pub prerelease: bool,
}

/// One release in the changelog: release notes, then the configured sections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub version: String,
    pub tag: String,
    pub date: Date,
    pub prerelease: bool,
    /// GitHub compare view from the previous release's tag to this one.
    pub compare_url: Option<String>,
    /// From `release-note` commits, oldest first.
    pub release_notes: Vec<ReleaseNote>,
    /// Configured sections in config order; sections without items are left out.
    pub sections: Vec<Section>,
}

impl Entry {
    /// Neither release notes nor section items: rendered as "No notable changes.".
    pub fn is_empty(&self) -> bool {
        self.release_notes.is_empty() && self.sections.is_empty()
    }
}

/// A hand-written note from a `release-note` commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseNote {
    /// The commit's subject description, without a trailing `(#N)`.
    pub title: String,
    /// The commit's body, Markdown, verbatim.
    pub body: Option<String>,
    /// From a trailing `(#N)` in the subject.
    pub pull_request: Option<u64>,
    pub pull_request_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Section {
    pub title: String,
    pub items: Vec<Item>,
}

/// One change in a section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub scope: Option<String>,
    /// The commit description; in a breaking section the `BREAKING CHANGE` footer text
    /// when there is one.
    pub description: String,
    /// Full commit hash.
    pub commit: String,
    pub commit_url: Option<String>,
    pub pull_request: Option<u64>,
    pub pull_request_url: Option<String>,
}

/// Builds the entry for `release` from the conventional changes in its range (newest
/// first). Changes whose subject matches an `exclude_commits` pattern are left out. A
/// breaking change goes into the breaking sections only, when any is configured; every
/// other change goes into each section listing its type. With a GitHub `slug`, commits,
/// pull requests, and the compare view are linked.
pub fn build_entry(
    release: &EntryRelease,
    changes: &[Change],
    config: &ChangelogConfig,
    slug: Option<&RepoSlug>,
) -> Entry {
    let excluded = RegexSet::new(&config.exclude_commits).expect("validated by Config::parse");
    let changes: Vec<&Change> = changes
        .iter()
        .filter(|change| !excluded.is_match(&change.subject))
        .collect();
    let web_url = slug.map(RepoSlug::web_url);
    let has_breaking_section = config.sections.iter().any(|section| section.breaking);
    let release_notes = changes
        .iter()
        .rev()
        .filter(|change| change.kind == RELEASE_NOTE_TYPE)
        .map(|change| ReleaseNote {
            title: change.description.clone(),
            body: change.body.clone(),
            pull_request: change.pull_request,
            pull_request_url: pull_request_url(web_url.as_deref(), change.pull_request),
        })
        .collect();
    let sections = config
        .sections
        .iter()
        .map(|section| Section {
            title: section.title.clone(),
            items: changes
                .iter()
                .filter(|change| {
                    if change.breaking && has_breaking_section {
                        section.breaking
                    } else {
                        section.types.contains(&change.kind)
                    }
                })
                .map(|change| item(change, section.breaking, web_url.as_deref()))
                .collect(),
        })
        .filter(|section| !section.items.is_empty())
        .collect();
    Entry {
        version: release.version.to_string(),
        tag: release.tag.to_owned(),
        date: release.date,
        prerelease: release.prerelease,
        compare_url: web_url
            .as_deref()
            .zip(release.previous_tag)
            .map(|(web_url, previous)| format!("{web_url}/compare/{previous}...{}", release.tag)),
        release_notes,
        sections,
    }
}

fn item(change: &Change, breaking_section: bool, web_url: Option<&str>) -> Item {
    let description = match &change.breaking_description {
        Some(text) if breaking_section => text.clone(),
        _ => change.description.clone(),
    };
    Item {
        scope: change.scope.clone(),
        description,
        commit: change.commit.0.clone(),
        commit_url: web_url.map(|url| format!("{url}/commit/{}", change.commit)),
        pull_request: change.pull_request,
        pull_request_url: pull_request_url(web_url, change.pull_request),
    }
}

/// The releases `gregor changelog --all` or `--since` shows, highest version first:
/// every reachable release whose tag is not in `excluded` (the history of the `--since`
/// tag), except pre-releases `X.Y.Z-*` whose stable `X.Y.Z` is reachable (collapse,
/// §7.3).
pub fn select<'a>(releases: &'a [Release], excluded: &HashSet<String>) -> Vec<&'a Release> {
    let reachable = || releases.iter().filter(|release| release.reachable);
    let mut selected: Vec<&Release> = reachable()
        .filter(|release| !excluded.contains(&release.tag))
        .filter(|release| {
            release.version.is_stable()
                || !reachable().any(|stable| {
                    stable.version.is_stable() && stable.version.base() == release.version.base()
                })
        })
        .collect();
    selected.sort_by(|a, b| b.version.cmp(&a.version));
    selected
}

/// Escapes commit-derived `text` for inline Markdown, so that it renders literally and
/// cannot inject HTML: [`INLINE_METACHARACTERS`] and `extra` get a backslash. Balanced
/// code spans (`` `load()` ``) stay as they are, their content is literal already;
/// unbalanced backticks are escaped.
pub fn escape_markdown(text: &str, extra: &[char]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c == '`' {
            let run = backtick_run(rest);
            match closing_backtick_run(&rest[run..], run) {
                Some(end) => {
                    let span = run + end + run;
                    out.push_str(&rest[..span]);
                    rest = &rest[span..];
                }
                None => {
                    out.push_str(&"\\`".repeat(run));
                    rest = &rest[run..];
                }
            }
            continue;
        }
        if INLINE_METACHARACTERS.contains(&c) || extra.contains(&c) {
            out.push('\\');
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Length of the backtick run `text` starts with.
fn backtick_run(text: &str) -> usize {
    text.len() - text.trim_start_matches('`').len()
}

/// Byte offset of the first backtick run of exactly `len` backticks in `text`.
fn closing_backtick_run(text: &str, len: usize) -> Option<usize> {
    let mut offset = 0;
    while let Some(found) = text[offset..].find('`') {
        let start = offset + found;
        let run = backtick_run(&text[start..]);
        if run == len {
            return Some(start);
        }
        offset = start + run;
    }
    None
}

/// Longest run of backticks in `text`, e.g. to pick a code fence that `text` cannot
/// close.
pub fn longest_backtick_run(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

/// Markdown entries separated by blank lines. Each entry: a `##` heading with version
/// and date, release notes as `###` headings with their body, then one `###` heading
/// per section with a bullet list.
pub fn render_markdown(entries: &[Entry]) -> String {
    entries
        .iter()
        .map(render_entry)
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_entry(entry: &Entry) -> String {
    let mut out = String::new();
    let version = match &entry.compare_url {
        Some(url) => format!("[{}]({url})", entry.version),
        None => entry.version.clone(),
    };
    // Writing to a String cannot fail.
    let _ = writeln!(out, "## {version} ({})", entry.date);
    for note in &entry.release_notes {
        let _ = writeln!(
            out,
            "\n### {}{}",
            escape_markdown(&note.title, &['#']),
            pull_request_link(note.pull_request, note.pull_request_url.as_deref())
        );
        if let Some(body) = &note.body {
            let _ = write!(out, "\n{body}\n");
        }
    }
    for section in &entry.sections {
        let _ = write!(out, "\n### {}\n\n", section.title);
        for item in &section.items {
            out.push_str(&render_item(item));
        }
    }
    if entry.is_empty() {
        out.push_str("\nNo notable changes.\n");
    }
    out
}

/// `* **scope:** description ([#12](…)) ([abc1234](…))`, scope and description escaped.
fn render_item(item: &Item) -> String {
    let mut line = String::from("* ");
    if let Some(scope) = &item.scope {
        let _ = write!(line, "**{}:** ", escape_markdown(scope, &[]));
    }
    line.push_str(&escape_markdown(&item.description, &[]));
    line.push_str(&pull_request_link(
        item.pull_request,
        item.pull_request_url.as_deref(),
    ));
    let short = short_hash(&item.commit);
    let _ = match &item.commit_url {
        Some(url) => writeln!(line, " ([{short}]({url}))"),
        None => writeln!(line, " ({short})"),
    };
    line
}

/// ` ([#12](…))`, or ` (#12)` without a URL, or nothing without a pull request.
fn pull_request_link(number: Option<u64>, url: Option<&str>) -> String {
    match (number, url) {
        (Some(number), Some(url)) => format!(" ([#{number}]({url}))"),
        (Some(number), None) => format!(" (#{number})"),
        (None, _) => String::new(),
    }
}

fn pull_request_url(web_url: Option<&str>, number: Option<u64>) -> Option<String> {
    web_url
        .zip(number)
        .map(|(url, number)| format!("{url}/pull/{number}"))
}

/// Entries as a pretty-printed JSON array.
pub fn render_json(entries: &[Entry]) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(entries)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::commits::CommitId;
    use crate::config::SectionConfig;
    use crate::release::TagTemplate;
    use crate::version::Channels;

    fn version(s: &str) -> ReleaseVersion {
        let channels = Channels::new(vec!["alpha".into(), "beta".into(), "rc".into()]);
        ReleaseVersion::parse(&semver::Version::parse(s).unwrap(), &channels).unwrap()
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

    fn slug() -> RepoSlug {
        RepoSlug {
            owner: "acme".into(),
            name: "widget".into(),
        }
    }

    #[test]
    fn builds_sections_in_config_order_and_skips_unlisted_types() {
        let version = version("1.1.0");
        let release = EntryRelease {
            version: &version,
            tag: "v1.1.0",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: Some("v1.0.0"),
            prerelease: false,
        };
        let changes = [
            change("c3c3c3c3c3", "fix", "handle empty input"),
            change("c2c2c2c2c2", "chore", "update CI"),
            change("c1c1c1c1c1", "feat", "add batching"),
        ];

        let entry = build_entry(&release, &changes, &ChangelogConfig::default(), None);

        assert_eq!(
            entry,
            Entry {
                version: "1.1.0".into(),
                tag: "v1.1.0".into(),
                date: jiff::civil::date(2024, 5, 1),
                prerelease: false,
                compare_url: None,
                release_notes: vec![],
                sections: vec![
                    Section {
                        title: "Features".into(),
                        items: vec![Item {
                            scope: None,
                            description: "add batching".into(),
                            commit: "c1c1c1c1c1".into(),
                            commit_url: None,
                            pull_request: None,
                            pull_request_url: None,
                        }],
                    },
                    Section {
                        title: "Bug Fixes".into(),
                        items: vec![Item {
                            scope: None,
                            description: "handle empty input".into(),
                            commit: "c3c3c3c3c3".into(),
                            commit_url: None,
                            pull_request: None,
                            pull_request_url: None,
                        }],
                    },
                ],
            }
        );
    }

    #[test]
    fn breaking_changes_appear_only_in_the_breaking_section_with_their_footer_text() {
        let version = version("2.0.0-rc.1");
        let release = EntryRelease {
            version: &version,
            tag: "v2.0.0-rc.1",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: None,
            prerelease: true,
        };
        let changes = [
            Change {
                breaking: true,
                breaking_description: Some("`load` now returns a Result".into()),
                scope: Some("api".into()),
                ..change("b2b2b2b2b2", "feat", "make load fallible")
            },
            Change {
                breaking: true,
                ..change("b1b1b1b1b1", "refactor", "drop Java 8")
            },
        ];

        let entry = build_entry(&release, &changes, &ChangelogConfig::default(), None);

        let rendered = render_markdown(&[entry]);
        assert_eq!(
            rendered,
            "## 2.0.0-rc.1 (2024-05-01)\n\
             \n\
             ### ⚠ Breaking Changes\n\
             \n\
             * **api:** `load` now returns a Result (b2b2b2b)\n\
             * drop Java 8 (b1b1b1b)\n"
        );
    }

    #[test]
    fn without_a_breaking_section_breaking_changes_stay_in_their_type_section() {
        let version = version("2.0.0");
        let release = EntryRelease {
            version: &version,
            tag: "v2.0.0",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: None,
            prerelease: false,
        };
        let changes = [Change {
            breaking: true,
            breaking_description: Some("`load` now returns a Result".into()),
            ..change("b2b2b2b2b2", "feat", "make load fallible")
        }];
        let mut config = ChangelogConfig::default();
        config.sections.retain(|section| !section.breaking);

        let entry = build_entry(&release, &changes, &config, None);

        assert_eq!(
            render_markdown(&[entry]),
            "## 2.0.0 (2024-05-01)\n\n### Features\n\n* make load fallible (b2b2b2b)\n"
        );
    }

    #[test]
    fn release_notes_come_first_oldest_first_with_verbatim_body() {
        let version = version("1.1.0");
        let release = EntryRelease {
            version: &version,
            tag: "v1.1.0",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: Some("v1.0.0"),
            prerelease: false,
        };
        let changes = [
            change("a3a3a3a3a3", "release-note", "Second note"),
            change("a2a2a2a2a2", "feat", "add batching"),
            Change {
                body: Some("Batch loads with:\n\n```kotlin\nloader.loadMany(keys)\n```".into()),
                ..change("a1a1a1a1a1", "release-note", "New batching API")
            },
        ];

        let entry = build_entry(&release, &changes, &ChangelogConfig::default(), None);

        insta::assert_snapshot!(render_markdown(&[entry]), @r"
        ## 1.1.0 (2024-05-01)

        ### New batching API

        Batch loads with:

        ```kotlin
        loader.loadMany(keys)
        ```

        ### Second note

        ### Features

        * add batching (a2a2a2a)
        ");
    }

    #[test]
    fn github_slug_links_compare_view_commits_and_pull_requests() {
        let version = version("1.1.0");
        let release = EntryRelease {
            version: &version,
            tag: "v1.1.0",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: Some("v1.0.0"),
            prerelease: false,
        };
        let changes = [
            Change {
                scope: Some("core".into()),
                pull_request: Some(42),
                ..change("f00dfeed00", "feat", "add batching")
            },
            change("deadbeef00", "fix", "handle empty input"),
        ];

        let entry = build_entry(
            &release,
            &changes,
            &ChangelogConfig::default(),
            Some(&slug()),
        );

        insta::assert_snapshot!(render_markdown(&[entry]), @r"
        ## [1.1.0](https://github.com/acme/widget/compare/v1.0.0...v1.1.0) (2024-05-01)

        ### Features

        * **core:** add batching ([#42](https://github.com/acme/widget/pull/42)) ([f00dfee](https://github.com/acme/widget/commit/f00dfeed00))

        ### Bug Fixes

        * handle empty input ([deadbee](https://github.com/acme/widget/commit/deadbeef00))
        ");
    }

    #[test]
    fn release_note_pull_requests_are_linked_like_items() {
        let version = version("1.1.0");
        let release = EntryRelease {
            version: &version,
            tag: "v1.1.0",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: None,
            prerelease: false,
        };
        let changes = [Change {
            pull_request: Some(3),
            body: Some("Details.".into()),
            ..change("a1a1a1a1a1", "release-note", "New batching API")
        }];
        let config = &ChangelogConfig::default();

        let rendered = [
            render_markdown(&[build_entry(&release, &changes, config, Some(&slug()))]),
            render_markdown(&[build_entry(&release, &changes, config, None)]),
        ];

        assert_eq!(
            rendered,
            [
                "## 1.1.0 (2024-05-01)\n\n\
                 ### New batching API ([#3](https://github.com/acme/widget/pull/3))\n\n\
                 Details.\n"
                    .to_owned(),
                "## 1.1.0 (2024-05-01)\n\n### New batching API (#3)\n\nDetails.\n".to_owned(),
            ]
        );
    }

    #[test]
    fn without_slug_pull_requests_are_plain_text() {
        let version = version("1.0.1");
        let release = EntryRelease {
            version: &version,
            tag: "v1.0.1",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: Some("v1.0.0"),
            prerelease: false,
        };
        let changes = [Change {
            pull_request: Some(7),
            ..change("0123456789", "fix", "handle empty input")
        }];

        let entry = build_entry(&release, &changes, &ChangelogConfig::default(), None);

        assert_eq!(
            render_markdown(&[entry]),
            "## 1.0.1 (2024-05-01)\n\n### Bug Fixes\n\n* handle empty input (#7) (0123456)\n"
        );
    }

    #[test]
    fn entry_without_notable_changes_says_so() {
        let version = version("1.1.0");
        let release = EntryRelease {
            version: &version,
            tag: "v1.1.0",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: None,
            prerelease: false,
        };
        let changes = [change("0123456789", "docs", "fix typo")];

        let entry = build_entry(&release, &changes, &ChangelogConfig::default(), None);

        assert_eq!(
            render_markdown(&[entry]),
            "## 1.1.0 (2024-05-01)\n\nNo notable changes.\n"
        );
    }

    #[test]
    fn commits_whose_subject_matches_an_exclude_pattern_are_left_out() {
        let version = version("0.7.0");
        let release = EntryRelease {
            version: &version,
            tag: "v0.7.0",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: None,
            prerelease: false,
        };
        let changes = [
            Change {
                scope: Some("release".into()),
                subject: "chore(release): update README version to 0.6.0".into(),
                ..change("c4c4c4c4c4", "chore", "update README version to 0.6.0")
            },
            Change {
                subject: "release-note: WIP draft".into(),
                ..change("c3c3c3c3c3", "release-note", "WIP draft")
            },
            Change {
                scope: Some("deps".into()),
                subject: "chore(deps): bump junit".into(),
                ..change("c2c2c2c2c2", "chore", "bump junit")
            },
            Change {
                subject: "feat: add batching (#12)".into(),
                pull_request: Some(12),
                ..change("c1c1c1c1c1", "feat", "add batching")
            },
        ];
        let mut config = ChangelogConfig::default();
        config.sections.push(SectionConfig {
            title: "Chores".into(),
            breaking: false,
            types: vec!["chore".into()],
        });
        config.exclude_commits = vec![r"^chore\(release\):".into(), "WIP".into()];

        let entry = build_entry(&release, &changes, &config, None);

        assert_eq!(
            render_markdown(&[entry]),
            "## 0.7.0 (2024-05-01)\n\n\
             ### Features\n\n\
             * add batching (#12) (c1c1c1c)\n\n\
             ### Chores\n\n\
             * **deps:** bump junit (c2c2c2c)\n"
        );
    }

    #[test]
    fn json_shape() {
        let version = version("1.1.0-beta.2");
        let release = EntryRelease {
            version: &version,
            tag: "v1.1.0-beta.2",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: Some("v1.1.0-beta.1"),
            prerelease: true,
        };
        let changes = [
            Change {
                pull_request: Some(42),
                scope: Some("core".into()),
                ..change("f00dfeed00", "feat", "add batching")
            },
            Change {
                body: Some("Details.".into()),
                ..change("a1a1a1a1a1", "release-note", "New batching API")
            },
        ];

        let entry = build_entry(
            &release,
            &changes,
            &ChangelogConfig::default(),
            Some(&slug()),
        );

        let json: serde_json::Value =
            serde_json::from_str(&render_json(&[entry]).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!([{
                "version": "1.1.0-beta.2",
                "tag": "v1.1.0-beta.2",
                "date": "2024-05-01",
                "prerelease": true,
                "compare_url": "https://github.com/acme/widget/compare/v1.1.0-beta.1...v1.1.0-beta.2",
                "release_notes": [{
                    "title": "New batching API",
                    "body": "Details.",
                    "pull_request": null,
                    "pull_request_url": null
                }],
                "sections": [{
                    "title": "Features",
                    "items": [{
                        "scope": "core",
                        "description": "add batching",
                        "commit": "f00dfeed00",
                        "commit_url": "https://github.com/acme/widget/commit/f00dfeed00",
                        "pull_request": 42,
                        "pull_request_url": "https://github.com/acme/widget/pull/42"
                    }]
                }]
            }])
        );
    }

    fn release(tag: &str, reachable: bool) -> Release {
        let channels = Channels::new(vec!["alpha".into(), "beta".into(), "rc".into()]);
        Release {
            tag: tag.into(),
            version: TagTemplate::new("v{version}")
                .unwrap()
                .parse(tag, &channels)
                .unwrap(),
            commit: CommitId(format!("commit-of-{tag}")),
            reachable,
        }
    }

    fn tags(selected: Vec<&Release>) -> Vec<&str> {
        selected.into_iter().map(|r| r.tag.as_str()).collect()
    }

    #[test]
    fn select_collapses_pre_releases_of_reachable_stable_versions() {
        let releases = [
            release("v1.0.0", true),
            release("v1.1.0-beta.1", true),
            release("v1.1.0-beta.2", true),
            release("v1.1.0-rc.1", true),
            release("v1.1.0", true),
            release("v1.2.0-alpha.1", true),
            release("v1.0.1", false),
        ];

        assert_eq!(
            tags(select(&releases, &HashSet::new())),
            ["v1.2.0-alpha.1", "v1.1.0", "v1.0.0"]
        );
    }

    #[test]
    fn select_keeps_pre_releases_when_the_stable_version_is_not_reachable() {
        let releases = [
            release("v1.0.0", true),
            release("v1.1.0-beta.1", true),
            release("v1.1.0-rc.1", true),
            release("v1.1.0", false),
        ];

        assert_eq!(
            tags(select(&releases, &HashSet::new())),
            ["v1.1.0-rc.1", "v1.1.0-beta.1", "v1.0.0"]
        );
    }

    #[test]
    fn select_leaves_out_excluded_tags_whatever_their_version() {
        let releases = [
            release("v1.0.0", true),
            release("v1.1.0", true),
            release("v1.0.1", true),
            release("v1.2.0-rc.1", true),
        ];
        let history_of_v1_1_0 = HashSet::from(["v1.0.0".to_owned(), "v1.1.0".to_owned()]);

        assert_eq!(
            tags(select(&releases, &history_of_v1_1_0)),
            ["v1.2.0-rc.1", "v1.0.1"]
        );
    }

    #[test]
    fn escape_markdown_neutralizes_markup_but_keeps_code_spans() {
        let cases = [
            (
                "plain text, (parens) and #12",
                "plain text, (parens) and #12",
            ),
            (
                "make *all* __the__ [links](x)",
                r"make \*all\* \_\_the\_\_ \[links\](x)",
            ),
            (
                "<img src=x onerror=alert(1)> &amp;",
                r"\<img src=x onerror=alert(1)\> \&amp;",
            ),
            ("~~gone~~ C:\\path", r"\~\~gone\~\~ C:\\path"),
            (
                "keep `load<T>()` and ``a ` b``",
                "keep `load<T>()` and ``a ` b``",
            ),
            ("unbalanced ` and ``x", r"unbalanced \` and \`\`x"),
        ];

        let results = cases.map(|(text, _)| escape_markdown(text, &[]));

        assert_eq!(results, cases.map(|(_, expected)| expected.to_owned()));
    }

    #[test]
    fn markdown_escapes_subject_text_but_not_release_note_bodies() {
        let version = version("1.1.0");
        let release = EntryRelease {
            version: &version,
            tag: "v1.1.0",
            date: jiff::civil::date(2024, 5, 1),
            previous_tag: None,
            prerelease: false,
        };
        let changes = [
            Change {
                scope: Some("a_b".into()),
                ..change("c2c2c2c2c2", "feat", "support <script> in `*.md` files")
            },
            Change {
                body: Some("Use **bold** <br> here.".into()),
                ..change("c1c1c1c1c1", "release-note", "C# support ##")
            },
        ];

        let entry = build_entry(&release, &changes, &ChangelogConfig::default(), None);

        insta::assert_snapshot!(render_markdown(&[entry]), @r"
        ## 1.1.0 (2024-05-01)

        ### C\# support \#\#

        Use **bold** <br> here.

        ### Features

        * **a\_b:** support \<script\> in `*.md` files (c2c2c2c)
        ");
    }

    #[test]
    fn longest_backtick_run_counts_consecutive_backticks() {
        assert_eq!(
            ["no ticks", "a `b` c", "```kotlin\n``x``"].map(longest_backtick_run),
            [0, 1, 3]
        );
    }
}
