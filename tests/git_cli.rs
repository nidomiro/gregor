//! `GitCli` against real temporary repositories.
//!
//! Every git process, whether started by the helpers below or by `GitCli`, runs without
//! user or system config. Identity, signing, and hook settings live in each test
//! repository's local `.git/config`.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gregor::commits::{CommitId, RawCommit};
use gregor::git::{GitCli, GitError, PushOutcome, PushRejection, Repo, Tag};
use pretty_assertions::assert_eq;
use tempfile::TempDir;

/// Variables that would point git at another repository.
const REPOSITORY_ENV: [&str; 3] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"];

/// Applies the isolation every test git process needs.
fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C");
    for key in REPOSITORY_ENV {
        command.env_remove(key);
    }
    command
}

/// `GitCli` for `path` with the same isolation as [`isolated`].
fn isolated_cli(path: &Path) -> GitCli {
    let mut cli = GitCli::discover(path)
        .expect("discover test repo")
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1")
        .with_env("LC_ALL", "C");
    for key in REPOSITORY_ENV {
        cli = cli.without_env(key);
    }
    cli
}

/// A temporary repository plus a fake clock, so commit dates (and thus ids and log order)
/// are deterministic.
struct TestRepo {
    dir: TempDir,
    clock: Cell<u64>,
}

impl TestRepo {
    /// Non-bare repository on branch `main` with local identity, no signing, no hooks.
    fn new() -> Self {
        let repo = Self::empty();
        repo.git(&["init", "--quiet", "--initial-branch=main"]);
        repo.configure();
        repo
    }

    /// Bare repository with `main` as its default branch.
    fn bare() -> Self {
        let repo = Self::empty();
        repo.git(&["init", "--quiet", "--bare", "--initial-branch=main"]);
        repo
    }

    /// Clone of `origin`, configured like [`TestRepo::new`].
    fn clone_of(origin: &TestRepo) -> Self {
        let repo = Self::empty();
        repo.git(&["clone", "--quiet", origin.path_str(), "."]);
        repo.configure();
        repo
    }

    fn empty() -> Self {
        Self {
            dir: TempDir::new().expect("create temp dir"),
            clock: Cell::new(0),
        }
    }

