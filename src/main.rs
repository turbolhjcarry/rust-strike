//! `strike` — a fast HTTP benchmarking CLI.
//!
//! The executable is a thin wrapper around the `strike` library; the engine
//! is added in the following commit.

use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use strike::cli;
use strike::report;
use strike::stats::{SharedStats, Summary, WorkerStats};

fn main() -> Result<()> {
    let cli = cli::Cli::parse();
    let config = cli::Config::from_cli(cli)?;

    // The engine lands in the following commit; render a synthetic report for
    // now so the rendering layer can be reviewed on its own.
    let mut worker = WorkerStats::new();
    for _ in 0..10 {
        worker.record_ok(200, Duration::from_millis(7), 48);
    }
    let shared = SharedStats::new();
    shared.flush(&mut worker);
    shared.record_connect(Duration::from_millis(1));

    let summary = Summary::merge(
        &shared.latency(),
        &shared.connect(),
        vec![worker],
        Duration::from_secs(1),
        &config.percentiles,
    );

    report::render(&config, &summary)?;

    Ok(())
}
