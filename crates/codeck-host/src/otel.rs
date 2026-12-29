//! claude's OpenTelemetry events (see ADR-0024). The Host receives the OTLP/HTTP JSON logs of the claude it starts on
//! 127.0.0.1, keeps only the usage fields of each `api_request` event, and appends them to the ledger
//! ([`codeck_core::usage`]) for the worker to replay into the index; the last minutes of them stay in memory for
//! the keep-alive to check its own `/btw` against ([`Otel::wait_for`]).

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use codeck_core::usage::ApiRequest;
use parking_lot::{Condvar, Mutex, RwLock};
use serde::Deserialize;
use serde_json::Value;

use crate::worker::{Job, JobSender};

/// The desktop app's and the daemon's port.
pub const DEFAULT_PORT: u16 = 38472;
const PATH: &str = "/v1/logs";
/// An export of claude's is a few KB.
const BODY_LIMIT: usize = 4 << 20;
/// How long the requests received stay in memory.
const KEEP: Duration = Duration::from_secs(600);

/// Where this process's receiver takes claude's logs (`http://127.0.0.1:<port>/v1/logs`), while it listens.
static ENDPOINT: RwLock<Option<String>> = RwLock::new(None);

/// The OTLP logs endpoint claude started now should send to; None while no receiver listens.
pub(crate) fn endpoint() -> Option<String> {
    ENDPOINT.read().clone()
}

/// A Host's receiver and the requests it received lately.
pub(crate) struct Otel {
    recent: Arc<Recent>,
    /// None: not listening.
    endpoint: Option<String>,
    server: Mutex<Option<Server>>,
}

struct Server {
    stop: tokio::sync::oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl Otel {
    /// Listens on `127.0.0.1:<port>` (0: any free port) and publishes [`endpoint`]; without a port, or when it cannot
    /// bind it, receives nothing.
    pub(crate) fn start(port: Option<u16>, ledger: PathBuf, jobs: JobSender) -> Otel {
        let mut otel = Otel {
            recent: Arc::default(),
            endpoint: None,
            server: Mutex::new(None),
        };
        let Some(port) = port else {
            return otel;
        };
        match listen(port, ledger, otel.recent.clone(), jobs) {
            Ok((endpoint, server)) => {
                tracing::info!("OTel receiver on {endpoint}");
                *ENDPOINT.write() = Some(endpoint.clone());
                otel.endpoint = Some(endpoint);
                otel.server = Mutex::new(Some(server));
            }
            Err(e) => tracing::warn!("OTel receiver: cannot listen on 127.0.0.1:{port}: {e}"),
        }
        otel
    }

    /// Where this receiver takes logs; None when it does not listen.
    pub(crate) fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    /// The requests received in the last 10 minutes that `pred` accepts; while there are none, waits for the first
    /// until `deadline` (then returns none). None at once when not listening.
    pub(crate) fn wait_for(
        &self,
        deadline: Instant,
        pred: impl Fn(&ApiRequest) -> bool,
    ) -> Vec<ApiRequest> {
        if self.endpoint.is_none() {
            return Vec::new();
        }
        let mut list = self.recent.list.lock();
        loop {
            prune(&mut list, Instant::now());
            let found: Vec<ApiRequest> = list
                .iter()
                .map(|(_, r)| r)
                .filter(|r| pred(r))
                .cloned()
                .collect();
            if !found.is_empty() || Instant::now() >= deadline {
                return found;
            }
            self.recent.arrived.wait_until(&mut list, deadline);
        }
    }

    /// Stops listening and withdraws [`endpoint`]; the port is free when this returns.
    pub(crate) fn shutdown(&self) {
        let Some(server) = self.server.lock().take() else {
            return;
        };
        ENDPOINT
            .write()
            .take_if(|e| self.endpoint.as_deref() == Some(e.as_str()));
        let _ = server.stop.send(());
        let _ = server.thread.join();
    }
}

/// Binds the port and serves it on a thread of its own (which also writes the ledger: it serves nothing else) until
/// [`Otel::shutdown`], or until the Host goes.
fn listen(
    port: u16,
    ledger: PathBuf,
    recent: Arc<Recent>,
    jobs: JobSender,
) -> std::io::Result<(String, Server)> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let listener = {
        let _rt = rt.enter();
        tokio::net::TcpListener::from_std(listener)?
    };
    let receiver = Receiver {
        hosts: [format!("127.0.0.1:{port}"), format!("localhost:{port}")],
        ledger: Ledger {
            path: ledger,
            file: Mutex::new(None),
        },
        recent,
        jobs,
    };
    let app = Router::new()
        .route(PATH, post(logs))
        .with_state(Arc::new(receiver));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("cv-otel".into())
        .spawn(move || {
            rt.spawn(async move {
                if let Err(e) = axum::serve(listener, app).await {
                    tracing::warn!("OTel receiver stopped: {e}");
                }
            });
            // Dropping the runtime then closes the listener and its connections.
            let _ = rt.block_on(stopped);
        })?;
    Ok((
        format!("http://127.0.0.1:{port}{PATH}"),
        Server { stop, thread },
    ))
}

