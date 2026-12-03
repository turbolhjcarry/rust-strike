//! Rendering of benchmark results, both as a human readable report and as a
//! machine readable JSON document.

use std::collections::BTreeMap;
use std::io::Write;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::cli::{Config, Format};
use crate::stats::{Snapshot, Summary};

/// ANSI escape helper that can be turned off globally.
struct Paint {
    enabled: bool,
}

impl Paint {
    fn wrap(&self, code: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn bold(&self, text: &str) -> String {
        self.wrap("1", text)
    }

    fn dim(&self, text: &str) -> String {
        self.wrap("2", text)
    }

    fn green(&self, text: &str) -> String {
        self.wrap("32", text)
    }

    fn yellow(&self, text: &str) -> String {
        self.wrap("33", text)
    }

    fn red(&self, text: &str) -> String {
        self.wrap("31", text)
    }

    fn cyan(&self, text: &str) -> String {
        self.wrap("36", text)
    }
}

/// Render one line made of `label value` pairs.
fn row(paint: &Paint, cells: &[(&str, String)]) -> String {
    let mut line = String::from("  ");
    for (label, value) in cells {
        line.push_str(&paint.dim(label));
        line.push_str(value);
        line.push_str("   ");
    }
    while line.ends_with(' ') {
        line.pop();
    }
    line.push('\n');
    line
}

/// Print the report and, when requested, also write the JSON document to disk.
pub fn render(config: &Config, summary: &Summary) -> Result<()> {
    match config.format {
        Format::Json => {
            let json = json_report(config, summary)?;
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{json}").context("failed to write to stdout")?;
        }
        Format::Text => {
            print!("{}", text_report(config, summary));
        }
    }

    if let Some(path) = &config.output {
        let json = json_report(config, summary)?;
        std::fs::write(path, json)
            .with_context(|| format!("failed to write the report to {}", path.display()))?;
    }

    Ok(())
}

/// Render the live progress line that is written to stderr while a run is in
/// flight.
pub fn progress_line(snapshot: &Snapshot, elapsed: std::time::Duration) -> String {
    let rps = if elapsed.as_secs_f64() > 0.0 {
        snapshot.requests as f64 / elapsed.as_secs_f64()
    } else {
        0.0
    };

    let mut parts = vec![
        format!("{:>6.1}s", elapsed.as_secs_f64()),
        format!("{:>9} req", thousands(snapshot.requests)),
        format!("{:>8} req/s", thousands(rps.round() as u64)),
        format!("{:>9}", fmt_bytes(snapshot.bytes)),
    ];
    if let Some(p50) = snapshot.p50 {
        parts.push(format!("p50 {}", fmt_duration(p50)));
    }
    if let Some(p99) = snapshot.p99 {
        parts.push(format!("p99 {}", fmt_duration(p99)));
    }
    if let Some(connect) = snapshot.connect_mean {
        parts.push(format!("connect {}", fmt_duration(connect)));
    }
    if snapshot.errors > 0 {
        parts.push(format!("{} errors", thousands(snapshot.errors)));
    }

    parts.join(" │ ")
}

/// Build the human readable report.
pub fn text_report(config: &Config, summary: &Summary) -> String {
    let paint = Paint { enabled: config.color };
    let mut out = String::new();

    out.push_str(&format!(
        "{} {}\n",
        paint.bold("strike"),
        paint.dim(env!("CARGO_PKG_VERSION"))
    ));
    out.push_str(&format!("  {}\n", paint.cyan(&config.url)));
    out.push('\n');

    out.push_str(&row(
        &paint,
        &[
            ("concurrency ", config.concurrency.to_string()),
            ("duration ", config.mode_label()),
            (
                "keep-alive ",
                if config.keep_alive { "on" } else { "off" }.to_string(),
            ),
        ],
    ));
    out.push('\n');

    let failed_text = if summary.failed > 0 {
        paint.red(&thousands(summary.failed))
    } else {
        paint.green("0")
    };
    out.push_str(&row(
        &paint,
        &[
            ("requests    ", thousands(summary.total_requests)),
            ("successful ", paint.green(&thousands(summary.successful))),
            ("failed     ", failed_text),
            ("errors     ", thousands(summary.errors)),
        ],
    ));

    let share = if summary.total_requests == 0 {
        0.0
    } else {
        summary.successful as f64 * 100.0 / summary.total_requests as f64
    };
    out.push_str(&row(
        &paint,
        &[
            ("throughput  ", format!("{} req/s", thousands(summary.throughput_rps().round() as u64))),
            ("transferred ", fmt_bytes(summary.bytes)),
            ("avg size    ", fmt_bytes(summary.avg_bytes() as u64)),
            ("success rate ", format!("{share:.1}%")),
        ],
    ));

    out.push_str(&row(
        &paint,
        &[
            ("latency     ", format!("min {}", fmt_duration(summary.min))),
            ("avg ", fmt_duration(summary.mean)),
            ("max ", fmt_duration(summary.max)),
            ("stddev ", fmt_duration(summary.stddev)),
        ],
    ));

    if !summary.percentiles.is_empty() {
        let labels: Vec<String> = summary
            .percentiles
            .iter()
            .map(|(p, _)| format!("p{} ", trim_float(*p)))
            .collect();
        let cells: Vec<(&str, String)> = summary
            .percentiles
            .iter()
            .zip(labels.iter())
            .map(|((_, value), label)| (label.as_str(), fmt_duration(*value)))
            .collect();
        out.push_str(&row(&paint, &cells));
    }
    out.push('\n');

    // Connection setup, measured separately from the request latency.
    if let Some(connect) = &summary.connect {
        out.push_str(&format!(
            "{}\n",
            paint.bold("Connection setup (measured separately from request latency)")
        ));
        out.push_str(&row(
            &paint,
            &[
                ("samples ", thousands(connect.samples)),
                ("min ", fmt_duration(connect.min)),
                ("avg ", fmt_duration(connect.mean)),
                ("p95 ", fmt_duration(connect.p95)),
                ("p99 ", fmt_duration(connect.p99)),
                ("max ", fmt_duration(connect.max)),
            ],
        ));
        if config.keep_alive {
            out.push_str(&format!(
                "  {}\n",
                paint.dim("connections were warmed up, so the request latency above excludes the setup cost")
            ));
        } else {
            out.push_str(&format!(
                "  {}\n",
                paint.yellow(
                    "keep-alive is off, every request pays the connection setup cost again"
                )
            ));
        }
        out.push('\n');
    }

    // Latency distribution.
    out.push_str(&format!("{}\n", paint.bold("Latency distribution")));
    let max_count = summary
        .buckets
        .iter()
        .map(|b| b.count)
        .max()
        .unwrap_or(0)
        .max(1);
    let bar_width = 28usize;
    for bucket in &summary.buckets {
        let filled = ((bucket.count as f64 / max_count as f64) * bar_width as f64).round() as usize;
        let bar = "█".repeat(filled);
        let bar = if config.color {
            paint.cyan(&bar)
        } else {
            bar
        };
        out.push_str(&format!(
            "  {:<10} {} {:>10}  {:>6}\n",
            bucket.label,
            bar,
            thousands(bucket.count),
            format!("{:.1}%", bucket.percent)
        ));
    }
    out.push('\n');

    // Status codes.
    out.push_str(&format!("{}\n", paint.bold("Status codes")));
    if summary.statuses.is_empty() {
        out.push_str(&format!("  {}\n", paint.dim("no responses")));
    }
    for (code, count) in &summary.statuses {
        let share = if summary.total_requests == 0 {
            0.0
        } else {
            *count as f64 / summary.total_requests as f64 * 100.0
        };
        let label = code.to_string();
        let colored = match code {
            c if *c < 300 => paint.green(&label),
            c if *c < 400 => paint.cyan(&label),
            c if *c < 500 => paint.yellow(&label),
            _ => paint.red(&label),
        };
        out.push_str(&format!(
            "  {} {:>10}  {:>6}\n",
            colored,
            thousands(*count),
            format!("{share:.1}%")
        ));
    }

    // Latency broken down per status code.
    if summary.status_latency.len() > 1 {
        out.push('\n');
        out.push_str(&format!("{}\n", paint.bold("Latency by status code")));
        out.push_str(&format!(
            "  {}{}{}{}{}{}\n",
            paint.dim("code"),
            paint.dim("      count"),
            paint.dim("     share"),
            paint.dim("      mean"),
            paint.dim("       p50"),
            paint.dim("       p99")
        ));
        for status in &summary.status_latency {
            let label = status.code.to_string();
            let colored = match status.code {
                c if c < 300 => paint.green(&label),
                c if c < 400 => paint.cyan(&label),
                c if c < 500 => paint.yellow(&label),
                _ => paint.red(&label),
            };
            out.push_str(&format!(
                "  {} {:>10}  {:>8}  {:>10}  {:>9}  {:>9}\n",
                colored,
                thousands(status.count),
                format!("{:.1}%", status.percent),
                fmt_duration(status.mean),
                fmt_duration(status.p50),
                fmt_duration(status.p99)
            ));
        }
    }

    if !summary.errors_by_kind.is_empty() {
        out.push('\n');
        out.push_str(&format!("{}\n", paint.bold("Errors")));
        for (kind, count) in &summary.errors_by_kind {
            out.push_str(&format!(
                "  {} {:>10}\n",
                paint.red(kind.label()),
                thousands(*count)
            ));
        }
    }

    if summary.interrupted {
        out.push('\n');
        out.push_str(&format!(
            "  {}\n",
            paint.yellow("run stopped early with Ctrl+C, results are partial")
        ));
    }

    out
}

/// JSON representation of a run.
#[derive(Serialize)]
struct JsonReport {
    tool: &'static str,
    version: &'static str,
    url: String,
    concurrency: usize,
    mode: String,
    keep_alive: bool,
    elapsed_ms: u64,
    interrupted: bool,
    total_requests: u64,
    successful: u64,
    failed: u64,
    errors: u64,
    throughput_rps: f64,
    bytes_received: u64,
    avg_response_bytes: f64,
    latency_ms: LatencyReport,
    status_codes: BTreeMap<String, u64>,
    error_kinds: BTreeMap<String, u64>,
    latency_distribution: Vec<BucketReport>,
    connection_setup: Option<ConnectReport>,
    status_latency: Vec<StatusLatencyReport>,
}

/// Connection setup cost, measured separately from the request latency.
#[derive(Serialize)]
struct ConnectReport {
    samples: u64,
    min_ms: f64,
    mean_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
}

/// Latency breakdown for one status code.
#[derive(Serialize)]
struct StatusLatencyReport {
    code: u16,
    count: u64,
    percent: f64,
    mean_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
}

/// Latency figures, all expressed in milliseconds.
#[derive(Serialize)]
struct LatencyReport {
    min: f64,
    max: f64,
    mean: f64,
    stddev: f64,
    percentiles: BTreeMap<String, f64>,
}

/// One entry of the latency distribution.
#[derive(Serialize)]
struct BucketReport {
    range: String,
    count: u64,
    percent: f64,
}

/// Build the JSON document.
pub fn json_report(config: &Config, summary: &Summary) -> Result<String> {
    let mut percentiles = BTreeMap::new();
    for (p, value) in &summary.percentiles {
        percentiles.insert(format!("p{}", trim_float(*p)), as_ms(*value));
    }

    let report = JsonReport {
        tool: "strike",
        version: env!("CARGO_PKG_VERSION"),
        url: config.url.clone(),
        concurrency: config.concurrency,
        mode: config.mode_label(),
        keep_alive: config.keep_alive,
        elapsed_ms: summary.elapsed.as_millis() as u64,
        interrupted: summary.interrupted,
        total_requests: summary.total_requests,
        successful: summary.successful,
        failed: summary.failed,
        errors: summary.errors,
        throughput_rps: (summary.throughput_rps() * 100.0).round() / 100.0,
        bytes_received: summary.bytes,
        avg_response_bytes: (summary.avg_bytes() * 100.0).round() / 100.0,
        latency_ms: LatencyReport {
            min: as_ms(summary.min),
            max: as_ms(summary.max),
            mean: as_ms(summary.mean),
            stddev: as_ms(summary.stddev),
            percentiles,
        },
        status_codes: summary
            .statuses
            .iter()
            .map(|(code, count)| (code.to_string(), *count))
            .collect(),
        error_kinds: summary
            .errors_by_kind
            .iter()
            .map(|(kind, count)| (kind.label().to_string(), *count))
            .collect(),
        latency_distribution: summary
            .buckets
            .iter()
            .map(|b| BucketReport {
                range: b.label.clone(),
                count: b.count,
                percent: (b.percent * 100.0).round() / 100.0,
            })
            .collect(),
        connection_setup: summary.connect.as_ref().map(|c| ConnectReport {
            samples: c.samples,
            min_ms: as_ms(c.min),
            mean_ms: as_ms(c.mean),
            p95_ms: as_ms(c.p95),
            p99_ms: as_ms(c.p99),
            max_ms: as_ms(c.max),
        }),
        status_latency: summary
            .status_latency
            .iter()
            .map(|s| StatusLatencyReport {
                code: s.code,
                count: s.count,
                percent: (s.percent * 100.0).round() / 100.0,
                mean_ms: as_ms(s.mean),
                p50_ms: as_ms(s.p50),
                p95_ms: as_ms(s.p95),
                p99_ms: as_ms(s.p99),
            })
            .collect(),
    };

    serde_json::to_string_pretty(&report).context("failed to serialize the report")
}

/// Duration as a float number of milliseconds.
fn as_ms(duration: std::time::Duration) -> f64 {
    (duration.as_micros() as f64 / 1000.0 * 100.0).round() / 100.0
}

/// Format a duration with a unit that suits its magnitude.
fn fmt_duration(duration: std::time::Duration) -> String {
    let micros = duration.as_micros() as f64;
    if micros < 1_000.0 {
        format!("{micros:.1}us")
    } else if micros < 1_000_000.0 {
        format!("{:.2}ms", micros / 1_000.0)
    } else {
        format!("{:.2}s", micros / 1_000_000.0)
    }
}

/// Format a byte count with a binary unit.
fn fmt_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", UNITS[unit])
}

/// Group an integer with thousands separators.
fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let len = digits.len();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (len - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Render a float without a trailing `.0`.
fn trim_float(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_groups_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn durations_pick_a_readable_unit() {
        assert_eq!(fmt_duration(std::time::Duration::from_micros(500)), "500.0us");
        assert_eq!(fmt_duration(std::time::Duration::from_millis(12)), "12.00ms");
        assert_eq!(fmt_duration(std::time::Duration::from_secs(3)), "3.00s");
    }

    #[test]
    fn bytes_use_binary_units() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2.00 KB");
    }

    #[test]
    fn floats_lose_trailing_zeros() {
        assert_eq!(trim_float(50.0), "50");
        assert_eq!(trim_float(99.5), "99.5");
    }

    #[test]
    fn a_row_pairs_every_label_with_a_value() {
        let paint = Paint { enabled: false };
        let line = row(&paint, &[("a ", "1".to_string()), ("b ", "2".to_string())]);
        assert_eq!(line, "  a 1   b 2\n");
    }
}
