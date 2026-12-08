//! Access to the git repository.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::commits::{CommitId, RawCommit};

/// A tag and the commit it points to (annotated tags peeled).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub commit: CommitId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    Pushed,
    /// The remote rejected the push, e.g. because the branch moved (non-fast-forward).
    /// With `--atomic`, nothing was updated.
    Rejected {
        message: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("failed to run git: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("`git {args}` failed: {stderr}")]
    Command { args: String, stderr: String },
    #[error("unexpected output from `git {args}`: {message}")]
    Output { args: String, message: String },
}

/// Read and write access to a git repository.
pub trait Repo {
    fn head(&self) -> Result<CommitId, GitError>;

    /// Name of the checked-out branch, `None` when `HEAD` is detached.
    fn current_branch(&self) -> Result<Option<String>, GitError>;

    /// No staged, unstaged, or untracked changes.
    fn is_clean(&self) -> Result<bool, GitError>;

    /// All local tags.
    fn tags(&self) -> Result<Vec<Tag>, GitError>;

    /// Whether `ancestor` is reachable from `descendant`; a commit is its own ancestor.
    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool, GitError>;

    /// Commits reachable from `include` but not from `exclude` (`exclude..include`),
    /// newest first. `exclude = None` returns the whole history of `include`.
    fn commits(
        &self,
        exclude: Option<&CommitId>,
        include: &CommitId,
    ) -> Result<Vec<RawCommit>, GitError>;

    /// Stages `paths` (relative to the repository root) and commits them on the
    /// current branch.
    fn commit_paths(&self, paths: &[PathBuf], message: &str) -> Result<CommitId, GitError>;

    fn create_annotated_tag(
        &self,
        name: &str,
        commit: &CommitId,
        message: &str,
    ) -> Result<(), GitError>;

    /// `git push --atomic <remote> [HEAD:refs/heads/<branch>] refs/tags/<tag>`.
    /// Without `branch`, only the tag is pushed.
    fn push_atomic(
        &self,
        remote: &str,
        branch: Option<&str>,
        tag: &str,
    ) -> Result<PushOutcome, GitError>;

    /// Commit `tag` points to on `remote` (peeled), `None` if the remote lacks it.
    fn remote_tag(&self, remote: &str, tag: &str) -> Result<Option<CommitId>, GitError>;

    fn remote_url(&self, remote: &str) -> Result<String, GitError>;
}

/// [`Repo`] implementation that runs the `git` CLI, so gregor behaves exactly like the
/// git the user (or CI) has configured: credentials, signing, hooks.
#[derive(Debug, Clone)]
pub struct GitCli {
    root: PathBuf,
}

impl GitCli {
    /// Opens the repository containing `start` (`git rev-parse --show-toplevel`).
    pub fn discover(start: &Path) -> Result<Self, GitError> {
        let args = os_args(["rev-parse", "--show-toplevel"]);
        let output = stdout_string(&args, checked(&args, git_command(start, &args).output()?)?)?;
        Ok(Self {
            root: PathBuf::from(output.trim_end_matches(['\n', '\r'])),
        })
    }

    /// Root of the working tree.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Runs git in the repository root; a non-zero exit is an error.
    fn run<I, S>(&self, args: I) -> Result<String, GitError>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let args = os_args(args);
        let stdout = checked(&args, self.output(&args)?)?;
        stdout_string(&args, stdout)
    }

    /// Runs git in the repository root without interpreting the exit status.
    fn output(&self, args: &[OsString]) -> Result<Output, GitError> {
        Ok(git_command(&self.root, args).output()?)
    }

    /// Runs `args` where exit code 1 without stderr means "no" (`Ok(None)`).
    fn run_optional(&self, args: &[OsString]) -> Result<Option<String>, GitError> {
        let output = self.output(args)?;
        if output.status.success() {
            return stdout_string(args, output.stdout).map(Some);
        }
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(None);
        }
        Err(command_error(args, &output))
    }
}

