//! The ledger of claude's API requests (`codeck_core::usage`): incremental replay into the index,
//! and its requests in stats and drill-down next to the transcripts', each request counted once.
mod common;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, TimeZone};
use codeck_core::Engine;
use codeck_core::model::{Drill, SessionQuery, Stats, StatsRequest, TimeRange};
use codeck_core::usage::ApiRequest;
use common::engine::open_engine;
use rusqlite::Connection;
use tempfile::TempDir;

const MAIN: &str = "66666666-0000-4000-8000-000000000001";
const SIDE: &str = "66666666-0000-4000-8000-000000000002";
/// Indexed, with nothing to show.
const EMPTY: &str = "66666666-0000-4000-8000-000000000003";
/// Not in the index.
const UNKNOWN: &str = "66666666-0000-4000-8000-000000000004";
const SONNET: &str = "claude-sonnet-4-6";
const HAIKU: &str = "claude-haiku-4-5";
/// SIDE's title request, the only request on its day.
const TITLE_TS: &str = "2026-06-13T12:00:00Z";

fn ms(ts: &str) -> i64 {
    DateTime::parse_from_rfc3339(ts).unwrap().timestamp_millis()
}

fn day(ts: &str) -> String {
    Local
        .timestamp_millis_opt(ms(ts))
        .unwrap()
        .date_naive()
        .to_string()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// An assistant entry of message `id` with `requestId` `request` (none when empty).
fn reply(sid: &str, uuid: &str, id: &str, request: &str, ts: &str, usage: &str) -> String {
    let request = if request.is_empty() {
        String::new()
    } else {
        format!(r#""requestId":"{request}","#)
    };
    format!(
        r#"{{"type":"assistant","uuid":"{uuid}","parentUuid":null,"sessionId":"{sid}",{request}"timestamp":"{ts}","message":{{"id":"{id}","role":"assistant","model":"{SONNET}","content":[{{"type":"text","text":"ok"}}],"usage":{usage}}}}}"#
    ) + "\n"
}

fn prompt(sid: &str, uuid: &str, ts: &str, meta: bool) -> String {
    format!(
        r#"{{"type":"user","uuid":"{uuid}","parentUuid":null,"sessionId":"{sid}","timestamp":"{ts}","isMeta":{meta},"message":{{"role":"user","content":"hi"}}}}"#
    ) + "\n"
}

fn main_file(root: &Path) -> PathBuf {
    root.join("projects")
        .join("-tmp-usage")
        .join(format!("{MAIN}.jsonl"))
}

/// MAIN (a Sonnet reply on 2026-06-11) and SIDE (one on 2026-06-09), each with its request id, and
/// EMPTY.
fn data_root() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = main_file(root.path()).parent().unwrap().to_path_buf();
    fs::create_dir_all(&dir).unwrap();
    let file = |sid: &str| dir.join(format!("{sid}.jsonl"));
    fs::write(
        file(MAIN),
        prompt(MAIN, "u1", "2026-06-11T10:00:00Z", false)
            + &reply(
                MAIN,
                "a1",
                "msg_main",
                "req_main",
                "2026-06-11T10:00:10Z",
                r#"{"input_tokens":100,"output_tokens":50}"#,
            ),
    )
    .unwrap();
    fs::write(
        file(SIDE),
        prompt(SIDE, "u2", "2026-06-09T10:00:00Z", false)
            + &reply(
                SIDE,
                "a2",
                "msg_side",
                "req_side",
                "2026-06-09T10:00:10Z",
                r#"{"input_tokens":10,"output_tokens":5}"#,
            ),
    )
    .unwrap();
    fs::write(
        file(EMPTY),
        prompt(EMPTY, "u3", "2026-06-11T09:00:00Z", true),
    )
    .unwrap();
    root
}

fn request(id: &str, session: &str, ts: &str, model: &str, input: i64, output: i64) -> ApiRequest {
    ApiRequest {
        ts_ms: ms(ts),
        session_id: session.into(),
        request_id: id.into(),
        query_source: None,
        prompt_id: None,
        model: Some(model.into()),
        canonical_model: None,
        estimated_cost_usd: None,
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: None,
        cache_creation_tokens: None,
        cache_creation_1h_tokens: None,
        duration_ms: None,
        ttft_ms: None,
        fast: false,
    }
}

/// MAIN's transcript request again (5 s later, under SIDE), MAIN's `/btw` and SIDE's title request
/// (in the ledger only), and requests of EMPTY and UNKNOWN.
fn ledger_requests() -> Vec<ApiRequest> {
    vec![
        request("req_main", SIDE, "2026-06-11T10:00:15Z", SONNET, 100, 50),
        ApiRequest {
            query_source: Some("side_question".into()),
            cache_read_tokens: Some(10_000),
            cache_creation_tokens: Some(2_000),
            cache_creation_1h_tokens: Some(1_000),
            ..request(
                "req_btw",
                MAIN,
                "2026-06-11T10:05:00Z",
                SONNET,
                1_000,
                1_000,
            )
        },
        ApiRequest {
            query_source: Some("generate_session_title".into()),
            ..request("req_title", SIDE, TITLE_TS, HAIKU, 300, 30)
        },
        request("req_empty", EMPTY, "2026-06-11T10:06:00Z", SONNET, 7, 7),
        request("req_unknown", UNKNOWN, "2026-06-11T10:07:00Z", SONNET, 9, 9),
    ]
}

fn line(r: &ApiRequest) -> String {
    serde_json::to_string(r).unwrap() + "\n"
}

fn write_ledger(path: &Path, reqs: &[ApiRequest]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, reqs.iter().map(line).collect::<String>()).unwrap();
}

