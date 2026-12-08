use std::path::PathBuf;

use clap::Parser;

/// Versions and releases applications in git repositories based on Conventional Commits.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Path to the config file.
    #[arg(long, global = true, default_value = gregor::config::DEFAULT_PATH)]
    config: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    gregor::config::Config::load(&cli.config)?;
    Ok(())
}
