//! Access to the git repository.

use std::collections::HashSet;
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
    /// The push was refused. With `--atomic`, nothing was updated.
    Rejected {
        reason: PushRejection,
        /// git's per-ref summaries, one line per rejected ref.
        message: String,
    },
}

/// Why a push was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushRejection {
    /// The local state is outdated: the branch moved on the remote (non-fast-forward,
    /// `fetch first`) or the tag already exists there. Rerunning on fresh state can help.
    Stale,
    /// The remote refused the update, e.g. a hook or branch protection.
    Remote,
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("failed to run git: {0}")]
    Spawn(#[from] std::io::Error),
    /// `stderr` holds git's stdout instead when stderr was empty.
    #[error("`git {args}` failed: {stderr}")]
    Command { args: String, stderr: String },
    #[error("unexpected output from `git {args}`: {message}")]
    Output { args: String, message: String },
    #[error("the repository has no commits yet")]
    NoCommits,
}

/// Read and write access to a git repository.
pub trait Repo {
    /// The checked-out commit; [`GitError::NoCommits`] on an unborn branch.
    fn head(&self) -> Result<CommitId, GitError>;

    /// Whether the clone is shallow, i.e. lacks part of the history.
    fn is_shallow(&self) -> Result<bool, GitError>;

    /// Name of the checked-out branch, `None` when `HEAD` is detached.
    fn current_branch(&self) -> Result<Option<String>, GitError>;

    /// No staged, unstaged, or untracked changes.
    fn is_clean(&self) -> Result<bool, GitError>;

    /// All local tags.
    fn tags(&self) -> Result<Vec<Tag>, GitError>;

    /// Whether `ancestor` is reachable from `descendant`; a commit is its own ancestor.
    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool, GitError>;

    /// Names of the tags whose commit is reachable from `commit` (including `commit`
    /// itself), in one pass.
    fn tags_merged_into(&self, commit: &CommitId) -> Result<HashSet<String>, GitError>;

    /// Commits reachable from `include` but not from `exclude` (`exclude..include`),
    /// newest first. `exclude = None` returns the whole history of `include`.
    fn commits(
        &self,
        exclude: Option<&CommitId>,
        include: &CommitId,
    ) -> Result<Vec<RawCommit>, GitError>;

    /// Committer date of `commit`, in the committer's time zone.
    fn commit_date(&self, commit: &CommitId) -> Result<jiff::civil::Date, GitError>;

    /// Stages `paths` (relative to the repository root) and commits them on the
    /// current branch.
    fn commit_paths(&self, paths: &[PathBuf], message: &str) -> Result<CommitId, GitError>;

    fn create_annotated_tag(
        &self,
        name: &str,
        commit: &CommitId,
        message: &str,
    ) -> Result<(), GitError>;

    /// Deletes the local tag `name`.
    fn delete_tag(&self, name: &str) -> Result<(), GitError>;

    /// `git reset --keep <commit>`: moves the current branch and the working tree to
    /// `commit`; fails instead of discarding local changes.
    fn reset_keep(&self, commit: &CommitId) -> Result<(), GitError>;

    /// `git push --atomic <remote> [HEAD:refs/heads/<branch>] refs/tags/<tag>`.
    /// Without `branch`, only the tag is pushed. A refused push is
    /// `Ok(PushOutcome::Rejected)`; failing to reach the remote is an error.
    fn push_atomic(
        &self,
        remote: &str,
        branch: Option<&str>,
        tag: &str,
    ) -> Result<PushOutcome, GitError>;

    /// Commit `tag` points to on `remote` (peeled), `None` if the remote lacks it. Asks
    /// the remote's push URL, where [`Repo::push_atomic`] pushes to.
    fn remote_tag(&self, remote: &str, tag: &str) -> Result<Option<CommitId>, GitError>;

    /// Commit `branch` points to on `remote`, `None` if the remote lacks it. Asks the
    /// remote's push URL, like [`Repo::remote_tag`].
    fn remote_branch(&self, remote: &str, branch: &str) -> Result<Option<CommitId>, GitError>;

    /// Fetch URL of `remote` with `insteadOf` rewrites applied, `None` if there is no
    /// such remote.
    fn remote_url(&self, remote: &str) -> Result<Option<String>, GitError>;
}

/// [`Repo`] implementation that runs the `git` CLI, so gregor behaves exactly like the
/// git the user (or CI) has configured: credentials, signing, hooks.
#[derive(Debug, Clone)]
pub struct GitCli {
    root: PathBuf,
    /// Environment changes for every git process: `Some` sets, `None` removes.
    env: Vec<(OsString, Option<OsString>)>,
}

