//! Command line surface: argument definitions and the validated, resolved
//! configuration that the rest of the program consumes.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, ValueEnum};

/// A fast HTTP benchmarking CLI.
#[derive(Parser, Debug)]
#[command(
    name = "strike",
    version,
    about = "A fast HTTP benchmarking CLI written in Rust",
    long_about = None,
)]
pub struct Cli {
    /// Target URL to benchmark.
    #[arg(value_name = "URL")]
    pub url: String,

    /// Number of concurrent connections.
    #[arg(short = 'c', long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..))]
    pub concurrency: u32,

    /// Duration of the test in seconds. Mutually exclusive with --requests.
    #[arg(short = 'd', long, value_parser = clap::value_parser!(u64).range(1..))]
    pub duration: Option<u64>,

    /// Total number of requests to send. Mutually exclusive with --duration.
    #[arg(short = 'n', long, value_parser = clap::value_parser!(u64).range(1..))]
    pub requests: Option<u64>,

    /// HTTP method to use.
    #[arg(short = 'X', long, value_enum, default_value_t = Method::Get)]
    pub method: Method,

    /// Extra request header in "Key: Value" form. Repeatable.
    #[arg(short = 'H', long = "header", value_name = "KEY: VALUE")]
    pub headers: Vec<String>,

    /// Raw request body.
    #[arg(short = 'b', long, value_name = "DATA")]
    pub body: Option<String>,

    /// JSON request body. Sets Content-Type: application/json automatically.
    #[arg(long, value_name = "JSON")]
    pub json: Option<String>,

    /// Content-Type header used for the request body.
    #[arg(short = 'T', long, value_name = "MIME")]
    pub content_type: Option<String>,

    /// Skip TLS certificate verification.
    #[arg(long)]
    pub insecure: bool,

    /// Per-request timeout in milliseconds.
    #[arg(long, default_value_t = 5000, value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: u64,

    /// Number of warm-up requests each worker sends before the measurement
    /// starts. Use 0 to include the connection setup in the request latency.
    #[arg(long, default_value_t = 1)]
    pub warmup: u64,

    /// Disable HTTP keep-alive so every request opens a fresh connection.
    #[arg(long)]
    pub no_keep_alive: bool,

    /// User-Agent header sent with every request.
    #[arg(long, default_value = concat!("strike/", env!("CARGO_PKG_VERSION")))]
    pub user_agent: String,

    /// Percentiles to report, comma separated.
    #[arg(long, value_delimiter = ',', default_value = "50,75,90,95,99")]
    pub percentiles: Vec<f64>,

    /// Report format written to stdout.
    #[arg(long, value_enum, default_value_t = Format::Text)]
    pub format: Format,

    /// Also write the JSON report to this file.
    #[arg(short = 'o', long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Disable ANSI colors in the text report.
    #[arg(long)]
    pub no_color: bool,

    /// Disable the live progress display (it is written to stderr).
    #[arg(long)]
    pub no_progress: bool,
}

/// HTTP methods understood by the tool.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl From<Method> for reqwest::Method {
    fn from(m: Method) -> Self {
        match m {
            Method::Get => reqwest::Method::GET,
            Method::Head => reqwest::Method::HEAD,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Patch => reqwest::Method::PATCH,
            Method::Delete => reqwest::Method::DELETE,
        }
    }
}

impl std::fmt::Display for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Method::Get => "get",
            Method::Head => "head",
            Method::Post => "post",
            Method::Put => "put",
            Method::Patch => "patch",
            Method::Delete => "delete",
        };
        f.write_str(name)
    }
}

/// Output format for the human facing report.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Human readable summary with a latency distribution chart.
    Text,
    /// Machine readable JSON document.
    Json,
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Format::Text => "text",
            Format::Json => "json",
        };
        f.write_str(name)
    }
}

/// How the benchmark decides when to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Keep running for a fixed wall-clock duration.
    Duration(Duration),
    /// Send a fixed total number of requests.
    Requests(u64),
}

/// A validated configuration. Everything the engine needs, already checked.
#[derive(Clone, Debug)]
pub struct Config {
    pub url: String,
    pub concurrency: usize,
    pub mode: Mode,
    pub method: Method,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub insecure: bool,
    pub timeout: Duration,
    pub warmup: u64,
    pub keep_alive: bool,
    pub user_agent: String,
    pub percentiles: Vec<f64>,
    pub format: Format,
    pub output: Option<PathBuf>,
    pub color: bool,
    pub progress: bool,
}

