//! Synthetic backend workflow benchmark. No app, user data or agent process is opened.
//! cargo run --release -p codeck-core --example bench_workflows -- 1000 30 15 10000
use std::fs::{self, File, OpenOptions};
use std::hint::black_box;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use codeck_core::model::{
    DataRootSource, SearchRequest, SessionQuery, StatsRequest, TranscriptRequest, TranscriptScope,
};
use codeck_core::{Engine, EngineConfig};
use serde::Serialize;
use serde_json::json;

fn id(n: usize) -> String {
    format!("f96b17a1-6a8d-46c5-a244-{n:012x}")
}

fn turn(out: &mut impl Write, n: usize, i: usize, cwd: &str, text: &str) {
    let sid = id(n);
    let parent = (i > 0).then(|| format!("{sid}-a{}", i - 1));
    let sec = i % 60;
    let minute = (i / 60) % 60;
    let hour = (i / 3600) % 24;
    let timestamp = format!("2026-10-07T{hour:02}:{minute:02}:{sec:02}Z");
    for entry in [
        json!({"type":"user","uuid":format!("{sid}-u{i}"),"parentUuid":parent,
            "sessionId":sid,"cwd":cwd,"timestamp":timestamp,
            "message":{"role":"user","content":"Explain how to test this change."}}),
        json!({"type":"assistant","uuid":format!("{sid}-a{i}"),
            "parentUuid":format!("{sid}-u{i}"),"sessionId":sid,"cwd":cwd,"timestamp":timestamp,
            "message":{"id":format!("{sid}-msg{i}"),"role":"assistant","model":"claude-sonnet-4-6",
            "content":[{"type":"text","text":text}], "usage":{"input_tokens":100,"output_tokens":50}}}),
    ] {
        serde_json::to_writer(&mut *out, &entry).unwrap();
        writeln!(out).unwrap();
    }
}

fn fixture(root: &Path, n: usize, turns: usize) -> PathBuf {
    let cwd = format!("/synthetic/codeck-perf/project-{}", n % 25);
    let dir = root.join("projects").join(cwd.replace('/', "-"));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}.jsonl", id(n)));
    let mut out = BufWriter::new(File::create(&path).unwrap());
    for i in 0..turns {
        let flavor = if n.is_multiple_of(100) && i.is_multiple_of(13) {
            "needleqz 独特"
        } else {
            "ordinary 基准"
        };
        let text = format!(
            "topic{n:06}-{i:06} {flavor} {}",
            "A synthetic response for broad transcript queries and token statistics. ".repeat(4)
        );
        turn(&mut out, n, i, &cwd, &text);
    }
    out.flush().unwrap();
    path
}

fn config(root: &Path, tmp: &Path) -> EngineConfig {
    EngineConfig {
        data_root: root.to_owned(),
        data_root_source: DataRootSource::Settings,
        agy_root: tmp.join("agy"),
        codex_root: tmp.join("codex"),
        pi_root: tmp.join("pi"),
        haa_home: tmp.join("haa"),
        cache_dir: tmp.join("cache"),
    }
}

fn once<T>(label: &str, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let value = f();
    println!("{label}: {:.4} ms", t.elapsed().as_secs_f64() * 1000.0);
    value
}

