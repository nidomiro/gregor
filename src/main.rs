use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::anyhow;
use clap::{Args, Parser, Subcommand, ValueEnum};
use gregor::changelog;
use gregor::ci::{self, GitHubActions};
use gregor::config::{self, Config, ConfigError};
use gregor::context::{Context, NextRelease};
use gregor::forge::Forge as _;
use gregor::forge::github::{GitHub, RepoSlug};
use gregor::git::{GitCli, Repo as _, redact_credentials};
use gregor::planner::PlanOutcome;
use gregor::publish::{self, ReleaseError, ReleaseOptions};
use gregor::report::{
    self, BumpReport, PlanReport, PlannedRelease, PublishedRef, ReleaseReport, ReleaseStatus,
};
use gregor::version::STABLE;

/// Versions and releases applications in git repositories based on Conventional Commits.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Config file [default: gregor.toml in the repository root]
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Output format [default: markdown for `changelog`, text otherwise]
    #[arg(long, global = true, value_enum)]
    output: Option<OutputFormat>,

    /// Print what gregor finds in the repository to stderr
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show the next release: version, tag, file changes, and release notes.
    /// Writes nothing, except step outputs and job summary in GitHub Actions.
    Plan(PlanArgs),
    /// Write the next release's version into the configured files.
    /// No commit, no tag, no push.
    Bump(ReleaseArgs),
    /// Release: update files, commit (if files change), tag, push atomically, and
    /// create the GitHub Release. Needs GITHUB_TOKEN (or GH_TOKEN).
    Release(ReleaseCommandArgs),
    /// Print release notes of the next release, or of past releases with --all or --since.
    Changelog(ChangelogArgs),
}

#[derive(Debug, Args)]
struct ReleaseArgs {
    /// `stable` or a configured pre-release channel
    #[arg(long, default_value = STABLE)]
    channel: String,

    /// Release exactly this `major.minor.patch` version
    #[arg(long, value_name = "VERSION")]
    release_as: Option<semver::Version>,
}

#[derive(Debug, Args)]
struct PlanArgs {
    #[command(flatten)]
    release: ReleaseArgs,

    /// Exit with code 1 when there is nothing to release
    #[arg(long)]
    fail_if_empty: bool,
}

#[derive(Debug, Args)]
struct ReleaseCommandArgs {
    /// `stable` or a configured pre-release channel
    #[arg(long)]
    channel: String,

    /// Release exactly this `major.minor.patch` version
    #[arg(long, value_name = "VERSION")]
    release_as: Option<semver::Version>,

    /// Abort before writing anything unless the release gets this version
    #[arg(long, value_name = "VERSION")]
    expect_version: Option<String>,

    /// Abort before writing anything unless HEAD is this commit (full hash)
    #[arg(long, value_name = "SHA")]
    expect_sha: Option<String>,

    /// Remote to push to; its URL names the GitHub repository
    #[arg(long, default_value = "origin")]
    remote: String,

    /// Exit with code 1 when there is nothing to release
    #[arg(long)]
    fail_if_empty: bool,

    /// Run all checks and show what would happen, but write nothing
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Args)]
struct ChangelogArgs {
    /// Channel of the next release: `stable` or a configured pre-release channel
    #[arg(long, default_value = STABLE, conflicts_with_all = ["all", "since"])]
    channel: String,

    /// Entries for every release reachable from HEAD
    #[arg(long, conflicts_with = "since")]
    all: bool,

