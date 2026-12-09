//! Commits as read from git and their Conventional Commit interpretation.

use std::fmt;

/// Trailer gregor adds to its own release commits: `Gregor-Release: 1.1.0-rc.1`.
pub const RELEASE_TRAILER: &str = "Gregor-Release";

/// Built-in commit type for hand-written release notes. Never bumps the version.
pub const RELEASE_NOTE_TYPE: &str = "release-note";

/// Full commit hash.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitId(pub String);

/// Length of abbreviated commit hashes shown to users.
const SHORT_HASH_LEN: usize = 7;

/// The first characters of a commit hash, as shown to users.
pub fn short_hash(hash: &str) -> &str {
    hash.get(..SHORT_HASH_LEN).unwrap_or(hash)
}

impl CommitId {
    /// Abbreviated hash, e.g. `1a2b3c4`.
    pub fn short(&self) -> &str {
        short_hash(&self.0)
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A commit as read from git, before Conventional Commit parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawCommit {
    pub id: CommitId,
    /// Full message: subject, body, and trailers.
    pub message: String,
    pub parent_count: usize,
}

/// A Conventional Commit that is relevant for versioning or release notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub commit: CommitId,
    /// Conventional Commit type, e.g. `feat` or `release-note`.
    pub kind: String,
    /// Subject line as written, e.g. `feat(core)!: add batching (#12)`.
    pub subject: String,
    pub scope: Option<String>,
    /// Subject after `type(scope)!: `, without a trailing ` (#N)` added by GitHub.
    pub description: String,
    /// Body without the footer block.
    pub body: Option<String>,
    /// `!` after type/scope, or a `BREAKING CHANGE` footer.
    pub breaking: bool,
    /// Text of the `BREAKING CHANGE` footer, if present.
    pub breaking_description: Option<String>,
    /// Pull request number from a trailing ` (#N)` in the subject.
    pub pull_request: Option<u64>,
    /// Version from a `Release-As` footer.
    pub release_as: Option<semver::Version>,
    /// Value of a `Release-As` footer that is not a plain `major.minor.patch` version.
    /// Ignored for versioning; the planner reports it as a warning.
    pub invalid_release_as: Option<String>,
}

/// How gregor interprets a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "parsed commits are consumed right away; boxing would allocate once per commit"
)]
pub enum ParsedCommit {
    /// A Conventional Commit, including `release-note` commits.
    Change(Change),
    /// One of gregor's own release commits: a `Gregor-Release: <version>` line anywhere in
    /// the message. Never counts as a change.
    ReleaseCommit { commit: CommitId, version: String },
    /// A commit with more than one parent. Skipped; its parents' commits count
    /// individually.
    Merge(CommitId),
    /// Not a Conventional Commit.
    NonConventional { commit: CommitId, subject: String },
}