struct Receiver {
    /// The `Host` headers claude sends.
    hosts: [String; 2],
    ledger: Ledger,
    recent: Arc<Recent>,
    jobs: JobSender,
}

/// `POST /v1/logs`, from claude's exporter only: a web page's request carries an `Origin` (and needs a preflight,
/// which nothing here answers, to send JSON), a DNS-rebound one another `Host`. Answers once the ledger has it.
async fn logs(State(rx): State<Arc<Receiver>>, req: Request) -> Response {
    let h = req.headers();
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
    if !host.is_some_and(|v| rx.hosts.iter().any(|a| a == v)) || h.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !is_json(h) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let Ok(body) = axum::body::to_bytes(req.into_body(), BODY_LIMIT).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(logs) = serde_json::from_slice::<LogsData>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let requests = api_requests(&logs);
    if !requests.is_empty() {
        if let Err(e) = rx.ledger.append(&requests) {
            tracing::warn!("cannot write {}: {e}", rx.ledger.path.display());
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        rx.recent.push(requests);
        rx.jobs.send(Job::IngestUsage);
    }
    axum::Json(serde_json::json!({})).into_response()
}

/// `Content-Type: application/json`, parameters aside.
fn is_json(h: &HeaderMap) -> bool {
    h.get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

/// An OTLP/HTTP JSON logs export, as far as it is read.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogsData {
    #[serde(default)]
    resource_logs: Vec<ResourceLogs>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceLogs {
    #[serde(default)]
    scope_logs: Vec<ScopeLogs>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScopeLogs {
    #[serde(default)]
    log_records: Vec<LogRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogRecord {
    #[serde(default)]
    time_unix_nano: Value,
    #[serde(default)]
    attributes: Vec<KeyValue>,
}

#[derive(Deserialize)]
struct KeyValue {
    key: String,
    /// `{"stringValue": …}`, `{"intValue": …}`, …
    #[serde(default)]
    value: Value,
}

/// The export's `api_request` events, as ledger lines.
fn api_requests(logs: &LogsData) -> Vec<ApiRequest> {
    logs.resource_logs
        .iter()
        .flat_map(|r| &r.scope_logs)
        .flat_map(|s| &s.log_records)
        .filter_map(LogRecord::api_request)
        .collect()
}

impl LogRecord {
    fn value(&self, key: &str, kind: &str) -> Option<&Value> {
        self.attributes
            .iter()
            .find(|a| a.key == key)?
            .value
            .get(kind)
    }

    fn string(&self, key: &str) -> Option<&str> {
        self.value(key, "stringValue")?.as_str()
    }

    fn int(&self, key: &str) -> Option<i64> {
        self.value(key, "intValue").and_then(int).or_else(|| {
            let d = self.value(key, "doubleValue")?.as_f64()?;
            Some(d as i64)
        })
    }

    /// Two encodings of one estimate. Prefer integer millionths; do not truncate a fractional
    /// or malformed value to zero. Older exports may only have the USD amount.
    fn estimated_cost_usd(&self) -> Option<f64> {
        if let Some(micros) = self
            .value("cost_usd_micros", "intValue")
            .and_then(int)
            .filter(|&n| n >= 0)
        {
            return Some(micros as f64 / 1_000_000.0);
        }
        self.value("cost_usd", "doubleValue")
            .and_then(Value::as_f64)
            .or_else(|| {
                self.value("cost_usd", "intValue")
                    .and_then(int)
                    .map(|n| n as f64)
            })
            .filter(|&usd| usd.is_finite() && usd >= 0.0)
    }

    /// The usage of an `api_request` event that names its Session and request; nothing else of it is kept.
    fn api_request(&self) -> Option<ApiRequest> {
        if self.string("event.name")? != "api_request" {
            return None;
        }
        let text = |key: &str| self.string(key).filter(|s| !s.is_empty()).map(String::from);
        let ts_ms = self
            .string("event.timestamp")
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp_millis())
            .or_else(|| {
                int(&self.time_unix_nano)
                    .filter(|&ns| ns > 0)
                    .map(|ns| ns / 1_000_000)
            })
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        // 2.1.345 mentions canonical_model for OTel, not necessarily for logs. Use only an
        // explicit attribute of this api_request; never infer an alias from a provider ID.
        let model = text("model");
        let canonical_model = text("canonical_model").filter(|s| Some(s) != model.as_ref());
        Some(ApiRequest {
            ts_ms,
            session_id: text("session.id")?,
            request_id: text("request_id")?,
            query_source: text("query_source"),
            prompt_id: text("prompt.id"),
            model,
            canonical_model,
            estimated_cost_usd: self.estimated_cost_usd(),
            input_tokens: self.int("input_tokens").unwrap_or(0),
            output_tokens: self.int("output_tokens").unwrap_or(0),
            cache_read_tokens: self.int("cache_read_tokens"),
            cache_creation_tokens: self.int("cache_creation_tokens"),
            cache_creation_1h_tokens: self.int("cache_creation_1h_tokens"),
            duration_ms: self.int("duration_ms"),
            ttft_ms: self.int("ttft_ms"),
            fast: self.string("speed") == Some("fast"),
        })
    }
}

/// OTLP's JSON writes 64-bit integers as strings; claude, as numbers.
fn int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// The ledger, appended to one export at a time.
struct Ledger {
    path: PathBuf,
    /// Opened at the first write, and again after one that failed.
    file: Mutex<Option<File>>,
}

impl Ledger {
    fn append(&self, requests: &[ApiRequest]) -> std::io::Result<()> {
        let mut lines = Vec::new();
        for r in requests {
            serde_json::to_writer(&mut lines, r)?;
            lines.push(b'\n');
        }
        let mut file = self.file.lock();
        let mut f = match file.take() {
            Some(f) => f,
            None => open_ledger(&self.path)?,
        };
        // A failed write drops the file: opening it again cuts off the part of a line it left.
        f.write_all(&lines)?;
        *file = Some(f);
        Ok(())
    }
}

/// Opens the ledger to append to (0600, its directory created), first cutting off a line a crash left unfinished.
fn open_ledger(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    let len = file.metadata()?.len();
    let mut end = len;
    let mut buf = vec![0; 64 << 10];
    while end > 0 {
        let start = end.saturating_sub(buf.len() as u64);
        let chunk = &mut buf[..(end - start) as usize];
        file.read_exact_at(chunk, start)?;
        if let Some(i) = chunk.iter().rposition(|&b| b == b'\n') {
            end = start + i as u64 + 1;
            break;
        }
        end = start;
    }
    if end < len {
        file.set_len(end)?;
    }
    Ok(file)
}

/// The requests received in the last [`KEEP`], oldest first, each with when it arrived.
#[derive(Default)]
struct Recent {
    list: Mutex<VecDeque<(Instant, ApiRequest)>>,
    arrived: Condvar,
}

impl Recent {
    fn push(&self, requests: Vec<ApiRequest>) {
        let now = Instant::now();
        let mut list = self.list.lock();
        prune(&mut list, now);
        list.extend(requests.into_iter().map(|r| (now, r)));
        self.arrived.notify_all();
    }
}

fn prune(list: &mut VecDeque<(Instant, ApiRequest)>, now: Instant) {
    while list
        .front()
        .is_some_and(|(at, _)| now.duration_since(*at) > KEEP)
    {
        list.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use serde_json::json;

    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/otel-api-request.json");

    /// A log record with these attributes.
    fn record(attrs: &[(&str, Value)]) -> Value {
        let attrs: Vec<Value> = attrs
            .iter()
            .map(|(key, value)| json!({ "key": key, "value": value }))
            .collect();
        json!({ "attributes": attrs })
    }

    fn parse(records: Vec<Value>) -> Vec<ApiRequest> {
        let logs = json!({ "resourceLogs": [{ "scopeLogs": [{ "logRecords": records }] }] });
        api_requests(&serde_json::from_value(logs).unwrap())
    }

    fn ids() -> Vec<(&'static str, Value)> {
        vec![
            ("event.name", json!({ "stringValue": "api_request" })),
            ("session.id", json!({ "stringValue": "s1" })),
            ("request_id", json!({ "stringValue": "req_1" })),
        ]
    }

    fn bare(ts_ms: i64) -> ApiRequest {
        ApiRequest {
            ts_ms,
            session_id: "s1".into(),
            request_id: "req_1".into(),
            query_source: None,
            prompt_id: None,
            model: None,
            canonical_model: None,
            estimated_cost_usd: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            cache_creation_1h_tokens: None,
            duration_ms: None,
            ttft_ms: None,
            fast: false,
        }
    }

    #[test]
    fn reads_integers_written_as_numbers_or_strings() {
        let mut attrs = ids();
        attrs.extend([
            (
                "event.timestamp",
                json!({ "stringValue": "2026-12-09T01:15:10.340Z" }),
            ),
            ("input_tokens", json!({ "intValue": "415" })),
            ("output_tokens", json!({ "intValue": 4 })),
            ("cache_read_tokens", json!({ "intValue": "28280" })),
            ("cache_creation_tokens", json!({ "doubleValue": 5.0 })),
            ("speed", json!({ "stringValue": "fast" })),
        ]);
        let want = ApiRequest {
            input_tokens: 415,
            output_tokens: 4,
            cache_read_tokens: Some(28280),
            cache_creation_tokens: Some(5),
            fast: true,
            ..bare(1_796_778_910_340)
        };
        assert_eq!(parse(vec![record(&attrs)]), [want]);
    }

    #[test]
    fn reads_one_estimate_and_only_the_api_requests_own_pricing_fields() {
        let mut attrs = ids();
        attrs.extend([
            ("model", json!({ "stringValue": "provider-alias" })),
            (
                "canonical_model",
                json!({ "stringValue": "claude-sonnet-4-6" }),
            ),
            ("cost_usd_micros", json!({ "intValue": "123456" })),
            ("cost_usd", json!({ "doubleValue": 0.1234558 })),
            ("plugin.name", json!({ "stringValue": "not retained" })),
            ("skill.name", json!({ "stringValue": "not retained" })),
            ("prompt", json!({ "stringValue": "not retained" })),
            ("api_key", json!({ "stringValue": "not retained" })),
            (
                "client_request_id",
                json!({ "stringValue": "not the server id" }),
            ),
        ]);
        let mut event = record(&attrs);
        event["timeUnixNano"] = json!("1796778910340000000");
        let want = ApiRequest {
            model: Some("provider-alias".into()),
            canonical_model: Some("claude-sonnet-4-6".into()),
            estimated_cost_usd: Some(0.123_456),
            ..bare(1_796_778_910_340)
        };
        assert_eq!(parse(vec![event]), [want]);
    }

    #[test]
    fn invalid_or_absent_micros_can_fall_back_to_usd_without_losing_the_request() {
        for (micros, usd, want) in [
            (
                json!({"intValue": 0}),
                json!({"doubleValue": 0.1}),
                Some(0.0),
            ),
            (
                json!({"intValue": -1}),
                json!({"doubleValue": 0.5}),
                Some(0.5),
            ),
            (
                json!({"intValue": "1.2"}),
                json!({"intValue": "2"}),
                Some(2.0),
            ),
            (
                Value::Null,
                json!({"doubleValue": 0.1234567}),
                Some(0.1234567),
            ),
            (
                json!({"intValue": "9223372036854775808"}),
                json!({"doubleValue": -1.0}),
                None,
            ),
            (
                json!({"doubleValue": 0.5}),
                json!({"stringValue": "NaN"}),
                None,
            ),
        ] {
            let mut attrs = ids();
            if !micros.is_null() {
                attrs.push(("cost_usd_micros", micros));
            }
            attrs.push(("cost_usd", usd));
            assert_eq!(parse(vec![record(&attrs)])[0].estimated_cost_usd, want);
        }
    }

    #[test]
    fn keeps_only_api_requests_that_name_their_session_and_request() {
        let without = |key: &str| {
            let mut attrs = ids();
            attrs.retain(|(k, _)| *k != key);
            record(&attrs)
        };
        let mut prompt = ids();
        prompt[0].1 = json!({ "stringValue": "user_prompt" });
        // No event.timestamp: the record's own time.
        let mut kept = record(&ids());
        kept["timeUnixNano"] = json!("1796778910340000000");
        let got = parse(vec![
            without("session.id"),
            without("request_id"),
            without("event.name"),
            record(&prompt),
            kept,
        ]);
        assert_eq!(got, [bare(1_796_778_910_340)]);
    }

    /// POSTs `body` to the receiver at `endpoint`; the status.
    fn post(endpoint: &str, body: &str) -> u16 {
        let addr = endpoint
            .trim_start_matches("http://")
            .trim_end_matches(PATH);
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        write!(
            s,
            "POST {PATH} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out[9..12].parse().unwrap()
    }

    #[test]
    fn wait_for_returns_what_arrived_or_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let (jobs, _rx, _) = crate::worker::channel();
        let off = Otel::start(None, dir.path().join("off.jsonl"), jobs.clone());
        let later = Instant::now() + Duration::from_secs(60);
        assert!(off.wait_for(later, |_| true).is_empty(), "not listening");

        let otel = Otel::start(Some(0), dir.path().join("api-requests.jsonl"), jobs);
        let endpoint = otel.endpoint().unwrap().to_string();
        let side = |r: &ApiRequest| r.query_source.as_deref() == Some("side_question");
        let waiting = std::thread::scope(|s| {
            let waiter = s.spawn(|| otel.wait_for(Instant::now() + Duration::from_secs(10), side));
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(post(&endpoint, FIXTURE), 200);
            waiter.join().unwrap()
        });
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].request_id, "req_011ChqGRrvm3zTtAYz75sk8N");

        let t = Instant::now();
        assert_eq!(otel.wait_for(later, side), waiting, "already there");
        assert!(t.elapsed() < Duration::from_secs(1));
        let t = Instant::now();
        let none = otel.wait_for(t + Duration::from_millis(200), |r| r.session_id == "other");
        assert!(none.is_empty());
        assert!(t.elapsed() >= Duration::from_millis(200));

        otel.shutdown();
        assert!(
            std::net::TcpStream::connect(
                endpoint
                    .trim_start_matches("http://")
                    .trim_end_matches(PATH)
            )
            .is_err()
        );
    }
}
