//! API cost: per-message pricing in the index, session / model / stats totals, sorting, and
//! re-pricing when a new price list arrives. Expected values are worked out by hand from the
//! LiteLLM rates of `claude-sonnet-4-6` ($3 / $15 / $0.30 read / $3.75 5m write / $6 1h write per
//! MTok).
mod common;

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use codeck_core::Engine;
use codeck_core::model::{SessionQuery, SessionSort, StatsRequest};
use common::engine::open_engine;
use common::{fixture_root, ids};
use tempfile::TempDir;

fn assistant(uuid: &str, msg_id: &str, model: &str, usage: &str) -> String {
    format!(
        r#"{{"type":"assistant","uuid":"{uuid}","parentUuid":null,"timestamp":"2026-10-07T10:00:01.000Z","sessionId":"{sid}","message":{{"id":"{msg_id}","role":"assistant","model":"{model}","content":[{{"type":"text","text":"ok"}}],"usage":{usage}}}}}"#,
        sid = ids::BASIC
    ) + "\n"
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// Basic fixture plus known messages appended; returns the engine and the added cost.
fn with_known_messages() -> (TempDir, TempDir, Engine, f64) {
    let root = fixture_root("basic");
    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();
    let before = engine.get_session(ids::BASIC).unwrap().summary.cost;

    let path = root
        .path()
        .join("projects")
        .join(ids::BASIC_DIR)
        .join(format!("{}.jsonl", ids::BASIC));
    let usage = r#"{"input_tokens":1000,"output_tokens":1000,"cache_read_input_tokens":10000,"cache_creation_input_tokens":2000,"cache_creation":{"ephemeral_5m_input_tokens":1000,"ephemeral_1h_input_tokens":1000}}"#;
    let mut f = OpenOptions::new().append(true).open(&path).unwrap();
    // Two fragments of one reply (same message id) count once; an unknown model is unpriced,
    // unless the message carries no tokens.
    f.write_all(assistant("c-1", "msg-cost", "claude-sonnet-4-6", usage).as_bytes())
        .unwrap();
    f.write_all(assistant("c-2", "msg-cost", "claude-sonnet-4-6", usage).as_bytes())
        .unwrap();
    f.write_all(assistant("c-3", "msg-nope", "claude-nope-1", r#"{"input_tokens":5}"#).as_bytes())
        .unwrap();
    f.write_all(assistant("c-4", "msg-empty", "claude-nope-1", r#"{"input_tokens":0}"#).as_bytes())
        .unwrap();
    drop(f);
    engine.apply_changes(&[path]).unwrap();
    // 1000×3 + 1000×15 + 10000×0.30 + 1000×3.75 + 1000×6, per MTok.
    (root, cache, engine, before + 0.030_75)
}

#[test]
fn session_cost_counts_each_reply_once_and_flags_unpriced_models() {
    let (_root, _cache, engine, expected) = with_known_messages();
    let d = engine.get_session(ids::BASIC).unwrap();
    assert!(
        close(d.summary.cost, expected),
        "{} vs {expected}",
        d.summary.cost
    );
    assert_eq!(d.summary.unpriced_messages, 1);

    let sonnet = d
        .model_costs
        .iter()
        .find(|m| m.model == "claude-sonnet-4-6")
        .unwrap();
    assert!(sonnet.cost >= 0.030_75 - 1e-9);
    let nope = d
        .model_costs
        .iter()
        .find(|m| m.model == "claude-nope-1")
        .unwrap();
    assert_eq!((nope.cost, nope.unpriced_messages), (0.0, 1));
    let total: f64 = d.model_costs.iter().map(|m| m.cost).sum();
    assert!(close(total, d.summary.cost));
}

#[test]
fn a_new_price_list_reprices_and_is_cached() {
    let (root, cache, engine, _) = with_known_messages();
    let cost_of = |e: &Engine, model: &str| {
        let d = e.get_session(ids::BASIC).unwrap();
        let m = d
            .model_costs
            .iter()
            .find(|m| m.model == model)
            .cloned()
            .unwrap();
        (m.cost, m.unpriced_messages, d.summary.unpriced_messages)
    };
    let (sonnet_before, _, unpriced_before) = cost_of(&engine, "claude-sonnet-4-6");
    let doubled = r#"{
        "claude-sonnet-4-6": {
            "input_cost_per_token": 6e-6, "output_cost_per_token": 3e-5,
            "cache_read_input_token_cost": 6e-7, "cache_creation_input_token_cost": 7.5e-6,
            "cache_creation_input_token_cost_above_1hr": 1.2e-5
        },
        "claude-nope-1": { "input_cost_per_token": 1e-3, "output_cost_per_token": 1e-3 }
    }"#;
    assert!(engine.update_prices(doubled).unwrap());
    // Every Sonnet rate doubled; `nope` is priced now (5 input tokens × $1e-3).
    let (sonnet_after, _, unpriced_after) = cost_of(&engine, "claude-sonnet-4-6");
    assert!(close(sonnet_after, 2.0 * sonnet_before));
    let (nope, nope_unpriced, _) = cost_of(&engine, "claude-nope-1");
    assert!(close(nope, 0.005));
    assert_eq!(nope_unpriced, 0);
    assert!(
        !engine.update_prices(doubled).unwrap(),
        "same table: nothing to do"
    );
    // The fixture's other models are missing from this list, so they become unpriced.
    let d = engine.get_session(ids::BASIC).unwrap();
    let others: Vec<_> = d
        .model_costs
        .iter()
        .filter(|m| m.model != "claude-sonnet-4-6" && m.model != "claude-nope-1")
        .collect();
    assert!(!others.is_empty());
    assert!(
        others
            .iter()
            .all(|m| m.cost == 0.0 && m.unpriced_messages > 0)
    );
    let unpriced: u32 = others.iter().map(|m| m.unpriced_messages).sum();
    assert_eq!((unpriced_before, unpriced_after), (1, unpriced));

    // A fresh engine starts from the cached list.
    drop(engine);
    let again = open_engine(root.path(), cache.path());
    let d2 = again.get_session(ids::BASIC).unwrap();
    assert!(close(d2.summary.cost, d.summary.cost));
    assert!(again.update_prices("not json").is_err());
}

#[test]
fn list_sorts_by_cost_and_stats_sum_it() {
    let root = fixture_root("subagents");
    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();

    let list = engine
        .list_sessions(&SessionQuery {
            sort: SessionSort::Cost,
            descending: true,
            ..SessionQuery::default()
        })
        .unwrap();
    assert!(!list.is_empty());
    assert!(list.windows(2).all(|w| w[0].cost >= w[1].cost));

    // The session total includes its Subagents' messages.
    let d = engine.get_session(ids::SUBAGENTS).unwrap();
    assert!(d.tokens_subagents.output > 0.0);
    let stats = engine.stats(&StatsRequest::default()).unwrap();
    let total: f64 = list.iter().map(|s| s.cost).sum();
    assert!(close(stats.overview.cost, total));
    let daily: f64 = stats.daily.iter().map(|d| d.cost).sum();
    assert!(close(daily, stats.overview.cost));
    assert_eq!(
        stats.daily.iter().map(|d| d.requests).sum::<u32>(),
        stats.overview.requests
    );
    assert!(d.summary.cost > 0.0);
}

/// Distinct assistant messages of the given session files, as (key, output tokens): fragments of
/// one reply share `message.id` and keep the max, mirroring `messages`.
fn distinct_output(files: &[&Path]) -> std::collections::HashMap<String, f64> {
    let mut out = std::collections::HashMap::new();
    for f in files {
        for line in std::fs::read_to_string(f).unwrap().lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
            if v["type"] != "assistant" {
                continue;
            }
            let key = v["message"]["id"]
                .as_str()
                .or(v["uuid"].as_str())
                .unwrap()
                .to_owned();
            let o = v["message"]["usage"]["output_tokens"]
                .as_f64()
                .unwrap_or(0.0);
            let e = out.entry(key).or_insert(0.0f64);
            *e = e.max(o);
        }
    }
    out
}

#[test]
fn a_fork_is_billed_only_for_its_own_messages_until_the_origin_is_gone() {
    let root = fixture_root("fork");
    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();
    let dir = root.path().join("projects").join(ids::FORK_DIR);
    let origin_file = dir.join(format!("{}.jsonl", ids::FORK_ORIGIN));
    let child_file = dir.join(format!("{}.jsonl", ids::FORK_CHILD));
    let origin_msgs = distinct_output(&[&origin_file]);
    let child_msgs = distinct_output(&[&child_file]);
    let own: f64 = child_msgs
        .iter()
        .filter(|(k, _)| !origin_msgs.contains_key(*k))
        .map(|(_, o)| o)
        .sum();
    assert!(
        child_msgs.keys().any(|k| origin_msgs.contains_key(k)),
        "the child inherits messages"
    );

    let out = |id: &str| engine.get_session(id).unwrap().summary.tokens.output;
    assert_eq!(out(ids::FORK_ORIGIN), origin_msgs.values().sum::<f64>());
    assert_eq!(out(ids::FORK_CHILD), own);
    let stats = engine.stats(&StatsRequest::default()).unwrap();
    assert_eq!(stats.overview.output_tokens, out(ids::FORK_ORIGIN) + own);

    // Without the origin, the child is the earliest holder of the inherited messages.
    std::fs::remove_file(&origin_file).unwrap();
    let cs = engine.apply_changes(&[origin_file]).unwrap();
    assert!(cs.changed.contains(&ids::FORK_CHILD.to_owned()), "{cs:?}");
    assert_eq!(out(ids::FORK_CHILD), child_msgs.values().sum::<f64>());
}

#[test]
fn a_sync_stopped_before_billing_is_rebilled_by_the_next_one() {
    let root = fixture_root("basic");
    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();
    let billed = engine.get_session(ids::BASIC).unwrap().summary;
    assert!(billed.cost > 0.0);
    drop(engine);

    // What a sync leaves when it stops after writing session rows: billing columns at their
    // defaults, the pending flag set.
    let db = codeck_core::paths::index_db_path(cache.path());
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "UPDATE messages SET billed = 0;
         UPDATE sessions SET in_tok = 0, out_tok = 0, cr_tok = 0, cc_tok = 0, cost = 0;
         INSERT INTO meta(key, value) VALUES ('rebill_pending', '1');",
    )
    .unwrap();
    drop(conn);

    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();
    let after = engine.get_session(ids::BASIC).unwrap().summary;
    assert!(
        close(after.cost, billed.cost),
        "{} vs {}",
        after.cost,
        billed.cost
    );
    assert_eq!(after.tokens, billed.tokens);
    drop(engine);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let pending: i64 = conn
        .query_row(
            "SELECT count(*) FROM meta WHERE key='rebill_pending'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pending, 0);
}

type BilledSnapshot = (
    Vec<(String, String, String, i64)>,
    Vec<(String, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64)>,
);

/// Snapshots every assistant message's `billed` flag and every session's billed token/cost totals
/// (cost rounded to 1e-12 USD for exact comparison).
fn billing_snapshot(conn: &rusqlite::Connection) -> BilledSnapshot {
    let mut st = conn
        .prepare(
            "SELECT session_id, agent_id, key, billed FROM messages
             WHERE role = 1 ORDER BY session_id, agent_id, key",
        )
        .unwrap();
    let msgs = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    let mut st = conn
        .prepare(
            "SELECT id, in_tok, out_tok, cr_tok, cc_tok, main_in_tok, main_out_tok, main_cr_tok,
                main_cc_tok, CAST(round(cost * 1e12) AS INTEGER), unpriced
             FROM sessions ORDER BY id",
        )
        .unwrap();
    let sessions = st
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    (msgs, sessions)
}

/// Asserts that the index's incremental billing state matches a fresh full `writer::rebill(None)`.
fn assert_matches_full_rebill(cache_dir: &Path) {
    let db = codeck_core::paths::index_db_path(cache_dir);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let before = billing_snapshot(&conn);
    codeck_core::index::writer::rebill(&conn, None).unwrap();
    let after = billing_snapshot(&conn);
    assert_eq!(
        before, after,
        "key-scoped billing diverged from full rebill"
    );
}

#[test]
fn unique_append_with_copy_neighbors_only_changes_active_session_and_matches_full_rebill() {
    let root = fixture_root("fork");
    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();

    let dir = root.path().join("projects").join(ids::FORK_DIR);
    let origin_file = dir.join(format!("{}.jsonl", ids::FORK_ORIGIN));
    let child_file = dir.join(format!("{}.jsonl", ids::FORK_CHILD));

    let origin_before = engine.get_session(ids::FORK_ORIGIN).unwrap().summary;
    let child_before = engine.get_session(ids::FORK_CHILD).unwrap().summary;

    // Appending a unique assistant message to the fork child must only emit FORK_CHILD.
    let child_line = format!(
        r#"{{"type":"assistant","uuid":"u-child-new","parentUuid":null,"timestamp":"2026-10-08T10:00:01.000Z","sessionId":"{sid}","message":{{"id":"msg-child-unique-1","role":"assistant","model":"claude-sonnet-4-6","content":[{{"type":"text","text":"hi"}}],"usage":{{"input_tokens":100,"output_tokens":250}}}}}}"#,
        sid = ids::FORK_CHILD
    ) + "\n";
    OpenOptions::new()
        .append(true)
        .open(&child_file)
        .unwrap()
        .write_all(child_line.as_bytes())
        .unwrap();
    let cs = engine.apply_changes(&[child_file]).unwrap();
    assert_eq!(
        cs.changed,
        vec![ids::FORK_CHILD.to_owned()],
        "unchanged copy neighbor must not be in cs.changed"
    );
    let origin_after = engine.get_session(ids::FORK_ORIGIN).unwrap().summary;
    let child_after = engine.get_session(ids::FORK_CHILD).unwrap().summary;
    assert_eq!(origin_after.tokens, origin_before.tokens);
    assert!(close(origin_after.cost, origin_before.cost));
    assert_eq!(
        child_after.tokens.output,
        child_before.tokens.output + 250.0
    );

    // Appending a unique assistant message to the fork origin must only emit FORK_ORIGIN.
    let origin_line = format!(
        r#"{{"type":"assistant","uuid":"u-origin-new","parentUuid":null,"timestamp":"2026-10-08T10:00:02.000Z","sessionId":"{sid}","message":{{"id":"msg-origin-unique-1","role":"assistant","model":"claude-sonnet-4-6","content":[{{"type":"text","text":"hi"}}],"usage":{{"input_tokens":50,"output_tokens":75}}}}}}"#,
        sid = ids::FORK_ORIGIN
    ) + "\n";
    OpenOptions::new()
        .append(true)
        .open(&origin_file)
        .unwrap()
        .write_all(origin_line.as_bytes())
        .unwrap();
    let cs = engine.apply_changes(&[origin_file]).unwrap();
    assert_eq!(
        cs.changed,
        vec![ids::FORK_ORIGIN.to_owned()],
        "unchanged fork child must not be in cs.changed"
    );
    assert_eq!(
        engine
            .get_session(ids::FORK_ORIGIN)
            .unwrap()
            .summary
            .tokens
            .output,
        origin_before.tokens.output + 75.0
    );
    drop(engine);
    assert_matches_full_rebill(cache.path());
}

#[test]
fn delete_reparse_and_superseded_flip_transfer_billing_to_neighbor() {
    // 1. Deleting a fork origin transfers billed=1 to the fork child and includes it in cs.changed.
    {
        let root = fixture_root("fork");
        let cache = tempfile::tempdir().unwrap();
        let engine = open_engine(root.path(), cache.path());
        engine.scan_all(&|_| {}).unwrap();
        let dir = root.path().join("projects").join(ids::FORK_DIR);
        let origin_file = dir.join(format!("{}.jsonl", ids::FORK_ORIGIN));
        let child_before = engine.get_session(ids::FORK_CHILD).unwrap().summary;

        std::fs::remove_file(&origin_file).unwrap();
        let cs = engine.apply_changes(&[origin_file]).unwrap();
        assert!(cs.changed.contains(&ids::FORK_CHILD.to_owned()), "{cs:?}");
        let child_after = engine.get_session(ids::FORK_CHILD).unwrap().summary;
        assert!(child_after.tokens.output > child_before.tokens.output);
        assert!(child_after.cost > child_before.cost);
        drop(engine);
        assert_matches_full_rebill(cache.path());
    }

    // 2. Reparsing (rewriting) a fork origin without the shared assistant messages transfers
    //    billed=1 to the fork child and includes it in cs.changed.
    {
        let root = fixture_root("fork");
        let cache = tempfile::tempdir().unwrap();
        let engine = open_engine(root.path(), cache.path());
        engine.scan_all(&|_| {}).unwrap();
        let dir = root.path().join("projects").join(ids::FORK_DIR);
        let origin_file = dir.join(format!("{}.jsonl", ids::FORK_ORIGIN));
        let child_before = engine.get_session(ids::FORK_CHILD).unwrap().summary;

        let rewritten = format!(
            r#"{{"type":"user","uuid":"u-rewritten","parentUuid":null,"timestamp":"2026-10-07T09:00:00.000Z","sessionId":"{sid}","message":{{"role":"user","content":"rewritten"}}}}"#,
            sid = ids::FORK_ORIGIN
        ) + "\n";
        std::fs::write(&origin_file, rewritten).unwrap();
        let cs = engine.apply_changes(&[origin_file]).unwrap();
        assert!(cs.changed.contains(&ids::FORK_CHILD.to_owned()), "{cs:?}");
        let child_after = engine.get_session(ids::FORK_CHILD).unwrap().summary;
        assert!(child_after.tokens.output > child_before.tokens.output);
        assert!(child_after.cost > child_before.cost);
        drop(engine);
        assert_matches_full_rebill(cache.path());
    }

    // 3. Flipping `superseded` (by appending a unique prompt to the superseded session) transfers
    //    billed=1 from the continuation successor back to the original session and emits both.
    {
        let root = fixture_root("continued");
        let cache = tempfile::tempdir().unwrap();
        let engine = open_engine(root.path(), cache.path());
        engine.scan_all(&|_| {}).unwrap();
        let dir = root.path().join("projects").join(ids::CONTINUED_DIR);
        let old_file = dir.join(format!("{}.jsonl", ids::CONTINUED_OLD));

        let new_before = engine.get_session(ids::CONTINUED_NEW).unwrap().summary;
        assert!(new_before.tokens.output > 0.0);

        let prompt = format!(
            r#"{{"type":"user","uuid":"u-old-diverged","parentUuid":null,"timestamp":"2026-10-08T12:00:00.000Z","sessionId":"{sid}","message":{{"role":"user","content":"diverged"}}}}"#,
            sid = ids::CONTINUED_OLD
        ) + "\n";
        OpenOptions::new()
            .append(true)
            .open(&old_file)
            .unwrap()
            .write_all(prompt.as_bytes())
            .unwrap();
        let cs = engine.apply_changes(&[old_file]).unwrap();
        assert!(
            cs.changed.contains(&ids::CONTINUED_OLD.to_owned())
                && cs.changed.contains(&ids::CONTINUED_NEW.to_owned()),
            "both sessions must be in cs.changed when superseded flips: {cs:?}"
        );
        let old_after = engine.get_session(ids::CONTINUED_OLD).unwrap().summary;
        let new_after = engine.get_session(ids::CONTINUED_NEW).unwrap().summary;
        assert!(old_after.tokens.output > 0.0);
        assert!(new_after.tokens.output < new_before.tokens.output);
        drop(engine);
        assert_matches_full_rebill(cache.path());
    }
}
