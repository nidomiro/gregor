//! `gregor changelog` against real temporary repositories.

mod support;

use pretty_assertions::assert_eq;
use support::{Run, TestRepo, today};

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
fn all_shows_pre_releases_of_a_line_that_is_not_stable_yet() {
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
fn since_shows_only_newer_releases() {
    let repo = released_history();

    let run = repo.gregor(&["changelog", "--since", "v1.0.0"]);

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(run.stdout);
}

#[test]
fn since_an_unknown_or_unreachable_tag_is_an_error() {
    let repo = released_history();
    repo.git(&["switch", "--quiet", "--create", "hotfix/1.0", "v1.0.0"]);
    repo.commit("fix: hotfix");
    repo.tag("v1.0.1");
    repo.git(&["switch", "--quiet", "main"]);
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
            error("`v9.9.9` is not a release tag: no tag of that name matches the tag template"),
            error("`nightly` is not a release tag: no tag of that name matches the tag template"),
            error("release tag `v1.0.1` is not reachable from HEAD"),
        ]
    );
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

    let run = repo.gregor(&["changelog", "--channel", "beta"]);

    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    insta::assert_snapshot!(run.stdout.replace(&today(), "[today]"));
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
