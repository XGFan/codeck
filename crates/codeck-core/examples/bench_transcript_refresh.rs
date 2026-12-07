//! Synthetic Engine benchmark; all source data and cache stay in a temporary directory.
//! cargo run --release -p codeck-core --example bench_transcript_refresh -- 10000 50
use std::fs::{self, File, OpenOptions};
use std::hint::black_box;
use std::io::{BufWriter, Write};
use std::time::{Duration, Instant};

use codeck_core::model::{DataRootSource, TranscriptRequest, TranscriptScope};
use codeck_core::{Engine, EngineConfig};
use serde_json::json;

const SID: &str = "d7656f62-8cef-47d8-bc07-49082eb335ac";

fn turn(out: &mut impl Write, i: usize, text: &str) {
    let parent = (i > 0).then(|| format!("a{}", i.saturating_sub(1)));
    for entry in [
        json!({"type":"user","uuid":format!("u{i}"),"parentUuid":parent,"sessionId":SID,
            "cwd":"/bench/project","timestamp":"2026-10-07T10:00:00Z",
            "message":{"role":"user","content":"Explain this code change"}}),
        json!({"type":"assistant","uuid":format!("a{i}"),"parentUuid":format!("u{i}"),
            "sessionId":SID,"cwd":"/bench/project","timestamp":"2026-10-07T10:00:01Z",
            "message":{"id":format!("msg_{i}"),"role":"assistant","model":"claude-test",
            "content":[{"type":"text","text":text}]}}),
    ] {
        serde_json::to_writer(&mut *out, &entry).unwrap();
        writeln!(out).unwrap();
    }
}

fn report(name: &str, mut samples: Vec<Duration>) {
    samples.sort_unstable();
    let at = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1].as_secs_f64() * 1000.0;
    println!(
        "{name}: p50={:.4} ms p95={:.4} ms (n={})",
        at(50),
        at(95),
        samples.len()
    );
}

fn main() {
    let mut args = std::env::args()
        .skip(1)
        .map(|arg| arg.parse::<usize>().unwrap());
    let turns = args.next().unwrap_or(10_000);
    let samples = args.next().unwrap_or(50);
    assert!(turns > 0 && samples > 0);
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let project = root.join("projects/-bench-project");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{SID}.jsonl"));
    let payload = "A synthetic response used to exercise node rendering and revision calculation. "
        .repeat(12);
    {
        let mut out = BufWriter::new(File::create(&path).unwrap());
        for i in 0..turns {
            turn(&mut out, i, &payload);
        }
        out.flush().unwrap();
    }
    let engine = Engine::open(EngineConfig {
        data_root: root,
        data_root_source: DataRootSource::Settings,
        agy_root: tmp.path().join("agy"),
        codex_root: tmp.path().join("codex"),
        pi_root: tmp.path().join("pi"),
        haa_home: tmp.path().join("haa"),
        cache_dir: tmp.path().join("cache"),
    })
    .unwrap();
    let t = Instant::now();
    engine.scan_all(&|_| {}).unwrap();
    println!(
        "initial index scan: {:.3} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );
    let req = TranscriptRequest {
        session_id: SID.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden: false,
    };
    let t = Instant::now();
    let initial = engine.get_transcript(&req).unwrap();
    println!(
        "initial transcript: {:.3} ms ({} nodes; {} bytes of JSONL)",
        t.elapsed().as_secs_f64() * 1000.0,
        initial.nodes.len(),
        fs::metadata(&path).unwrap().len()
    );
    assert_eq!(initial.nodes.len(), 2 * turns);

    for _ in 0..5 {
        black_box(
            engine
                .get_transcript_changes(&req, initial.revision)
                .unwrap()
                .unwrap(),
        );
    }
    let mut idle = Vec::new();
    for _ in 0..samples {
        let t = Instant::now();
        let delta = engine
            .get_transcript_changes(&req, initial.revision)
            .unwrap()
            .unwrap();
        let encoded = serde_json::to_vec(&delta).unwrap();
        idle.push(t.elapsed());
        assert_eq!(delta.revision, initial.revision);
        assert!(delta.added.is_empty() && delta.changed.is_empty());
        black_box(encoded);
    }
    report("unchanged transcript refresh + JSON", idle);

    let mut out = BufWriter::new(OpenOptions::new().append(true).open(&path).unwrap());
    let mut revision = initial.revision;
    let mut append = Vec::new();
    for i in turns..turns + samples {
        turn(&mut out, i, &payload);
        out.flush().unwrap();
        let t = Instant::now();
        let delta = engine
            .get_transcript_changes(&req, revision)
            .unwrap()
            .unwrap();
        let encoded = serde_json::to_vec(&delta).unwrap();
        append.push(t.elapsed());
        assert_eq!(delta.added.len(), 2);
        assert_eq!(delta.keep as usize, 2 * i);
        revision = delta.revision;
        black_box(encoded);
    }
    report("refresh after one appended turn + JSON", append);
}