impl Config {
    /// Validate the parsed CLI arguments and turn them into a `Config`.
    pub fn from_cli(cli: Cli) -> Result<Self> {
        let url = reqwest::Url::parse(&cli.url)
            .with_context(|| format!("invalid URL: {}", cli.url))?;
        if url.scheme() != "http" && url.scheme() != "https" {
            bail!("unsupported URL scheme '{}', expected http or https", url.scheme());
        }

        let mode = match (cli.duration, cli.requests) {
            (Some(_), Some(_)) => bail!("--duration and --requests are mutually exclusive"),
            (Some(d), None) => Mode::Duration(Duration::from_secs(d)),
            (None, Some(n)) => Mode::Requests(n),
            (None, None) => Mode::Duration(Duration::from_secs(10)),
        };

        if cli.body.is_some() && cli.json.is_some() {
            bail!("--body and --json are mutually exclusive");
        }

        let mut headers = Vec::with_capacity(cli.headers.len() + 1);
        for raw in &cli.headers {
            let (key, value) = raw
                .split_once(':')
                .with_context(|| format!("invalid header '{raw}', expected 'Key: Value'"))?;
            let key = key.trim();
            if key.is_empty() {
                bail!("invalid header '{raw}', the name is empty");
            }
            headers.push((key.to_string(), value.trim().to_string()));
        }

        let body = match (&cli.json, &cli.body) {
            (Some(json), _) => {
                // Validate that the payload really is JSON before we start
                // firing requests at the target.
                serde_json::from_str::<serde_json::Value>(json)
                    .with_context(|| "--json payload is not valid JSON")?;
                headers.push(("content-type".to_string(), "application/json".to_string()));
                Some(json.clone().into_bytes())
            }
            (None, Some(body)) => Some(body.clone().into_bytes()),
            (None, None) => None,
        };
        if let Some(ct) = &cli.content_type {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
            headers.push(("content-type".to_string(), ct.clone()));
        }
        // A user supplied Connection header would fight with --no-keep-alive,
        // so it is always replaced by the option's own decision.
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("connection"));
        if cli.no_keep_alive {
            headers.push(("connection".to_string(), "close".to_string()));
        }

        if cli.percentiles.is_empty() {
            bail!("at least one percentile is required");
        }
        for p in &cli.percentiles {
            if !p.is_finite() || *p <= 0.0 || *p > 100.0 {
                bail!("percentile {p} is out of range, expected a value in (0, 100]");
            }
        }
        let mut percentiles = cli.percentiles.clone();
        percentiles.sort_by(|a, b| a.partial_cmp(b).unwrap());
        percentiles.dedup();

        Ok(Config {
            url: url.to_string(),
            concurrency: cli.concurrency as usize,
            mode,
            method: cli.method,
            headers,
            body,
            insecure: cli.insecure,
            timeout: Duration::from_millis(cli.timeout),
            warmup: cli.warmup,
            keep_alive: !cli.no_keep_alive,
            user_agent: cli.user_agent,
            percentiles,
            format: cli.format,
            output: cli.output,
            color: !cli.no_color,
            progress: !cli.no_progress,
        })
    }

    /// A short human readable description of the run mode.
    pub fn mode_label(&self) -> String {
        match self.mode {
            Mode::Duration(d) => format!("{}s", d.as_secs()),
            Mode::Requests(n) => format!("{n} requests"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Config> {
        let mut argv = vec!["strike"];
        argv.extend_from_slice(args);
        Config::from_cli(Cli::parse_from(argv))
    }

    #[test]
    fn defaults_to_ten_second_run() {
        let cfg = parse(&["http://example.com"]).unwrap();
        assert_eq!(cfg.mode, Mode::Duration(Duration::from_secs(10)));
        assert_eq!(cfg.concurrency, 10);
        assert!(cfg.keep_alive);
    }

    #[test]
    fn rejects_two_modes() {
        let err = parse(&["http://example.com", "-d", "5", "-n", "100"]).unwrap_err();
        assert!(err.to_string().contains("mutually exclusive"));
    }

    #[test]
    fn rejects_bad_percentile() {
        let err = parse(&["http://example.com", "--percentiles", "0"]).unwrap_err();
        assert!(err.to_string().contains("out of range"));
    }

    #[test]
    fn parses_headers_and_body() {
        let cfg = parse(&["http://example.com", "-H", "X-Token: abc", "-b", "hello"]).unwrap();
        assert!(cfg.headers.iter().any(|(k, v)| k == "X-Token" && v == "abc"));
        assert_eq!(cfg.body.as_deref(), Some(&b"hello"[..]));
    }

    #[test]
    fn json_body_sets_content_type() {
        let cfg = parse(&["http://example.com", "--json", r#"{"a":1}"#]).unwrap();
        assert!(cfg
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v == "application/json"));
    }

    #[test]
    fn rejects_invalid_json_payload() {
        let err = parse(&["http://example.com", "--json", "{oops"]).unwrap_err();
        assert!(err.to_string().contains("not valid JSON"));
    }

    #[test]
    fn rejects_non_http_scheme() {
        let err = parse(&["ftp://example.com"]).unwrap_err();
        assert!(err.to_string().contains("unsupported URL scheme"));
    }

    #[test]
    fn percentiles_are_sorted_and_deduped() {
        let cfg = parse(&["http://example.com", "--percentiles", "99,50,99"]).unwrap();
        assert_eq!(cfg.percentiles, vec![50.0, 99.0]);
    }
}
