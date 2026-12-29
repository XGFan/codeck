//! The OTel receiver of a Host on loopback (ADR-0024): what it writes to the usage ledger, what it refuses, and the
//! worker replaying the ledger into the index.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use codeck_core::paths::usage_ledger_path;
use codeck_core::usage::ApiRequest;
use codeck_host::{Host, HostConfig, HostEvent};
use serde_json::Value;

const FIXTURE: &str = include_str!("fixtures/otel-api-request.json");
const SESSION: &str = "ef9309dd-50d4-465a-89a9-e99486d938ac";

/// A Host keeping its state in `state`, over an empty data root, and its events.
fn start(state: &Path, otel_port: Option<u16>) -> (Arc<Host>, mpsc::Receiver<HostEvent>) {
    let root = state.join("root");
    std::fs::create_dir_all(root.join("projects")).unwrap();
    let (tx, rx) = mpsc::channel();
    let host = Host::start(
        HostConfig {
            cache_dir: state.join("cache"),
            settings_path: state.join("settings.json"),
            ccrpc_logs: Some(state.join("logs")),
            images: Some(state.join("images")),
            data_root: Some(root),
            agy_root: state.join("__agy"),
            codex_root: state.join("__haa").join("__codex"),
            pi_root: state.join("__haa").join("__pi"),
            haa_home: state.join("__haa"),
            refresh_prices: false,
            otel_port,
            ..HostConfig::desktop()
        },
        Arc::new(move |e| {
            let _ = tx.send(e);
        }),
    )
    .unwrap();
    (host, rx)
}

/// The receiver's `address:port`.
fn addr(host: &Host) -> String {
    let endpoint = host.otel_endpoint().unwrap();
    let addr = endpoint.strip_prefix("http://").unwrap();
    addr.strip_suffix("/v1/logs").unwrap().to_string()
}

