//! `gregor release` against real temporary repositories, a local bare `origin`, and a
//! mocked GitHub API.
//!
//! `origin` has a github.com fetch URL, which names the GitHub repository, and the bare
//! repository as push URL, where pushes and `ls-remote` go.

mod support;

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use support::{BareRepo, Run, TestRepo, redact_today, today};
use tempfile::TempDir;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const CONFIG: &str = r#"[release]
pre-release-channels = ["beta", "rc"]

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

/// No `[[files]]`: every release only tags `HEAD`.
const TAG_ONLY_CONFIG: &str = r#"[release]
pre-release-channels = ["beta", "rc"]
"#;

const PROPERTIES: &str = "group=com.acme\nversion=1.0.0\n";

/// A repository that released `v1.0.0` (tag only, no GitHub Release), its `origin`,
/// the mocked GitHub API, and a directory for `$GITHUB_OUTPUT`.
struct Fixture {
    repo: TestRepo,
    origin: BareRepo,
    github: MockServer,
    ci: TempDir,
}

/// What a release may change, locally and on `origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct State {
    head: String,
    tags: String,
    status: String,
    properties: String,
    origin_main: Option<String>,
    origin_tags: String,
}

impl Fixture {
    async fn new(config: &str) -> Self {
        let origin = BareRepo::new();
        let repo = TestRepo::new();
        repo.git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ]);
        repo.git(&["remote", "set-url", "--push", "origin", origin.path_str()]);
        repo.write("gradle.properties", PROPERTIES);
        repo.commit_file("gregor.toml", config, "chore: set up gregor");
        repo.tag("v1.0.0");

        let github = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/widget/releases"))
            .respond_with(|request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("JSON body");
                let tag = body["tag_name"].as_str().expect("tag_name").to_owned();
                ResponseTemplate::new(201).set_body_json(release_json(&tag))
            })
            .mount(&github)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("^/repos/acme/widget/releases/tags/"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "message": "Not Found",
            })))
            .mount(&github)
            .await;

        Self {
            repo,
            origin,
            github,
            ci: TempDir::new().expect("create temp dir"),
        }
    }

    /// Pushes `main` and all tags to `origin`.
    fn push(&self) {
        self.repo
            .git(&["push", "--quiet", "origin", "main", "--tags"]);
    }

    fn output_path(&self) -> PathBuf {
        self.ci.path().join("output")
    }

    /// `$GITHUB_OUTPUT`, `None` if nothing was written.
    fn outputs(&self) -> Option<String> {
        fs::read_to_string(self.output_path()).ok()
    }

    /// Runs `gregor release <args>` with a token and the mocked API.
    fn release(&self, args: &[&str]) -> Run {
        let uri = self.github.uri();
        self.release_with_env(
            args,
            &[
                ("GITHUB_TOKEN", OsStr::new("test-token")),
                ("GITHUB_API_URL", OsStr::new(&uri)),
            ],
        )
    }

    fn release_with_env(&self, args: &[&str], env: &[(&str, &OsStr)]) -> Run {
        let mut command = vec!["release"];
        command.extend(args);
        let output = self.output_path();
        let mut env = env.to_vec();
        env.push(("GITHUB_OUTPUT", output.as_os_str()));
        self.repo.gregor_with_env(&command, &env)
    }

    /// Bodies of the release creation requests, in order.
    async fn created_releases(&self) -> Vec<Value> {
        self.github
            .received_requests()
            .await
            .expect("recording")
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|request| serde_json::from_slice(&request.body).expect("JSON body"))
            .collect()
    }

    fn state(&self) -> State {
        State {
            head: self.repo.head(),
            tags: self.repo.git(&["tag", "--list"]),
            status: self.repo.git(&["status", "--porcelain"]),
            properties: self.repo.read("gradle.properties"),
            origin_main: self.origin.resolve("refs/heads/main"),
            origin_tags: self.origin.git(&["tag", "--list"]),
        }
    }

    fn commit_link(&self, revision: &str) -> String {
        let full = self.repo.git(&["rev-parse", revision]);
        format!(
            "([{}](https://github.com/acme/widget/commit/{full}))",
            &full[..7]
        )
    }
}