impl Repo for GitCli {
    fn head(&self) -> Result<CommitId, GitError> {
        let output = self.run(["rev-parse", "--verify", "HEAD^{commit}"])?;
        Ok(CommitId(output.trim_end().to_owned()))
    }

    fn current_branch(&self) -> Result<Option<String>, GitError> {
        let args = os_args(["symbolic-ref", "--quiet", "HEAD"]);
        let Some(output) = self.run_optional(&args)? else {
            return Ok(None);
        };
        let reference = output.trim_end();
        match reference.strip_prefix("refs/heads/") {
            Some(branch) => Ok(Some(branch.to_owned())),
            None => Err(GitError::Output {
                args: display_args(&args),
                message: format!("HEAD points to `{reference}`, not to a branch"),
            }),
        }
    }

    fn is_clean(&self) -> Result<bool, GitError> {
        let output = self.run(["status", "--porcelain", "--untracked-files=all"])?;
        Ok(output.is_empty())
    }

    fn tags(&self) -> Result<Vec<Tag>, GitError> {
        // `*` peels one level only; tags of tags are peeled fully below.
        let args = os_args([
            "for-each-ref",
            "--format=%(refname:strip=2)%00%(objecttype)%00%(objectname)%00%(*objecttype)%00%(*objectname)",
            "refs/tags",
        ]);
        let output = self.run(&args)?;
        let mut tags = Vec::new();
        for line in output.lines() {
            let fields: Vec<&str> = line.split('\0').collect();
            let [name, kind, id, peeled_kind, peeled_id] = fields[..] else {
                return Err(GitError::Output {
                    args: display_args(&args),
                    message: format!("unexpected line `{}`", line.replace('\0', "\\0")),
                });
            };
            let commit = match (kind, peeled_kind) {
                ("commit", _) => id.to_owned(),
                ("tag", "commit") => peeled_id.to_owned(),
                ("tag", "tag") => {
                    let fully_peeled = format!("{id}^{{}}");
                    let peeled = self.run(["rev-parse", "--verify", fully_peeled.as_str()])?;
                    let peeled = peeled.trim_end();
                    let peeled_kind = self.run(["cat-file", "-t", peeled])?;
                    if peeled_kind.trim_end() != "commit" {
                        continue;
                    }
                    peeled.to_owned()
                }
                // Tags of trees or blobs cannot mark releases.
                _ => continue,
            };
            tags.push(Tag {
                name: name.to_owned(),
                commit: CommitId(commit),
            });
        }
        Ok(tags)
    }

    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool, GitError> {
        let args = os_args([
            "merge-base",
            "--is-ancestor",
            ancestor.0.as_str(),
            descendant.0.as_str(),
        ]);
        Ok(self.run_optional(&args)?.is_some())
    }

    fn commits(
        &self,
        exclude: Option<&CommitId>,
        include: &CommitId,
    ) -> Result<Vec<RawCommit>, GitError> {
        // `-z` terminates each commit with NUL, and NUL cannot occur in commit messages,
        // so every commit is exactly three NUL-terminated fields.
        let mut args = os_args([
            "log",
            "-z",
            "--topo-order",
            "--format=%H%x00%P%x00%B",
            include.0.as_str(),
        ]);
        if let Some(exclude) = exclude {
            args.push(format!("^{exclude}").into());
        }
        args.push("--".into());
        let output = self.run(&args)?;
        if output.is_empty() {
            return Ok(Vec::new());
        }
        let unexpected = |message: String| GitError::Output {
            args: display_args(&args),
            message,
        };
        let records = output
            .strip_suffix('\0')
            .ok_or_else(|| unexpected("output is not NUL-terminated".to_owned()))?;
        let fields: Vec<&str> = records.split('\0').collect();
        let (commits, remainder) = fields.as_chunks::<3>();
        if !remainder.is_empty() {
            return Err(unexpected(format!(
                "expected 3 fields per commit, got {} fields",
                fields.len()
            )));
        }
        Ok(commits
            .iter()
            .map(|[id, parents, message]| RawCommit {
                id: CommitId((*id).to_owned()),
                message: message.trim_end_matches('\n').to_owned(),
                parent_count: parents.split_whitespace().count(),
            })
            .collect())
    }

