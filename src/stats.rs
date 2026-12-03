//! Latency accounting.
//!
//! Every worker keeps a private accumulator so that the hot path never
//! contends on a lock. The workers periodically *flush* their pending samples
//! into a shared histogram, which is both the source of truth for the overall
//! latency distribution and the data the live progress display renders.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use hdrhistogram::Histogram;

/// Upper bounds (in milliseconds) of the latency distribution buckets.
/// The last entry is `u64::MAX` and acts as the open ended "everything else"
/// bucket.
pub const BUCKET_BOUNDS_MS: [u64; 12] = [1, 2, 5, 10, 25, 50, 100, 250, 500, 1000, 5000, u64::MAX];

/// Number of distribution buckets.
pub const BUCKET_COUNT: usize = BUCKET_BOUNDS_MS.len();

/// Human readable labels matching `BUCKET_BOUNDS_MS`.
/// Bucket `i` holds the range `(BUCKET_BOUNDS_MS[i - 1], BUCKET_BOUNDS_MS[i]]`.
pub const BUCKET_LABELS: [&str; BUCKET_COUNT] = [
    "<=1ms", "1-2ms", "2-5ms", "5-10ms", "10-25ms", "25-50ms", "50-100ms", "100-250ms",
    "250-500ms", "500ms-1s", "1-5s", ">5s",
];

/// Highest latency that can be recorded, in microseconds (60 seconds).
const MAX_LATENCY_US: u32 = 60_000_000;

/// Significant digits kept in the main histogram.
const PRECISION: u8 = 3;

/// Significant digits kept in the per status code histograms. Those use a
/// coarser configuration because they only power a breakdown table and there
/// is one of them per status code.
const COMPACT_PRECISION: u8 = 2;

/// A histogram with the main configuration.
fn new_histogram() -> Histogram<u32> {
    Histogram::<u32>::new_with_bounds(1, MAX_LATENCY_US as u64, PRECISION).expect("valid bounds")
}

/// A smaller histogram used for the per status code breakdown.
fn new_compact_histogram() -> Histogram<u32> {
    Histogram::<u32>::new_with_bounds(1, MAX_LATENCY_US as u64, COMPACT_PRECISION)
        .expect("valid bounds")
}

/// Classification of a failed request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ErrorKind {
    /// The request exceeded the configured timeout.
    Timeout,
    /// The connection could not be established.
    Connect,
    /// Any other transport level failure.
    Other,
}

impl ErrorKind {
    /// Stable label used in reports.
    pub fn label(self) -> &'static str {
        match self {
            ErrorKind::Timeout => "timeout",
            ErrorKind::Connect => "connect",
            ErrorKind::Other => "other",
        }
    }
}

/// One bucket of the latency distribution.
#[derive(Clone, Debug)]
pub struct BucketStat {
    /// Human readable range, for example `1-2ms`.
    pub label: String,
    /// Number of requests that landed in this bucket.
    pub count: u64,
    /// Share of all responses, in percent.
    pub percent: f64,
}

/// Connection establishment cost, measured separately from request latency.
#[derive(Clone, Debug)]
pub struct ConnectSummary {
    /// Number of successful connection setups that were sampled.
    pub samples: u64,
    /// Fastest connection setup.
    pub min: Duration,
    /// Average connection setup.
    pub mean: Duration,
    /// 95th percentile of the connection setup.
    pub p95: Duration,
    /// 99th percentile of the connection setup.
    pub p99: Duration,
    /// Slowest connection setup.
    pub max: Duration,
}

/// Latency breakdown for a single status code.
#[derive(Clone, Debug)]
pub struct StatusSummary {
    /// The HTTP status code.
    pub code: u16,
    /// How many responses carried this status code.
    pub count: u64,
    /// Share of all responses, in percent.
    pub percent: f64,
    /// Average latency for this status code.
    pub mean: Duration,
    /// 50th percentile for this status code.
    pub p50: Duration,
    /// 95th percentile for this status code.
    pub p95: Duration,
    /// 99th percentile for this status code.
    pub p99: Duration,
}

/// Statistics collected by a single worker.
#[derive(Debug)]
pub struct WorkerStats {
    /// Samples that have not been flushed into the shared histogram yet.
    pending: Histogram<u32>,
    buckets: [u64; BUCKET_COUNT],
    statuses: BTreeMap<u16, u64>,
    status_hist: BTreeMap<u16, Histogram<u32>>,
    errors: BTreeMap<ErrorKind, u64>,
    bytes: u64,
    responses: u64,
    pending_requests: u64,
    pending_errors: u64,
    pending_bytes: u64,
}