    /// Entries for every release reachable from HEAD that is newer than this tag
    #[arg(long, value_name = "TAG")]
    since: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    Text,
    Markdown,
    Json,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.command {
        Command::Plan(args) => plan(&cli, args),
        Command::Bump(args) => bump(&cli, args),
        Command::Release(args) => release(&cli, args),
        Command::Changelog(args) => changelog(&cli, args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn plan(cli: &Cli, args: &PlanArgs) -> anyhow::Result<()> {
    let (repo, config) = open(cli)?;
    let context = load_context(cli, &repo, &config)?;
    let channel = &args.release.channel;
    let mut warnings: Vec<String> = context.warnings().iter().map(ToString::to_string).collect();
    let mut already_released = None;
    let release = match context.next(channel, args.release.release_as.clone())? {
        NextRelease::Planned(plan) => {
            warnings.extend(plan.warnings.iter().map(ToString::to_string));
            let file_changes = publish::file_changes(repo.root(), &config, &plan.version)?;
            let entry = context.planned_entry(&plan, today());
            Some(PlannedRelease::new(&plan, entry, &file_changes))
        }
        NextRelease::Tagged(tagged) => match published_url(cli, &context, &tagged.release.tag)? {
            Some(url) => {
                already_released = Some(PublishedRef {
                    version: tagged.release.version.to_string(),
                    tag: tagged.release.tag.clone(),
                    url,
                });
                None
            }
            None => {
                let entry = context.released_entry(&tagged.release)?;
                Some(PlannedRelease::tagged(&tagged, entry))
            }
        },
        NextRelease::Nothing => None,
    };
    print_warnings(&warnings);
    let report = PlanReport {
        release_planned: release.is_some(),
        channel: channel.clone(),
        sha: context.head().0.clone(),
        release,
        already_released,
        warnings,
    };
    let stdout = match cli.output.unwrap_or(OutputFormat::Text) {
        OutputFormat::Text => report::render_plan_text(&report),
        OutputFormat::Markdown => report::render_plan_markdown(&report),
        OutputFormat::Json => format!("{}\n", serde_json::to_string_pretty(&report)?),
    };
    // CI files first: when writing them fails, nothing reads as a successful plan.
    let actions = GitHubActions::from_env();
    actions.write_outputs(&ci::plan_outputs(&report))?;
    actions.write_summary(&report::render_plan_markdown(&report))?;
    if !report.release_planned && args.fail_if_empty {
        return Err(nothing_to_release(channel));
    }
    print!("{stdout}");
    Ok(())
}

/// URL of the GitHub Release for `tag` when a token is set and `origin` is on GitHub;
/// `None` when it does not exist or gregor cannot ask.
fn published_url(
    cli: &Cli,
    context: &Context<'_, GitCli>,
    tag: &str,
) -> anyhow::Result<Option<String>> {
    let (Some(token), Some(slug)) = (env_github_token(), context.github()) else {
        verbose(
            cli,
            &format!("no GitHub token or repository; not checking whether `{tag}` is released"),
        );
        return Ok(None);
    };
    let slug = slug.clone();
    let found = runtime()?.block_on(async {
        let forge = github_forge(token, slug)?;
        anyhow::Ok(forge.find_release(tag).await?)
    })?;
    Ok(found.map(|release| release.url))
}

fn release(cli: &Cli, args: &ReleaseCommandArgs) -> anyhow::Result<()> {
    let (repo, config) = open(cli)?;
    // Everything the GitHub Release needs is checked before anything is written.
    let token = env_github_token().ok_or_else(|| {
        anyhow!("creating the GitHub Release needs an API token; set GITHUB_TOKEN (or GH_TOKEN)")
    })?;
    let slug = github_repository(&repo, &args.remote)?;
    verbose(cli, &format!("GitHub Releases of {}", slug.web_url()));
    let context = load_context(cli, &repo, &config)?;
    let options = ReleaseOptions {
        channel: &args.channel,
        release_as: args.release_as.clone(),
        expect_version: args.expect_version.as_deref(),
        expect_sha: args.expect_sha.as_deref(),
        remote: &args.remote,
        dry_run: args.dry_run,
        date: today(),
    };
    let result = runtime()?.block_on(async {
        let forge = github_forge(token, slug)?;
        anyhow::Ok(publish::release(&context, &repo, repo.root(), &config, &forge, &options).await)
    })?;
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            // Pushed without a GitHub Release: later steps must see what exists.
            if let ReleaseError::Publish { report, .. } = &error {
                write_release_ci(report)?;
            }
            return Err(error.into());
        }
    };
    print_warnings(&report.warnings);
    let stdout = match cli.output.unwrap_or(OutputFormat::Text) {
        OutputFormat::Text => report::render_release_text(&report),
        OutputFormat::Markdown => report::render_release_markdown(&report),
        OutputFormat::Json => format!("{}\n", serde_json::to_string_pretty(&report)?),
    };
    // CI files first: when writing them fails, nothing reads as a successful release.
    if !report.dry_run {
        write_release_ci(&report)?;
    }
    if report.status == ReleaseStatus::NothingToRelease && args.fail_if_empty {
        return Err(nothing_to_release(&args.channel));
    }
    print!("{stdout}");
    Ok(())
}

fn write_release_ci(report: &ReleaseReport) -> anyhow::Result<()> {
    let actions = GitHubActions::from_env();
    actions.write_outputs(&ci::release_outputs(report))?;
    actions.write_summary(&report::render_release_markdown(report))?;
    Ok(())
}

fn nothing_to_release(channel: &str) -> anyhow::Error {
    anyhow!("nothing to release in channel `{channel}` (--fail-if-empty)")
}

/// The API token for GitHub: `GITHUB_TOKEN`, else `GH_TOKEN`.
fn env_github_token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|token| !token.is_empty()))
}