/// A release object as GitHub returns it (abridged).
fn release_json(tag: &str) -> Value {
    json!({
        "id": 1,
        "tag_name": tag,
        "name": tag,
        "html_url": format!("https://github.com/acme/widget/releases/tag/{tag}"),
    })
}

/// `body` with today's date (taken before and after the run) as `[today]`.
fn redact_body(mut release: Value, before: &str, after: &str) -> Value {
    if let Some(body) = release["body"].as_str() {
        release["body"] = Value::from(redact_today(body, before, after));
    }
    release
}

#[tokio::test]
async fn release_with_file_changes_commits_tags_pushes_and_publishes() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading (#12)");
    fixture.push();
    let planned = fixture.repo.head();

    let before = today();
    let run = fixture.release(&[
        "--channel",
        "rc",
        "--expect-sha",
        &planned,
        "--expect-version",
        "1.1.0-rc.1",
    ]);
    let after = today();

    let repo = &fixture.repo;
    let release = repo.head();
    let created: Vec<Value> = fixture
        .created_releases()
        .await
        .into_iter()
        .map(|release| redact_body(release, &before, &after))
        .collect();
    assert_eq!(
        (
            (run.code, run.stderr.as_str()),
            repo.git(&["rev-parse", "HEAD~1"]),
            repo.git(&["log", "-1", "--format=%B"]),
            repo.git(&["show", "--name-only", "--format=", "HEAD"]),
            repo.read("gradle.properties"),
            repo.git(&["cat-file", "-t", "v1.1.0-rc.1"]),
            repo.git(&["tag", "--list", "--format=%(contents)", "v1.1.0-rc.1"]),
            (
                fixture.origin.resolve("refs/heads/main"),
                fixture.origin.resolve("refs/tags/v1.1.0-rc.1"),
            ),
            repo.git(&["status", "--porcelain"]),
            created,
            fixture.outputs(),
        ),
        (
            (0, ""),
            planned.clone(),
            "chore(release): v1.1.0-rc.1\n\nGregor-Release: 1.1.0-rc.1".to_owned(),
            "gradle.properties".to_owned(),
            "group=com.acme\nversion=1.1.0-rc.1\n".to_owned(),
            "tag".to_owned(),
            "v1.1.0-rc.1".to_owned(),
            (Some(release.clone()), Some(release.clone())),
            String::new(),
            vec![json!({
                "tag_name": "v1.1.0-rc.1",
                "name": "v1.1.0-rc.1",
                "body": format!(
                    "## [1.1.0-rc.1](https://github.com/acme/widget/compare/v1.0.0...v1.1.0-rc.1) \
                     ([today])\n\n### Features\n\n\
                     * batch loading ([#12](https://github.com/acme/widget/pull/12)) {}\n",
                    fixture.commit_link("HEAD~1")
                ),
                "draft": false,
                "prerelease": true,
                "make_latest": "false",
            })],
            Some(format!(
                "release_created=true\nversion=1.1.0-rc.1\ntag=v1.1.0-rc.1\nchannel=rc\n\
                 prerelease=true\nsha={release}\n"
            )),
        )
    );
    insta::assert_snapshot!(
        redact_today(&run.stdout, &before, &after)
            .replace(&release, "[release]")
            .replace(&planned, "[planned]")
    );
}