    fn commit_paths(&self, paths: &[PathBuf], message: &str) -> Result<CommitId, GitError> {
        let mut add = os_args(["add", "--"]);
        add.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
        self.run(add)?;

        // `whitespace` keeps lines starting with `#` (e.g. Markdown headings).
        let mut commit = os_args(["commit", "--cleanup=whitespace", "--message", message, "--"]);
        commit.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
        self.run(commit)?;

        self.head()
    }

    fn create_annotated_tag(
        &self,
        name: &str,
        commit: &CommitId,
        message: &str,
    ) -> Result<(), GitError> {
        self.run([
            "tag",
            "--annotate",
            "--cleanup=whitespace",
            "--message",
            message,
            name,
            commit.0.as_str(),
        ])?;
        Ok(())
    }

    fn push_atomic(
        &self,
        remote: &str,
        branch: Option<&str>,
        tag: &str,
    ) -> Result<PushOutcome, GitError> {
        let mut args = os_args(["push", "--atomic", "--porcelain", remote]);
        if let Some(branch) = branch {
            args.push(format!("HEAD:refs/heads/{branch}").into());
        }
        args.push(format!("refs/tags/{tag}").into());

        let output = self.output(&args)?;
        if output.status.success() {
            return Ok(PushOutcome::Pushed);
        }
        // Porcelain lines: `<flag>\t<from>:<to>\t<summary>`, flag `!` = rejected.
        let stdout = String::from_utf8_lossy(&output.stdout);
        let rejected: Vec<String> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("!\t"))
            .map(|line| line.replace('\t', " "))
            .collect();
        if rejected.is_empty() {
            return Err(command_error(&args, &output));
        }
        Ok(PushOutcome::Rejected {
            message: rejected.join("\n"),
        })
    }

    fn remote_tag(&self, remote: &str, tag: &str) -> Result<Option<CommitId>, GitError> {
        let reference = format!("refs/tags/{tag}");
        let peeled_reference = format!("{reference}^{{}}");
        let output = self.run([
            "ls-remote",
            "--tags",
            remote,
            reference.as_str(),
            peeled_reference.as_str(),
        ])?;
        let mut direct = None;
        let mut peeled = None;
        for line in output.lines() {
            match line.split_once('\t') {
                Some((id, name)) if name == peeled_reference => peeled = Some(id),
                Some((id, name)) if name == reference => direct = Some(id),
                _ => {}
            }
        }
        Ok(peeled.or(direct).map(|id| CommitId(id.to_owned())))
    }

    fn remote_url(&self, remote: &str) -> Result<String, GitError> {
        let output = self.run(["remote", "get-url", remote])?;
        Ok(output.trim_end().to_owned())
    }
}

fn git_command(dir: &Path, args: &[OsString]) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    command
}

fn os_args<I, S>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    args.into_iter().map(Into::into).collect()
}

fn display_args(args: &[OsString]) -> String {
    args.iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Stdout of a successful run, otherwise [`GitError::Command`].
fn checked(args: &[OsString], output: Output) -> Result<Vec<u8>, GitError> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(command_error(args, &output))
    }
}

fn command_error(args: &[OsString], output: &Output) -> GitError {
    GitError::Command {
        args: display_args(args),
        stderr: String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_owned(),
    }
}

fn stdout_string(args: &[OsString], stdout: Vec<u8>) -> Result<String, GitError> {
    String::from_utf8(stdout).map_err(|error| GitError::Output {
        args: display_args(args),
        message: format!("not UTF-8: {error}"),
    })
}