/// Runtime for the commands that talk to GitHub.
fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| anyhow!("cannot start the async runtime: {error}"))
}

/// Client for `GITHUB_API_URL` (set by GitHub Actions), else api.github.com. Must be
/// called within the [`runtime`].
fn github_forge(token: String, slug: RepoSlug) -> anyhow::Result<GitHub> {
    let api = std::env::var("GITHUB_API_URL")
        .ok()
        .filter(|url| !url.is_empty());
    Ok(match api {
        Some(url) => GitHub::with_base_uri(token, slug, &url)?,
        None => GitHub::new(token, slug)?,
    })
}

/// The GitHub repository named by the fetch URL of `remote`.
fn github_repository(repo: &GitCli, remote: &str) -> anyhow::Result<RepoSlug> {
    let url = repo
        .remote_url(remote)?
        .ok_or_else(|| anyhow!("there is no remote `{remote}` to release to"))?;
    RepoSlug::from_remote_url(&url).map_err(|_| {
        anyhow!(
            "remote `{remote}` ({}) is not a GitHub repository; gregor release creates \
             GitHub Releases",
            redact_credentials(&url)
        )
    })
}

fn bump(cli: &Cli, args: &ReleaseArgs) -> anyhow::Result<()> {
    let (repo, config) = open(cli)?;
    let context = load_context(cli, &repo, &config)?;
    let mut warnings: Vec<String> = context.warnings().iter().map(ToString::to_string).collect();
    let report = match context.plan(&args.channel, args.release_as.clone())? {
        PlanOutcome::Release(plan) => {
            warnings.extend(plan.warnings.iter().map(ToString::to_string));
            let file_changes = publish::file_changes(repo.root(), &config, &plan.version)?;
            for change in &file_changes {
                let path = repo.root().join(&change.path);
                fs::write(&path, &change.after)
                    .map_err(|error| anyhow!("cannot write {}: {error}", path.display()))?;
            }
            BumpReport {
                release_planned: true,
                channel: args.channel.clone(),
                version: Some(plan.version.to_string()),
                tag: Some(plan.tag.clone()),
                files: file_changes
                    .iter()
                    .map(|change| report::display_path(&change.path))
                    .collect(),
            }
        }
        PlanOutcome::NothingToRelease => BumpReport {
            release_planned: false,
            channel: args.channel.clone(),
            version: None,
            tag: None,
            files: Vec::new(),
        },
    };
    print_warnings(&warnings);
    match cli.output.unwrap_or(OutputFormat::Text) {
        OutputFormat::Text | OutputFormat::Markdown => {
            print!("{}", report::render_bump_text(&report));
        }
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
    }
    Ok(())
}