fn samples<T: Serialize>(label: &str, count: usize, mut f: impl FnMut() -> T) {
    let mut timings = Vec::with_capacity(count);
    for i in 0..count + 3 {
        let t = Instant::now();
        black_box(serde_json::to_vec(&f()).unwrap());
        if i >= 3 {
            timings.push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    timings.sort_unstable_by(f64::total_cmp);
    let p = |pct: usize| timings[(pct * count).div_ceil(100) - 1];
    println!(
        "{label}: p50={:.4} ms p95={:.4} ms (n={count})",
        p(50),
        p(95)
    );
}

fn main() {
    let mut args = std::env::args()
        .skip(1)
        .map(|s| s.parse::<usize>().unwrap());
    let sessions = args.next().unwrap_or(1_000);
    let turns = args.next().unwrap_or(30);
    let count = args.next().unwrap_or(15);
    let long = args.next().unwrap_or(10_000);
    assert!(sessions > 0 && turns > 0 && count > 0 && long > 0);
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    for n in 0..sessions {
        fixture(&root, n, turns);
    }
    let last = fixture(&root, sessions, long);
    println!("synthetic: {sessions} x {turns} turns + one {long}-turn Session");
    let cfg = config(&root, tmp.path());
    let engine = once("fresh engine open", || Engine::open(cfg.clone()).unwrap());
    let scanned = once("initial metadata index", || {
        engine.scan_all(&|_| {}).unwrap()
    });
    assert_eq!(scanned.changed.len(), sessions + 1);
    once("initial full-text index", || {
        engine
            .index_text_backlog(&|_| {}, &AtomicBool::new(false))
            .unwrap()
    });
    assert!(engine.index_status().text_ready);
    assert_eq!(
        engine
            .list_sessions(&SessionQuery::default())
            .unwrap()
            .len(),
        sessions + 1
    );
    let warm = once("existing engine reopen", || Engine::open(cfg).unwrap());
    let list = SessionQuery {
        descending: true,
        ..SessionQuery::default()
    };
    samples("Session list + JSON", count, || {
        warm.list_sessions(&list).unwrap()
    });
    samples("project list + JSON", count, || {
        warm.list_projects().unwrap()
    });
    for (label, query) in [
        ("search rare", "needleqz"),
        ("search broad", "synthetic"),
        ("search CJK two chars", "基准"),
    ] {
        let request = SearchRequest {
            query: query.into(),
            project_id: None,
            max_sessions: 50,
            hits_per_session: 5,
        };
        assert!(warm.search(&request).unwrap().total_hits > 0);
        samples(label, count, || warm.search(&request).unwrap());
    }
    samples("stats + JSON", count, || {
        warm.stats(&StatsRequest::default()).unwrap()
    });
    samples("unchanged metadata rescan", count, || {
        assert!(warm.scan_all(&|_| {}).unwrap().changed.is_empty());
    });
    let req = TranscriptRequest {
        session_id: id(sessions),
        scope: TranscriptScope::Main,
        branch_choices: Vec::new(),
        include_hidden: false,
    };
    let first = once("first long Transcript", || {
        warm.get_transcript(&req).unwrap()
    });
    assert_eq!(first.nodes.len(), 2 * long);
    samples("unchanged long Transcript + JSON", count, || {
        let d = warm
            .get_transcript_changes(&req, first.revision)
            .unwrap()
            .unwrap();
        assert!(d.changed.is_empty() && d.added.is_empty());
        d
    });
    let mut writer = BufWriter::new(OpenOptions::new().append(true).open(&last).unwrap());
    let mut i = long;
    let mut revision = first.revision;
    let mut watch = Vec::new();
    let mut delta = Vec::new();
    for sample in 0..count + 3 {
        turn(
            &mut writer,
            sessions,
            i,
            &format!("/synthetic/codeck-perf/project-{}", sessions % 25),
            "A newly written turn with a distinct answer.",
        );
        writer.flush().unwrap();
        let started = Instant::now();
        warm.apply_changes(std::slice::from_ref(&last)).unwrap();
        let indexed = started.elapsed().as_secs_f64() * 1000.0;
        let started = Instant::now();
        let d = warm
            .get_transcript_changes(&req, revision)
            .unwrap()
            .unwrap();
        black_box(serde_json::to_vec(&d).unwrap());
        if sample >= 3 {
            watch.push(indexed);
            delta.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert_eq!(d.added.len(), 2);
        assert_eq!(d.keep as usize, 2 * i);
        revision = d.revision;
        i += 1;
    }
    for (label, mut timings) in [
        ("live append index batch", watch),
        ("live append Transcript + JSON", delta),
    ] {
        timings.sort_unstable_by(f64::total_cmp);
        println!(
            "{label}: p50={:.4} ms p95={:.4} ms (n={count})",
            timings[count.div_ceil(2) - 1],
            timings[(95 * count).div_ceil(100) - 1]
        );
    }
}