    fn configure(&self) {
        self.git(&["config", "user.name", "Test User"]);
        self.git(&["config", "user.email", "test@example.com"]);
        self.git(&["config", "commit.gpgsign", "false"]);
        self.git(&["config", "tag.gpgsign", "false"]);
        self.git(&["config", "core.hooksPath", "/dev/null"]);
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn path_str(&self) -> &str {
        self.path().to_str().expect("UTF-8 temp path")
    }

    fn cli(&self) -> GitCli {
        isolated_cli(self.path())
    }

    /// Runs git isolated from user and system config; returns trimmed stdout.
    fn git(&self, args: &[&str]) -> String {
        let tick = self.clock.get() + 1;
        self.clock.set(tick);
        let date = format!("@{} +0000", 1_700_000_000 + tick * 60);
        let output = isolated(Command::new("git").arg("-C").arg(self.path()).args(args))
            .env("GIT_AUTHOR_NAME", "Test User")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test User")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("UTF-8 output")
            .trim_end()
            .to_owned()
    }

    fn commit(&self, message: &str) -> CommitId {
        self.git(&["commit", "--quiet", "--allow-empty", "--message", message]);
        self.rev_parse("HEAD")
    }

    fn rev_parse(&self, revision: &str) -> CommitId {
        CommitId(self.git(&["rev-parse", "--verify", revision]))
    }

    /// `Some(commit)` the ref resolves to (peeled), `None` if it does not exist.
    fn resolve(&self, reference: &str) -> Option<CommitId> {
        let output = isolated(
            Command::new("git")
                .arg("-C")
                .arg(self.path())
                .args(["rev-parse", "--verify", "--quiet"])
                .arg(format!("{reference}^{{commit}}")),
        )
        .output()
        .expect("run git");
        output.status.success().then(|| {
            CommitId(
                String::from_utf8(output.stdout)
                    .expect("UTF-8 output")
                    .trim_end()
                    .to_owned(),
            )
        })
    }
}

#[test]
fn discover_finds_the_root_from_a_subdirectory() {
    let repo = TestRepo::new();
    fs::create_dir_all(repo.path().join("a/b")).expect("create subdir");

    let cli = GitCli::discover(&repo.path().join("a/b")).expect("discover");

    let expected = repo.path().canonicalize().expect("canonical path");
    assert_eq!(cli.root(), expected.as_path());
}

#[test]
fn discover_outside_a_repository_fails_with_the_command() {
    let dir = TempDir::new().expect("create temp dir");

    let error = GitCli::discover(dir.path()).expect_err("not a repository");

    let args = match error {
        GitError::Command { args, .. } => args,
        other => panic!("unexpected error: {other:?}"),
    };
    assert_eq!(args, "rev-parse --show-toplevel");
}

#[test]
fn head_and_current_branch_on_a_branch() {
    let repo = TestRepo::new();
    let commit = repo.commit("feat: first");
    let cli = repo.cli();

    let state = (
        cli.head().expect("head"),
        cli.current_branch().expect("branch"),
    );

    assert_eq!(state, (commit, Some("main".to_owned())));
}

#[test]
fn current_branch_is_none_when_detached() {
    let repo = TestRepo::new();
    let first = repo.commit("feat: first");
    repo.commit("feat: second");
    repo.git(&["checkout", "--quiet", "--detach", &first.0]);
    let cli = repo.cli();

    let state = (
        cli.head().expect("head"),
        cli.current_branch().expect("branch"),
    );

    assert_eq!(state, (first, None));
}

#[test]
fn is_clean_detects_modified_staged_and_untracked_files() {
    let repo = TestRepo::new();
    fs::write(repo.path().join("tracked.txt"), "one\n").expect("write");
    repo.git(&["add", "tracked.txt"]);
    repo.commit("feat: tracked");
    let cli = repo.cli();

    let clean = cli.is_clean().expect("status");
    fs::create_dir(repo.path().join("dir")).expect("create dir");
    fs::write(repo.path().join("dir/untracked.txt"), "new\n").expect("write");
    let untracked = cli.is_clean().expect("status");
    fs::remove_file(repo.path().join("dir/untracked.txt")).expect("remove");
    fs::write(repo.path().join("tracked.txt"), "two\n").expect("write");
    let modified = cli.is_clean().expect("status");
    repo.git(&["add", "tracked.txt"]);
    let staged = cli.is_clean().expect("status");

    assert_eq!(
        (clean, untracked, modified, staged),
        (true, false, false, false)
    );
}

#[test]
fn tags_peel_annotated_and_nested_tags_and_skip_non_commits() {
    let repo = TestRepo::new();
    let first = repo.commit("feat: first");
    let second = repo.commit("feat: second");
    repo.git(&["tag", "v1.0.0", &first.0]);
    repo.git(&["tag", "--annotate", "--message", "Release 1.1.0", "v1.1.0"]);
    repo.git(&[
        "tag",
        "--annotate",
        "--message",
        "tag of a tag",
        "nested",
        "v1.1.0",
    ]);
    repo.git(&["tag", "tree", "HEAD^{tree}"]);
    repo.git(&[
        "tag",
        "--annotate",
        "--message",
        "tree",
        "tree-annotated",
        "HEAD^{tree}",
    ]);
    repo.git(&[
        "tag",
        "--annotate",
        "--message",
        "tag of a tree tag",
        "tree-nested",
        "tree-annotated",
    ]);

    let tags = repo.cli().tags().expect("tags");

    assert_eq!(
        tags,
        vec![
            Tag {
                name: "nested".to_owned(),
                commit: second.clone(),
            },
            Tag {
                name: "v1.0.0".to_owned(),
                commit: first,
            },
            Tag {
                name: "v1.1.0".to_owned(),
                commit: second,
            },
        ]
    );
}

#[test]
fn tags_of_a_repository_without_tags_are_empty() {
    let repo = TestRepo::new();
    repo.commit("feat: first");

    assert_eq!(repo.cli().tags().expect("tags"), Vec::<Tag>::new());
}

#[test]
fn is_ancestor_cases() {
    let repo = TestRepo::new();
    let first = repo.commit("feat: first");
    let second = repo.commit("feat: second");
    repo.git(&["checkout", "--quiet", "-b", "side", &first.0]);
    let side = repo.commit("feat: side");
    let cli = repo.cli();
    let cases = [
        (&first, &second, true),
        (&second, &first, false),
        (&second, &second, true),
        (&side, &second, false),
        (&first, &side, true),
    ];

    let results: Vec<bool> = cases
        .iter()
        .map(|(ancestor, descendant, _)| cli.is_ancestor(ancestor, descendant).expect("merge-base"))
        .collect();

    let expected: Vec<bool> = cases.iter().map(|(_, _, expected)| *expected).collect();
    assert_eq!(results, expected);
}

#[test]
fn commits_in_a_range_keep_full_multi_paragraph_messages() {
    let repo = TestRepo::new();
    let first = repo.commit("feat: first");
    let second = repo.commit(
        "feat(api): second\n\nFirst paragraph\nspans lines.\n\n# Not a comment\n\nBREAKING CHANGE: gone\nRefs: #12",
    );
    let third = repo.commit("fix: third");
    let cli = repo.cli();

    let commits = cli.commits(Some(&first), &third).expect("log");

    assert_eq!(
        commits,
        vec![
            RawCommit {
                id: third,
                message: "fix: third".to_owned(),
                parent_count: 1,
            },
            RawCommit {
                id: second,
                message: "feat(api): second\n\nFirst paragraph\nspans lines.\n\n# Not a comment\n\nBREAKING CHANGE: gone\nRefs: #12".to_owned(),
                parent_count: 1,
            },
        ]
    );
}

#[test]
fn commits_without_exclude_return_the_whole_history() {
    let repo = TestRepo::new();
    let first = repo.commit("feat: first");
    let second = repo.commit("fix: second");

    let commits = repo.cli().commits(None, &second).expect("log");

    assert_eq!(
        commits,
        vec![
            RawCommit {
                id: second,
                message: "fix: second".to_owned(),
                parent_count: 1,
            },
            RawCommit {
                id: first,
                message: "feat: first".to_owned(),
                parent_count: 0,
            },
        ]
    );
}

#[test]
fn commits_of_an_empty_range_are_empty() {
    let repo = TestRepo::new();
    let first = repo.commit("feat: first");

    let commits = repo.cli().commits(Some(&first), &first).expect("log");

    assert_eq!(commits, Vec::<RawCommit>::new());
}

#[test]
fn commits_ignore_log_show_signature_from_config() {
    let repo = TestRepo::new();
    let key = repo.path().join(".git/signing-key");
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(&key)
        .status()
        .expect("run ssh-keygen");
    assert!(status.success(), "ssh-keygen failed");
    repo.git(&["config", "gpg.format", "ssh"]);
    repo.git(&[
        "config",
        "user.signingkey",
        key.to_str().expect("UTF-8 path"),
    ]);
    repo.git(&[
        "commit",
        "--quiet",
        "--allow-empty",
        "-S",
        "--message",
        "feat: signed",
    ]);
    let signed = repo.rev_parse("HEAD");
    let unsigned = repo.commit("fix: unsigned");
    repo.git(&["config", "log.showSignature", "true"]);
    repo.git(&["config", "color.ui", "always"]);

    let commits = repo.cli().commits(None, &unsigned).expect("log");

    assert_eq!(
        commits,
        vec![
            RawCommit {
                id: unsigned,
                message: "fix: unsigned".to_owned(),
                parent_count: 1,
            },
            RawCommit {
                id: signed,
                message: "feat: signed".to_owned(),
                parent_count: 0,
            },
        ]
    );
}

#[test]
fn commits_include_merge_commits_with_both_parents_counted() {
    let repo = TestRepo::new();
    let base = repo.commit("feat: base");
    repo.git(&["checkout", "--quiet", "-b", "feature"]);
    let feature = repo.commit("feat: on feature");
    repo.git(&["checkout", "--quiet", "main"]);
    let on_main = repo.commit("fix: on main");
    repo.git(&[
        "merge",
        "--quiet",
        "--no-ff",
        "--message",
        "Merge branch 'feature'",
        "feature",
    ]);
    let merge = repo.rev_parse("HEAD");

    let commits = repo.cli().commits(Some(&base), &merge).expect("log");

    assert_eq!(
        commits,
        vec![
            RawCommit {
                id: merge,
                message: "Merge branch 'feature'".to_owned(),
                parent_count: 2,
            },
            RawCommit {
                id: feature,
                message: "feat: on feature".to_owned(),
                parent_count: 1,
            },
            RawCommit {
                id: on_main,
                message: "fix: on main".to_owned(),
                parent_count: 1,
            },
        ]
    );
}

#[test]
fn commit_paths_commits_only_the_given_paths() {
    let repo = TestRepo::new();
    fs::write(repo.path().join("version.txt"), "1.0.0\n").expect("write");
    repo.git(&["add", "version.txt"]);
    let before = repo.commit("feat: first");
    fs::create_dir(repo.path().join("app")).expect("create dir");
    fs::write(repo.path().join("version.txt"), "1.1.0\n").expect("write");
    fs::write(repo.path().join("app/new.txt"), "1.1.0\n").expect("write");
    fs::write(repo.path().join("unrelated.txt"), "keep out\n").expect("write");
    let cli = repo.cli();

    let commit = cli
        .commit_paths(
            &[PathBuf::from("version.txt"), PathBuf::from("app/new.txt")],
            "chore(release): 1.1.0\n\n# Notes\n\nGregor-Release: 1.1.0",
        )
        .expect("commit");

    let result = (
        repo.rev_parse("HEAD"),
        repo.rev_parse("HEAD^"),
        repo.git(&["log", "-1", "--format=%B"]),
        repo.git(&["show", "--name-only", "--format=", "HEAD"]),
        repo.git(&["status", "--porcelain"]),
    );
    assert_eq!(
        result,
        (
            commit,
            before,
            "chore(release): 1.1.0\n\n# Notes\n\nGregor-Release: 1.1.0".to_owned(),
            "app/new.txt\nversion.txt".to_owned(),
            "?? unrelated.txt".to_owned(),
        )
    );
}

#[test]
fn create_annotated_tag_tags_the_given_commit() {
    let repo = TestRepo::new();
    let first = repo.commit("feat: first");
    repo.commit("feat: second");
    let cli = repo.cli();

    cli.create_annotated_tag("v1.0.0", &first, "Release 1.0.0\n\n## Features")
        .expect("tag");

    let result = (
        repo.git(&["cat-file", "-t", "v1.0.0"]),
        repo.rev_parse("v1.0.0^{commit}"),
        repo.git(&["tag", "--list", "--format=%(contents)", "v1.0.0"]),
    );
    assert_eq!(
        result,
        (
            "tag".to_owned(),
            first,
            "Release 1.0.0\n\n## Features".to_owned(),
        )
    );
}

/// A clone whose `origin` is a fresh bare repository that already has `main`.
fn repo_with_origin() -> (TestRepo, TestRepo) {
    let origin = TestRepo::bare();
    let repo = TestRepo::new();
    repo.commit("feat: initial");
    repo.git(&["remote", "add", "origin", origin.path_str()]);
    repo.git(&["push", "--quiet", "origin", "main"]);
    (repo, origin)
}

#[test]
fn push_atomic_pushes_branch_and_tag() {
    let (repo, origin) = repo_with_origin();
    let release = repo.commit("chore(release): 1.0.0");
    let cli = repo.cli();
    cli.create_annotated_tag("v1.0.0", &release, "Release 1.0.0")
        .expect("tag");

    let outcome = cli
        .push_atomic("origin", Some("main"), "v1.0.0")
        .expect("push");

    let result = (
        outcome,
        origin.resolve("refs/heads/main"),
        origin.resolve("refs/tags/v1.0.0"),
        origin.git(&["cat-file", "-t", "refs/tags/v1.0.0"]),
    );
    assert_eq!(
        result,
        (
            PushOutcome::Pushed,
            Some(release.clone()),
            Some(release),
            "tag".to_owned(),
        )
    );
}

#[test]
fn push_atomic_is_rejected_when_the_remote_branch_moved() {
    let (repo, origin) = repo_with_origin();
    let other = TestRepo::clone_of(&origin);
    let concurrent = other.commit("fix: concurrent");
    other.git(&["push", "--quiet", "origin", "main"]);
    let release = repo.commit("chore(release): 1.0.0");
    let cli = repo.cli();
    cli.create_annotated_tag("v1.0.0", &release, "Release 1.0.0")
        .expect("tag");

    let outcome = cli
        .push_atomic("origin", Some("main"), "v1.0.0")
        .expect("push");

    let outcome = match outcome {
        PushOutcome::Rejected { reason, message } => {
            let refs: Vec<String> = message
                .lines()
                .map(|line| line.split(' ').next().unwrap_or_default().to_owned())
                .collect();
            Some((reason, refs))
        }
        PushOutcome::Pushed => None,
    };
    let result = (
        outcome,
        origin.resolve("refs/heads/main"),
        origin.resolve("refs/tags/v1.0.0"),
    );
    assert_eq!(
        result,
        (
            Some((
                PushRejection::Stale,
                vec![
                    "HEAD:refs/heads/main".to_owned(),
                    "refs/tags/v1.0.0:refs/tags/v1.0.0".to_owned(),
                ]
            )),
            Some(concurrent),
            None,
        )
    );
}

#[test]
fn push_atomic_is_stale_when_the_tag_already_exists_on_the_remote() {
    let (repo, origin) = repo_with_origin();
    let initial = repo.rev_parse("HEAD");
    let other = TestRepo::clone_of(&origin);
    other.git(&["tag", "v1.0.0"]);
    other.git(&["push", "--quiet", "origin", "v1.0.0"]);
    let release = repo.commit("chore(release): 1.0.0");
    let cli = repo.cli();
    cli.create_annotated_tag("v1.0.0", &release, "Release 1.0.0")
        .expect("tag");

    let outcome = cli
        .push_atomic("origin", Some("main"), "v1.0.0")
        .expect("push");

    let reason = match outcome {
        PushOutcome::Rejected { reason, .. } => Some(reason),
        PushOutcome::Pushed => None,
    };
    let result = (
        reason,
        origin.resolve("refs/heads/main"),
        origin.resolve("refs/tags/v1.0.0"),
    );
    assert_eq!(
        result,
        (
            Some(PushRejection::Stale),
            Some(initial.clone()),
            Some(initial)
        )
    );
}

#[cfg(unix)]
#[test]
fn push_atomic_reports_a_remote_refusal() {
    use std::os::unix::fs::PermissionsExt;

    let (repo, origin) = repo_with_origin();
    let initial = repo.rev_parse("HEAD");
    let hook = origin.path().join("hooks/pre-receive");
    fs::write(&hook, "#!/bin/sh\necho 'protected branch' >&2\nexit 1\n").expect("write hook");
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod hook");
    let release = repo.commit("chore(release): 1.0.0");
    let cli = repo.cli();
    cli.create_annotated_tag("v1.0.0", &release, "Release 1.0.0")
        .expect("tag");

    let outcome = cli
        .push_atomic("origin", Some("main"), "v1.0.0")
        .expect("push");

    let reason = match outcome {
        PushOutcome::Rejected { reason, .. } => Some(reason),
        PushOutcome::Pushed => None,
    };
    let result = (
        reason,
        origin.resolve("refs/heads/main"),
        origin.resolve("refs/tags/v1.0.0"),
    );
    assert_eq!(result, (Some(PushRejection::Remote), Some(initial), None));
}

#[test]
fn push_atomic_without_branch_pushes_only_the_tag() {
    let (repo, origin) = repo_with_origin();
    let initial = repo.rev_parse("HEAD");
    let unpushed = repo.commit("feat: not pushed");
    let cli = repo.cli();
    cli.create_annotated_tag("v1.0.0", &unpushed, "Release 1.0.0")
        .expect("tag");

    let outcome = cli.push_atomic("origin", None, "v1.0.0").expect("push");

    let result = (
        outcome,
        origin.resolve("refs/heads/main"),
        origin.resolve("refs/tags/v1.0.0"),
    );
    assert_eq!(result, (PushOutcome::Pushed, Some(initial), Some(unpushed)));
}

#[test]
fn push_atomic_to_an_unknown_remote_is_an_error() {
    let repo = TestRepo::new();
    let commit = repo.commit("feat: first");
    let cli = repo.cli();
    cli.create_annotated_tag("v1.0.0", &commit, "Release 1.0.0")
        .expect("tag");

    let error = cli
        .push_atomic("nowhere", Some("main"), "v1.0.0")
        .expect_err("unknown remote");

    let args = match error {
        GitError::Command { args, .. } => args,
        other => panic!("unexpected error: {other:?}"),
    };
    assert_eq!(
        args,
        "push --atomic --porcelain -- nowhere HEAD:refs/heads/main refs/tags/v1.0.0"
    );
}

#[test]
fn remote_and_tag_names_are_never_parsed_as_options() {
    let (repo, origin) = repo_with_origin();
    let initial = repo.rev_parse("HEAD");
    repo.git(&["remote", "add", "--", "-dash", origin.path_str()]);
    repo.git(&["tag", "v1.0.0"]);
    let cli = repo.cli();

    let result = (
        cli.remote_url("-dash").expect("remote url"),
        cli.remote_tag("-dash", "v1.0.0").expect("ls-remote"),
        cli.push_atomic("-dash", None, "v1.0.0").expect("push"),
        cli.remote_url("-v").expect("remote url"),
        cli.remote_tag("--upload-pack=false", "v1.0.0").is_err(),
        cli.push_atomic("--dry-run", None, "v1.0.0").is_err(),
        cli.create_annotated_tag("--force", &initial, "message")
            .is_err(),
    );
    assert_eq!(
        result,
        (
            Some(origin.path_str().to_owned()),
            None,
            PushOutcome::Pushed,
            None,
            true,
            true,
            true,
        )
    );
}

#[test]
fn remote_tag_resolves_annotated_and_lightweight_tags_and_absent_ones() {
    let (repo, _origin) = repo_with_origin();
    let initial = repo.rev_parse("HEAD");
    let second = repo.commit("feat: second");
    repo.git(&[
        "tag",
        "--annotate",
        "--message",
        "Release 1.0.0",
        "v1.0.0",
        &initial.0,
    ]);
    repo.git(&["tag", "v1.1.0", &second.0]);
    repo.git(&["push", "--quiet", "origin", "v1.0.0", "v1.1.0"]);
    let cli = repo.cli();

    let result = (
        cli.remote_tag("origin", "v1.0.0").expect("ls-remote"),
        cli.remote_tag("origin", "v1.1.0").expect("ls-remote"),
        cli.remote_tag("origin", "v1.0").expect("ls-remote"),
        cli.remote_tag("origin", "v2.0.0").expect("ls-remote"),
    );
    assert_eq!(result, (Some(initial), Some(second), None, None));
}

#[test]
fn remote_branch_resolves_branches_and_absent_ones() {
    let (repo, _origin) = repo_with_origin();
    let initial = repo.rev_parse("HEAD");
    repo.git(&["tag", "main-tag"]);
    repo.git(&["push", "--quiet", "origin", "main-tag"]);
    let cli = repo.cli();

    let result = (
        cli.remote_branch("origin", "main").expect("ls-remote"),
        cli.remote_branch("origin", "main-tag").expect("ls-remote"),
        cli.remote_branch("origin", "hotfix/1.0")
            .expect("ls-remote"),
    );

    assert_eq!(result, (Some(initial), None, None));
}

#[test]
fn remote_tag_asks_the_push_url() {
    let (repo, origin) = repo_with_origin();
    let initial = repo.rev_parse("HEAD");
    repo.git(&["tag", "v1.0.0"]);
    repo.git(&["push", "--quiet", "origin", "v1.0.0"]);
    let missing = repo.path().join("no-such-repository");
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        &missing.display().to_string(),
    ]);
    repo.git(&["remote", "set-url", "--push", "origin", origin.path_str()]);

    let tag = repo
        .cli()
        .remote_tag("origin", "v1.0.0")
        .expect("ls-remote");

    assert_eq!(tag, Some(initial));
}