impl GitCli {
    /// Opens the repository containing `start` (`git rev-parse --show-toplevel`).
    /// Runs with the inherited environment; [`GitCli::with_env`] applies afterwards.
    pub fn discover(start: &Path) -> Result<Self, GitError> {
        let args = os_args(["rev-parse", "--show-toplevel"]);
        let mut command = Command::new("git");
        command.arg("-C").arg(start).args(&args);
        let output = stdout_string(&args, checked(&args, command.output()?)?)?;
        Ok(Self {
            root: PathBuf::from(output.trim_end_matches(['\n', '\r'])),
            env: Vec::new(),
        })
    }

    /// Sets an environment variable for every git process this instance starts.
    pub fn with_env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), Some(value.into())));
        self
    }

    /// Removes an inherited environment variable for every git process this instance
    /// starts.
    pub fn without_env(mut self, key: impl Into<OsString>) -> Self {
        self.env.push((key.into(), None));
        self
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
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.root).args(args);
        for (key, value) in &self.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        Ok(command.output()?)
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

    /// `git remote get-url [options] -- <remote>`, `None` if there is no such remote.
    fn configured_remote_url(
        &self,
        remote: &str,
        options: &[&str],
    ) -> Result<Option<String>, GitError> {
        let remotes = self.run(["remote"])?;
        if !remotes.lines().any(|name| name == remote) {
            return Ok(None);
        }
        let mut args = os_args(["remote", "get-url"]);
        args.extend(os_args(options));
        args.extend(os_args(["--", remote]));
        let output = self.run(args)?;
        Ok(Some(output.trim_end().to_owned()))
    }

    /// Commit `reference` points to (peeled) at the push URL of `remote`.
    fn remote_commit(&self, remote: &str, reference: &str) -> Result<Option<CommitId>, GitError> {
        // `remote.<name>.pushurl` may differ from the fetch URL `ls-remote` would use.
        let push_url = self.configured_remote_url(remote, &["--push"])?;
        let peeled_reference = format!("{reference}^{{}}");
        let output = self.run([
            "ls-remote",
            "--",
            push_url.as_deref().unwrap_or(remote),
            reference,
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
}

impl Repo for GitCli {
    fn head(&self) -> Result<CommitId, GitError> {
        let args = os_args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
        match self.run_optional(&args)? {
            Some(output) => Ok(CommitId(output.trim_end().to_owned())),
            None => Err(GitError::NoCommits),
        }
    }

    fn is_shallow(&self) -> Result<bool, GitError> {
        let args = os_args(["rev-parse", "--is-shallow-repository"]);
        match self.run(&args)?.trim_end() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(GitError::Output {
                args: display_args(&args),
                message: format!("expected `true` or `false`, got `{other}`"),
            }),
        }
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

    fn tags_merged_into(&self, commit: &CommitId) -> Result<HashSet<String>, GitError> {
        let merged = format!("--merged={commit}");
        let output = self.run([
            "for-each-ref",
            "--format=%(refname:strip=2)",
            merged.as_str(),
            "refs/tags",
        ])?;
        Ok(output.lines().map(str::to_owned).collect())
    }

    fn commits(
        &self,
        exclude: Option<&CommitId>,
        include: &CommitId,
    ) -> Result<Vec<RawCommit>, GitError> {
        // `-z` terminates each commit with NUL, and NUL cannot occur in commit messages,
        // so every commit is exactly three NUL-terminated fields.
        // Options that user config could turn into extra output are disabled explicitly.
        let mut args = os_args([
            "log",
            "-z",
            "--topo-order",
            "--no-show-signature",
            "--no-color",
            "--no-notes",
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

    fn commit_date(&self, commit: &CommitId) -> Result<jiff::civil::Date, GitError> {
        let args = os_args([
            "log",
            "-1",
            "--no-show-signature",
            "--no-color",
            "--format=%cs",
            commit.0.as_str(),
            "--",
        ]);
        let output = self.run(&args)?;
        let date = output.trim_end();
        date.parse().map_err(|error| GitError::Output {
            args: display_args(&args),
            message: format!("`{date}` is not a date: {error}"),
        })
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
            "--",
            name,
            commit.0.as_str(),
        ])?;
        Ok(())
    }

    fn delete_tag(&self, name: &str) -> Result<(), GitError> {
        self.run(["tag", "--delete", "--", name])?;
        Ok(())
    }

    fn reset_keep(&self, commit: &CommitId) -> Result<(), GitError> {
        self.run(["reset", "--quiet", "--keep", commit.0.as_str()])?;
        Ok(())
    }

    fn push_atomic(
        &self,
        remote: &str,
        branch: Option<&str>,
        tag: &str,
    ) -> Result<PushOutcome, GitError> {
        let mut args = os_args(["push", "--atomic", "--porcelain", "--", remote]);
        if let Some(branch) = branch {
            args.push(format!("HEAD:refs/heads/{branch}").into());
        }
        args.push(format!("refs/tags/{tag}").into());

        let output = self.output(&args)?;
        if output.status.success() {
            return Ok(PushOutcome::Pushed);
        }
        // Porcelain lines: `<flag>\t<from>:<to>\t<summary>`, flag `!` = rejected.
        // With `--atomic`, refs that were fine report `[rejected] (atomic push failed)`
        // and say nothing about the cause.
        let stdout = String::from_utf8_lossy(&output.stdout);
        let rejected: Vec<&str> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("!\t"))
            .collect();
        let summaries = rejected
            .iter()
            .filter_map(|line| line.split('\t').nth(1))
            .filter(|summary| !summary.ends_with("(atomic push failed)"));
        let mut reason = None;
        for summary in summaries {
            if summary.starts_with("[rejected]") {
                reason = Some(PushRejection::Stale);
                break;
            }
            if summary.starts_with("[remote rejected]") || summary.starts_with("[remote failure]") {
                reason = Some(PushRejection::Remote);
            }
        }
        let Some(reason) = reason else {
            return Err(command_error(&args, &output));
        };
        Ok(PushOutcome::Rejected {
            reason,
            message: rejected
                .iter()
                .map(|line| line.replace('\t', " "))
                .collect::<Vec<_>>()
                .join("\n"),
        })
    }

    fn remote_tag(&self, remote: &str, tag: &str) -> Result<Option<CommitId>, GitError> {
        self.remote_commit(remote, &format!("refs/tags/{tag}"))
    }

    fn remote_branch(&self, remote: &str, branch: &str) -> Result<Option<CommitId>, GitError> {
        self.remote_commit(remote, &format!("refs/heads/{branch}"))
    }

    fn remote_url(&self, remote: &str) -> Result<Option<String>, GitError> {
        self.configured_remote_url(remote, &[])
    }
}

/// `text` with the user info of every `scheme://user:password@host` URL in it replaced
/// by `***`, so that credentials in remote URLs never reach the output.
pub fn redact_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let authority_start = scheme_end + 3;
        out.push_str(&rest[..authority_start]);
        rest = &rest[authority_start..];
        let authority_end = rest
            .find(|c: char| c == '/' || c.is_whitespace())
            .unwrap_or(rest.len());
        if let Some(at) = rest[..authority_end].rfind('@') {
            out.push_str("***");
            rest = &rest[at..];
        }
    }
    out.push_str(rest);
    out
}