fn changelog(cli: &Cli, args: &ChangelogArgs) -> anyhow::Result<()> {
    let (repo, config) = open(cli)?;
    let context = load_context(cli, &repo, &config)?;
    let mut warnings: Vec<String> = context.warnings().iter().map(ToString::to_string).collect();
    let mut notice = None;
    let entries = if args.all || args.since.is_some() {
        let entries = context.released_entries(args.since.as_deref())?;
        if entries.is_empty() {
            notice = Some(match &args.since {
                Some(tag) => {
                    format!(
                        "No releases with notable changes outside the history of `{tag}` are \
                         reachable from HEAD."
                    )
                }
                None => "No releases with notable changes are reachable from HEAD.".to_owned(),
            });
        }
        entries
    } else {
        match context.plan(&args.channel, None)? {
            PlanOutcome::Release(plan) => {
                warnings.extend(plan.warnings.iter().map(ToString::to_string));
                vec![context.planned_entry(&plan, today())]
            }
            PlanOutcome::NothingToRelease => {
                notice = Some(format!("Nothing to release in channel `{}`.", args.channel));
                Vec::new()
            }
        }
    };
    print_warnings(&warnings);
    if let Some(notice) = notice {
        eprintln!("{notice}");
    }
    match cli.output.unwrap_or(OutputFormat::Markdown) {
        OutputFormat::Text | OutputFormat::Markdown => {
            print!("{}", changelog::render_markdown(&entries));
        }
        OutputFormat::Json => println!("{}", changelog::render_json(&entries)?),
    }
    Ok(())
}

/// The repository containing the working directory and its config: `--config`, or
/// `gregor.toml` in the repository root, or the defaults when that file is missing.
fn open(cli: &Cli) -> anyhow::Result<(GitCli, Config)> {
    let cwd = std::env::current_dir()
        .map_err(|error| anyhow!("cannot determine the working directory: {error}"))?;
    let repo = GitCli::discover(&cwd)?;
    verbose(cli, &format!("repository: {}", repo.root().display()));
    let config = match &cli.config {
        Some(path) => {
            verbose(cli, &format!("config: {}", path.display()));
            Config::load(path)?
        }
        None => {
            let path = repo.root().join(config::DEFAULT_PATH);
            match Config::load(&path) {
                Err(ConfigError::Read { source, .. })
                    if source.kind() == io::ErrorKind::NotFound =>
                {
                    print_warnings(&[format!(
                        "no {} in {}; using the default configuration",
                        config::DEFAULT_PATH,
                        repo.root().display()
                    )]);
                    Config::default()
                }
                loaded => {
                    verbose(cli, &format!("config: {}", path.display()));
                    loaded?
                }
            }
        }
    };
    Ok((repo, config))
}

fn load_context<'a>(
    cli: &Cli,
    repo: &'a GitCli,
    config: &'a Config,
) -> anyhow::Result<Context<'a, GitCli>> {
    let context = Context::load(repo, config)?;
    if cli.verbose {
        let releases = context.releases();
        let reachable = releases.iter().filter(|release| release.reachable).count();
        verbose(cli, &format!("HEAD: {}", context.head()));
        verbose(
            cli,
            &format!(
                "releases: {} tagged, {reachable} reachable from HEAD",
                releases.len()
            ),
        );
        match context.github() {
            Some(slug) => verbose(cli, &format!("GitHub repository: {}", slug.web_url())),
            None => verbose(cli, "no GitHub remote `origin`; entries carry no links"),
        }
    }
    Ok(context)
}

/// Date for the planned release: today in the local time zone.
fn today() -> jiff::civil::Date {
    jiff::ZonedDateTime::now().date()
}

fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
}

fn verbose(cli: &Cli, message: &str) {
    if cli.verbose {
        eprintln!("info: {message}");
    }
}
