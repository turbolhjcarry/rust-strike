//! The benchmark engine.
//!
//! A run happens in three phases:
//!
//! 1. **Probe** – a handful of fresh connections are opened purely to measure
//!    how long a TCP + TLS handshake costs. That cost is reported separately
//!    from the request latency.
//! 2. **Warm up** – every worker sends a few throwaway requests so the
//!    connection pool is warm. Without this the first request of every
//!    connection would pay for the handshake and the reported latency would
//!    be dominated by connection setup instead of the server.
//! 3. **Measure** – the actual run. Workers keep private accumulators and
//!    periodically flush them into a shared histogram that also feeds the
//!    live progress display.

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use reqwest::Client;
use tokio::task::JoinSet;

use crate::cli::{Config, Mode};
use crate::stats::{ErrorKind, SharedStats, Summary, WorkerStats};

/// How often a worker flushes its samples into the shared histogram.
const FLUSH_INTERVAL: Duration = Duration::from_millis(200);

/// Upper bound on the number of connection setup samples that are taken.
const MAX_CONNECT_PROBES: usize = 8;

/// Run a benchmark described by `config` and return the merged summary.
pub async fn run(config: &Config) -> Result<Summary> {
    let client = build_client(config)?;
    let shared = Arc::new(SharedStats::new());

    // Phase 1: measure the connection setup cost on its own.
    probe_connections(config, &shared).await;

    // Phase 2: warm the pool so the measured phase does not pay for the
    // handshake.
    if config.warmup > 0 {
        warm_up(&client, config).await;
    }

    // Phase 3: measure.
    let started = Instant::now();
    let progress = start_progress(config, Arc::clone(&shared), started);
    let mut workers = JoinSet::new();

    match config.mode {
        Mode::Duration(duration) => {
            let deadline = Instant::now() + duration;
            for _ in 0..config.concurrency {
                let client = client.clone();
                let config = config.clone();
                let shared = Arc::clone(&shared);
                workers.spawn(async move { run_until(client, config, deadline, shared).await });
            }
        }
        Mode::Requests(total) => {
            let concurrency = config.concurrency as u64;
            let base = total / concurrency;
            let remainder = total % concurrency;
            for id in 0..concurrency {
                let count = base + u64::from(id < remainder);
                let client = client.clone();
                let config = config.clone();
                let shared = Arc::clone(&shared);
                workers.spawn(async move { run_count(client, config, count, shared).await });
            }
        }
    }

    let mut collected = Vec::with_capacity(config.concurrency);
    let interrupted = loop {
        tokio::select! {
            result = workers.join_next() => {
                match result {
                    Some(worker) => collected.push(worker.context("a benchmark worker panicked")?),
                    None => break false,
                }
            }
            _ = tokio::signal::ctrl_c() => {
                // Stop the run early but keep whatever was measured so far.
                workers.abort_all();
                break true;
            }
        }
    };

    let elapsed = started.elapsed();
    stop_progress(progress);

    let latency = shared.latency();
    let connect = shared.connect();
    let mut summary = Summary::merge(&latency, &connect, collected, elapsed, &config.percentiles);
    summary.interrupted = interrupted;
    Ok(summary)
}

/// Open a few fresh connections and time how long the setup takes.
///
/// The probes run one after another on purpose: establishing many
/// connections at the same time would measure the contention of that burst
/// instead of what a single connection costs.
async fn probe_connections(config: &Config, shared: &SharedStats) {
    let Ok(url) = reqwest::Url::parse(&config.url) else {
        return;
    };
    let samples = config.concurrency.min(MAX_CONNECT_PROBES);

    for _ in 0..samples {
        if let Ok(duration) = probe_connect(&url, config.insecure).await {
            shared.record_connect(duration);
        }
    }
}

/// Time a single TCP (+ TLS) connection setup.
async fn probe_connect(url: &reqwest::Url, insecure: bool) -> Result<Duration, ErrorKind> {
    let host = url.host_str().ok_or(ErrorKind::Other)?.to_string();
    let port = url.port_or_known_default().ok_or(ErrorKind::Other)?;

    let started = Instant::now();
    let stream = tokio::net::TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|_| ErrorKind::Connect)?;

    if url.scheme() == "https" {
        let mut builder = native_tls::TlsConnector::builder();
        if insecure {
            builder.danger_accept_invalid_certs(true);
        }
        let connector = builder.build().map_err(|_| ErrorKind::Other)?;
        let connector = tokio_native_tls::TlsConnector::from(connector);
        let _ = connector
            .connect(host.as_str(), stream)
            .await
            .map_err(|_| ErrorKind::Other)?;
    }

    Ok(started.elapsed())
}

