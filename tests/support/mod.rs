//! Temporary repositories and a runner for the `gregor` binary.
//!
//! Every git process, whether started here or by gregor, runs without user or system
//! config. Identity, signing, and hook settings live in each repository's `.git/config`.

#![allow(dead_code, reason = "each test binary uses a different subset")]

use std::cell::Cell;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

/// Variables that would point git at another repository, inject config, limit
/// repository discovery, make gregor write CI files, or talk to GitHub.
const REMOVED_ENV: [&str; 11] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CEILING_DIRECTORIES",
    "GITHUB_OUTPUT",
    "GITHUB_STEP_SUMMARY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "GITHUB_API_URL",
];

/// 2024-01-01T12:00:00Z
const START: u64 = 1_704_110_400;
const DAY: u64 = 86_400;

/// Applies the isolation every git and gregor process needs.
fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C")
        .env("TZ", "UTC");
    for key in REMOVED_ENV {
        command.env_remove(key);
    }
    command
}

/// Exit code, stdout, and stderr of a gregor run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// A repository on branch `main` with a fake clock: every git command happens one day
/// after the previous one, so commit dates and ids are deterministic.
pub struct TestRepo {
    dir: TempDir,
    clock: Cell<u64>,
}

impl TestRepo {
    pub fn new() -> Self {
        let repo = Self {
            dir: TempDir::new().expect("create temp dir"),
            clock: Cell::new(0),
        };
        repo.git(&["init", "--quiet", "--initial-branch=main"]);
        repo.git(&["config", "user.name", "Test User"]);
        repo.git(&["config", "user.email", "test@example.com"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo.git(&["config", "tag.gpgsign", "false"]);
        repo.git(&["config", "core.hooksPath", "/dev/null"]);
        repo
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Runs git; returns trimmed stdout.
    pub fn git(&self, args: &[&str]) -> String {
        let tick = self.clock.get() + 1;
        self.clock.set(tick);
        let date = format!("@{} +0000", START + tick * DAY);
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

    /// An empty commit with `message`.
    pub fn commit(&self, message: &str) {
        self.git(&["commit", "--quiet", "--allow-empty", "--message", message]);
    }

    /// Writes `content` to `path` (relative to the root) and commits everything.
    pub fn commit_file(&self, path: &str, content: &str, message: &str) {
        self.write(path, content);
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--message", message]);
    }

    /// Annotated tag on `HEAD`.
    pub fn tag(&self, name: &str) {
        self.git(&["tag", "--annotate", "--message", name, name]);
    }

    pub fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    pub fn write(&self, path: &str, content: &str) {
        fs::write(self.path().join(path), content).expect("write file");
    }

    pub fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path().join(path)).expect("read file")
    }

    /// Runs the gregor binary in the repository root.
    pub fn gregor(&self, args: &[&str]) -> Run {
        self.gregor_with_env(args, &[])
    }

    /// Runs the gregor binary in the repository root with extra environment variables.
    pub fn gregor_with_env(&self, args: &[&str], env: &[(&str, &OsStr)]) -> Run {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gregor"));
        isolated(command.current_dir(self.path()).args(args));
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command.output().expect("run gregor");
        Run {
            code: output.status.code().expect("exit code"),
            stdout: String::from_utf8(output.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
        }
    }

    /// A `--depth 1` clone of this repository.
    pub fn shallow_clone(&self) -> TestRepo {
        let clone = TestRepo {
            dir: TempDir::new().expect("create temp dir"),
            clock: Cell::new(self.clock.get()),
        };
        let url = format!("file://{}", self.path().display());
        clone.git(&["clone", "--quiet", "--depth", "1", &url, "."]);
        clone
    }
}

/// A bare repository on branch `main`, e.g. the `origin` of a [`TestRepo`].
pub struct BareRepo {
    dir: TempDir,
}

impl BareRepo {
    pub fn new() -> Self {
        let repo = Self {
            dir: TempDir::new().expect("create temp dir"),
        };
        repo.git(&["init", "--quiet", "--bare", "--initial-branch=main"]);
        repo
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn path_str(&self) -> &str {
        self.path().to_str().expect("UTF-8 temp path")
    }

    /// Runs git; returns trimmed stdout.
    pub fn git(&self, args: &[&str]) -> String {
        let output = isolated(Command::new("git").arg("-C").arg(self.path()).args(args))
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

    /// The commit `reference` points to (peeled), `None` if it does not exist.
    pub fn resolve(&self, reference: &str) -> Option<String> {
        let revision = format!("{reference}^{{commit}}");
        let output = isolated(Command::new("git").arg("-C").arg(self.path()).args([
            "rev-parse",
            "--verify",
            "--quiet",
            &revision,
        ]))
        .output()
        .expect("run git");
        output.status.success().then(|| {
            String::from_utf8(output.stdout)
                .expect("UTF-8 output")
                .trim_end()
                .to_owned()
        })
    }
}

/// Today in UTC, the date gregor (run with `TZ=UTC`) gives a planned release. Take it
/// before and after a run and pass both to [`redact_today`], so that a run across
/// midnight still passes.
pub fn today() -> String {
    jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date()
        .to_string()
}

/// `text` with the dates `before` and `after` (see [`today`]) replaced by `[today]`.
pub fn redact_today(text: &str, before: &str, after: &str) -> String {
    text.replace(before, "[today]").replace(after, "[today]")
}
