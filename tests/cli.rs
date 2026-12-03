//! End to end tests: the real binary is executed against a local HTTP server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::thread;
use std::time::Duration;

/// Start a tiny HTTP server that answers every request with `200 OK`.
///
/// Every connection is served on its own thread, so concurrent clients are
/// not queued behind each other.
fn start_server() -> String {
    start_server_with_delay(0)
}

/// A server whose *first* response on every connection is delayed.
///
/// That models what a connection setup costs: it is paid once when a
/// connection is established, and never again while the connection is reused.
fn start_server_with_delay(delay_ms: u64) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to an ephemeral port");
    let addr = listener.local_addr().expect("read the local address");

    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0u8; 4096];
                let mut first = true;
                loop {
                    let read = match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    if read == 0 {
                        break;
                    }
                    if first && delay_ms > 0 {
                        thread::sleep(Duration::from_millis(delay_ms));
                    }
                    first = false;
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: text/plain\r\n\r\nok",
                    );
                    let _ = stream.flush();
                }
            });
        }
    });

    format!("http://{addr}")
}

fn strike(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_strike"))
        .args(args)
        .output()
        .expect("failed to run the strike binary")
}

fn json_report(args: &[&str]) -> serde_json::Value {
    let output = strike(args);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is valid JSON")
}

#[test]
fn json_report_contains_the_expected_measurements() {
    let url = start_server();
    let report = json_report(&[&url, "-n", "12", "-c", "3", "--format", "json"]);

    assert_eq!(report["total_requests"], 12);
    assert_eq!(report["successful"], 12);
    assert_eq!(report["failed"], 0);
    assert_eq!(report["errors"], 0);
    assert_eq!(report["concurrency"], 3);
    assert_eq!(report["status_codes"]["200"], 12);
    assert!(report["throughput_rps"].as_f64().expect("a number") > 0.0);
    assert!(report["latency_ms"]["max"].as_f64().expect("a number") >= 0.0);
    assert!(report["latency_distribution"].as_array().expect("an array").len() > 0);
}

#[test]
fn text_report_renders_a_distribution_chart() {
    let url = start_server();

    let output = strike(&[&url, "-n", "4", "-c", "2"]);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success());
    assert!(stdout.contains("Latency distribution"));
    assert!(stdout.contains("Status codes"));
    assert!(stdout.contains("throughput"));
}

#[test]
fn report_file_is_written_as_json() {
    let url = start_server();
    let dir = std::env::temp_dir().join("strike-it-test");
    std::fs::create_dir_all(&dir).expect("create the temp directory");
    let path = dir.join("report.json");
    let path_str = path.to_string_lossy().to_string();

    let output = strike(&[&url, "-n", "3", "-c", "1", "-o", &path_str]);
    assert!(output.status.success());

    let written = std::fs::read_to_string(&path).expect("the report file exists");
    let report: serde_json::Value = serde_json::from_str(&written).expect("valid JSON");
    assert_eq!(report["total_requests"], 3);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn invalid_url_fails_with_a_clear_message() {
    let output = strike(&["not-a-url"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid URL"), "stderr: {stderr}");
}

#[test]
fn conflicting_modes_fail() {
    let output = strike(&["http://127.0.0.1:1", "-d", "5", "-n", "10"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("mutually exclusive"), "stderr: {stderr}");
}

#[test]
fn unreachable_target_is_reported_as_an_error() {
    // Port 1 on loopback is not listening, so every request fails to connect.
    let output = strike(&["http://127.0.0.1:1", "-n", "3", "-c", "1", "--format", "json"]);
    assert!(output.status.success());

    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is valid JSON");
    assert_eq!(report["total_requests"], 0);
    assert_eq!(report["errors"], 3);

    // Every failure must be attributed to one of the error kinds.
    let kinds = report["error_kinds"].as_object().expect("an object");
    let classified: u64 = kinds.values().map(|v| v.as_u64().unwrap_or(0)).sum();
    assert_eq!(classified, 3);
}

#[test]
fn help_is_available() {
    let output = strike(&["--help"]);
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--concurrency"));
    assert!(stdout.contains("--duration"));
}

#[test]
fn connection_setup_is_reported_separately_from_request_latency() {
    let url = start_server();
    let report = json_report(&[&url, "-n", "10", "-c", "5", "--format", "json"]);

    let setup = &report["connection_setup"];
    assert!(setup.is_object(), "the setup cost should be reported");
    assert!(setup["samples"].as_u64().expect("a number") > 0);
    assert!(setup["mean_ms"].as_f64().expect("a number") >= 0.0);
}

#[test]
fn warming_up_removes_the_connection_setup_from_the_request_latency() {
    // The server delays the first response on every connection, which models
    // the cost of establishing one. Five workers with two requests each means
    // half of the requests are the first on their connection.
    let url = start_server_with_delay(20);

    let warm = json_report(&[&url, "-n", "10", "-c", "5", "--format", "json"]);
    let cold = json_report(&[&url, "-n", "10", "-c", "5", "--warmup", "0", "--format", "json"]);

    let warm_mean = warm["latency_ms"]["mean"].as_f64().expect("a number");
    let cold_mean = cold["latency_ms"]["mean"].as_f64().expect("a number");
    let warm_p95 = warm["latency_ms"]["percentiles"]["p95"].as_f64().expect("a number");
    let cold_p95 = cold["latency_ms"]["percentiles"]["p95"].as_f64().expect("a number");

    // The distribution is bimodal, so the median lands on the boundary
    // between the fast and the slow half. The mean and the upper tail show
    // the difference clearly.
    assert!(
        cold_mean > 5.0,
        "the cold run should include the setup cost, got a mean of {cold_mean}ms"
    );
    assert!(
        cold_p95 > 10.0,
        "the cold run should have a slow tail, got a p95 of {cold_p95}ms"
    );
    assert!(
        warm_mean < 5.0,
        "the warm run should exclude the setup cost, got a mean of {warm_mean}ms"
    );
    assert!(
        warm_p95 < 10.0,
        "the warm run should not have a slow tail, got a p95 of {warm_p95}ms"
    );
}

#[test]
fn latency_is_broken_down_per_status_code() {
    let url = start_server();
    let report = json_report(&[&url, "-n", "10", "-c", "2", "--format", "json"]);

    let breakdown = report["status_latency"].as_array().expect("an array");
    assert_eq!(breakdown.len(), 1);
    assert_eq!(breakdown[0]["code"], 200);
    assert_eq!(breakdown[0]["count"], 10);
    assert!(breakdown[0]["p99_ms"].as_f64().expect("a number") >= 0.0);
}
