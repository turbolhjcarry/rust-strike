//! `strike` — a fast HTTP benchmarking CLI.
//!
//! The crate is split into a library plus a thin binary, so that the command
//! line interface, the engine, the statistics and the report can be tested
//! and reused independently of the executable.
//!
//! The modules are added one concern per commit:
//!
//! - [`cli`] — argument definitions and validated configuration
//! - [`stats`] — latency histograms, percentiles and distribution buckets
//! - [`report`] — human readable and JSON reports plus the live progress line
//! - `bench` — the concurrent benchmarking engine

pub mod cli;
pub mod report;
pub mod stats;
