//! `strike` — a fast HTTP benchmarking CLI.
//!
//! The executable is a thin wrapper around the `strike` library; the command
//! line interface, the engine and the report are added in the following
//! commits, one concern at a time.

use clap::Parser;
use strike::cli;

fn main() {
    let cli = cli::Cli::parse();
    println!("target: {}", cli.url);
}
