//! `strike` — a fast HTTP benchmarking CLI.
//!
//! The executable is a thin wrapper around the `strike` library; the engine
//! and the report are added in the following commits, one concern at a time.

use anyhow::Result;
use clap::Parser;
use strike::cli;

fn main() -> Result<()> {
    let cli = cli::Cli::parse();
    let config = cli::Config::from_cli(cli)?;

    // The engine and the report land in the following commits.
    println!(
        "target: {} ({} connections, {})",
        config.url,
        config.concurrency,
        config.mode_label()
    );

    Ok(())
}