fn os_args<I, S>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    args.into_iter().map(Into::into).collect()
}

fn display_args(args: &[OsString]) -> String {
    let args = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    redact_credentials(&args)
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
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim_end();
    let message = if stderr.is_empty() {
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned()
    } else {
        stderr.to_owned()
    };
    GitError::Command {
        args: display_args(args),
        stderr: message,
    }
}

fn stdout_string(args: &[OsString], stdout: Vec<u8>) -> Result<String, GitError> {
    String::from_utf8(stdout).map_err(|error| GitError::Output {
        args: display_args(args),
        message: format!("not UTF-8: {error}"),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn command_error_falls_back_to_stdout_when_stderr_is_empty() {
        let cases = [
            ("", "only stdout\n", "only stdout"),
            ("from stderr\n", "from stdout\n", "from stderr"),
            ("", "", ""),
        ];

        let messages: Vec<String> = cases
            .iter()
            .map(|(stderr, stdout, _)| {
                let output = Output {
                    status: ExitStatus::from_raw(1 << 8),
                    stdout: stdout.as_bytes().to_vec(),
                    stderr: stderr.as_bytes().to_vec(),
                };
                command_error(&os_args(["push"]), &output).to_string()
            })
            .collect();

        let expected: Vec<String> = cases
            .iter()
            .map(|(_, _, message)| format!("`git push` failed: {message}"))
            .collect();
        assert_eq!(messages, expected);
    }

    #[test]
    fn credentials_in_urls_are_redacted() {
        let cases = [
            (
                "https://x-access-token:ghs_secret@github.com/o/r.git",
                "https://***@github.com/o/r.git",
            ),
            ("https://ghp_secret@github.com", "https://***@github.com"),
            (
                "ls-remote -- https://u:p@host/a@b refs/tags/v1 ssh://git@host/x",
                "ls-remote -- https://***@host/a@b refs/tags/v1 ssh://***@host/x",
            ),
            (
                "https://github.com/o/r.git git@github.com:o/r.git /srv/a@b",
                "https://github.com/o/r.git git@github.com:o/r.git /srv/a@b",
            ),
        ];

        let redacted = cases.map(|(text, _)| redact_credentials(text));

        assert_eq!(redacted, cases.map(|(_, expected)| expected.to_owned()));
    }

    #[test]
    fn displayed_args_hide_credentials() {
        let args = os_args(["push", "--", "https://user:secret@example.com/r.git", "v1"]);

        assert_eq!(
            display_args(&args),
            "push -- https://***@example.com/r.git v1"
        );
    }
}
