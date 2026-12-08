//! `gregor changelog` against real temporary repositories.

mod support;

use pretty_assertions::assert_eq;
use support::{Run, TestRepo, redact_today, today};

const CONFIG: &str = r#"[release]
tag-template = "v{version}"
pre-release-channels = ["alpha", "beta", "rc"]
"#;

/// The §3.2 example of the plan: 1.0.0 → beta.1 → beta.2 → rc.1 → 1.1.0, with a GitHub
/// remote so that entries carry links.
fn released_history() -> TestRepo {
    let repo = TestRepo::new();
    repo.git(&["remote", "add", "origin", "git@github.com:acme/widget.git"]);
    repo.commit_file("gregor.toml", CONFIG, "chore: set up gregor");
    repo.commit("feat: load single keys");
    repo.tag("v1.0.0");
    repo.commit(
        "release-note: New batching API\n\n\
         Load many keys at once:\n\n\
         ```kotlin\nloader.loadMany(keys)\n```",
    );
    repo.commit("feat(batch): add batch loading (#12)");
    repo.tag("v1.1.0-beta.1");
    repo.commit("fix(batch): keep the key order (#13)");
    repo.tag("v1.1.0-beta.2");
    repo.commit("perf: cache lookups");
    repo.tag("v1.1.0-rc.1");
    repo.commit("docs: explain batching");
    repo.commit("fix: close the cache on shutdown (#15)");
    repo.tag("v1.1.0");
    repo
}

#[test]
fn all_collapses_pre_releases_into_their_stable_release() {
    let repo = released_history();

    let run = repo.gregor(&["changelog", "--all"]);

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(run.stdout);
}

#[test]
fn since_shows_pre_releases_of_a_line_that_is_not_stable_yet() {
    let repo = released_history();
    repo.commit("feat: stream results");
    repo.tag("v1.2.0-alpha.1");
    repo.commit("fix: flush the stream");
    repo.tag("v1.2.0-alpha.2");

    let run = repo.gregor(&["changelog", "--since", "v1.1.0"]);

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(run.stdout);
}

#[test]
fn all_shows_pre_releases_of_a_line_that_is_not_stable_yet() {
    let repo = TestRepo::new();
    repo.commit_file("gregor.toml", CONFIG, "chore: set up gregor");
    repo.commit("feat: load single keys");
    repo.tag("v1.0.0");
    repo.commit("feat: batch loading");
    repo.tag("v1.1.0-beta.1");
    repo.commit("fix: keep the key order");
    repo.tag("v1.1.0-beta.2");
    repo.commit("perf: cache lookups");
    repo.tag("v1.1.0-rc.1");

    let run = repo.gregor(&["changelog", "--all"]);

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(run.stdout);
}

/// `main` released 1.0.0 and 1.1.0; `hotfix/1.0` released 1.0.1 from 1.0.0.
fn history_with_hotfix() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit_file("gregor.toml", CONFIG, "chore: set up gregor");
    repo.commit("feat: load single keys");
    repo.tag("v1.0.0");
    repo.commit("feat: batch loading");
    repo.tag("v1.1.0");
    repo.git(&["switch", "--quiet", "--create", "hotfix/1.0", "v1.0.0"]);
    repo.commit("fix: keep the key order");
    repo.tag("v1.0.1");
    repo.git(&["switch", "--quiet", "main"]);
    repo
}

#[test]
fn all_leaves_out_an_unmerged_hotfix_release() {
    let repo = history_with_hotfix();

    let run = repo.gregor(&["changelog", "--all"]);

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(run.stdout);
}

#[test]
fn all_and_since_after_merging_a_hotfix_follow_ancestry() {
    let repo = history_with_hotfix();
    repo.git(&["merge", "--quiet", "--no-ff", "--no-edit", "hotfix/1.0"]);

    let all = repo.gregor(&["changelog", "--all"]);
    let since = repo.gregor(&["changelog", "--since", "v1.1.0"]);

    assert_eq!(
        (
            all.code,
            all.stderr.as_str(),
            since.code,
            since.stderr.as_str()
        ),
        (0, "", 0, "")
    );
    // 1.1.0 keeps its range since 1.0.0: the merged 1.0.1 is not in its history.
    insta::assert_snapshot!("all_after_merging_a_hotfix", all.stdout);
    // 1.0.1 is not in v1.1.0's history, although its version is lower.
    insta::assert_snapshot!("since_after_merging_a_hotfix", since.stdout);
}

#[test]
fn tag_template_with_a_path_prefix() {
    let repo = TestRepo::new();
    repo.commit_file(
        "gregor.toml",
        "[release]\ntag-template = \"app/v{version}\"\n",
        "chore: set up gregor",
    );
    repo.commit("feat: load single keys");
    repo.tag("app/v1.0.0");
    repo.tag("v5.0.0");
    repo.commit("fix: keep the key order");
    repo.tag("app/v1.0.1");

    let all = repo.gregor(&["changelog", "--all"]);
    let since = repo.gregor(&["changelog", "--since", "app/v1.0.0"]);
    let foreign = repo.gregor(&["changelog", "--since", "v5.0.0"]);

    assert_eq!(
        (all.code, all.stderr.as_str(), foreign.stderr.as_str()),
        (
            0,
            "",
            "error: tag `v5.0.0` is not a release: it does not match the tag template \
             `app/v{version}`\n"
        )
    );
    insta::assert_snapshot!("tag_template_with_a_path_prefix_all", all.stdout);
    insta::assert_snapshot!("tag_template_with_a_path_prefix_since", since.stdout);
}