#[tokio::test]
async fn without_file_changes_only_the_tag_is_pushed() {
    let fixture = Fixture::new(TAG_ONLY_CONFIG).await;
    fixture.push();
    fixture.repo.commit("fix: keep the key order");
    let head = fixture.repo.head();
    let uri = fixture.github.uri();

    let before = today();
    let run = fixture.release_with_env(
        &["--channel", "stable"],
        &[
            ("GH_TOKEN", OsStr::new("gh-token")),
            ("GITHUB_API_URL", OsStr::new(&uri)),
        ],
    );
    let after = today();

    let requests = fixture.github.received_requests().await.expect("recording");
    let authorization: Vec<&str> = requests
        .iter()
        .filter_map(|request| request.headers.get("authorization"))
        .filter_map(|value| value.to_str().ok())
        .collect();
    let created: Vec<Value> = fixture
        .created_releases()
        .await
        .into_iter()
        .map(|release| redact_body(release, &before, &after))
        .collect();
    assert_eq!(
        (
            run.code,
            run.stderr.as_str(),
            fixture.repo.head(),
            fixture.origin.resolve("refs/heads/main"),
            fixture.origin.resolve("refs/tags/v1.0.1"),
            authorization,
            created,
            fixture.outputs(),
        ),
        (
            0,
            "",
            head.clone(),
            Some(fixture.repo.git(&["rev-parse", "v1.0.0^{commit}"])),
            Some(head.clone()),
            vec!["Bearer gh-token"],
            vec![json!({
                "tag_name": "v1.0.1",
                "name": "v1.0.1",
                "body": format!(
                    "## [1.0.1](https://github.com/acme/widget/compare/v1.0.0...v1.0.1) \
                     ([today])\n\n### Bug Fixes\n\n* keep the key order {}\n",
                    fixture.commit_link("HEAD")
                ),
                "draft": false,
                "prerelease": false,
                "make_latest": "true",
            })],
            Some(format!(
                "release_created=true\nversion=1.0.1\ntag=v1.0.1\nchannel=stable\n\
                 prerelease=false\nsha={head}\n"
            )),
        )
    );
}

#[tokio::test]
async fn beta_rc_and_stable_bodies_follow_the_changelog_range() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading (#12)");
    fixture.push();

    let before = today();
    let mut runs = vec![fixture.release(&["--channel", "beta"])];
    fixture.repo.commit("fix: keep the key order (#13)");
    fixture.push();
    runs.push(fixture.release(&["--channel", "beta"]));
    runs.push(fixture.release(&["--channel", "rc"]));
    runs.push(fixture.release(&["--channel", "stable"]));
    let after = today();

    let created = fixture.created_releases().await;
    let flags: Vec<(i32, &Value, &Value, &Value)> = runs
        .iter()
        .zip(&created)
        .map(|(run, release)| {
            (
                run.code,
                &release["tag_name"],
                &release["prerelease"],
                &release["make_latest"],
            )
        })
        .collect();
    assert_eq!(
        (flags, fixture.repo.read("gradle.properties")),
        (
            vec![
                (0, &json!("v1.1.0-beta.1"), &json!(true), &json!("false")),
                (0, &json!("v1.1.0-beta.2"), &json!(true), &json!("false")),
                (0, &json!("v1.1.0-rc.1"), &json!(true), &json!("false")),
                (0, &json!("v1.1.0"), &json!(false), &json!("true")),
            ],
            "group=com.acme\nversion=1.1.0\n".to_owned()
        )
    );
    let hashes = regex::Regex::new("[0-9a-f]{40}").expect("regex");
    let short_hashes = regex::Regex::new(r"\[[0-9a-f]{7}\]").expect("regex");
    let bodies: Vec<String> = created
        .iter()
        .map(|release| {
            let body = redact_today(release["body"].as_str().expect("body"), &before, &after);
            let body = hashes.replace_all(&body, "[sha]");
            short_hashes.replace_all(&body, "[short]").into_owned()
        })
        .collect();
    insta::assert_snapshot!(bodies.join("\n---\n\n"));
}

#[tokio::test]
async fn a_hotfix_below_a_higher_stable_release_does_not_become_latest() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let minor = fixture.release(&["--channel", "stable"]);
    fixture
        .repo
        .git(&["switch", "--quiet", "--create", "hotfix/1.0", "v1.0.0"]);
    fixture.repo.commit("fix: keep the key order");
    fixture
        .repo
        .git(&["push", "--quiet", "origin", "hotfix/1.0"]);

    let hotfix = fixture.release(&["--channel", "stable"]);

    let created = fixture.created_releases().await;
    let flags: Vec<(&Value, &Value, &Value)> = created
        .iter()
        .map(|release| {
            (
                &release["tag_name"],
                &release["prerelease"],
                &release["make_latest"],
            )
        })
        .collect();
    assert_eq!(
        (
            minor.code,
            hotfix.code,
            hotfix.stderr.as_str(),
            flags,
            fixture.origin.resolve("refs/heads/hotfix/1.0"),
            fixture.origin.resolve("refs/tags/v1.0.1"),
            fixture.repo.read("gradle.properties"),
        ),
        (
            0,
            0,
            "",
            vec![
                (&json!("v1.1.0"), &json!(false), &json!("true")),
                (&json!("v1.0.1"), &json!(false), &json!("false")),
            ],
            Some(fixture.repo.head()),
            Some(fixture.repo.head()),
            "group=com.acme\nversion=1.0.1\n".to_owned(),
        )
    );
}