impl WorkerStats {
    /// Create an empty accumulator.
    pub fn new() -> Self {
        WorkerStats {
            pending: new_histogram(),
            buckets: [0; BUCKET_COUNT],
            statuses: BTreeMap::new(),
            status_hist: BTreeMap::new(),
            errors: BTreeMap::new(),
            bytes: 0,
            responses: 0,
            pending_requests: 0,
            pending_errors: 0,
            pending_bytes: 0,
        }
    }

    /// Record a response that came back with a status code.
    pub fn record_ok(&mut self, status: u16, latency: Duration, bytes: u64) {
        let micros = latency.as_micros().min(MAX_LATENCY_US as u128) as u32;
        let micros = micros.max(1);

        let _ = self.pending.record(micros as u64);
        self.buckets[bucket_index(latency)] += 1;
        *self.statuses.entry(status).or_insert(0) += 1;
        let _ = self
            .status_hist
            .entry(status)
            .or_insert_with(new_compact_histogram)
            .record(micros as u64);

        self.bytes += bytes;
        self.responses += 1;
        self.pending_requests += 1;
        self.pending_bytes += bytes;
    }

    /// Record a transport level failure.
    pub fn record_error(&mut self, kind: ErrorKind) {
        *self.errors.entry(kind).or_insert(0) += 1;
        self.responses += 1;
        self.pending_requests += 1;
        self.pending_errors += 1;
    }
}

impl Default for WorkerStats {
    fn default() -> Self {
        Self::new()
    }
}

/// A point in time view of the shared statistics, used by the progress display.
#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    /// Responses received so far.
    pub requests: u64,
    /// Transport level failures so far.
    pub errors: u64,
    /// Bytes received so far.
    pub bytes: u64,
    /// Current median latency.
    pub p50: Option<Duration>,
    /// Current 99th percentile latency.
    pub p99: Option<Duration>,
    /// Average connection setup time.
    pub connect_mean: Option<Duration>,
}

/// Statistics shared by every worker.
///
/// Workers flush into this structure; the progress display and the final
/// report both read from it.
#[derive(Debug)]
pub struct SharedStats {
    inner: Mutex<SharedInner>,
}

#[derive(Debug)]
struct SharedInner {
    latency: Histogram<u32>,
    connect: Histogram<u32>,
    requests: u64,
    errors: u64,
    bytes: u64,
}