#[test]
fn delete_tag_removes_only_the_local_tag() {
    let (repo, origin) = repo_with_origin();
    let initial = repo.rev_parse("HEAD");
    repo.git(&["tag", "--annotate", "--message", "Release 1.0.0", "v1.0.0"]);
    repo.git(&["push", "--quiet", "origin", "v1.0.0"]);

    repo.cli().delete_tag("v1.0.0").expect("delete tag");

    assert_eq!(
        (
            repo.resolve("refs/tags/v1.0.0"),
            origin.resolve("refs/tags/v1.0.0")
        ),
        (None, Some(initial))
    );
}

#[test]
fn reset_keep_moves_the_branch_and_keeps_unrelated_changes() {
    let repo = TestRepo::new();
    fs::write(repo.path().join("version.txt"), "1.0.0\n").expect("write");
    repo.git(&["add", "version.txt"]);
    let original = repo.commit("feat: first");
    fs::write(repo.path().join("version.txt"), "1.1.0\n").expect("write");
    repo.git(&["add", "version.txt"]);
    repo.commit("chore(release): v1.1.0");
    fs::write(repo.path().join("notes.txt"), "untracked\n").expect("write");

    repo.cli().reset_keep(&original).expect("reset");

    assert_eq!(
        (
            repo.rev_parse("HEAD"),
            repo.git(&["symbolic-ref", "HEAD"]),
            fs::read_to_string(repo.path().join("version.txt")).expect("read"),
            repo.git(&["status", "--porcelain"]),
        ),
        (
            original,
            "refs/heads/main".to_owned(),
            "1.0.0\n".to_owned(),
            "?? notes.txt".to_owned(),
        )
    );
}

