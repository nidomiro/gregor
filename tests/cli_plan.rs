//! `gregor plan` against real temporary repositories.

mod support;

use pretty_assertions::assert_eq;
use support::{Run, TestRepo, redact_today, today};

const CONFIG: &str = r#"[release]
pre-release-channels = ["alpha", "beta", "rc"]

[[release.branches]]
pattern = "main"

[[release.branches]]
pattern = "hotfix/*"
max-bump = "patch"

[[files]]
path = "gradle.properties"
kind = "properties"
key = "version"
"#;

/// Released 1.0.0 and 1.1.0, then new work on `main` for the next version line.
fn fresh_line() -> TestRepo {
    let repo = TestRepo::new();
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/acme/widget.git",
    ]);
    repo.write("gradle.properties", "group=com.acme\nversion=1.0.0\n");
    repo.commit_file("gregor.toml", CONFIG, "chore: set up gregor");
    repo.tag("v1.0.0");
    repo.commit("feat: batch loading");
    repo.commit_file(
        "gradle.properties",
        "group=com.acme\nversion=1.1.0\n",
        "chore: release 1.1.0\n\nGregor-Release: 1.1.0",
    );
    repo.tag("v1.1.0");
    repo.commit("feat(stream): stream results (#20)");
    repo.commit("WIP");
    repo.commit("fix(stream): flush on close (#21)");
    repo
}

#[test]
fn plan_rc_on_a_fresh_line() {
    let repo = fresh_line();

    let before = today();
    let run = repo.gregor(&["plan", "--channel", "rc"]);
    let after = today();

    let head = repo.head();
    let wip = repo.git(&["rev-parse", "--short=7", "HEAD~1"]);
    assert_eq!(
        (run.code, run.stderr),
        (
            0,
            format!(
                "warning: commit {wip} is not a Conventional Commit and is left out of \
                 version and changelog: WIP\n"
            )
        )
    );
    insta::assert_snapshot!(redact_today(&run.stdout, &before, &after).replace(&head, "[head]"));
}

#[test]
fn plan_as_json() {
    let repo = fresh_line();

    let before = today();
    let run = repo.gregor(&["plan", "--channel", "rc", "--output", "json"]);
    let after = today();

    assert_eq!(run.code, 0);
    insta::assert_snapshot!(
        redact_today(&run.stdout, &before, &after).replace(&repo.head(), "[head]")
    );
}

#[test]
fn release_as_sets_the_version() {
    let repo = fresh_line();

    let run = repo.gregor(&["plan", "--release-as", "2.0.0", "--output", "json"]);

    let json: serde_json::Value = serde_json::from_str(&run.stdout).expect("JSON output");
    assert_eq!(
        (
            run.code,
            &json["release"]["version"],
            &json["release"]["tag"]
        ),
        (0, &serde_json::json!("2.0.0"), &serde_json::json!("v2.0.0"))
    );
}

#[test]
fn nothing_to_release() {
    let repo = fresh_line();
    repo.git(&["reset", "--quiet", "--hard", "v1.1.0"]);
    repo.commit("docs: typo");

    let run = repo.gregor(&["plan"]);

    assert_eq!(
        run,
        Run {
            code: 0,
            stdout: "Nothing to release in channel `stable`.\n".into(),
            stderr: String::new(),
        }
    );
}

#[test]
fn planner_and_branch_errors_fail_with_a_message() {
    let repo = fresh_line();
    let unknown_channel = repo.gregor(&["plan", "--channel", "nightly"]);
    let bad_release_as = repo.gregor(&["plan", "--release-as", "1.0.5"]);
    repo.git(&["switch", "--quiet", "--create", "feature/stream"]);
    let feature_branch = repo.gregor(&["plan"]);
    repo.git(&["switch", "--quiet", "--create", "hotfix/1.1"]);
    let hotfix_branch = repo.gregor(&["plan"]);
    repo.git(&["switch", "--quiet", "--detach", "main"]);
    let detached = repo.gregor(&["plan"]);

    let error = |message: &str| Run {
        code: 1,
        stdout: String::new(),
        stderr: format!("error: {message}\n"),
    };
    assert_eq!(
        [
            unknown_channel,
            bad_release_as,
            feature_branch,
            hotfix_branch,
            detached
        ],
        [
            error("unknown channel `nightly`; configured channels: alpha, beta, rc, stable"),
            error("Release-As 1.0.5 must be greater than the latest reachable release 1.1.0"),
            error(
                "branch `feature/stream` does not match any of release.branches (`main`, `hotfix/*`)"
            ),
            error("the commits require a minor bump, but this branch allows at most patch"),
            error(
                "HEAD is detached; releases are only made from a branch matching \
                 release.branches (`main`, `hotfix/*`)"
            ),
        ]
    );
}

