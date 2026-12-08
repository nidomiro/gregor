use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::anyhow;
use clap::{Args, Parser, Subcommand, ValueEnum};
use gregor::changelog;
use gregor::ci::{self, GitHubActions};
use gregor::config::{self, Config, ConfigError};
use gregor::context::Context;
use gregor::git::GitCli;
use gregor::planner::{PlanOutcome, ReleasePlan};
use gregor::report::{self, BumpReport, PlanReport, PlannedRelease};
use gregor::updaters::{FileChange, plan_file_updates};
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
    Plan(ReleaseArgs),
    /// Write the next release's version into the configured files.
    /// No commit, no tag, no push.
    Bump(ReleaseArgs),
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

fn plan(cli: &Cli, args: &ReleaseArgs) -> anyhow::Result<()> {
    let (repo, config) = open(cli)?;
    let context = load_context(cli, &repo, &config)?;
    let mut warnings: Vec<String> = context.warnings().iter().map(ToString::to_string).collect();
    let release = match context.plan(&args.channel, args.release_as.clone())? {
        PlanOutcome::Release(plan) => {
            warnings.extend(plan.warnings.iter().map(ToString::to_string));
            let file_changes = file_changes(&repo, &config, &plan)?;
            let entry = context.planned_entry(&plan, today());
            Some(PlannedRelease::new(&plan, entry, &file_changes))
        }
        PlanOutcome::NothingToRelease => None,
    };
    print_warnings(&warnings);
    let report = PlanReport {
        release_planned: release.is_some(),
        channel: args.channel.clone(),
        sha: context.head().0.clone(),
        release,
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
    print!("{stdout}");
    Ok(())
}

fn bump(cli: &Cli, args: &ReleaseArgs) -> anyhow::Result<()> {
    let (repo, config) = open(cli)?;
    let context = load_context(cli, &repo, &config)?;
    let mut warnings: Vec<String> = context.warnings().iter().map(ToString::to_string).collect();
    let report = match context.plan(&args.channel, args.release_as.clone())? {
        PlanOutcome::Release(plan) => {
            warnings.extend(plan.warnings.iter().map(ToString::to_string));
            let file_changes = file_changes(&repo, &config, &plan)?;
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

/// File changes for the planned version, reading files from the working tree.
fn file_changes(
    repo: &GitCli,
    config: &Config,
    plan: &ReleasePlan,
) -> anyhow::Result<Vec<FileChange>> {
    Ok(plan_file_updates(&config.files, &plan.version, |path| {
        fs::read_to_string(repo.root().join(path))
    })?)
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