#[test]
fn reset_keep_refuses_to_discard_local_changes() {
    let repo = TestRepo::new();
    fs::write(repo.path().join("version.txt"), "1.0.0\n").expect("write");
    repo.git(&["add", "version.txt"]);
    let original = repo.commit("feat: first");
    fs::write(repo.path().join("version.txt"), "1.1.0\n").expect("write");
    repo.git(&["add", "version.txt"]);
    let release = repo.commit("chore(release): v1.1.0");
    fs::write(repo.path().join("version.txt"), "edited\n").expect("write");

    let result = repo.cli().reset_keep(&original);

    assert_eq!(
        (
            matches!(result, Err(GitError::Command { .. })),
            repo.rev_parse("HEAD"),
            fs::read_to_string(repo.path().join("version.txt")).expect("read"),
        ),
        (true, release, "edited\n".to_owned())
    );
}

#[test]
fn remote_url_returns_the_configured_url() {
    let repo = TestRepo::new();
    repo.git(&[
        "remote",
        "add",
        "origin",
        "git@github.com:nidomiro/gregor.git",
    ]);

    let url = repo.cli().remote_url("origin").expect("remote url");

    assert_eq!(url, Some("git@github.com:nidomiro/gregor.git".to_owned()));
}

#[test]
fn remote_url_of_a_missing_remote_is_none() {
    let repo = TestRepo::new();
    repo.git(&["remote", "add", "upstream", "https://github.com/o/r.git"]);

    let url = repo.cli().remote_url("origin").expect("remote url");

    assert_eq!(url, None);
}