#[test]
fn since_an_unknown_or_unreachable_tag_is_an_error() {
    let repo = history_with_hotfix();
    repo.git(&["tag", "nightly"]);

    let runs = [
        repo.gregor(&["changelog", "--since", "v9.9.9"]),
        repo.gregor(&["changelog", "--since", "nightly"]),
        repo.gregor(&["changelog", "--since", "v1.0.1"]),
    ];

    let error = |message: &str| Run {
        code: 1,
        stdout: String::new(),
        stderr: format!("error: {message}\n"),
    };
    assert_eq!(
        runs,
        [
            error("tag `v9.9.9` does not exist"),
            error(
                "tag `nightly` is not a release: it does not match the tag template `v{version}`"
            ),
            error("release tag `v1.0.1` is not reachable from HEAD"),
        ]
    );
}

#[test]
fn warns_when_no_release_is_reachable() {
    let repo = TestRepo::new();
    repo.commit_file("gregor.toml", CONFIG, "chore: set up gregor");
    repo.git(&["switch", "--quiet", "--create", "side"]);
    repo.commit("feat: side work");
    repo.git(&["switch", "--quiet", "main"]);
    repo.commit("feat: load single keys");
    repo.tag("v1.0.0");
    repo.git(&["switch", "--quiet", "side"]);

    let run = repo.gregor(&["changelog", "--all"]);

    assert_eq!(
        run,
        Run {
            code: 0,
            stdout: String::new(),
            stderr: "warning: 1 tag(s) match the tag template, but none is reachable from HEAD; \
                     versions start over at release.initial-version\n\
                     No releases with notable changes are reachable from HEAD.\n"
                .into(),
        }
    );
}

#[test]
fn all_and_since_hide_releases_without_notable_changes() {
    let repo = TestRepo::new();
    repo.commit_file("gregor.toml", CONFIG, "chore: set up gregor");
    repo.commit("feat: load single keys");
    repo.tag("v1.0.0");
    repo.commit("docs: explain loading");
    repo.tag("v1.0.1");
    let feature = repo.git(&["rev-parse", "--short=7", "v1.0.0^{commit}"]);

    let all = repo.gregor(&["changelog", "--all"]);
    let since = repo.gregor(&["changelog", "--since", "v1.0.0"]);

    assert_eq!(
        [all, since],
        [
            Run {
                code: 0,
                stdout: format!(
                    "## 1.0.0 (2024-01-10)\n\n### Features\n\n* load single keys ({feature})\n"
                ),
                stderr: String::new(),
            },
            Run {
                code: 0,
                stdout: String::new(),
                stderr: "No releases with notable changes outside the history of `v1.0.0` are \
                         reachable from HEAD.\n"
                    .into(),
            },
        ]
    );
}

#[test]
fn a_repository_without_commits_is_an_error() {
    let repo = TestRepo::new();
    repo.write("gregor.toml", CONFIG);

    let run = repo.gregor(&["changelog", "--all"]);

    assert_eq!(
        run,
        Run {
            code: 1,
            stdout: String::new(),
            stderr: "error: the repository has no commits yet\n".into(),
        }
    );
}

#[test]
fn a_shallow_clone_is_an_error() {
    let origin = released_history();
    let clone = origin.shallow_clone();

    let run = clone.gregor(&["changelog", "--all"]);

    assert_eq!(
        run,
        Run {
            code: 1,
            stdout: String::new(),
            stderr: "error: the repository is a shallow clone; gregor needs the full history \
                     and all tags (run `git fetch --unshallow --tags`, or use \
                     `actions/checkout` with `fetch-depth: 0`)\n"
                .into(),
        }
    );
}

#[test]
fn since_shows_only_newer_releases() {
    let repo = released_history();

    let run = repo.gregor(&["changelog", "--since", "v1.0.0"]);

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(run.stdout);
}

#[test]
fn all_as_json() {
    let repo = released_history();

    let run = repo.gregor(&["changelog", "--all", "--output", "json"]);

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(run.stdout);
}

#[test]
fn without_flags_shows_the_next_release_of_the_channel() {
    let repo = released_history();
    repo.commit("feat(stream): stream results (#20)");

    let before = today();
    let run = repo.gregor(&["changelog", "--channel", "beta"]);
    let after = today();

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(redact_today(&run.stdout, &before, &after));
}

#[test]
fn without_flags_and_without_changes_says_there_is_nothing_to_release() {
    let repo = released_history();
    repo.commit("docs: typo");

    let run = repo.gregor(&["changelog"]);

    assert_eq!(
        run,
        Run {
            code: 0,
            stdout: String::new(),
            stderr: "Nothing to release in channel `stable`.\n".into(),
        }
    );
}

#[test]
fn ignores_foreign_tags_and_warns_about_invalid_versions_without_a_config_file() {
    let repo = TestRepo::new();
    repo.commit("feat: load single keys");
    repo.tag("v0.1.0");
    repo.tag("latest");
    repo.tag("v0.1");
    repo.tag("v0.2.0-SNAPSHOT");

    let run = repo.gregor(&["changelog", "--all"]);

    let root = repo.path().canonicalize().expect("canonical path");
    assert_eq!(
        run,
        Run {
            code: 0,
            stdout: format!(
                "## 0.1.0 (2024-01-08)\n\n### Features\n\n* load single keys ({})\n",
                repo.git(&["rev-parse", "--short=7", "HEAD"])
            ),
            stderr: format!(
                "warning: no gregor.toml in {}; using the default configuration\n\
                 warning: ignoring tag `v0.1`: it matches the tag template, but `0.1` is not \
                 `major.minor.patch` or `major.minor.patch-<channel>.<n>` with a configured channel\n\
                 warning: ignoring tag `v0.2.0-SNAPSHOT`: it matches the tag template, but \
                 `0.2.0-SNAPSHOT` is not `major.minor.patch` or `major.minor.patch-<channel>.<n>` \
                 with a configured channel\n",
                root.display()
            ),
        }
    );
}