fn append(path: &Path, text: &str) {
    let mut f = OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

struct Env {
    root: TempDir,
    cache: TempDir,
    ledger: PathBuf,
    engine: Engine,
}

impl Env {
    fn new() -> Env {
        let root = data_root();
        let cache = tempfile::tempdir().unwrap();
        let ledger = codeck_core::paths::usage_ledger_path(cache.path());
        let engine = open_engine(root.path(), cache.path());
        Env {
            root,
            cache,
            ledger,
            engine,
        }
    }

    fn scan(&self) {
        self.engine.scan_all(&|_| {}).unwrap();
    }

    fn ingest(&self) -> Vec<String> {
        self.engine.ingest_usage(&self.ledger).unwrap()
    }

    fn db(&self) -> Connection {
        Connection::open(self.cache.path().join("index.sqlite")).unwrap()
    }

    fn ledger_rows(&self) -> u32 {
        self.db()
            .query_row("SELECT count(*) FROM api_requests", [], |r| r.get(0))
            .unwrap()
    }

    fn stats(&self, range: Option<(&str, &str)>) -> Stats {
        let time_range = range.map(|(from, to)| TimeRange {
            from_ms: Some(ms(from) as f64),
            to_ms: Some(ms(to) as f64),
        });
        self.engine.stats(&StatsRequest { time_range }).unwrap()
    }

    fn drill(&self, drill: Drill, range: Option<(&str, &str)>) -> Vec<String> {
        let time_range = range.map(|(from, to)| TimeRange {
            from_ms: Some(ms(from) as f64),
            to_ms: Some(ms(to) as f64),
        });
        self.engine
            .list_sessions(&SessionQuery {
                drill: Some(drill),
                time_range,
                ..SessionQuery::default()
            })
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect()
    }
}

// ---------------------------------------------------------------- replay

#[test]
fn replay_goes_on_from_the_last_complete_line() {
    let e = Env::new();
    e.scan();
    assert!(e.ingest().is_empty(), "no ledger yet");
    let reqs = ledger_requests();
    let unknown = line(&reqs[4]);
    let (head, tail) = unknown.split_at(20);
    write_ledger(&e.ledger, &reqs[1..3]);
    append(&e.ledger, head);
    assert_eq!(e.ingest(), [MAIN, SIDE]);
    assert_eq!(e.ledger_rows(), 2);
    assert!(e.ingest().is_empty());

    // The rest of that line, a line that does not parse, lines without an id, and one leaving out
    // the optional fields.
    let no_request = request("", MAIN, "2026-06-11T10:08:00Z", SONNET, 1, 1);
    let no_session = request("req_no_session", "", "2026-06-11T10:08:00Z", SONNET, 1, 1);
    let bare = format!(
        r#"{{"ts_ms":{},"session_id":"{EMPTY}","request_id":"req_bare","input_tokens":1,"output_tokens":2,"fast":false}}"#,
        ms("2026-06-11T10:09:00Z")
    );
    append(
        &e.ledger,
        &format!(
            "{tail}not json\n{}{}{bare}\n",
            line(&no_request),
            line(&no_session)
        ),
    );
    assert_eq!(e.ingest(), [EMPTY, UNKNOWN]);
    assert_eq!(e.ledger_rows(), 4);
    let model: Option<String> = e
        .db()
        .query_row(
            "SELECT model FROM api_requests WHERE request_id = 'req_bare'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(model, None);
}

#[test]
fn a_shrunk_or_replaced_ledger_is_read_again_from_the_start() {
    let e = Env::new();
    let reqs = ledger_requests();
    write_ledger(&e.ledger, &reqs);
    assert_eq!(e.ingest(), [MAIN, SIDE, EMPTY, UNKNOWN]);

    // Reading on from the old offset would miss each request not seen yet.
    let x1 = request("req_x1", UNKNOWN, "2026-06-11T11:00:00Z", SONNET, 1, 1);
    let x2 = request("req_x2", EMPTY, "2026-06-11T11:01:00Z", SONNET, 1, 1);
    let x3 = request("req_x3", MAIN, "2026-06-11T11:02:00Z", SONNET, 1, 1);
    // Cut back to its first lines (the same first bytes), then appended to.
    write_ledger(&e.ledger, &reqs[..2]);
    assert!(e.ingest().is_empty());
    append(&e.ledger, &line(&x1));
    assert_eq!(e.ingest(), [UNKNOWN]);
    // Another file starting the same, longer than what was read.
    fs::remove_file(&e.ledger).unwrap();
    write_ledger(
        &e.ledger,
        &[reqs[0].clone(), x2.clone(), reqs[1].clone(), x1.clone()],
    );
    assert_eq!(e.ingest(), [EMPTY]);
    // The same file rewritten, no shorter: told by its first bytes.
    write_ledger(&e.ledger, &[x3, x2, x1, reqs[0].clone(), reqs[1].clone()]);
    assert_eq!(e.ingest(), [MAIN]);
    assert!(e.ingest().is_empty());
    assert_eq!(e.ledger_rows(), 8, "each request once");
}

#[test]
fn opening_v18_rebuilds_and_replays_the_unchanged_legacy_ledger() {
    let mut e = Env::new();
    e.scan();
    write_ledger(&e.ledger, &ledger_requests());
    e.ingest();
    let before = e.stats(None).overview;
    assert_eq!(before.requests, 4);
    let ledger = fs::read_to_string(&e.ledger).unwrap();
    assert!(!ledger.contains("canonical_model") && !ledger.contains("estimated_cost_usd"));

    // Reconstruct the v18 cache, including its replay position at the end of the ledger.
    let db = e.db();
    drop(e.engine);
    db.execute_batch(
        "ALTER TABLE api_requests DROP COLUMN canonical_model;
         ALTER TABLE api_requests DROP COLUMN estimated_cost;
         ALTER TABLE api_requests DROP COLUMN prompt_id;
         ALTER TABLE api_requests DROP COLUMN ttft_ms;
         ALTER TABLE api_requests DROP COLUMN output_ms;
         PRAGMA user_version = 18;",
    )
    .unwrap();
    drop(db);

    e.engine = open_engine(e.root.path(), e.cache.path());
    assert_eq!(e.ledger_rows(), 0, "the disposable cache was rebuilt");
    e.scan();
    assert_eq!(e.stats(None).overview.requests, 2, "transcripts only");
    assert_eq!(e.ingest(), [MAIN, SIDE, EMPTY, UNKNOWN]);
    assert_eq!(e.stats(None).overview, before);
    assert!(e.ingest().is_empty(), "already replayed");
    assert_eq!(fs::read_to_string(&e.ledger).unwrap(), ledger);
}

#[test]
fn a_rebuilt_index_replays_the_ledger_from_the_start() {
    let e = Env::new();
    e.scan();
    write_ledger(&e.ledger, &ledger_requests());
    e.ingest();
    let before = e.stats(None);
    assert_eq!(before.overview.requests, 4);

    e.engine.rebuild(&|_| {}).unwrap();
    assert_eq!(e.stats(None).overview.requests, 2, "the transcripts' alone");
    assert_eq!(e.ingest(), [MAIN, SIDE, EMPTY, UNKNOWN]);
    let after = e.stats(None);
    assert_eq!(after.overview.requests, before.overview.requests);
    assert_eq!(after.overview.output_tokens, before.overview.output_tokens);
    assert!(close(after.overview.cost, before.overview.cost));
}

// ---------------------------------------------------------------- speed

#[test]
fn output_speed_leaves_out_untimed_requests_and_replies_that_came_in_one_piece() {
    let e = Env::new();
    let usage = r#"{"output_tokens":1}"#;
    let at = |s: u32| format!("2026-06-11T10:01:{s:02}Z");
    for (id, s) in [("long", 10), ("burst", 20), ("untimed", 30)] {
        let (msg, req) = (format!("msg_{id}"), format!("req_{id}"));
        append(
            &main_file(e.root.path()),
            &reply(MAIN, id, &msg, &req, &at(s), usage),
        );
    }
    e.scan();
    let timed = |id: &str, ts: &str, prompt: &str, output: i64, ms: i64| ApiRequest {
        prompt_id: Some(prompt.into()),
        duration_ms: Some(1_000 + ms),
        ttft_ms: Some(1_000),
        ..request(id, MAIN, ts, SONNET, 1, output)
    };
    write_ledger(
        &e.ledger,
        &[
            timed("req_main", "2026-06-11T10:00:10Z", "p1", 100, 1_000),
            timed("req_long", &at(10), "p2", 600, 3_000),
            // The turn's answer, though its speed says nothing.
            timed("req_burst", &at(20), "p2", 42, 9),
            request("req_untimed", MAIN, &at(30), SONNET, 1, 900),
            // Not in the transcript, like a `/btw`.
            timed("req_btw", &at(40), "p3", 5_000, 1_000),
        ],
    );
    assert_eq!(e.ingest(), [MAIN]);

    let d = e.engine.get_session(MAIN).unwrap();
    assert!(
        close(d.output_speed.unwrap(), 175.0),
        "{:?}",
        d.output_speed
    );
    let turns: Vec<_> = d
        .turn_speeds
        .iter()
        .map(|t| (&*t.prompt_id, t.tokens_per_sec))
        .collect();
    assert_eq!(turns, [("p1", 100.0), ("p2", 200.0)]);

    let side = e.engine.get_session(SIDE).unwrap();
    assert_eq!((side.output_speed, side.turn_speeds), (None, vec![]));
}

#[test]
fn turn_stats_add_up_the_messages_asked_for() {
    let e = Env::new();
    let file = main_file(e.root.path());
    let tokens = r#"{"input_tokens":1000,"output_tokens":200}"#;
    let effort = |line: String| line.replacen('{', r#"{"effort":"high","#, 1);
    // The answer in two blocks, the second 7 s after the first; then an API error, which is no reply.
    let (first, last) = ("2026-06-11T10:01:20Z", "2026-06-11T10:01:27Z");
    for l in [
        reply(MAIN, "b1", "msg_x", "req_x", "2026-06-11T10:01:10Z", tokens),
        effort(reply(MAIN, "b2", "msg_y", "req_y", first, tokens)),
        effort(reply(MAIN, "b3", "msg_y", "req_y", last, tokens)),
        reply(MAIN, "b4", "msg_err", "", "2026-06-11T10:01:30Z", "{}"),
    ] {
        append(&file, &l);
    }
    e.scan();
    let stats = |ids: &[&str]| {
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        e.engine.turn_stats(MAIN, &ids).unwrap()
    };
    let turn = ["msg_x", "msg_y", "msg_err", "msg_unknown"];

    // From the transcript alone: nothing was timed.
    let t = stats(&turn);
    assert_eq!(t.model.as_deref(), Some(SONNET));
    assert_eq!(t.effort.as_deref(), Some("high"));
    assert_eq!(t.ended_ms, Some(ms(last) as f64));
    assert_eq!(t.output_tokens, 400.0);
    // Sonnet's $3 and $15 / MTok.
    assert!(close(t.cost.unwrap(), 0.012), "{t:?}");
    assert_eq!((t.first_response_ms, t.output_speed), (None, None));

    let timed = |id: &str, ts: &str, ttft: i64, ms: i64| ApiRequest {
        duration_ms: Some(ttft + ms),
        ttft_ms: Some(ttft),
        ..request(id, MAIN, ts, SONNET, 1000, 200)
    };
    write_ledger(
        &e.ledger,
        &[
            timed("req_x", first, 1_200, 1_000),
            timed("req_y", last, 700, 3_000),
        ],
    );
    e.ingest();
    let t = stats(&turn);
    assert_eq!(t.first_response_ms, Some(1_200.0));
    assert_eq!(t.output_speed, Some(100.0));

    assert_eq!(stats(&["msg_unknown"]), Default::default());
    assert_eq!(stats(&[]), Default::default());
}

// ---------------------------------------------------------------- stats

#[test]
fn pricing_falls_back_to_the_alias_then_estimate_even_after_repricing_and_replay() {
    let e = Env::new();
    e.scan();
    let r = ApiRequest {
        canonical_model: Some(HAIKU.into()),
        estimated_cost_usd: Some(0.25),
        ..request("req_proxy", SIDE, TITLE_TS, "claude-proxy", 100, 0)
    };
    // An exporter retry must not add a second charge.
    write_ledger(&e.ledger, &[r.clone(), r.clone()]);
    e.ingest();
    let check = |want: f64| {
        assert_eq!(e.ledger_rows(), 1);
        let st = e.stats(Some((TITLE_TS, TITLE_TS)));
        assert_eq!(st.overview.requests, 1);
        assert_eq!(st.overview.unpriced_messages, 0);
        assert_eq!(st.daily[0].model, "claude-proxy");
        assert!(close(st.overview.cost, want), "{:?}", st.overview);
        assert!(close(e.engine.api_request_cost(&r).unwrap(), want));
    };
    check(0.0001); // Haiku's $1 / MTok; no price for the provider alias.
    let neither = r#"{"claude-other":{"input_cost_per_token":1e-5}}"#;
    let both = r#"{"claude-proxy":{"input_cost_per_token":1e-3},
                   "claude-haiku-4-5":{"input_cost_per_token":2e-3}}"#;
    e.engine.update_prices(neither).unwrap();
    check(0.25);
    e.engine.rebuild(&|_| {}).unwrap();
    e.ingest();
    check(0.25);
    e.engine.update_prices(both).unwrap();
    check(0.1);
    e.engine.update_prices(neither).unwrap();
    check(0.25);
}

#[test]
fn an_otel_estimate_never_replaces_the_transcripts_historical_cost() {
    let e = Env::new();
    let r = ApiRequest {
        estimated_cost_usd: Some(0.25),
        ..request("req_old", MAIN, TITLE_TS, "unknown-provider", 100, 0)
    };
    write_ledger(&e.ledger, &[r]);
    e.ingest();
    let old = reply(
        MAIN,
        "a3",
        "msg_old",
        "req_old",
        TITLE_TS,
        r#"{"input_tokens":100}"#,
    )
    .replacen(
        r#""type":"assistant""#,
        r#""type":"assistant","costUSD":0.75"#,
        1,
    );
    append(&main_file(e.root.path()), &old);
    e.scan();
    let st = e.stats(Some((TITLE_TS, TITLE_TS)));
    assert_eq!(st.overview.requests, 1);
    assert!(close(st.overview.cost, 0.75));
}

#[test]
fn ledger_requests_count_once_next_to_the_transcripts() {
    // The transcripts indexed before the ledger is replayed, and after.
    let scanned_first = Env::new();
    scanned_first.scan();
    write_ledger(&scanned_first.ledger, &ledger_requests());
    scanned_first.ingest();
    let replayed_first = Env::new();
    write_ledger(&replayed_first.ledger, &ledger_requests());
    replayed_first.ingest();
    replayed_first.scan();

    for e in [&scanned_first, &replayed_first] {
        let empty: bool = e
            .db()
            .query_row(
                "SELECT is_empty FROM sessions WHERE id = ?1",
                [EMPTY],
                |r| r.get(0),
            )
            .unwrap();
        assert!(empty);

        // MAIN's and SIDE's replies, MAIN's /btw and SIDE's title request.
        let st = e.stats(None);
        assert_eq!(st.overview.requests, 4);
        assert_eq!(st.overview.output_tokens, 50.0 + 5.0 + 1_000.0 + 30.0);
        assert_eq!(st.overview.unpriced_messages, 0);
        let daily: BTreeMap<(String, String), ([f64; 4], u32)> = st
            .daily
            .iter()
            .map(|d| {
                (
                    (d.day.clone(), d.model.clone()),
                    (
                        [d.input, d.output, d.cache_read, d.cache_creation],
                        d.requests,
                    ),
                )
            })
            .collect();
        let main_day = day("2026-06-11T10:00:10Z");
        assert_eq!(
            daily,
            BTreeMap::from([
                (
                    (day("2026-06-09T10:00:10Z"), SONNET.to_owned()),
                    ([10.0, 5.0, 0.0, 0.0], 1)
                ),
                (
                    (main_day.clone(), SONNET.to_owned()),
                    ([1_100.0, 1_050.0, 10_000.0, 2_000.0], 2)
                ),
                (
                    (day(TITLE_TS), HAIKU.to_owned()),
                    ([300.0, 30.0, 0.0, 0.0], 1)
                ),
            ])
        );
        // Sonnet per MTok: $3 in, $15 out, $0.30 read, $3.75 5-minute and $6 1-hour write.
        let main_cost = st
            .daily
            .iter()
            .find(|d| d.day == main_day && d.model == SONNET)
            .unwrap()
            .cost;
        assert!(close(main_cost, 0.001_05 + 0.030_75), "{main_cost}");

        // MAIN's UTC day: by hour, by hour and model, and by Session.
        let st = e.stats(Some(("2026-06-11T00:00:00Z", "2026-06-11T23:59:59.999Z")));
        assert_eq!(st.overview.requests, 2);
        assert_eq!(st.hourly.iter().map(|h| h.requests).sum::<u32>(), 2);
        let models: Vec<(&str, u32)> = st
            .hourly_models
            .iter()
            .map(|h| (h.model.as_str(), h.requests))
            .collect();
        assert_eq!(models, [(SONNET, 2)]);
        let sessions: Vec<(&str, u32)> = st
            .sessions
            .iter()
            .map(|s| (s.session_id.as_str(), s.requests))
            .collect();
        assert_eq!(sessions, [(MAIN, 2)]);
        assert!(close(st.sessions[0].cost, 0.001_05 + 0.030_75));

        // The ledger's copy of MAIN's reply stays out though the transcript's is outside the range.
        let st = e.stats(Some(("2026-06-11T10:00:12Z", "2026-06-11T10:00:20Z")));
        assert_eq!(st.overview.requests, 0);

        // Drill-down finds SIDE by the day and the model only its ledger request has.
        assert_eq!(e.drill(Drill::Day { day: day(TITLE_TS) }, None), [SIDE]);
        let haiku = Drill::Model {
            models: vec![HAIKU.to_owned()],
        };
        assert_eq!(e.drill(haiku, None), [SIDE]);
        assert_eq!(e.drill(Drill::Day { day: main_day }, None), [MAIN]);
        let sonnet = Drill::Model {
            models: vec![SONNET.to_owned()],
        };
        let btw_to_unknown = ("2026-06-11T10:04:00Z", "2026-06-11T10:08:00Z");
        assert_eq!(e.drill(sonnet, Some(btw_to_unknown)), [MAIN]);
    }
}

#[test]
fn request_id_is_kept_across_fragments_and_appends() {
    let e = Env::new();
    let fragment = |uuid: &str| {
        reply(
            MAIN,
            uuid,
            "msg_main",
            "",
            "2026-06-11T10:00:11Z",
            r#"{"input_tokens":100,"output_tokens":50}"#,
        )
    };
    let file = main_file(e.root.path());
    append(&file, &fragment("a1-b"));
    e.scan();
    let request_id = || -> Option<String> {
        e.db()
            .query_row(
                "SELECT request_id FROM messages WHERE key = 'msg_main'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(request_id().as_deref(), Some("req_main"));
    append(&file, &fragment("a1-c"));
    e.engine.apply_changes(std::slice::from_ref(&file)).unwrap();
    assert_eq!(request_id().as_deref(), Some("req_main"));

    write_ledger(&e.ledger, &ledger_requests()[..1]);
    e.ingest();
    assert_eq!(e.stats(None).overview.requests, 2);
}
