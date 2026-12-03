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
//! - `bench` — the concurrent benchmarking engine
//! - `report` — human readable and JSON reports plus the live progress line

pub mod cli;
pub mod stats;