impl SharedStats {
    /// Create an empty shared accumulator.
    pub fn new() -> Self {
        SharedStats {
            inner: Mutex::new(SharedInner {
                latency: new_histogram(),
                connect: new_histogram(),
                requests: 0,
                errors: 0,
                bytes: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SharedInner> {
        // A poisoned lock would mean a worker panicked while holding it; the
        // data is still consistent enough to report, so recover instead of
        // taking the whole run down.
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Move a worker's pending samples into the shared histogram.
    pub fn flush(&self, worker: &mut WorkerStats) {
        let mut inner = self.lock();
        let _ = inner.latency.add(&worker.pending);
        worker.pending = new_histogram();

        inner.requests += worker.pending_requests;
        inner.errors += worker.pending_errors;
        inner.bytes += worker.pending_bytes;

        worker.pending_requests = 0;
        worker.pending_errors = 0;
        worker.pending_bytes = 0;
    }

    /// Record one connection setup measurement.
    pub fn record_connect(&self, duration: Duration) {
        let micros = duration.as_micros().min(MAX_LATENCY_US as u128) as u32;
        let mut inner = self.lock();
        let _ = inner.connect.record(micros.max(1) as u64);
    }

    /// A cheap point in time view for the progress display.
    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        let (p50, p99) = if inner.latency.is_empty() {
            (None, None)
        } else {
            (
                Some(Duration::from_micros(inner.latency.value_at_percentile(50.0) as u64)),
                Some(Duration::from_micros(inner.latency.value_at_percentile(99.0) as u64)),
            )
        };
        let connect_mean = if inner.connect.is_empty() {
            None
        } else {
            Some(Duration::from_micros(inner.connect.mean() as u64))
        };

        Snapshot {
            requests: inner.requests,
            errors: inner.errors,
            bytes: inner.bytes,
            p50,
            p99,
            connect_mean,
        }
    }

    /// A copy of the merged latency histogram.
    pub fn latency(&self) -> Histogram<u32> {
        self.lock().latency.clone()
    }

    /// A copy of the connection setup histogram.
    pub fn connect(&self) -> Histogram<u32> {
        self.lock().connect.clone()
    }
}

impl Default for SharedStats {
    fn default() -> Self {
        Self::new()
    }
}

/// The merged result of a whole benchmark run.
#[derive(Clone, Debug)]
pub struct Summary {
    /// Total requests that produced a response.
    pub total_requests: u64,
    /// Responses with a 2xx or 3xx status code.
    pub successful: u64,
    /// Responses with a 4xx or 5xx status code.
    pub failed: u64,
    /// Requests that never produced a response.
    pub errors: u64,
    /// Total bytes received in response bodies.
    pub bytes: u64,
    /// Wall clock duration of the measured phase.
    pub elapsed: Duration,
    /// Fastest response.
    pub min: Duration,
    /// Slowest response.
    pub max: Duration,
    /// Average latency.
    pub mean: Duration,
    /// Standard deviation of the latency.
    pub stddev: Duration,
    /// Requested percentiles and their values.
    pub percentiles: Vec<(f64, Duration)>,
    /// Status code counts, most frequent first.
    pub statuses: Vec<(u16, u64)>,
    /// Latency distribution buckets, from fastest to slowest.
    pub buckets: Vec<BucketStat>,
    /// Transport failures grouped by kind.
    pub errors_by_kind: Vec<(ErrorKind, u64)>,
    /// True when the run was stopped early with Ctrl+C.
    pub interrupted: bool,
    /// Connection establishment cost, when it was measured.
    pub connect: Option<ConnectSummary>,
    /// Latency broken down per status code.
    pub status_latency: Vec<StatusSummary>,
}

impl Summary {
    /// Merge every worker's accumulator into a single report.
    pub fn merge(
        latency: &Histogram<u32>,
        connect: &Histogram<u32>,
        workers: Vec<WorkerStats>,
        elapsed: Duration,
        percentiles: &[f64],
    ) -> Summary {
        let mut buckets = [0u64; BUCKET_COUNT];
        let mut statuses: BTreeMap<u16, u64> = BTreeMap::new();
        let mut errors: BTreeMap<ErrorKind, u64> = BTreeMap::new();
        let mut status_hist: BTreeMap<u16, Histogram<u32>> = BTreeMap::new();
        let mut bytes = 0u64;

        for w in &workers {
            for (i, count) in w.buckets.iter().enumerate() {
                buckets[i] += count;
            }
            for (code, count) in &w.statuses {
                *statuses.entry(*code).or_insert(0) += count;
            }
            for (kind, count) in &w.errors {
                *errors.entry(*kind).or_insert(0) += count;
            }
            for (code, hist) in &w.status_hist {
                let target = status_hist.entry(*code).or_insert_with(new_compact_histogram);
                let _ = target.add(hist);
            }
            bytes += w.bytes;
        }

        let total_requests: u64 = statuses.values().sum();
        let mut successful = 0u64;
        for (code, count) in &statuses {
            if *code < 400 {
                successful += count;
            }
        }
        let failed = total_requests - successful;

        let has_samples = !latency.is_empty();
        let min = if has_samples {
            Duration::from_micros(latency.min() as u64)
        } else {
            Duration::ZERO
        };
        let max = if has_samples {
            Duration::from_micros(latency.max() as u64)
        } else {
            Duration::ZERO
        };
        let mean = if has_samples {
            Duration::from_secs_f64(latency.mean() / 1_000_000.0)
        } else {
            Duration::ZERO
        };
        let stddev = if has_samples {
            Duration::from_secs_f64(latency.stdev() / 1_000_000.0)
        } else {
            Duration::ZERO
        };

        let percentile_values = percentiles
            .iter()
            .map(|p| {
                // `value_at_percentile` takes a 0-100 percentile, while
                // `value_at_quantile` expects a 0.0-1.0 quantile.
                let v = if has_samples {
                    Duration::from_micros(latency.value_at_percentile(*p) as u64)
                } else {
                    Duration::ZERO
                };
                (*p, v)
            })
            .collect();

        let mut status_vec: Vec<(u16, u64)> = statuses.iter().map(|(k, v)| (*k, *v)).collect();
        status_vec.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

        let bucket_vec = BUCKET_BOUNDS_MS
            .iter()
            .enumerate()
            .map(|(i, _)| BucketStat {
                label: bucket_label(i).to_string(),
                count: buckets[i],
                percent: if total_requests == 0 {
                    0.0
                } else {
                    buckets[i] as f64 * 100.0 / total_requests as f64
                },
            })
            .collect();

        let status_latency = status_hist
            .iter()
            .map(|(code, hist)| {
                let count = statuses.get(code).copied().unwrap_or(0);
                let empty = hist.is_empty();
                StatusSummary {
                    code: *code,
                    count,
                    percent: if total_requests == 0 {
                        0.0
                    } else {
                        count as f64 * 100.0 / total_requests as f64
                    },
                    mean: if empty {
                        Duration::ZERO
                    } else {
                        Duration::from_secs_f64(hist.mean() / 1_000_000.0)
                    },
                    p50: if empty {
                        Duration::ZERO
                    } else {
                        Duration::from_micros(hist.value_at_percentile(50.0) as u64)
                    },
                    p95: if empty {
                        Duration::ZERO
                    } else {
                        Duration::from_micros(hist.value_at_percentile(95.0) as u64)
                    },
                    p99: if empty {
                        Duration::ZERO
                    } else {
                        Duration::from_micros(hist.value_at_percentile(99.0) as u64)
                    },
                }
            })
            .collect();

        let connect_summary = if connect.is_empty() {
            None
        } else {
            Some(ConnectSummary {
                samples: connect.len(),
                min: Duration::from_micros(connect.min() as u64),
                mean: Duration::from_secs_f64(connect.mean() / 1_000_000.0),
                p95: Duration::from_micros(connect.value_at_percentile(95.0) as u64),
                p99: Duration::from_micros(connect.value_at_percentile(99.0) as u64),
                max: Duration::from_micros(connect.max() as u64),
            })
        };

        Summary {
            total_requests,
            successful,
            failed,
            errors: errors.values().sum(),
            bytes,
            elapsed,
            min,
            max,
            mean,
            stddev,
            percentiles: percentile_values,
            statuses: status_vec,
            buckets: bucket_vec,
            errors_by_kind: errors.into_iter().collect(),
            interrupted: false,
            connect: connect_summary,
            status_latency,
        }
    }

    /// Requests per second over the measured window.
    pub fn throughput_rps(&self) -> f64 {
        let secs = self.elapsed.as_secs_f64();
        if secs <= 0.0 {
            0.0
        } else {
            self.total_requests as f64 / secs
        }
    }

    /// Average response body size in bytes.
    pub fn avg_bytes(&self) -> f64 {
        if self.total_requests == 0 {
            0.0
        } else {
            self.bytes as f64 / self.total_requests as f64
        }
    }
}

/// Index of the bucket a latency belongs to.
pub fn bucket_index(latency: Duration) -> usize {
    let ms = latency.as_millis() as u64;
    BUCKET_BOUNDS_MS
        .iter()
        .position(|&bound| ms <= bound)
        .unwrap_or(BUCKET_COUNT - 1)
}

/// Human readable label of a bucket.
pub fn bucket_label(index: usize) -> &'static str {
    BUCKET_LABELS[index]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker_with(values: &[u64]) -> WorkerStats {
        let mut w = WorkerStats::new();
        for v in values {
            w.record_ok(200, Duration::from_millis(*v), 10);
        }
        w
    }

    fn merged(values: &[u64]) -> Summary {
        let mut worker = worker_with(values);
        let shared = SharedStats::new();
        shared.flush(&mut worker);
        let latency = shared.latency();
        Summary::merge(&latency, &new_histogram(), vec![worker], Duration::from_secs(1), &[50.0, 99.0])
    }

    #[test]
    fn buckets_cover_the_whole_range() {
        // A bucket holds the range (previous bound, bound], so 1ms lands in
        // the very first bucket.
        assert_eq!(bucket_index(Duration::from_micros(500)), 0);
        assert_eq!(bucket_index(Duration::from_millis(1)), 0);
        assert_eq!(bucket_index(Duration::from_millis(2)), 1);
        assert_eq!(bucket_index(Duration::from_millis(10)), 3);
        assert_eq!(bucket_index(Duration::from_millis(30)), 5);
        assert_eq!(bucket_index(Duration::from_millis(100)), 6);
        assert_eq!(bucket_index(Duration::from_secs(60)), 11);
    }

    #[test]
    fn merge_sums_counts_across_workers() {
        let shared = SharedStats::new();
        let mut first = worker_with(&[10, 20, 30]);
        let mut second = worker_with(&[40, 50]);
        shared.flush(&mut first);
        shared.flush(&mut second);
        let latency = shared.latency();

        let s = Summary::merge(
            &latency,
            &new_histogram(),
            vec![first, second],
            Duration::from_secs(1),
            &[50.0, 99.0],
        );
        assert_eq!(s.total_requests, 5);
        assert_eq!(s.successful, 5);
        assert_eq!(s.failed, 0);
        assert_eq!(s.bytes, 50);
        assert_eq!(s.buckets.iter().map(|b| b.count).sum::<u64>(), 5);
    }

    #[test]
    fn percentiles_track_the_distribution() {
        let s = merged(&[10, 20, 30, 40, 50, 60, 70, 80, 90, 100]);
        let p50 = s.percentiles.iter().find(|(p, _)| *p == 50.0).unwrap().1;
        let p99 = s.percentiles.iter().find(|(p, _)| *p == 99.0).unwrap().1;

        // The histogram keeps three significant digits, so a quantile is
        // reported with a small quantisation error around its bucket.
        let p50_ms = p50.as_millis() as u64;
        let p99_ms = p99.as_millis() as u64;
        assert!(
            (45..=60).contains(&p50_ms),
            "p50 should sit near the middle of the samples, got {p50_ms}ms"
        );
        assert!(
            (90..=105).contains(&p99_ms),
            "p99 should sit near the slowest sample, got {p99_ms}ms"
        );
    }

    #[test]
    fn failed_status_codes_are_counted_separately() {
        let mut w = WorkerStats::new();
        w.record_ok(200, Duration::from_millis(5), 1);
        w.record_ok(500, Duration::from_millis(5), 1);
        w.record_error(ErrorKind::Timeout);

        let shared = SharedStats::new();
        shared.flush(&mut w);
        let latency = shared.latency();
        let s = Summary::merge(
            &latency,
            &new_histogram(),
            vec![w],
            Duration::from_secs(1),
            &[50.0],
        );
        assert_eq!(s.total_requests, 2);
        assert_eq!(s.successful, 1);
        assert_eq!(s.failed, 1);
        assert_eq!(s.errors, 1);
        assert_eq!(s.errors_by_kind[0].0, ErrorKind::Timeout);
    }

    #[test]
    fn latency_is_broken_down_per_status_code() {
        let mut w = WorkerStats::new();
        for _ in 0..10 {
            w.record_ok(200, Duration::from_millis(5), 1);
        }
        for _ in 0..3 {
            w.record_ok(500, Duration::from_millis(120), 1);
        }

        let shared = SharedStats::new();
        shared.flush(&mut w);
        let latency = shared.latency();
        let s = Summary::merge(
            &latency,
            &new_histogram(),
            vec![w],
            Duration::from_secs(1),
            &[50.0],
        );

        assert_eq!(s.status_latency.len(), 2);
        let ok = s.status_latency.iter().find(|s| s.code == 200).unwrap();
        let err = s.status_latency.iter().find(|s| s.code == 500).unwrap();
        assert_eq!(ok.count, 10);
        assert_eq!(err.count, 3);
        assert!(err.mean > ok.mean * 5, "the 500s should be much slower");
        assert!(err.p99 >= Duration::from_millis(100));
    }

    #[test]
    fn empty_run_is_safe() {
        let s = Summary::merge(
            &new_histogram(),
            &new_histogram(),
            vec![],
            Duration::from_secs(1),
            &[50.0],
        );
        assert_eq!(s.total_requests, 0);
        assert_eq!(s.throughput_rps(), 0.0);
        assert_eq!(s.min, Duration::ZERO);
        assert!(s.connect.is_none());
    }

    #[test]
    fn throughput_divides_by_elapsed_time() {
        let s = merged(&[1; 100]);
        assert!((s.throughput_rps() - 100.0).abs() < 0.001);
    }

    #[test]
    fn flushing_moves_samples_into_the_shared_histogram() {
        let shared = SharedStats::new();
        let mut worker = worker_with(&[1, 2, 3, 4, 5]);
        shared.flush(&mut worker);

        let snapshot = shared.snapshot();
        assert_eq!(snapshot.requests, 5);

        // A second flush must not count the same samples twice.
        shared.flush(&mut worker);
        assert_eq!(shared.snapshot().requests, 5);
    }

    #[test]
    fn connection_setup_is_tracked_separately() {
        let shared = SharedStats::new();
        shared.record_connect(Duration::from_millis(12));
        shared.record_connect(Duration::from_millis(30));

        let connect = shared.connect();
        assert_eq!(connect.len(), 2);
        // The histogram reports the highest equivalent value of a bucket, so
        // the reading may sit slightly above the recorded latency.
        assert!((12_000..=12_100).contains(&connect.min()));
        assert!((30_000..=30_100).contains(&connect.max()));
    }
}
