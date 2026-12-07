//! Synthetic large-file benchmark, using a temporary index and no GUI or agent process.
//! `python3 scripts/perf/make-search-fixture.py "$(mktemp -d /tmp/codeck-perf.XXXXXX)/data" 2290`
//! `cargo run --release -p codeck-core --example bench_search_scale -- <generated-root>`
//! Copy this same runner to a separate baseline worktree; use independent Cargo build/target dirs.
//! First-recent-result times start after metadata indexing; RSS readings are cumulative high-water marks.
use std::cell::{Cell, RefCell};
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use codeck_core::model::{DataRootSource, IndexPhase, SearchRequest};
use codeck_core::{Engine, EngineConfig};

fn request(term: &str) -> SearchRequest {
    SearchRequest {
        query: term.into(),
        project_id: None,
        max_sessions: 50,
        hits_per_session: 5,
    }
}

#[cfg(target_os = "macos")]
fn report_peak(stage: &str) {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0 {
        let mib = unsafe { usage.assume_init() }.ru_maxrss as f64 / 1048576.0;
        println!("{stage} cumulative peak RSS: {mib:.1} MiB");
    }
}

#[cfg(not(target_os = "macos"))]
fn report_peak(_: &str) {}

fn main() {
    let root = PathBuf::from(std::env::args_os().nth(1).expect("synthetic data root"));
    let n = std::fs::read_to_string(root.join("BENCH_SYNTHETIC_V1"))
        .expect("generate the synthetic fixture first")
        .trim()
        .parse::<usize>()
        .unwrap();
    let newest = format!("10000000-ef01-4f01-81aa-{:012x}", n - 1);
    let cache = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig {
        data_root: root,
        data_root_source: DataRootSource::Settings,
        cache_dir: cache.path().join("cache"),
        agy_root: cache.path().join("agy"),
        codex_root: cache.path().join("codex"),
        pi_root: cache.path().join("pi"),
        haa_home: cache.path().join("haa"),
    })
    .unwrap();
    report_peak("before scan");
    let start = Instant::now();
    let changed = engine.scan_all(&|_| {}).unwrap();
    assert_eq!(changed.changed.len(), n);
    println!("metadata_ms {:.3}", start.elapsed().as_secs_f64() * 1000.0);
    report_peak("metadata");
    let start = Instant::now();
    let first = Cell::new(true);
    let searching = Cell::new(true);
    let transactions = RefCell::new(Vec::new());
    engine
        .index_text_backlog(
            &|status| {
                if status.phase != IndexPhase::IndexingText || status.bytes_done == 0.0 {
                    return;
                }
                let at = start.elapsed().as_secs_f64() * 1000.0;
                transactions.borrow_mut().push(at);
                if first.replace(false) {
                    println!("first_commit_ms {at:.3} files {}", status.files_done);
                }
                if searching.get() {
                    let r = engine.search(&request("firstindexfixture")).unwrap();
                    if r.groups.iter().any(|g| g.session.id == newest) {
                        searching.set(false);
                        println!(
                            "recent_searchable_ms {:.3} files {} partial {}",
                            start.elapsed().as_secs_f64() * 1000.0,
                            status.files_done,
                            !r.index_complete
                        );
                    }
                }
            },
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(!searching.get() && engine.index_status().text_ready);
    assert_eq!(
        engine
            .search(&request("firstindexfixture"))
            .unwrap()
            .total_hits,
        2
    );
    println!(
        "text_done_ms {:.3} transactions {}",
        start.elapsed().as_secs_f64() * 1000.0,
        transactions.borrow().len()
    );
    report_peak("text");
    let bytes: u64 = std::fs::read_dir(cache.path().join("cache"))
        .unwrap()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum();
    println!("cache_bytes {bytes}");
    for term in ["测试", "部署", "𠀀𠀁", "测试 -部署", "error", "flamegraph"] {
        let mut timings = Vec::new();
        let mut totals = (0, 0);
        for i in 0..28 {
            let start = Instant::now();
            let result = engine.search(&request(term)).unwrap();
            totals = (result.total_sessions, result.total_hits);
            black_box(serde_json::to_vec(&result).unwrap());
            if i >= 3 {
                timings.push(start.elapsed().as_secs_f64() * 1000.0);
            }
        }
        timings.sort_unstable_by(f64::total_cmp);
        println!(
            "{term:?}: P50 {:.3} P95 {:.3} n={} sessions={} hits={}",
            timings[12],
            timings[23],
            timings.len(),
            totals.0,
            totals.1
        );
    }
    report_peak("queries");
}
