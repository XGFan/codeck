//! Real-data benchmark. It clones `<data root>/projects` (APFS copy-on-write) into a new
//! directory of its own and works only there, so the source is never written to:
//!
//! cargo run --release -p codeck-core --example bench_real -- ~/.claude "$(mktemp -d)/run" 10 error 测试 部署 测
//!
//! Remove the run directory afterwards. Prints timings, counts and sizes, never content. Peak RSS
//! readings are cumulative high-water marks.
use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::hint::black_box;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use codeck_core::model::{
    DataRootSource, IndexPhase, SearchRequest, SessionQuery, StatsRequest, TranscriptRequest,
    TranscriptScope,
};
use codeck_core::{Engine, EngineConfig};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{Value, json};

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn pct(v: &mut [f64], p: usize) -> f64 {
    v.sort_by(f64::total_cmp);
    v[(p * v.len()).div_ceil(100) - 1]
}

fn peak(stage: &str) {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0 {
        // macOS reports bytes.
        let mib = unsafe { usage.assume_init() }.ru_maxrss as f64 / 1048576.0;
        println!("  peak RSS after {stage}: {mib:.0} MiB");
    }
}

/// Times `f` plus encoding its result as JSON, as the IPC does.
fn samples<T: Serialize>(label: &str, count: usize, mut f: impl FnMut() -> T) {
    let mut t = Vec::new();
    let mut bytes = 0;
    for i in 0..count + 2 {
        let s = Instant::now();
        let v = serde_json::to_vec(&f()).unwrap();
        let e = ms(s);
        bytes = v.len();
        black_box(v);
        if i >= 2 {
            t.push(e);
        }
    }
    println!(
        "{label}: p50={:.3} ms p95={:.3} ms (n={count}, json={} KB)",
        pct(&mut t, 50),
        pct(&mut t, 95),
        bytes / 1024
    );
}

/// Main Transcript files (`projects/<dir>/<id>.jsonl`) inside `root`, by size.
fn main_files(root: &Path) -> Vec<(u64, PathBuf)> {
    let mut out = Vec::new();
    for d in fs::read_dir(root.join("projects")).unwrap().flatten() {
        let Ok(rd) = fs::read_dir(d.path()) else {
            continue;
        };
        for f in rd.flatten() {
            let p = f.path();
            if p.extension().is_some_and(|e| e == "jsonl")
                && let Ok(md) = fs::symlink_metadata(&p)
                && md.is_file()
                && fs::canonicalize(&p).is_ok_and(|c| c.starts_with(root))
            {
                out.push((md.len(), p));
            }
        }
    }
    out.sort();
    out
}