#[test]
fn writes_github_actions_outputs_and_job_summary() {
    let repo = fresh_line();
    let ci = tempfile::TempDir::new().expect("create temp dir");
    let output = ci.path().join("output");
    let summary = ci.path().join("summary");

    let before = today();
    let run = repo.gregor_with_env(
        &["plan", "--channel", "rc"],
        &[
            ("GITHUB_OUTPUT", output.as_os_str()),
            ("GITHUB_STEP_SUMMARY", summary.as_os_str()),
        ],
    );
    let after = today();

    let head = repo.head();
    assert_eq!(
        (run.code, std::fs::read_to_string(&output).expect("outputs")),
        (
            0,
            format!("release_planned=true\nversion=1.2.0-rc.1\ntag=v1.2.0-rc.1\nsha={head}\n")
        )
    );
    let summary = std::fs::read_to_string(&summary).expect("summary");
    insta::assert_snapshot!(redact_today(&summary, &before, &after).replace(&head, "[head]"));
}

#[test]
fn github_actions_outputs_when_nothing_is_planned() {
    let repo = fresh_line();
    repo.git(&["reset", "--quiet", "--hard", "v1.1.0"]);
    repo.commit("docs: typo");
    let ci = tempfile::TempDir::new().expect("create temp dir");
    let output = ci.path().join("output");
    let summary = ci.path().join("summary");

    let run = repo.gregor_with_env(
        &["plan"],
        &[
            ("GITHUB_OUTPUT", output.as_os_str()),
            ("GITHUB_STEP_SUMMARY", summary.as_os_str()),
        ],
    );

    assert_eq!(
        (
            run.code,
            std::fs::read_to_string(&output).expect("outputs"),
            std::fs::read_to_string(&summary).expect("summary")
        ),
        (
            0,
            "release_planned=false\n".to_owned(),
            "# Release plan\n\nNothing to release in channel `stable`.\n".to_owned()
        )
    );
}

#[test]
fn fail_if_empty_exits_with_1_after_writing_the_outputs() {
    let repo = fresh_line();
    repo.git(&["reset", "--quiet", "--hard", "v1.1.0"]);
    repo.commit("docs: typo");
    let ci = tempfile::TempDir::new().expect("create temp dir");
    let output = ci.path().join("output");

    let run = repo.gregor_with_env(
        &["plan", "--fail-if-empty"],
        &[("GITHUB_OUTPUT", output.as_os_str())],
    );

    assert_eq!(
        (run, std::fs::read_to_string(&output).expect("outputs")),
        (
            Run {
                code: 1,
                stdout: String::new(),
                stderr: "error: nothing to release in channel `stable` (--fail-if-empty)\n".into(),
            },
            "release_planned=false\n".to_owned()
        )
    );
}

#[test]
fn a_release_tagged_at_head_is_planned_instead_of_a_new_one() {
    let repo = fresh_line();
    repo.git(&["reset", "--quiet", "--hard", "v1.1.0"]);
    let ci = tempfile::TempDir::new().expect("create temp dir");
    let output = ci.path().join("output");

    let run = repo.gregor_with_env(&["plan"], &[("GITHUB_OUTPUT", output.as_os_str())]);

    let head = repo.head();
    assert_eq!(
        (
            run.code,
            run.stderr,
            std::fs::read_to_string(&output).expect("outputs")
        ),
        (
            0,
            String::new(),
            format!("release_planned=true\nversion=1.1.0\ntag=v1.1.0\nsha={head}\n")
        )
    );
    insta::assert_snapshot!(run.stdout.replace(&head, "[head]"));
}

#[test]
fn the_first_matching_branch_pattern_applies() {
    let repo = TestRepo::new();
    repo.commit_file(
        "gregor.toml",
        r#"[[release.branches]]
pattern = "main"

[[release.branches]]
pattern = "release/*"
max-bump = "patch"

[[release.branches]]
pattern = "release/**"
"#,
        "chore: set up gregor",
    );
    repo.tag("v1.0.0");
    repo.git(&["switch", "--quiet", "--create", "release/1.0"]);
    repo.commit("feat: batch loading");
    let first_match = repo.gregor(&["plan"]);
    repo.git(&["switch", "--quiet", "--create", "release/team/1.0"]);
    let nested = repo.gregor(&["plan"]);

    assert_eq!(
        (first_match, nested.code, nested.stdout.lines().next()),
        (
            Run {
                code: 1,
                stdout: String::new(),
                stderr: "error: the commits require a minor bump, but this branch allows at \
                         most patch\n"
                    .into(),
            },
            0,
            Some("Version:         1.1.0")
        )
    );
}
