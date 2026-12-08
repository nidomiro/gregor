//! `gregor bump` against real temporary repositories.

mod support;

use pretty_assertions::assert_eq;
use support::{Run, TestRepo};

const CONFIG: &str = r#"[[files]]
path = "gradle.properties"
kind = "properties"
key = "version"

[[files]]
path = "README.md"
kind = "markers"
channels = ["stable"]
"#;

const README: &str = "# Widget

Current version: 1.0.0 <!-- gregor:version -->

<!-- gregor:start -->
```kotlin
implementation(\"com.acme:widget:1.0.0\")
```
<!-- gregor:end -->
";

fn released_1_0_0() -> TestRepo {
    let repo = TestRepo::new();
    repo.write("gradle.properties", "group=com.acme\nversion=1.0.0\n");
    repo.write("README.md", README);
    repo.commit_file("gregor.toml", CONFIG, "chore: set up gregor");
    repo.tag("v1.0.0");
    repo
}

#[test]
fn pre_release_updates_only_files_for_all_channels() {
    let repo = released_1_0_0();
    repo.commit("feat: batch loading");
    let head = repo.head();

    let run = repo.gregor(&["bump", "--channel", "rc"]);

    assert_eq!(
        (
            run,
            repo.read("gradle.properties"),
            repo.read("README.md"),
            repo.head(),
            repo.git(&["tag", "--list"]),
        ),
        (
            Run {
                code: 0,
                stdout: "Updated files to 1.1.0-rc.1:\n  gradle.properties\n".into(),
                stderr: String::new(),
            },
            "group=com.acme\nversion=1.1.0-rc.1\n".to_owned(),
            README.to_owned(),
            head,
            "v1.0.0".to_owned(),
        )
    );
}

#[test]
fn stable_release_also_updates_stable_only_files() {
    let repo = released_1_0_0();
    repo.commit("fix: keep the key order");

    let run = repo.gregor(&["bump"]);

    assert_eq!(
        (run, repo.read("gradle.properties"), repo.read("README.md")),
        (
            Run {
                code: 0,
                stdout: "Updated files to 1.0.1:\n  gradle.properties\n  README.md\n".into(),
                stderr: String::new(),
            },
            "group=com.acme\nversion=1.0.1\n".to_owned(),
            README.replace("1.0.0", "1.0.1"),
        )
    );
}

#[test]
fn json_output_lists_the_written_files() {
    let repo = released_1_0_0();
    repo.commit("feat: batch loading");

    let run = repo.gregor(&["bump", "--channel", "beta", "--output", "json"]);

    let json: serde_json::Value = serde_json::from_str(&run.stdout).expect("JSON output");
    assert_eq!(
        (run.code, json),
        (
            0,
            serde_json::json!({
                "release_planned": true,
                "channel": "beta",
                "version": "1.1.0-beta.1",
                "tag": "v1.1.0-beta.1",
                "files": ["gradle.properties"]
            })
        )
    );
}

#[test]
fn nothing_to_release_writes_nothing() {
    let repo = released_1_0_0();
    repo.commit("docs: typo");

    let run = repo.gregor(&["bump"]);

    assert_eq!(
        (run, repo.git(&["status", "--porcelain"])),
        (
            Run {
                code: 0,
                stdout: "Nothing to release in channel `stable`.\n".into(),
                stderr: String::new(),
            },
            String::new(),
        )
    );
}

#[test]
fn branch_not_allowed_writes_nothing() {
    let repo = released_1_0_0();
    repo.git(&["switch", "--quiet", "--create", "feature/batch"]);
    repo.commit("feat: batch loading");

    let run = repo.gregor(&["bump"]);

    assert_eq!(
        (run, repo.git(&["status", "--porcelain"])),
        (
            Run {
                code: 1,
                stdout: String::new(),
                stderr: "error: branch `feature/batch` does not match any of release.branches \
                         (`main`)\n"
                    .into(),
            },
            String::new(),
        )
    );
}