#[tokio::test]
async fn github_prerelease_channels_choose_the_releases_marked_as_pre_release() {
    let fixture = Fixture::new(
        r#"[release]
pre-release-channels = ["alpha", "beta", "rc"]
github-prerelease-channels = ["alpha", "beta"]

[[release.branches]]
pattern = "main"

[[release.branches]]
pattern = "hotfix/*"
max-bump = "patch"
"#,
    )
    .await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let minor = fixture.repo.head();
    let mut runs = vec![
        fixture.release(&["--channel", "beta"]),
        fixture.release(&["--channel", "rc"]),
        fixture.release(&["--channel", "stable"]),
    ];
    fixture
        .repo
        .git(&["switch", "--quiet", "--create", "hotfix/1.0", "v1.0.0"]);
    fixture.repo.commit("fix: keep the key order");
    fixture
        .repo
        .git(&["push", "--quiet", "origin", "hotfix/1.0"]);
    let hotfix = fixture.repo.head();
    runs.push(fixture.release(&["--channel", "rc"]));

    let created = fixture.created_releases().await;
    let flags: Vec<(i32, &Value, &Value, &Value)> = runs
        .iter()
        .zip(&created)
        .map(|(run, release)| {
            (
                run.code,
                &release["tag_name"],
                &release["prerelease"],
                &release["make_latest"],
            )
        })
        .collect();
    assert_eq!(
        (flags, fixture.outputs()),
        (
            vec![
                (0, &json!("v1.1.0-beta.1"), &json!(true), &json!("false")),
                (0, &json!("v1.1.0-rc.1"), &json!(false), &json!("true")),
                (0, &json!("v1.1.0"), &json!(false), &json!("true")),
                (0, &json!("v1.0.1-rc.1"), &json!(false), &json!("false")),
            ],
            Some(format!(
                "release_created=true\nversion=1.1.0-beta.1\ntag=v1.1.0-beta.1\nchannel=beta\n\
                 prerelease=true\nsha={minor}\n\
                 release_created=true\nversion=1.1.0-rc.1\ntag=v1.1.0-rc.1\nchannel=rc\n\
                 prerelease=false\nsha={minor}\n\
                 release_created=true\nversion=1.1.0\ntag=v1.1.0\nchannel=stable\n\
                 prerelease=false\nsha={minor}\n\
                 release_created=true\nversion=1.0.1-rc.1\ntag=v1.0.1-rc.1\nchannel=rc\n\
                 prerelease=false\nsha={hotfix}\n"
            )),
        )
    );
}

#[tokio::test]
async fn a_rejected_push_fails_and_undoes_the_local_release() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let planned = fixture.repo.head();
    fixture.repo.commit("fix: pushed concurrently");
    let concurrent = fixture.repo.head();
    fixture.repo.git(&["push", "--quiet", "origin", "main"]);
    fixture.repo.git(&["reset", "--quiet", "--hard", &planned]);
    let state = fixture.state();

    let run = fixture.release(&["--channel", "rc"]);

    assert_eq!(
        (
            run,
            fixture.state(),
            fixture.created_releases().await,
            fixture.outputs()
        ),
        (
            Run {
                code: 1,
                stdout: String::new(),
                stderr: "error: branch or tag moved on the remote; rerun the release\n\
                         HEAD:refs/heads/main [rejected] (non-fast-forward)\n\
                         refs/tags/v1.1.0-rc.1:refs/tags/v1.1.0-rc.1 [rejected] (atomic push failed)\n\
                         The local release changes were undone.\n"
                    .into(),
            },
            State {
                origin_main: Some(concurrent),
                ..state
            },
            vec![],
            None,
        )
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_remote_refusal_fails_and_undoes_the_local_release() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let hook = fixture.origin.path().join("hooks/pre-receive");
    fs::write(&hook, "#!/bin/sh\necho 'protected branch' >&2\nexit 1\n").expect("write hook");
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod hook");
    let state = fixture.state();

    let run = fixture.release(&["--channel", "rc"]);

    assert_eq!(
        (
            run,
            fixture.state(),
            fixture.created_releases().await,
            fixture.outputs()
        ),
        (
            Run {
                code: 1,
                stdout: String::new(),
                stderr: "error: the remote refused the push (branch protection?)\n\
                         HEAD:refs/heads/main [remote rejected] (pre-receive hook declined)\n\
                         refs/tags/v1.1.0-rc.1:refs/tags/v1.1.0-rc.1 [remote rejected] \
                         (pre-receive hook declined)\n\
                         The local release changes were undone.\n"
                    .into(),
            },
            state,
            vec![],
            None,
        )
    );
}