/// Send a few throwaway requests so every worker holds an established
/// connection before the measured phase starts.
async fn warm_up(client: &Client, config: &Config) {
    let mut warmers = JoinSet::new();
    for _ in 0..config.concurrency {
        let client = client.clone();
        let config = config.clone();
        warmers.spawn(async move {
            for _ in 0..config.warmup {
                let _ = send(&client, &config).await;
            }
        });
    }
    while let Some(result) = warmers.join_next().await {
        let _ = result;
    }
}

/// Build the shared HTTP client used by every worker.
fn build_client(config: &Config) -> Result<Client> {
    let mut builder = Client::builder()
        .timeout(config.timeout)
        .user_agent(config.user_agent.clone())
        .pool_max_idle_per_host(config.concurrency)
        .tcp_nodelay(true);

    if config.insecure {
        builder = builder.danger_accept_invalid_certs(true);
    }
    if !config.keep_alive {
        // A zero sized idle pool forces a fresh connection per request.
        builder = builder.pool_max_idle_per_host(0);
    }

    builder.build().context("failed to build the HTTP client")
}

/// Assemble a request from the configuration.
fn build_request(client: &Client, config: &Config) -> reqwest::RequestBuilder {
    let mut request = client.request(config.method.into(), &config.url);
    for (key, value) in &config.headers {
        request = request.header(key, value);
    }
    if let Some(body) = &config.body {
        request = request.body(body.clone());
    }
    request
}

/// Perform one request and measure the full round trip including the body.
async fn send(
    client: &Client,
    config: &Config,
) -> std::result::Result<(u16, Duration, u64), ErrorKind> {
    let request = build_request(client, config).build().map_err(classify)?;
    let started = Instant::now();

    let response = client.execute(request).await.map_err(classify)?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(classify)?.len() as u64;

    Ok((status, started.elapsed(), bytes))
}

/// Map a transport failure onto a coarse error kind.
fn classify(error: reqwest::Error) -> ErrorKind {
    if error.is_timeout() {
        ErrorKind::Timeout
    } else if error.is_connect() {
        ErrorKind::Connect
    } else {
        ErrorKind::Other
    }
}

/// Worker that keeps sending requests until the deadline is reached.
async fn run_until(
    client: Client,
    config: Config,
    deadline: Instant,
    shared: Arc<SharedStats>,
) -> WorkerStats {
    let mut stats = WorkerStats::new();
    let mut last_flush = Instant::now();

    loop {
        if Instant::now() >= deadline {
            break;
        }
        match send(&client, &config).await {
            Ok((status, latency, bytes)) => stats.record_ok(status, latency, bytes),
            Err(kind) => stats.record_error(kind),
        }
        if last_flush.elapsed() >= FLUSH_INTERVAL {
            shared.flush(&mut stats);
            last_flush = Instant::now();
        }
    }

    shared.flush(&mut stats);
    stats
}

/// Worker that sends a fixed number of requests.
async fn run_count(
    client: Client,
    config: Config,
    count: u64,
    shared: Arc<SharedStats>,
) -> WorkerStats {
    let mut stats = WorkerStats::new();
    let mut last_flush = Instant::now();

    for _ in 0..count {
        match send(&client, &config).await {
            Ok((status, latency, bytes)) => stats.record_ok(status, latency, bytes),
            Err(kind) => stats.record_error(kind),
        }
        if last_flush.elapsed() >= FLUSH_INTERVAL {
            shared.flush(&mut stats);
            last_flush = Instant::now();
        }
    }

    shared.flush(&mut stats);
    stats
}

/// Start the live progress display, if the user wants one.
fn start_progress(
    config: &Config,
    shared: Arc<SharedStats>,
    started: Instant,
) -> Option<tokio::task::JoinHandle<()>> {
    if !config.progress {
        return None;
    }

    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(FLUSH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let snapshot = shared.snapshot();
            eprint!(
                "\r  {}",
                crate::report::progress_line(&snapshot, started.elapsed())
            );
            let _ = std::io::stderr().flush();
        }
    }))
}

/// Stop the live progress display and wipe the line it left behind.
fn stop_progress(handle: Option<tokio::task::JoinHandle<()>>) {
    let Some(handle) = handle else {
        return;
    };
    handle.abort();
    eprint!("\r{}\r", " ".repeat(120));
    let _ = std::io::stderr().flush();
}
