//! `strike` — a fast HTTP benchmarking CLI.
//!
//! The executable is a thin wrapper around the `strike` library: it parses
//! the command line, runs the benchmark and hands the result to the report.

use anyhow::Result;
use clap::Parser;
use strike::{bench, cli, report};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = cli::Cli::parse();
    let config = cli::Config::from_cli(cli)?;

    let summary = bench::run(&config).await?;
    report::render(&config, &summary)?;

    Ok(())
}