#[tokio::test]
async fn failed_preconditions_write_nothing() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let other = BareRepo::new();
    fixture
        .repo
        .git(&["remote", "add", "upstream", other.path_str()]);
    fixture.repo.git(&[
        "remote",
        "add",
        "mirror",
        "https://x-access-token:ghs_secret@gitlab.example/acme/widget.git",
    ]);
    let head = fixture.repo.head();
    let state = fixture.state();

    let runs = [
        fixture.release(&["--channel", "rc", "--expect-sha", "0123456789abcdef"]),
        fixture.release(&["--channel", "rc", "--expect-version", "1.1.0"]),
        fixture.release_with_env(&["--channel", "rc"], &[]),
        fixture.release(&["--channel", "rc", "--remote", "upstream"]),
        fixture.release(&["--channel", "rc", "--remote", "nowhere"]),
        fixture.release(&["--channel", "rc", "--remote", "mirror"]),
        fixture.release(&["--channel", "nightly"]),
    ];
    fixture.repo.write("notes.txt", "draft\n");
    let dirty = fixture.release(&["--channel", "rc"]);
    fs::remove_file(fixture.repo.path().join("notes.txt")).expect("remove file");

    let error = |message: &str| Run {
        code: 1,
        stdout: String::new(),
        stderr: format!("error: {message}\n"),
    };
    assert_eq!(
        (
            runs,
            dirty,
            fixture.state(),
            fixture.created_releases().await,
            fixture.outputs()
        ),
        (
            [
                error(&format!(
                    "HEAD is {head}, but --expect-sha is 0123456789abcdef; the branch moved \
                     since the plan"
                )),
                error("--expect-version is 1.1.0, but the release would be 1.1.0-rc.1"),
                error(
                    "creating the GitHub Release needs an API token; set GITHUB_TOKEN (or \
                     GH_TOKEN)"
                ),
                error(&format!(
                    "remote `upstream` ({}) is not a GitHub repository; gregor release \
                     creates GitHub Releases",
                    other.path_str()
                )),
                error("there is no remote `nowhere` to release to"),
                error(
                    "remote `mirror` (https://***@gitlab.example/acme/widget.git) is not a \
                     GitHub repository; gregor release creates GitHub Releases"
                ),
                error("unknown channel `nightly`; configured channels: beta, rc, stable"),
            ],
            error(
                "the working tree has uncommitted or untracked changes; gregor releases only \
                 from a clean checkout"
            ),
            state,
            vec![],
            None,
        )
    );
}

#[tokio::test]
async fn dry_run_checks_everything_and_writes_nothing() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let head = fixture.repo.head();
    let state = fixture.state();

    let before = today();
    let run = fixture.release(&[
        "--channel",
        "rc",
        "--dry-run",
        "--expect-sha",
        &head,
        "--expect-version",
        "1.1.0-rc.1",
    ]);
    let after = today();

    let requests = fixture.github.received_requests().await.expect("recording");
    assert_eq!(
        (
            run.code,
            run.stderr.as_str(),
            fixture.state(),
            requests.len(),
            fixture.outputs()
        ),
        (0, "", state, 0, None)
    );
    insta::assert_snapshot!(redact_today(&run.stdout, &before, &after));
}