/// The last user or assistant entry, to chain appended turns to.
fn last_entry(path: &Path) -> Option<Value> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(8 << 20))).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    text.lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| matches!(v["type"].as_str(), Some("user" | "assistant")) && v["uuid"].is_string())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: bench_real <data root> <new run dir> <samples> [query…]");
        std::process::exit(2);
    }
    let source = fs::canonicalize(&args[0])
        .expect("data root")
        .join("projects");
    assert!(source.is_dir(), "no projects/ under {}", args[0]);
    // Everything written goes into a new directory, never inside the read-only data of this machine.
    let run = std::path::absolute(&args[1]).expect("run dir");
    let parent = run
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .expect("the run dir's parent must exist");
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let mut protected: Vec<PathBuf> = [
        ".claude",
        ".codex",
        ".pi/agent",
        ".gemini/antigravity-cli",
        ".haa",
    ]
    .iter()
    .map(|p| home.join(p))
    .collect();
    protected.extend(std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from));
    // The run dir itself is checked, and a protected path that does not exist yet counts as given.
    let target = parent.join(run.file_name().expect("run dir name"));
    for p in protected
        .iter()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
    {
        if target.starts_with(&p) {
            eprintln!("bench_real: the run dir is inside {}", p.display());
            std::process::exit(1);
        }
    }
    if let Err(e) = fs::create_dir(&run) {
        eprintln!("bench_real: {}: {e}; give a new directory", run.display());
        std::process::exit(1);
    }
    let run = fs::canonicalize(&run).unwrap();
    let root = run.join("data");
    fs::create_dir(&root).unwrap();
    let cloned = |args: &[&str]| {
        // A failed attempt may have left part of the copy: each one starts from nothing.
        let _ = fs::remove_dir_all(root.join("projects"));
        Command::new("cp")
            .args(args)
            .arg(&source)
            .arg(root.join("projects"))
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(
        cloned(&["-cR"]) || cloned(&["-R"]),
        "copying {} failed",
        source.display()
    );
    let count: usize = args[2].parse().expect("samples");
    assert!(count > 0, "samples must be at least 1");
    let queries = &args[3..];
    let empty = run.join("empty");
    fs::create_dir_all(&empty).unwrap();
    let index_dir = run.join("index");
    let cfg = EngineConfig {
        data_root: root.clone(),
        data_root_source: DataRootSource::Settings,
        agy_root: empty.join("agy"),
        codex_root: empty.join("codex"),
        pi_root: empty.join("pi"),
        haa_home: empty.join("haa"),
        cache_dir: index_dir.clone(),
    };
    let files = main_files(&root);
    assert!(
        !files.is_empty(),
        "no main Transcript files under {}",
        root.display()
    );
    let total: u64 = files.iter().map(|(s, _)| s).sum();
    println!("main files: {} ({} MB)", files.len(), total >> 20);

    // ---------------------------------------------------------------- indexing from scratch
    let engine = Engine::open(cfg.clone()).unwrap();
    let list = SessionQuery {
        descending: true,
        ..SessionQuery::default()
    };
    let t0 = Instant::now();
    // What the list holds once the first transaction is committed.
    let first_listed: std::cell::RefCell<Option<(f64, Vec<String>)>> = Default::default();
    let changed = engine
        .scan_all(&|s| {
            if s.phase == IndexPhase::Scanning
                && s.files_done > 0
                && first_listed.borrow().is_none()
            {
                let ids = engine.list_sessions(&list).unwrap();
                *first_listed.borrow_mut() = Some((
                    t0.elapsed().as_secs_f64(),
                    ids.into_iter().map(|s| s.id).collect(),
                ));
            }
        })
        .unwrap();
    let meta = t0.elapsed().as_secs_f64();
    println!(
        "metadata index: {meta:.2} s ({} sessions)",
        changed.changed.len()
    );
    peak("metadata index");
    let newest: Vec<String> = engine
        .list_sessions(&list)
        .unwrap()
        .iter()
        .take(10)
        .map(|s| s.id.to_string())
        .collect();
    if let Some((at, ids)) = first_listed.into_inner() {
        println!(
            "first metadata commit: {at:.2} s, {} sessions listed, {} of the newest {}",
            ids.len(),
            newest.iter().filter(|id| ids.contains(id)).count(),
            newest.len()
        );
    }
    let db = Connection::open_with_flags(
        codeck_core::paths::index_db_path(&index_dir),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    let indexed = |sid: &str| -> bool {
        db.query_row(
            "SELECT count(*) FROM files WHERE session_id=?1 AND source='claude' AND text_offset < parsed_offset",
            [sid],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            == 0
    };
    let t1 = Instant::now();
    let (first_commit, newest_done, top_done) = (Cell::new(None), Cell::new(None), Cell::new(None));
    let commits = Cell::new(0usize);
    engine
        .index_text_backlog(
            &|s| {
                if s.phase != IndexPhase::IndexingText || s.bytes_done == 0.0 {
                    return;
                }
                commits.set(commits.get() + 1);
                let at = (t1.elapsed().as_secs_f64(), t0.elapsed().as_secs_f64());
                if first_commit.get().is_none() {
                    first_commit.set(Some(at));
                }
                if newest_done.get().is_none() && indexed(&newest[0]) {
                    newest_done.set(Some(at));
                }
                if top_done.get().is_none() && newest.iter().all(|id| indexed(id)) {
                    top_done.set(Some(at));
                }
            },
            &AtomicBool::new(false),
        )
        .unwrap();
    let full = t1.elapsed().as_secs_f64();
    let show = |c: &Cell<Option<(f64, f64)>>| c.get().map_or("-".into(), |v| format!("{:.2}", v.0));
    let from_scan =
        |c: &Cell<Option<(f64, f64)>>| c.get().map_or("-".into(), |v| format!("{:.2}", v.1));
    println!(
        "full-text index from its start: first commit {} s | text of newest Session {} s | of newest {} {} s | all {full:.2} s ({} commits)",
        show(&first_commit),
        show(&newest_done),
        newest.len(),
        show(&top_done),
        commits.get()
    );
    println!(
        "from scan start: text of newest Session {} s | of newest {} {} s | all {:.2} s",
        from_scan(&newest_done),
        newest.len(),
        from_scan(&top_done),
        t0.elapsed().as_secs_f64()
    );
    peak("full-text index");
    drop(db);
    drop(engine);
    let bytes: u64 = fs::read_dir(&index_dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum();
    println!("index files: {} MB", bytes >> 20);

    // ---------------------------------------------------------------- queries on a reopened index
    let warm = Engine::open(cfg).unwrap();
    println!(
        "listed sessions: {}",
        warm.list_sessions(&list).unwrap().len()
    );
    samples("Session list + JSON", count, || {
        warm.list_sessions(&list).unwrap()
    });
    samples("Project list + JSON", count, || {
        warm.list_projects().unwrap()
    });
    for q in queries {
        let req = SearchRequest {
            query: q.clone(),
            project_id: None,
            max_sessions: 50,
            hits_per_session: 5,
        };
        let r = warm.search(&req).unwrap();
        samples(
            &format!(
                "search [{q}] sessions={} hits={}",
                r.total_sessions, r.total_hits
            ),
            count,
            || warm.search(&req).unwrap(),
        );
    }
    samples("stats + JSON", count, || {
        warm.stats(&StatsRequest::default()).unwrap()
    });
    samples("unchanged metadata rescan", count, || {
        assert!(warm.scan_all(&|_| {}).unwrap().changed.is_empty());
    });

    // ---------------------------------------------------------------- Transcripts by size
    let n = files.len();
    let picks = [
        ("p50", n / 2),
        ("p90", n * 90 / 100),
        ("p99", n * 99 / 100),
        ("max", n - 1),
    ];
    let mut seen = std::collections::HashSet::new();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos()
        ^ std::process::id();
    for (tier, (tag, i)) in picks.into_iter().enumerate() {
        if !seen.insert(i) {
            println!("Transcript {tag}: same file as a smaller tier, skipped");
            continue;
        }
        let (size, path) = &files[i];
        let sid = path.file_stem().unwrap().to_string_lossy().into_owned();
        let req = TranscriptRequest {
            session_id: sid.clone(),
            scope: TranscriptScope::Main,
            branch_choices: Vec::new(),
            include_hidden: false,
        };
        let label = format!("Transcript {tag} ({:.1} MB)", *size as f64 / 1048576.0);
        let t = Instant::now();
        let first = match warm.get_transcript(&req) {
            Ok(v) => v,
            Err(e) => {
                println!("{label}: skipped ({e})");
                continue;
            }
        };
        let json = serde_json::to_vec(&first).unwrap().len();
        println!(
            "{label} first read + JSON: {:.1} ms ({} nodes, json={} KB)",
            ms(t),
            first.nodes.len(),
            json / 1024
        );
        samples(&format!("{label} unchanged refresh + JSON"), count, || {
            warm.get_transcript_changes(&req, first.revision).unwrap()
        });
        let Some(last) = last_entry(path) else {
            println!("{label}: no message entry to chain an append to");
            continue;
        };
        let mut parent = last["uuid"].as_str().unwrap().to_owned();
        let cwd = last["cwd"].clone();
        let mut revision = first.revision;
        let (mut idx, mut delta, mut whole_reads) = (Vec::new(), Vec::new(), Vec::new());
        for k in 0..count + 2 {
            // Ids unique to this run, tier and sample: an id seen before is dropped as a copy.
            let u = format!("{nonce:08x}-0000-4000-8000-{tier:04}{:08}", 2 * k);
            let a = format!("{nonce:08x}-0000-4000-8000-{tier:04}{:08}", 2 * k + 1);
            let msg = format!("msg_bench_{nonce:08x}_{tier}_{k}");
            let ts = format!("2099-12-31T00:{:02}:{:02}Z", k / 60, k % 60);
            assert!(
                fs::canonicalize(path).unwrap().starts_with(&root),
                "append outside the clone"
            );
            assert_eq!(
                fs::metadata(path).unwrap().nlink(),
                1,
                "append to a hard-linked file"
            );
            let mut f = OpenOptions::new().append(true).open(path).unwrap();
            for e in [
                json!({"type":"user","uuid":u,"parentUuid":parent,"sessionId":sid,"cwd":cwd,
                    "timestamp":ts,"message":{"role":"user","content":"bench append"}}),
                json!({"type":"assistant","uuid":a,"parentUuid":u,"sessionId":sid,"cwd":cwd,
                    "timestamp":ts,"message":{"id":msg,"role":"assistant",
                    "model":"claude-sonnet-4-6","content":[{"type":"text","text":"bench reply"}],
                    "usage":{"input_tokens":10,"output_tokens":5}}}),
            ] {
                serde_json::to_writer(&mut f, &e).unwrap();
                writeln!(f).unwrap();
            }
            f.flush().unwrap();
            drop(f);
            parent = a.clone();
            let t = Instant::now();
            warm.apply_changes(std::slice::from_ref(path)).unwrap();
            let ti = ms(t);
            let t = Instant::now();
            // The appended turn has to be in what comes back, whichever way it comes.
            let has = |json: &[u8]| {
                [&msg, &u, &a]
                    .iter()
                    .any(|id| json.windows(id.len()).any(|w| w == id.as_bytes()))
            };
            let (rev, whole, json) = match warm.get_transcript_changes(&req, revision).unwrap() {
                Some(d) => (d.revision, false, serde_json::to_vec(&d).unwrap()),
                None => {
                    let full = warm.get_transcript(&req).unwrap();
                    (full.revision, true, serde_json::to_vec(&full).unwrap())
                }
            };
            // Timed up to here; the check below is not part of it.
            let took = ms(t);
            assert!(has(&json), "the appended turn is not in what came back");
            revision = rev;
            if k >= 2 {
                idx.push(ti);
                if whole {
                    whole_reads.push(took);
                } else {
                    delta.push(took);
                }
            }
        }
        let q = |v: &mut Vec<f64>| {
            if v.is_empty() {
                "-".to_string()
            } else {
                format!(
                    "p50={:.3} p95={:.3} (n={})",
                    pct(v, 50),
                    pct(v, 95),
                    v.len()
                )
            }
        };
        println!(
            "{label} append a turn: index batch {} ms | Transcript changes + JSON {} ms | read whole instead {} ms",
            q(&mut idx),
            q(&mut delta),
            q(&mut whole_reads)
        );
    }
    peak("queries");
}