#[test]
fn commit_date_is_the_committer_date_in_the_committer_time_zone() {
    let repo = TestRepo::new();
    let output = isolated(Command::new("git").arg("-C").arg(repo.path()).args([
        "commit",
        "--quiet",
        "--allow-empty",
        "--message",
        "feat: x",
    ]))
    .env("GIT_AUTHOR_DATE", "2024-01-01T12:00:00+00:00")
    // 2024-03-01 01:30 at UTC+02:00 is still 2024-02-29 in UTC.
    .env("GIT_COMMITTER_DATE", "2024-03-01T01:30:00+02:00")
    .output()
    .expect("run git");
    assert!(output.status.success(), "commit failed: {output:?}");
    let commit = repo.rev_parse("HEAD");

    let date = repo.cli().commit_date(&commit).expect("commit date");

    assert_eq!(date, jiff::civil::date(2024, 3, 1));
}

#[test]
fn head_of_a_repository_without_commits_is_no_commits() {
    let repo = TestRepo::new();

    let error = repo.cli().head().expect_err("unborn branch");

    assert!(
        matches!(error, GitError::NoCommits),
        "unexpected error: {error:?}"
    );
}

#[test]
fn is_shallow_detects_shallow_clones() {
    let origin = TestRepo::new();
    origin.commit("feat: first");
    origin.commit("feat: second");
    let shallow = TestRepo::empty();
    let url = format!("file://{}", origin.path_str());
    shallow.git(&["clone", "--quiet", "--depth", "1", &url, "."]);

    let result = (
        origin.cli().is_shallow().expect("origin"),
        shallow.cli().is_shallow().expect("shallow clone"),
    );

    assert_eq!(result, (false, true));
}

#[test]
fn tags_merged_into_lists_lightweight_and_annotated_tags_reachable_from_a_commit() {
    let repo = TestRepo::new();
    let first = repo.commit("feat: first");
    repo.git(&["tag", "v1.0.0"]);
    repo.git(&["tag", "--annotate", "--message", "app", "app/v1.0.0"]);
    let second = repo.commit("feat: second");
    repo.git(&["tag", "--annotate", "--message", "Release 1.1.0", "v1.1.0"]);
    repo.git(&["checkout", "--quiet", "-b", "side", &first.0]);
    repo.commit("fix: side");
    repo.git(&["tag", "v1.0.1"]);
    let cli = repo.cli();

    let result = (
        cli.tags_merged_into(&first).expect("merged into first"),
        cli.tags_merged_into(&second).expect("merged into second"),
    );

    let set = |tags: &[&str]| tags.iter().map(|t| (*t).to_owned()).collect();
    assert_eq!(
        result,
        (
            set(&["app/v1.0.0", "v1.0.0"]),
            set(&["app/v1.0.0", "v1.0.0", "v1.1.0"])
        )
    );
}
