//! Synthetic watcher -> Engine notification timing. Does not start the Host or any agent process.
//! cargo run --release -p codeck-host --example bench_watcher -- 10
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

use codeck_core::model::{DataRootSource, TranscriptRequest, TranscriptScope};
use codeck_core::{Engine, EngineConfig};
use codeck_host::{watcher, worker};
use serde_json::json;

fn show(label: &str, mut ms: Vec<f64>) {
    let n = ms.len();
    ms.sort_unstable_by(f64::total_cmp);
    println!(
        "{label}: p50={:.3} ms p95={:.3} ms (n={n})",
        ms[n.div_ceil(2) - 1],
        ms[(n * 95).div_ceil(100) - 1]
    );
}

fn main() {
    let mode = std::env::args().nth(1);
    let stream = mode.as_deref() == Some("--stream");
    let count: usize = mode
        .filter(|_| !stream)
        .map(|n| n.parse().unwrap())
        .unwrap_or(10);
    assert!(count > 0);
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data").to_path_buf();
    let project = root.join("projects/-watch");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(root.join("sessions")).unwrap();
    let root = root.canonicalize().unwrap();
    let sid = "106fc535-c897-4d68-9620-01352342a106";
    let file = project.join(format!("{sid}.jsonl"));
    fs::write(&file, "").unwrap();
    let file = file.canonicalize().unwrap();
    let append = |n: usize| {
        let mut out = OpenOptions::new().append(true).open(&file).unwrap();
        let previous = (n > 0).then(|| format!("u{}", n - 1));
        let entry = json!({"type":"user","uuid":format!("u{n}"),"parentUuid":previous,"sessionId":sid,
            "cwd":"/synthetic/watcher","timestamp":"2026-10-07T10:00:00Z","message":{"role":"user","content":format!("marker-{n}")}});
        writeln!(out, "{entry}").unwrap();
        out.flush().unwrap();
    };
    append(0);
    let engine = Engine::open(EngineConfig {
        data_root: root.clone(),
        data_root_source: DataRootSource::Settings,
        agy_root: tmp.path().join("agy"),
        codex_root: tmp.path().join("codex"),
        pi_root: tmp.path().join("pi"),
        haa_home: tmp.path().join("haa"),
        cache_dir: tmp.path().join("cache"),
    })
    .unwrap();
    engine.scan_all(&|_| {}).unwrap();
    let req = TranscriptRequest {
        session_id: sid.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden: false,
    };
    let mut revision = engine.get_transcript(&req).unwrap().revision;
    let (tx, rx, _) = worker::channel();
    let _watcher = watcher::start(&root, tx).expect("synthetic watcher");
    std::thread::sleep(Duration::from_millis(500));
    let mut notify_ms = Vec::new();
    let mut index_ms = Vec::new();
    let mut delta_ms = Vec::new();
    let stdin = io::stdin();
    let mut commands = stdin.lock().lines();
    if stream {
        println!("ready");
    }
    for i in 1.. {
        if stream {
            let Some(command) = commands.next() else {
                break;
            };
            command.expect("read append command");
        } else if i > count {
            break;
        }
        let t = Instant::now();
        append(i);
        let paths = loop {
            match rx
                .recv_timeout(Duration::from_secs(4))
                .expect("filesystem notification")
            {
                worker::Job::Fs(paths) if paths.iter().any(|p| p == &file) => break paths,
                worker::Job::Rescan => panic!("watcher reported lost events"),
                _ => {}
            }
        };
        notify_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = Instant::now();
        assert!(
            engine
                .apply_changes(&paths)
                .unwrap()
                .changed
                .iter()
                .any(|s| s == sid)
        );
        index_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = Instant::now();
        let delta = engine
            .get_transcript_changes(&req, revision)
            .unwrap()
            .unwrap();
        assert_eq!(delta.added.last().unwrap().id, format!("u{i}"));
        let _ = std::hint::black_box(serde_json::to_vec(&delta).unwrap());
        delta_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        revision = delta.revision;
        if stream {
            println!(
                "{}",
                json!({
                    "marker":format!("marker-{i}"),
                    "notifyMs":notify_ms.pop().unwrap(),
                    "indexMs":index_ms.pop().unwrap(),
                    "deltaMs":delta_ms.pop().unwrap()
                })
            );
        }
    }
    if stream {
        return;
    }
    show("write to watcher job", notify_ms);
    show("job to index", index_ms);
    show("index to Transcript JSON", delta_ms);
}