/// Interprets a commit, in this order: merge commit, release commit, Conventional Commit.
///
/// Footers (`BREAKING CHANGE`, `Release-As`) count only in the trailing footer block, never
/// in body prose: squash commits carry whole PR descriptions as body, where a
/// `BREAKING CHANGE:` paragraph in the middle is prose. The footer block is the longest run
/// of trailing paragraphs in which every line is a footer line (`Token: value`,
/// `Token #value`, `BREAKING CHANGE: value`; tokens are letters, digits, and hyphens).
/// Footer values span one line. A paragraph with any other line belongs to the body, but a
/// last paragraph like `Note: see the docs` is a footer, as the spec defines.
///
/// With several `Release-As` footers the last one wins.
pub fn parse_commit(raw: &RawCommit) -> ParsedCommit {
    if raw.parent_count > 1 {
        return ParsedCommit::Merge(raw.id.clone());
    }
    if let Some(version) = release_trailer(&raw.message) {
        return ParsedCommit::ReleaseCommit {
            commit: raw.id.clone(),
            version: version.to_owned(),
        };
    }
    let (subject, paragraphs) = split_message(&raw.message);
    let Ok(commit) = git_conventional::Commit::parse(subject) else {
        return ParsedCommit::NonConventional {
            commit: raw.id.clone(),
            subject: subject.to_owned(),
        };
    };

    let body_len = paragraphs
        .iter()
        .rposition(|paragraph| !paragraph.iter().all(|line| footer(line).is_some()))
        .map_or(0, |last_body| last_body + 1);
    let (body, footers) = paragraphs.split_at(body_len);

    let mut release_as = None;
    let mut invalid_release_as = None;
    let mut breaking_description = None;
    for (token, value) in footers.iter().flatten().filter_map(|line| footer(line)) {
        if token.eq_ignore_ascii_case("Release-As") {
            release_as = plain_version(value);
            invalid_release_as = release_as.is_none().then(|| value.to_owned());
        } else if (token == "BREAKING CHANGE" || token == "BREAKING-CHANGE")
            && breaking_description.is_none()
        {
            breaking_description = Some(value.to_owned());
        }
    }
    let (description, pull_request) = split_pull_request(commit.description());
    let body = body
        .iter()
        .map(|paragraph| paragraph.join("\n"))
        .collect::<Vec<_>>()
        .join("\n\n");

    ParsedCommit::Change(Change {
        commit: raw.id.clone(),
        kind: commit.type_().as_str().to_lowercase(),
        subject: subject.to_owned(),
        scope: commit.scope().map(|scope| scope.as_str().to_owned()),
        description: description.to_owned(),
        body: (!body.is_empty()).then_some(body),
        breaking: commit.breaking() || breaking_description.is_some(),
        breaking_description,
        pull_request,
        release_as,
        invalid_release_as,
    })
}

/// Value of the first `Gregor-Release:` line.
fn release_trailer(message: &str) -> Option<&str> {
    message.lines().find_map(|line| {
        let version = line
            .strip_prefix(RELEASE_TRAILER)?
            .strip_prefix(':')?
            .trim();
        (!version.is_empty()).then_some(version)
    })
}

/// Subject line and the paragraphs after it, as lines without trailing whitespace.
fn split_message(message: &str) -> (&str, Vec<Vec<&str>>) {
    let mut lines = message.trim().lines();
    let subject = lines.next().unwrap_or_default().trim_end();
    let mut paragraphs = Vec::new();
    let mut current = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
        } else {
            current.push(line.trim_end());
        }
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    (subject, paragraphs)
}

/// Token and value of a footer line: `Token: value`, `Token #value`, or
/// `BREAKING CHANGE: value`.
fn footer(line: &str) -> Option<(&str, &str)> {
    let token_len = if line.starts_with("BREAKING CHANGE") {
        "BREAKING CHANGE".len()
    } else {
        line.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))?
    };
    if token_len == 0 {
        return None;
    }
    let (token, rest) = line.split_at(token_len);
    let value = rest
        .strip_prefix(": ")
        .or_else(|| rest.strip_prefix(" #"))?
        .trim();
    (!value.is_empty()).then_some((token, value))
}

/// Splits GitHub's ` (#N)` suffix off a description.
fn split_pull_request(description: &str) -> (&str, Option<u64>) {
    let number = description
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" (#"))
        .and_then(|(text, number)| Some((text, number.parse::<u64>().ok()?)));
    match number {
        Some((text, number)) => (text.trim_end(), Some(number)),
        None => (description, None),
    }
}