#[tokio::test]
async fn nothing_to_release_fails_only_with_fail_if_empty() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("docs: explain loading");
    fixture.push();

    let quiet = fixture.release(&["--channel", "stable"]);
    let outputs = fixture.outputs();
    let failing = fixture.release(&["--channel", "stable", "--fail-if-empty"]);

    assert_eq!(
        (quiet, outputs, failing),
        (
            Run {
                code: 0,
                stdout: "Nothing to release in channel `stable`.\n".into(),
                stderr: String::new(),
            },
            Some("release_created=false\nchannel=stable\n".to_owned()),
            Run {
                code: 1,
                stdout: String::new(),
                stderr: "error: nothing to release in channel `stable` (--fail-if-empty)\n".into(),
            },
        )
    );
}

#[tokio::test]
async fn a_release_whose_github_release_failed_resumes_from_the_planned_commit() {
    let fixture = Fixture::new(CONFIG).await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/widget/releases"))
        .respond_with(ResponseTemplate::new(502).set_body_json(json!({
            "message": "Server Error",
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fixture.github)
        .await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let planned = fixture.repo.head();
    let failed = fixture.release(&["--channel", "rc"]);
    let failed_outputs = fixture.outputs().unwrap_or_default();
    let release = fixture.repo.head();
    // A rerun of a CI job that checks out the planned commit instead of the branch.
    fixture.repo.git(&["reset", "--quiet", "--hard", &planned]);

    let before = today();
    let resumed = fixture.release(&[
        "--channel",
        "rc",
        "--expect-sha",
        &planned,
        "--expect-version",
        "1.1.0-rc.1",
    ]);
    let after = today();

    let tags: Vec<Value> = fixture
        .created_releases()
        .await
        .iter()
        .map(|release| release["tag_name"].clone())
        .collect();
    assert_eq!(
        (
            failed,
            resumed.code,
            resumed.stderr.as_str(),
            fixture.repo.head(),
            fixture.repo.git(&["status", "--porcelain"]),
            fixture.origin.resolve("refs/heads/main"),
            tags,
            fixture.outputs(),
        ),
        (
            Run {
                code: 1,
                stdout: String::new(),
                stderr: "error: pushed `v1.1.0-rc.1`, but creating its GitHub Release failed; \
                         rerun `gregor release` to create it: API request failed: cannot \
                         create release `v1.1.0-rc.1`: HTTP 502 Bad Gateway: Server Error\n"
                    .into(),
            },
            0,
            "",
            release.clone(),
            String::new(),
            Some(release.clone()),
            vec![json!("v1.1.0-rc.1"), json!("v1.1.0-rc.1")],
            Some(format!(
                "{failed_outputs}release_created=true\nversion=1.1.0-rc.1\ntag=v1.1.0-rc.1\n\
                 channel=rc\nprerelease=true\nsha={release}\n"
            )),
        )
    );
    insta::assert_snapshot!(
        redact_today(&resumed.stdout, &before, &after)
            .replace(&release, "[release]")
            .replace(&release[..7], "[release]")
    );
    assert_eq!(
        failed_outputs,
        format!(
            "release_created=false\nversion=1.1.0-rc.1\ntag=v1.1.0-rc.1\nchannel=rc\n\
             prerelease=true\nsha={release}\n"
        )
    );
}

#[tokio::test]
async fn a_rerun_on_the_branch_accepts_the_planned_commit_as_the_release_commit_parent() {
    let fixture = Fixture::new(CONFIG).await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/widget/releases"))
        .respond_with(ResponseTemplate::new(502).set_body_json(json!({
            "message": "Server Error",
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fixture.github)
        .await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let planned = fixture.repo.head();
    let failed = fixture.release(&["--channel", "rc"]);
    let release = fixture.repo.head();

    let resumed = fixture.release(&[
        "--channel",
        "rc",
        "--expect-sha",
        &planned,
        "--expect-version",
        "1.1.0-rc.1",
    ]);

    assert_eq!(
        (
            failed.code,
            resumed.code,
            resumed.stderr.as_str(),
            resumed.stdout.lines().skip(8).take(3).collect::<Vec<_>>(),
            fixture.repo.head(),
            fixture.created_releases().await.len(),
        ),
        (
            1,
            0,
            "",
            vec![
                "",
                "Steps:",
                "  1. create GitHub Release `v1.1.0-rc.1` (prerelease, not latest)"
            ],
            release,
            2,
        )
    );
}

#[tokio::test]
async fn a_push_that_fails_after_reaching_the_remote_still_publishes() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    // A second push URL that fails makes `git push` fail after the first one went through.
    let missing = fixture.ci.path().join("missing.git");
    fixture.repo.git(&[
        "remote",
        "set-url",
        "--add",
        "--push",
        "origin",
        &missing.display().to_string(),
    ]);

    let run = fixture.release(&["--channel", "rc"]);

    let release = fixture.repo.head();
    assert_eq!(
        (
            run.code,
            run.stderr.as_str(),
            fixture.origin.resolve("refs/heads/main"),
            fixture.origin.resolve("refs/tags/v1.1.0-rc.1"),
            fixture.created_releases().await.len(),
        ),
        (0, "", Some(release.clone()), Some(release), 1)
    );
}

#[tokio::test]
async fn a_push_with_unknown_outcome_keeps_the_local_release() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let planned = fixture.repo.head();
    let missing = fixture.ci.path().join("missing.git");
    fixture.repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        &missing.display().to_string(),
    ]);

    let run = fixture.release(&["--channel", "rc"]);

    let release = fixture.repo.head();
    assert_eq!(
        (
            run.code,
            run.stdout.as_str(),
            fixture.repo.git(&["rev-parse", "HEAD~1"]),
            fixture.repo.git(&["rev-parse", "v1.1.0-rc.1^{commit}"]),
            fixture.origin.resolve("refs/tags/v1.1.0-rc.1"),
            fixture.created_releases().await.len(),
        ),
        (1, "", planned.clone(), release, None, 0)
    );
    insta::assert_snapshot!(
        run.stderr
            .replace(&missing.display().to_string(), "[missing]")
            .replace(&planned, "[planned]")
    );
}

#[tokio::test]
async fn a_pushed_tag_without_github_release_at_head_gets_its_release() {
    let fixture = Fixture::new(TAG_ONLY_CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.repo.tag("v1.1.0-beta.1");
    fixture.push();
    let head = fixture.repo.head();

    let run = fixture.release(&["--channel", "beta"]);

    let created: Vec<(Value, Value, Value)> = fixture
        .created_releases()
        .await
        .iter()
        .map(|release| {
            (
                release["tag_name"].clone(),
                release["prerelease"].clone(),
                release["body"].clone(),
            )
        })
        .collect();
    assert_eq!(
        (run.code, run.stderr.as_str(), created, fixture.outputs()),
        (
            0,
            "",
            vec![(
                json!("v1.1.0-beta.1"),
                json!(true),
                json!(format!(
                    "## [1.1.0-beta.1](https://github.com/acme/widget/compare/v1.0.0...v1.1.0-beta.1) \
                     ({})\n\n### Features\n\n* batch loading {}\n",
                    fixture.repo.git(&["log", "-1", "--format=%cs"]),
                    fixture.commit_link("HEAD")
                )),
            )],
            Some(format!(
                "release_created=true\nversion=1.1.0-beta.1\ntag=v1.1.0-beta.1\nchannel=beta\n\
                 prerelease=true\nsha={head}\n"
            )),
        )
    );
}

#[tokio::test]
async fn an_existing_github_release_is_reported_as_already_released() {
    let fixture = Fixture::new(TAG_ONLY_CONFIG).await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/widget/releases/tags/v1.1.0-beta.1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(release_json("v1.1.0-beta.1")))
        .with_priority(1)
        .mount(&fixture.github)
        .await;
    fixture.repo.commit("feat: batch loading");
    fixture.repo.tag("v1.1.0-beta.1");
    fixture.push();
    let head = fixture.repo.head();

    let run = fixture.release(&["--channel", "beta"]);

    assert_eq!(
        (
            run.code,
            run.stderr.as_str(),
            run.stdout.lines().take(10).collect::<Vec<_>>(),
            fixture.created_releases().await,
            fixture.outputs(),
        ),
        (
            0,
            "",
            vec![
                "Status:          already released",
                "Version:         1.1.0-beta.1",
                "Tag:             v1.1.0-beta.1",
                "Channel:         beta",
                "Prerelease:      yes",
                "Latest:          no",
                &format!("Commit:          {head}"),
                "GitHub Release:  https://github.com/acme/widget/releases/tag/v1.1.0-beta.1",
                "",
                "Release entry:",
            ],
            vec![],
            Some(format!(
                "release_created=false\nversion=1.1.0-beta.1\ntag=v1.1.0-beta.1\nchannel=beta\n\
                 prerelease=true\nsha={head}\n"
            )),
        )
    );
}

#[tokio::test]
async fn an_interrupted_tag_only_release_is_pushed_and_published() {
    let fixture = Fixture::new(TAG_ONLY_CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    fixture.repo.tag("v1.1.0-beta.1");
    let head = fixture.repo.head();

    let run = fixture.release(&["--channel", "beta"]);

    let tags: Vec<Value> = fixture
        .created_releases()
        .await
        .iter()
        .map(|release| release["tag_name"].clone())
        .collect();
    assert_eq!(
        (
            run.code,
            run.stderr.as_str(),
            run.stdout.lines().skip(8).take(4).collect::<Vec<_>>(),
            fixture.origin.resolve("refs/heads/main"),
            fixture.origin.resolve("refs/tags/v1.1.0-beta.1"),
            tags,
        ),
        (
            0,
            "",
            vec![
                "",
                "Steps:",
                "  1. push `v1.1.0-beta.1` to `origin`",
                "  2. create GitHub Release `v1.1.0-beta.1` (prerelease, not latest)",
            ],
            Some(head.clone()),
            Some(head),
            vec![json!("v1.1.0-beta.1")],
        )
    );
}

#[tokio::test]
async fn an_interrupted_release_commit_is_pushed_and_published() {
    let fixture = Fixture::new(CONFIG).await;
    fixture.repo.commit("feat: batch loading");
    fixture.push();
    let planned = fixture.repo.head();
    // What a release left behind when it stopped between tagging and pushing.
    fixture.repo.commit_file(
        "gradle.properties",
        "group=com.acme\nversion=1.1.0-rc.1\n",
        "chore(release): v1.1.0-rc.1\n\nGregor-Release: 1.1.0-rc.1",
    );
    fixture.repo.tag("v1.1.0-rc.1");
    let release = fixture.repo.head();

    let run = fixture.release(&["--channel", "rc", "--expect-sha", &planned]);

    assert_eq!(
        (
            run.code,
            run.stderr.as_str(),
            run.stdout.lines().skip(8).take(4).collect::<Vec<_>>(),
            fixture.origin.resolve("refs/heads/main"),
            fixture.origin.resolve("refs/tags/v1.1.0-rc.1"),
            fixture.created_releases().await.len(),
            fixture.outputs(),
        ),
        (
            0,
            "",
            vec![
                "",
                "Steps:",
                "  1. push `main` and `v1.1.0-rc.1` to `origin` atomically",
                "  2. create GitHub Release `v1.1.0-rc.1` (prerelease, not latest)",
            ],
            Some(release.clone()),
            Some(release.clone()),
            1,
            Some(format!(
                "release_created=true\nversion=1.1.0-rc.1\ntag=v1.1.0-rc.1\nchannel=rc\n\
                 prerelease=true\nsha={release}\n"
            )),
        )
    );
}

#[tokio::test]
async fn a_release_tag_that_gregor_cannot_push_is_an_error_with_instructions() {
    let fixture = Fixture::new(TAG_ONLY_CONFIG).await;
    fixture.push();
    fixture.repo.commit("feat: batch loading");
    fixture.repo.commit("fix: keep the key order");
    fixture.repo.tag("v1.1.0-beta.1");
    let state = fixture.state();

    let run = fixture.release(&["--channel", "beta"]);

    assert_eq!(
        (run, fixture.state(), fixture.created_releases().await),
        (
            Run {
                code: 1,
                stdout: String::new(),
                stderr: "error: release tag `v1.1.0-beta.1` is at HEAD but not on `origin`, and \
                         HEAD is neither `origin`'s `main` nor a release commit directly on top \
                         of it, so gregor cannot finish it. Push it yourself (`git push --atomic \
                         origin HEAD:refs/heads/main refs/tags/v1.1.0-beta.1`) or drop it (`git \
                         tag --delete v1.1.0-beta.1`, plus `git reset --keep HEAD~1` if HEAD is \
                         its release commit)\n"
                    .into(),
            },
            state,
            vec![],
        )
    );
}