/// One HTTP/1.1 request (`head`: the request line and headers); the status, the head and the body.
fn request(addr: &str, head: &str, body: &[u8]) -> (u16, String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(
        s,
        "{head}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .unwrap();
    s.write_all(body).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    (
        head[9..12].parse().unwrap(),
        head.to_ascii_lowercase(),
        body.to_string(),
    )
}

fn post_logs(addr: &str, body: &str) -> (u16, String, String) {
    let head = format!("POST /v1/logs HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json");
    request(addr, &head, body.as_bytes())
}

/// The two `api_request` events of the fixture (its third record is a `user_prompt`).
fn fixture_requests() -> [ApiRequest; 2] {
    let main = ApiRequest {
        ts_ms: 1_796_778_880_993,
        session_id: SESSION.into(),
        request_id: "req_011ChqGPfqCx1288xp4RsQA4".into(),
        query_source: Some("repl_main_thread".into()),
        prompt_id: Some("bfb7cb9e-48c7-4948-ad02-a7838dbd72e2".into()),
        model: Some("claude-opus-5-5".into()),
        canonical_model: None,
        estimated_cost_usd: Some(0.111_611),
        input_tokens: 2,
        output_tokens: 4,
        cache_read_tokens: Some(14693),
        cache_creation_tokens: Some(13573),
        cache_creation_1h_tokens: Some(13573),
        duration_ms: Some(1757),
        ttft_ms: Some(1741),
        fast: false,
    };
    let side = ApiRequest {
        ts_ms: 1_796_778_910_340,
        request_id: "req_011ChqGRrvm3zTtAYz75sk8N".into(),
        query_source: Some("side_question".into()),
        prompt_id: Some("bc1d01a5-fc75-4c27-9bd2-9790c93b4986".into()),
        estimated_cost_usd: Some(0.007_421),
        input_tokens: 415,
        cache_read_tokens: Some(28280),
        cache_creation_tokens: Some(5),
        cache_creation_1h_tokens: Some(0),
        duration_ms: Some(833),
        ttft_ms: Some(828),
        ..main.clone()
    };
    [main, side]
}

fn line(r: &ApiRequest) -> String {
    serde_json::to_string(r).unwrap() + "\n"
}

/// Whether, within 20 s, the worker reports `session` changed.
fn replayed(events: &mpsc::Receiver<HostEvent>, session: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(left) {
            Ok(HostEvent::SessionsChanged(c)) if c.changed.iter().any(|id| id == session) => {
                return true;
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

#[test]
fn keeps_only_the_usage_of_each_api_request() {
    let state = tempfile::tempdir().unwrap();
    let (host, _events) = start(state.path(), Some(0));
    let (status, head, body) = post_logs(&addr(&host), FIXTURE);
    assert_eq!((status, body.as_str()), (200, "{}"));
    assert!(head.contains("content-type: application/json"), "{head}");

    let ledger = usage_ledger_path(state.path());
    let text = std::fs::read_to_string(&ledger).unwrap();
    assert!(text.ends_with('\n'));
    // Field for field: no email, account, organization, prompt or resource attribute.
    let got: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let want: Vec<Value> = fixture_requests()
        .iter()
        .map(|r| serde_json::to_value(r).unwrap())
        .collect();
    assert_eq!(got, want);
    let mode = std::fs::metadata(&ledger).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn refuses_what_is_not_claudes_export() {
    let state = tempfile::tempdir().unwrap();
    let (host, _events) = start(state.path(), Some(0));
    let addr = addr(&host);
    let port = addr.rsplit_once(':').unwrap().1;
    let json = "Content-Type: application/json";
    let cases = [
        (
            "text/plain",
            format!("POST /v1/logs HTTP/1.1\r\nHost: {addr}\r\nContent-Type: text/plain"),
            415,
        ),
        (
            "a web page",
            format!(
                "POST /v1/logs HTTP/1.1\r\nHost: {addr}\r\n{json}\r\nOrigin: http://example.com"
            ),
            403,
        ),
        (
            "another Host",
            format!("POST /v1/logs HTTP/1.1\r\nHost: example.com:{port}\r\n{json}"),
            403,
        ),
        ("GET", format!("GET /v1/logs HTTP/1.1\r\nHost: {addr}"), 405),
        (
            "localhost",
            format!("POST /v1/logs HTTP/1.1\r\nHost: localhost:{port}\r\n{json}"),
            200,
        ),
    ];
    for (what, head, status) in cases {
        assert_eq!(request(&addr, &head, b"{}").0, status, "{what}");
    }
    let big = vec![b' '; (4 << 20) + 1];
    let head = format!("POST /v1/logs HTTP/1.1\r\nHost: {addr}\r\n{json}");
    assert_eq!(request(&addr, &head, &big).0, 413);
    assert!(!usage_ledger_path(state.path()).exists());
}

#[test]
fn cuts_off_a_torn_line_before_appending() {
    let state = tempfile::tempdir().unwrap();
    let ledger = usage_ledger_path(state.path());
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    let earlier = line(&ApiRequest {
        request_id: "req_earlier".into(),
        ..fixture_requests()[0].clone()
    });
    std::fs::write(&ledger, format!("{earlier}{{\"ts_ms\":17967")).unwrap();
    let (host, _events) = start(state.path(), Some(0));
    assert_eq!(post_logs(&addr(&host), FIXTURE).0, 200);
    let [main, side] = fixture_requests();
    let want = format!("{earlier}{}{}", line(&main), line(&side));
    assert_eq!(std::fs::read_to_string(&ledger).unwrap(), want);
}

#[test]
fn replays_each_export_into_the_index() {
    let state = tempfile::tempdir().unwrap();
    let (host, events) = start(state.path(), Some(0));
    let addr = addr(&host);
    assert_eq!(post_logs(&addr, FIXTURE).0, 200);
    assert!(replayed(&events, SESSION));
    // The next export is replayed too: one replay is queued at a time, not one ever.
    let other = "0e0f6b1c-2f5c-4a3e-9d1e-6c7b8a9d0e1f";
    let next = FIXTURE
        .replace(SESSION, other)
        .replace("req_011", "req_022");
    assert_eq!(post_logs(&addr, &next).0, 200);
    assert!(replayed(&events, other));
}

#[test]
fn replays_the_ledger_at_start_without_a_receiver() {
    let state = tempfile::tempdir().unwrap();
    let ledger = usage_ledger_path(state.path());
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    let [main, side] = fixture_requests();
    std::fs::write(&ledger, line(&main) + &line(&side)).unwrap();
    let (host, events) = start(state.path(), None);
    assert!(host.otel_endpoint().is_none());
    assert!(replayed(&events, SESSION));
}

/// The installed claude, started with the arguments CoDeck gives it, reports its request to the Host (haiku, a
/// fraction of a cent): `cargo test -p codeck-host --test otel -- --ignored real_claude`.
#[test]
#[ignore = "runs the installed claude against the API"]
fn real_claude_reports_its_requests() {
    use codeck_host::ccrpc::launch::Launch;
    let d = tempfile::tempdir().unwrap();
    let (host, _events) = start(d.path(), Some(0));
    let cwd = d.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let launch = Launch {
        rules: &[],
        hidden: false,
        keep_alive: false,
        otel_endpoint: host.otel_endpoint(),
    };
    let env: std::collections::HashMap<String, String> = std::env::vars().collect();
    let args = launch.claude_args(&cwd, &env).unwrap();
    assert_eq!(
        args[0], "--settings",
        "no telemetry of the user's own here: {args:?}"
    );
    let out = std::process::Command::new("claude")
        .args([
            "-p",
            "Reply with just: hi",
            "--model",
            "haiku",
            "--no-session-persistence",
        ])
        .args(&args)
        .current_dir(&cwd)
        .env_remove("CLAUDECODE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ledger = usage_ledger_path(d.path());
    let deadline = Instant::now() + Duration::from_secs(20);
    let lines = loop {
        let text = std::fs::read_to_string(&ledger).unwrap_or_default();
        let lines: Vec<ApiRequest> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        if !lines.is_empty() || Instant::now() > deadline {
            break lines;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let r = lines
        .iter()
        .find(|r| r.query_source.as_deref() == Some("sdk"))
        .unwrap_or_else(|| panic!("{lines:?}"));
    assert!(
        !r.session_id.is_empty() && r.request_id.starts_with("req_"),
        "{r:?}"
    );
    assert!(
        r.input_tokens + r.cache_read_tokens.unwrap_or(0) + r.cache_creation_tokens.unwrap_or(0)
            > 0
    );
    host.shutdown();
}