/// A `major.minor.patch` version without pre-release or build metadata.
fn plain_version(value: &str) -> Option<semver::Version> {
    let version = semver::Version::parse(value).ok()?;
    (version.pre.is_empty() && version.build.is_empty()).then_some(version)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn raw(id: &str, message: &str) -> RawCommit {
        RawCommit {
            id: CommitId(id.into()),
            message: message.into(),
            parent_count: 1,
        }
    }

    #[test]
    fn parses_subject_scope_and_pull_request() {
        let messages = [
            "feat(api): add search (#42)",
            "Fix: handle empty input\n",
            "docs: mention (#tag) syntax",
            "chore: release (#abc)",
        ];
        assert_eq!(
            messages.map(|message| parse_commit(&raw("c1", message))),
            [
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "feat".into(),
                    subject: "feat(api): add search (#42)".into(),
                    scope: Some("api".into()),
                    description: "add search".into(),
                    body: None,
                    breaking: false,
                    breaking_description: None,
                    pull_request: Some(42),
                    release_as: None,
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "fix".into(),
                    subject: "Fix: handle empty input".into(),
                    scope: None,
                    description: "handle empty input".into(),
                    body: None,
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "docs".into(),
                    subject: "docs: mention (#tag) syntax".into(),
                    scope: None,
                    description: "mention (#tag) syntax".into(),
                    body: None,
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "chore".into(),
                    subject: "chore: release (#abc)".into(),
                    scope: None,
                    description: "release (#abc)".into(),
                    body: None,
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
            ]
        );
    }

    #[test]
    fn detects_breaking_changes_from_bang_and_trailing_footer_block() {
        let messages = [
            "feat!: drop v1 API",
            "feat: new config\n\nBody text.\n\nBREAKING CHANGE: `foo` is gone\nRefs: #12",
            "fix: parser\n\nBREAKING-CHANGE: stricter input",
            "fix: parser\n\nBody.\n\nBREAKING CHANGE: gone\n\nCo-authored-by: A <a@b.c>",
        ];
        assert_eq!(
            messages.map(|message| parse_commit(&raw("c1", message))),
            [
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "feat".into(),
                    subject: "feat!: drop v1 API".into(),
                    scope: None,
                    description: "drop v1 API".into(),
                    body: None,
                    breaking: true,
                    breaking_description: None,
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "feat".into(),
                    subject: "feat: new config".into(),
                    scope: None,
                    description: "new config".into(),
                    body: Some("Body text.".into()),
                    breaking: true,
                    breaking_description: Some("`foo` is gone".into()),
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "fix".into(),
                    subject: "fix: parser".into(),
                    scope: None,
                    description: "parser".into(),
                    body: None,
                    breaking: true,
                    breaking_description: Some("stricter input".into()),
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "fix".into(),
                    subject: "fix: parser".into(),
                    scope: None,
                    description: "parser".into(),
                    body: Some("Body.".into()),
                    breaking: true,
                    breaking_description: Some("gone".into()),
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
            ]
        );
    }

    #[test]
    fn ignores_footer_like_prose_in_the_body() {
        let messages = [
            "feat: batching (#7)\n\n\
             Adds a batching API.\n\n\
             BREAKING CHANGE: none, the old API keeps working.\n\n\
             Thanks for reviewing!\n",
            "feat: batching\n\nBREAKING CHANGE: none\nthe old API keeps working.",
            "feat: batching\n\nAdds a batching API.\n\nNote: see the docs",
        ];
        assert_eq!(
            messages.map(|message| parse_commit(&raw("c1", message))),
            [
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "feat".into(),
                    subject: "feat: batching (#7)".into(),
                    scope: None,
                    description: "batching".into(),
                    body: Some(
                        "Adds a batching API.\n\n\
                         BREAKING CHANGE: none, the old API keeps working.\n\n\
                         Thanks for reviewing!"
                            .into()
                    ),
                    breaking: false,
                    breaking_description: None,
                    pull_request: Some(7),
                    release_as: None,
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "feat".into(),
                    subject: "feat: batching".into(),
                    scope: None,
                    description: "batching".into(),
                    body: Some("BREAKING CHANGE: none\nthe old API keeps working.".into()),
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "feat".into(),
                    subject: "feat: batching".into(),
                    scope: None,
                    description: "batching".into(),
                    body: Some("Adds a batching API.".into()),
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: None,
                }),
            ]
        );
    }

    #[test]
    fn parses_crlf_messages() {
        let message = "feat(api)!: drop v1 (#3)\r\n\r\nBody line one.\r\nLine two.\r\n\r\n\
                       BREAKING CHANGE: v1 is gone\r\nRelease-As: 2.0.0\r\n";
        assert_eq!(
            parse_commit(&raw("c1", message)),
            ParsedCommit::Change(Change {
                commit: CommitId("c1".into()),
                kind: "feat".into(),
                subject: "feat(api)!: drop v1 (#3)".into(),
                scope: Some("api".into()),
                description: "drop v1".into(),
                body: Some("Body line one.\nLine two.".into()),
                breaking: true,
                breaking_description: Some("v1 is gone".into()),
                pull_request: Some(3),
                release_as: Some(semver::Version::new(2, 0, 0)),
                invalid_release_as: None,
            })
        );
    }

    #[test]
    fn keeps_release_note_body_verbatim() {
        let message = "release-note: New batching API\n\n\
                       Use `batch()` to group calls:\n\n\
                       - fewer round trips\n- less memory\n";
        assert_eq!(
            parse_commit(&raw("c1", message)),
            ParsedCommit::Change(Change {
                commit: CommitId("c1".into()),
                kind: RELEASE_NOTE_TYPE.into(),
                subject: "release-note: New batching API".into(),
                scope: None,
                description: "New batching API".into(),
                body: Some(
                    "Use `batch()` to group calls:\n\n- fewer round trips\n- less memory".into()
                ),
                breaking: false,
                breaking_description: None,
                pull_request: None,
                release_as: None,
                invalid_release_as: None,
            })
        );
    }

    #[test]
    fn reads_release_as_footer_and_keeps_invalid_values_aside() {
        let messages = [
            "chore: prepare 2.0\n\nRelease-As: 2.0.0",
            "chore: prepare 2.0\n\nRelease-As: 2.0.0-rc.1",
            "chore: prepare 2.0\n\nrelease-as: two",
            "chore: prepare 3.0\n\nRelease-As: 2.0.0\n\nRelease-As: 3.0.0",
        ];
        assert_eq!(
            messages.map(|message| parse_commit(&raw("c1", message))),
            [
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "chore".into(),
                    subject: "chore: prepare 2.0".into(),
                    scope: None,
                    description: "prepare 2.0".into(),
                    body: None,
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: Some(semver::Version::new(2, 0, 0)),
                    invalid_release_as: None,
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "chore".into(),
                    subject: "chore: prepare 2.0".into(),
                    scope: None,
                    description: "prepare 2.0".into(),
                    body: None,
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: Some("2.0.0-rc.1".into()),
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "chore".into(),
                    subject: "chore: prepare 2.0".into(),
                    scope: None,
                    description: "prepare 2.0".into(),
                    body: None,
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: None,
                    invalid_release_as: Some("two".into()),
                }),
                ParsedCommit::Change(Change {
                    commit: CommitId("c1".into()),
                    kind: "chore".into(),
                    subject: "chore: prepare 3.0".into(),
                    scope: None,
                    description: "prepare 3.0".into(),
                    body: None,
                    breaking: false,
                    breaking_description: None,
                    pull_request: None,
                    release_as: Some(semver::Version::new(3, 0, 0)),
                    invalid_release_as: None,
                }),
            ]
        );
    }

    #[test]
    fn classifies_release_merge_and_non_conventional_commits() {
        let commits = [
            raw(
                "c1",
                "chore(release): 1.1.0-rc.1\n\nGregor-Release: 1.1.0-rc.1\n",
            ),
            raw(
                "c2",
                "Release v1.0.1\n\nSome text.\nGregor-Release: 1.0.1\nSigned-off-by: a",
            ),
            RawCommit {
                id: CommitId("c3".into()),
                message: "Merge branch 'hotfix/1.0'".into(),
                parent_count: 2,
            },
            raw("c4", "Update README.md"),
            raw("c5", "feat : spaced colon\n\nbody"),
        ];
        assert_eq!(
            commits.map(|commit| parse_commit(&commit)),
            [
                ParsedCommit::ReleaseCommit {
                    commit: CommitId("c1".into()),
                    version: "1.1.0-rc.1".into(),
                },
                ParsedCommit::ReleaseCommit {
                    commit: CommitId("c2".into()),
                    version: "1.0.1".into(),
                },
                ParsedCommit::Merge(CommitId("c3".into())),
                ParsedCommit::NonConventional {
                    commit: CommitId("c4".into()),
                    subject: "Update README.md".into(),
                },
                ParsedCommit::NonConventional {
                    commit: CommitId("c5".into()),
                    subject: "feat : spaced colon".into(),
                },
            ]
        );
    }
}
