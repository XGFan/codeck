//! Background worker: consumes jobs (full scan, FS batches, text backlog, rebuild, root swap,
//! usage ledger replay) over a channel and emits events.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use codeck_core::model::{AppInfo, IndexPhase, IndexStatus, LiveChanged, SessionsChanged};
use codeck_core::{ChangeSet, CoreError, CoreResult, Engine, paths};
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use parking_lot::Mutex;

use crate::awake::Awake;
use crate::events::{EventSink, HostEvent};
use crate::prices;
use crate::settings;
use crate::state::{AppState, open_engine};
use crate::watcher::{self, Watcher};

const LIVE_POLL: Duration = Duration::from_secs(3);
/// The last resort for changes no filesystem batch reported (10 minutes).
const RESCAN_EVERY_POLLS: u32 = 200;
const STATUS_INTERVAL: Duration = Duration::from_millis(200); // <= 5 events/s
/// Why App Nap is off while the worker scans or indexes text (`awake`).
const INDEXING: &str = "Indexing Sessions";
/// A text backlog smaller than this is a live append's: its progress is not sent.
const SMALL_BACKLOG_BYTES: f64 = (1 << 20) as f64;

#[derive(Debug)]
pub enum Job {
    /// Stat walk + metadata parse; followed by `TextBacklog`.
    FullScan,
    /// Debounced filesystem batch (paths under `<root>/projects` or `<root>/sessions`). Queued
    /// batches merge into the first one.
    Fs(Vec<PathBuf>),
    /// Requests the full-text backlog. Requests coalesce; the backlog runs whenever no other job
    /// is queued and yields to any other job between transactions.
    TextBacklog,
    Rebuild,
    /// Restart the watcher and rescan (at startup).
    SetRoot,
    /// Saves the data root override (`None` = default), opens an Engine on it and swaps it in,
    /// then restarts the watcher and rescans. Done here, between jobs, so the old Engine is not
    /// writing to the index the new one opens (both use the same file).
    SwapRoot {
        data_root: Option<String>,
        reply: Sender<CoreResult<AppInfo>>,
    },
    /// Periodic stat rescan; also refreshes the watcher (new symlinked projects).
    Rescan,
    /// Fetches the price list in the background when the cached one is a day old.
    RefreshPrices,
    /// A fetched price list (LiteLLM JSON) to adopt.
    ApplyPrices(String),
    /// Adds the usage ledger's new lines to the index (`otel`). At most one is queued.
    IngestUsage,
}

/// Queues jobs; any job except `TextBacklog` also asks a running backlog to yield (after its
/// current transaction commits).
#[derive(Clone)]
pub struct JobSender {
    tx: Sender<Job>,
    backlog_cancel: Arc<AtomicBool>,
    /// An `IngestUsage` is queued: it reads whatever a second one would.
    usage_queued: Arc<AtomicBool>,
}

impl JobSender {
    /// Returns false once the worker is gone.
    pub fn send(&self, job: Job) -> bool {
        if matches!(job, Job::IngestUsage) && self.usage_queued.swap(true, Ordering::SeqCst) {
            return true;
        }
        if !matches!(job, Job::TextBacklog) {
            self.backlog_cancel.store(true, Ordering::Relaxed);
        }
        self.tx.send(job).is_ok()
    }
}

pub fn channel() -> (JobSender, Receiver<Job>, Arc<AtomicBool>) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let cancel = Arc::new(AtomicBool::new(false));
    (
        JobSender {
            tx,
            backlog_cancel: cancel.clone(),
            usage_queued: Arc::default(),
        },
        rx,
        cancel,
    )
}

/// Paths carried by the worker so `SwapRoot` opens the replacement Engine with the same
/// agy/haa/cache/probe directories as startup.
pub struct WorkerPaths {
    pub agy_root: PathBuf,
    pub haa_home: PathBuf,
    pub codex_root: PathBuf,
    pub pi_root: PathBuf,
    pub cache_dir: PathBuf,
    pub ignore_live_cwd: Option<PathBuf>,
    /// Shared with the Host's probes: a swapped-in Engine excludes them too.
    pub probe_pids: codeck_core::ProbePids,
    /// The ledger of claude's API requests (`otel`), replayed into the index.
    pub usage_ledger: PathBuf,
}

/// Spawns the worker and the timer: it polls Live Sessions itself (process files only, no index:
/// it neither waits behind indexing nor interrupts it) and queues periodic rescans.
pub fn spawn(
    state: Arc<AppState>,
    sink: EventSink,
    paths: WorkerPaths,
    rx: Receiver<Job>,
    backlog_cancel: Arc<AtomicBool>,
) -> watcher::WorkerFilesHandle {
    let jobs = state.jobs.clone();
    // The Worker conversations' directories never change, and each FSEvents watch takes a second or more:
    // followed once, off the worker thread (which restarts its own watcher on every rescan), for good.
    let roots = watcher::WorkerRoots {
        agy: paths.agy_root.clone(),
        codex: paths.codex_root.clone(),
        pi: paths.pi_root.clone(),
    };
    let worker_files_sink = sink.clone();
    let worker_files_control = Arc::new(watcher::WorkerFilesControl::new());
    let follow_control = worker_files_control.clone();
    let worker_files_join = std::thread::Builder::new()
        .name("cv-worker-files".into())
        .spawn(move || watcher::follow_workers(&roots, worker_files_sink, follow_control))
        .expect("spawn Worker file watcher thread");
    let worker_files = watcher::WorkerFilesHandle::new(worker_files_control, worker_files_join);
    let (timer_state, timer_sink, timer_jobs) = (state.clone(), sink.clone(), jobs.clone());
    std::thread::Builder::new()
        .name("cv-timer".into())
        .spawn(move || {
            let mut polls = 0u32;
            loop {
                std::thread::sleep(LIVE_POLL);
                polls += 1;
                if polls.is_multiple_of(RESCAN_EVERY_POLLS) {
                    if !timer_jobs.send(Job::Rescan) || !timer_jobs.send(Job::RefreshPrices) {
                        break;
                    }
                } else {
                    let engine = timer_state.engine();
                    poll_live(&timer_sink, &engine);
                }
            }
        })
        .expect("spawn timer thread");
    std::thread::Builder::new()
        .name("cv-worker".into())
        .spawn(move || {
            Worker {
                state,
                sink,
                paths,
                queue: Queue::new(rx, backlog_cancel.clone()),
                jobs,
                backlog_cancel,
                watcher: None,
                last_status: Arc::new(Mutex::new(None)),
                sent_status: Arc::new(Mutex::new(None)),
                fetching_prices: Arc::new(AtomicBool::new(false)),
            }
            .run()
        })
        .expect("spawn worker thread");
    worker_files
}

/// What the worker does next.
#[derive(Debug)]
enum Step {
    Job(Job),
    Backlog,
}

/// The job queue plus the coalesced text-backlog request. Queued jobs always go first, in order,
/// except that filesystem batches merge into the first one queued; the backlog runs only when the
/// queue is empty and stays requested until it completes.
struct Queue {
    rx: Receiver<Job>,
    backlog_cancel: Arc<AtomicBool>,
    backlog: bool,
    /// Received but not run yet.
    pending: VecDeque<Job>,
}

impl Queue {
    fn new(rx: Receiver<Job>, backlog_cancel: Arc<AtomicBool>) -> Self {
        Queue {
            rx,
            backlog_cancel,
            backlog: false,
            pending: VecDeque::new(),
        }
    }

    /// Blocks for the next step; `None` once every sender is gone and nothing is left.
    fn next(&mut self) -> Option<Step> {
        loop {
            if self.backlog {
                // Cleared before looking at the queue: any job sent from here on raises it again,
                // so a running backlog yields to it.
                self.backlog_cancel.store(false, Ordering::Relaxed);
            }
            let mut gone = false;
            loop {
                match self.rx.try_recv() {
                    Ok(job) => self.push(job),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        gone = true;
                        break;
                    }
                }
            }
            if let Some(job) = self.take() {
                return Some(Step::Job(job));
            }
            if gone {
                return None;
            }
            if self.backlog {
                return Some(Step::Backlog);
            }
            match self.rx.recv() {
                Ok(job) => self.push(job),
                Err(_) => return None,
            }
        }
    }

    fn push(&mut self, job: Job) {
        match job {
            Job::TextBacklog => self.backlog = true,
            job => self.pending.push_back(job),
        }
    }

    /// The next job; a filesystem batch takes in every other queued batch (each one re-runs the
    /// same stat walk).
    fn take(&mut self) -> Option<Job> {
        match self.pending.pop_front()? {
            Job::Fs(mut paths) => {
                self.pending.retain(|j| match j {
                    Job::Fs(more) => {
                        paths.extend(more.iter().cloned());
                        false
                    }
                    _ => true,
                });
                paths.sort();
                paths.dedup();
                Some(Job::Fs(paths))
            }
            job => Some(job),
        }
    }
}

struct Worker {
    state: Arc<AppState>,
    sink: EventSink,
    paths: WorkerPaths,
    queue: Queue,
    jobs: JobSender,
    backlog_cancel: Arc<AtomicBool>,
    watcher: Option<Watcher>,
    /// Time of the last emitted progress status (throttle).
    last_status: Arc<Mutex<Option<Instant>>>,
    /// The last status sent: the same one again is not sent (each append used to repeat it).
    sent_status: Arc<Mutex<Option<IndexStatus>>>,
    /// A price fetch is in flight.
    fetching_prices: Arc<AtomicBool>,
}

/// Sends `status` unless it is the one sent last; tells whether it was sent.
fn send_status(sink: &EventSink, sent: &Mutex<Option<IndexStatus>>, status: &IndexStatus) -> bool {
    let mut sent = sent.lock();
    if sent.as_ref() == Some(status) {
        return false;
    }
    *sent = Some(status.clone());
    sink(HostEvent::IndexStatus(status.clone()));
    true
}

/// While a full scan or a rebuild commits its transactions, the newest Sessions first (`sync::plan::batches`), clients
/// read the whole list again at most once a second (`projects_changed`): a rebuild or a first run lists the newest in
/// about a second, not when all of them are read (7–8 s at a few thousand Sessions).
#[derive(Default)]
struct ScanListing {
    last: Option<Instant>,
}

impl ScanListing {
    const INTERVAL: Duration = Duration::from_secs(1);

    /// After a commit that more will follow (the last one is the scan's own `sessions-changed`).
    fn due(&mut self, status: &IndexStatus, now: Instant) -> bool {
        let committed = status.phase == IndexPhase::Scanning
            && status.files_done > 0
            && status.bytes_done < status.bytes_total;
        if !committed
            || self
                .last
                .is_some_and(|t| now.duration_since(t) < Self::INTERVAL)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

fn log_err(op: &str, e: &CoreError) {
    match e {
        CoreError::Cancelled => tracing::debug!("{op}: {e}"),
        _ => tracing::warn!("{op} failed: {e}"),
    }
}

impl Worker {
    fn run(mut self) {
        while let Some(step) = self.queue.next() {
            let engine = self.state.engine();
            let job = match step {
                Step::Backlog => {
                    let _awake = Awake::new(INDEXING);
                    self.queue.backlog = self.text_backlog(&engine);
                    continue;
                }
                Step::Job(job) => job,
            };
            let _awake = matches!(
                job,
                Job::SetRoot | Job::Rescan | Job::SwapRoot { .. } | Job::FullScan | Job::Rebuild
            )
            .then(|| Awake::new(INDEXING));
            match job {
                Job::SetRoot | Job::Rescan => {
                    self.restart_watcher(&engine);
                    self.full_scan(&engine);
                }
                Job::SwapRoot { data_root, reply } => self.swap_root(engine, data_root, &reply),
                Job::FullScan => self.full_scan(&engine),
                Job::Fs(paths) => self.fs_batch(&engine, &paths),
                // `Queue::next` absorbs backlog requests; kept for exhaustiveness.
                Job::TextBacklog => self.queue.backlog = true,
                Job::Rebuild => {
                    let result = engine.rebuild(&self.scan_progress());
                    self.scan_done(&engine, "rebuild", result);
                }
                Job::RefreshPrices => self.refresh_prices(&engine),
                Job::ApplyPrices(json) => match engine.update_prices(&json) {
                    Ok(true) => (self.sink)(HostEvent::PricesChanged),
                    Ok(false) => {}
                    Err(e) => log_err("update prices", &e),
                },
                Job::IngestUsage => {
                    // Cleared first: what the receiver writes from now on queues another.
                    self.jobs.usage_queued.store(false, Ordering::SeqCst);
                    self.ingest_usage(&engine);
                }
            }
        }
    }

    /// Fetches off the worker thread (a slow network must not hold up indexing) and hands the
    /// result back as `ApplyPrices`. Failures keep the current table (cache or embedded snapshot).
    fn refresh_prices(&self, engine: &Engine) {
        if prices::is_fresh(engine.prices_fetched_at())
            || self.fetching_prices.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let jobs = self.jobs.clone();
        let fetching = self.fetching_prices.clone();
        let spawned = std::thread::Builder::new()
            .name("cv-prices".into())
            .spawn(move || {
                match prices::fetch() {
                    Ok(json) => {
                        jobs.send(Job::ApplyPrices(json));
                    }
                    Err(e) => tracing::warn!("fetch prices: {e}"),
                }
                fetching.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.fetching_prices.store(false, Ordering::SeqCst);
        }
    }

    fn swap_root(
        &mut self,
        old: Arc<Engine>,
        data_root: Option<String>,
        reply: &Sender<CoreResult<AppInfo>>,
    ) {
        // Release this thread's handle first: if it was the last one, the old index connections
        // close before the new Engine may replace the index file.
        drop(old);
        // Saved only once the new root opens: a failure keeps the settings on the running root.
        let mut wanted = settings::load();
        wanted.data_root = data_root.clone();
        let opened = open_engine(
            wanted.data_root.as_deref().map(std::path::Path::new),
            self.paths.agy_root.clone(),
            self.paths.haa_home.clone(),
            [self.paths.codex_root.clone(), self.paths.pi_root.clone()],
            self.paths.cache_dir.clone(),
            self.paths.ignore_live_cwd.clone(),
            self.paths.probe_pids.clone(),
        )
        .and_then(|engine| {
            settings::update(|s| s.data_root = data_root).map_err(CoreError::from)?;
            Ok(engine)
        });
        match opened {
            Ok(engine) => {
                let engine = Arc::new(engine);
                *self.state.engine.write() = engine.clone();
                let _ = reply.send(Ok(engine.app_info()));
                self.restart_watcher(&engine);
                // A new Engine reports Live Sessions only once there are some: replace the
                // previous root's list now, even with an empty one.
                let live = match engine.poll_live() {
                    Ok(Some(live)) => live,
                    Ok(None) => LiveChanged { live: Vec::new() },
                    Err(e) => {
                        log_err("poll_live", &e);
                        LiveChanged { live: Vec::new() }
                    }
                };
                (self.sink)(HostEvent::LiveChanged(live));
                self.full_scan(&engine);
            }
            Err(e) => {
                let _ = reply.send(Err(e));
            }
        }
    }

    fn restart_watcher(&mut self, engine: &Engine) {
        self.watcher = None;
        let info = engine.app_info();
        let root = PathBuf::from(info.data_root);
        self.watcher = watcher::start(&root, self.jobs.clone());
        if let Some(w) = &self.watcher {
            tracing::info!("watching {} dirs under {}", w.watched, root.display());
        }
    }

    fn emit_status(&self, status: IndexStatus) {
        send_status(&self.sink, &self.sent_status, &status);
    }

    fn emit_error(&self, engine: &Engine, e: &CoreError) {
        let mut status = engine.index_status();
        status.error = Some(e.to_string());
        self.emit_status(status);
    }

    fn emit_changes(&self, cs: ChangeSet) {
        if cs.changed.is_empty() && cs.removed.is_empty() && !cs.projects_changed {
            return;
        }
        (self.sink)(HostEvent::SessionsChanged(SessionsChanged {
            changed: cs.changed,
            removed: cs.removed,
            projects_changed: cs.projects_changed,
        }));
    }

    /// Throttled progress callback for the engine.
    fn progress(&self) -> impl Fn(&IndexStatus) + 'static {
        let sink = self.sink.clone();
        let last = self.last_status.clone();
        let sent = self.sent_status.clone();
        move |status: &IndexStatus| {
            let mut last = last.lock();
            let now = Instant::now();
            if last.is_some_and(|t| now.duration_since(t) < STATUS_INTERVAL) {
                return;
            }
            if send_status(&sink, &sent, status) {
                *last = Some(now);
            }
        }
    }

    /// [`Self::progress`] for a full scan or a rebuild, which also tells clients to read the list again as its
    /// transactions are committed ([`ScanListing`]).
    fn scan_progress(&self) -> impl Fn(&IndexStatus) + 'static {
        let publish = self.progress();
        let sink = self.sink.clone();
        let sent = self.sent_status.clone();
        let listing = Mutex::new(ScanListing::default());
        move |status: &IndexStatus| {
            if listing.lock().due(status, Instant::now()) {
                // Scanning reaches clients first, whatever the throttle dropped: they wait for its end (「添加 Project」).
                send_status(&sink, &sent, status);
                sink(HostEvent::SessionsChanged(SessionsChanged {
                    changed: Vec::new(),
                    removed: Vec::new(),
                    projects_changed: true,
                }));
            }
            publish(status);
        }
    }

    fn full_scan(&self, engine: &Engine) {
        let result = engine.scan_all(&self.scan_progress());
        self.scan_done(engine, "scan_all", result);
    }

    /// Emits a full scan's (or rebuild's) changes, replays the usage ledger (a new or rebuilt index reads it from the
    /// start) and queues the text backlog.
    fn scan_done(&self, engine: &Engine, op: &str, result: Result<ChangeSet, CoreError>) {
        match result {
            Ok(cs) => {
                self.emit_changes(cs);
                self.emit_status(engine.index_status());
                self.jobs.send(Job::TextBacklog);
            }
            Err(e) => {
                log_err(op, &e);
                self.emit_error(engine, &e);
            }
        }
        self.ingest_usage(engine);
    }

    /// Adds the ledger's new API requests to the index; their Sessions' stats changed.
    fn ingest_usage(&self, engine: &Engine) {
        match engine.ingest_usage(&self.paths.usage_ledger) {
            Ok(changed) => self.emit_changes(ChangeSet {
                changed,
                removed: Vec::new(),
                projects_changed: false,
            }),
            Err(e) => log_err("ingest_usage", &e),
        }
    }

    fn fs_batch(&self, engine: &Engine, paths: &[PathBuf]) {
        let sessions_dir = paths::sessions_dir(&PathBuf::from(engine.app_info().data_root));
        let (live, project): (Vec<&PathBuf>, Vec<&PathBuf>) =
            paths.iter().partition(|p| p.starts_with(&sessions_dir));
        if !project.is_empty() {
            let project: Vec<PathBuf> = project.into_iter().cloned().collect();
            match engine.apply_changes(&project) {
                Ok(cs) => {
                    let any = !cs.changed.is_empty() || !cs.removed.is_empty();
                    self.emit_changes(cs);
                    if any {
                        self.emit_status(engine.index_status());
                        self.jobs.send(Job::TextBacklog);
                    }
                }
                Err(e) => log_err("apply_changes", &e),
            }
        }
        if !live.is_empty() {
            poll_live(&self.sink, engine);
        }
    }

    /// Runs the backlog until done or until another job is queued (it yields after the current
    /// transaction). Returns whether the backlog is still wanted.
    fn text_backlog(&self, engine: &Engine) -> bool {
        let publish = self.progress();
        let first = std::cell::Cell::new(None);
        // A live append's backlog is one small transaction: its progress tells nothing the final status
        // doesn't (its text_ready flip is what refreshes an open search), so none of it is sent.
        let small = std::cell::Cell::new(None);
        let progress = |status: &IndexStatus| {
            if status.phase == IndexPhase::IndexingText {
                let is_small = small.get().unwrap_or_else(|| {
                    let s = status.bytes_total - status.bytes_done < SMALL_BACKLOG_BYTES;
                    small.set(Some(s));
                    s
                });
                if is_small {
                    return;
                }
            }
            // Expose the first searchable commit immediately. It can land inside the normal
            // progress throttle; waiting for the next large transaction masks the fast start.
            match first.get() {
                None if status.phase == IndexPhase::IndexingText => {
                    let fresh = status.bytes_done == 0.0 && status.bytes_total > 0.0;
                    first.set(Some(fresh));
                    if fresh {
                        self.emit_status(status.clone());
                    } else {
                        publish(status);
                    }
                }
                Some(true)
                    if status.phase == IndexPhase::IndexingText && status.bytes_done > 0.0 =>
                {
                    first.set(Some(false));
                    self.emit_status(status.clone());
                }
                _ => publish(status),
            }
        };
        let result = engine.index_text_backlog(&progress, &self.backlog_cancel);
        self.emit_status(engine.index_status());
        match result {
            Ok(()) => false,
            Err(CoreError::Cancelled) => true,
            Err(e) => {
                log_err("index_text_backlog", &e);
                self.emit_error(engine, &e);
                false
            }
        }
    }
}

/// Emits the Live Sessions when they changed since the last poll.
fn poll_live(sink: &EventSink, engine: &Engine) {
    match engine.poll_live() {
        Ok(Some(live)) => sink(HostEvent::LiveChanged(live)),
        Ok(None) => {}
        Err(e) => log_err("poll_live", &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue() -> (JobSender, Queue) {
        let (jobs, rx, cancel) = channel();
        (jobs, Queue::new(rx, cancel))
    }

    #[test]
    fn backlog_requests_coalesce_and_run_after_queued_jobs() {
        let (jobs, mut q) = queue();
        // Two backlog requests used to requeue each other forever (worker livelock).
        jobs.send(Job::TextBacklog);
        jobs.send(Job::TextBacklog);
        jobs.send(Job::Rescan);
        jobs.send(Job::TextBacklog);
        assert!(matches!(q.next(), Some(Step::Job(Job::Rescan))));
        assert!(matches!(q.next(), Some(Step::Backlog)));
        assert!(q.rx.is_empty());
    }

    #[test]
    fn backlog_yields_to_new_jobs_and_resumes() {
        let (jobs, mut q) = queue();
        jobs.send(Job::TextBacklog);
        assert!(matches!(q.next(), Some(Step::Backlog)));
        assert!(!q.backlog_cancel.load(Ordering::Relaxed));
        // A job arriving while the backlog runs asks it to yield.
        jobs.send(Job::FullScan);
        assert!(q.backlog_cancel.load(Ordering::Relaxed));
        // The backlog yielded (still wanted): the job runs first, then the backlog resumes.
        assert!(matches!(q.next(), Some(Step::Job(Job::FullScan))));
        assert!(matches!(q.next(), Some(Step::Backlog)));
        assert!(!q.backlog_cancel.load(Ordering::Relaxed));
        // Completed: the queue blocks again until the next job.
        q.backlog = false;
        jobs.send(Job::Rescan);
        assert!(matches!(q.next(), Some(Step::Job(Job::Rescan))));
        drop(jobs);
        assert!(q.next().is_none());
    }

    #[test]
    fn usage_ingests_queue_one_at_a_time() {
        let (jobs, mut q) = queue();
        jobs.send(Job::IngestUsage);
        jobs.send(Job::IngestUsage);
        jobs.send(Job::Rescan);
        jobs.send(Job::IngestUsage);
        assert!(matches!(q.next(), Some(Step::Job(Job::IngestUsage))));
        assert!(matches!(q.next(), Some(Step::Job(Job::Rescan))));
        assert!(q.rx.is_empty());
    }

    #[test]
    fn queued_fs_batches_merge_into_the_first_one() {
        let (jobs, mut q) = queue();
        let p = |s: &str| PathBuf::from(s);
        jobs.send(Job::Fs(vec![p("/r/a"), p("/r/b")]));
        jobs.send(Job::Rebuild);
        jobs.send(Job::Fs(vec![p("/r/b"), p("/r/c")]));
        jobs.send(Job::Fs(vec![p("/r/d")]));
        match q.next() {
            Some(Step::Job(Job::Fs(paths))) => {
                assert_eq!(paths, [p("/r/a"), p("/r/b"), p("/r/c"), p("/r/d")]);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(q.next(), Some(Step::Job(Job::Rebuild))));
        drop(jobs);
        assert!(q.next().is_none());
    }

    #[test]
    fn a_scan_lists_its_commits_at_most_once_a_second_until_the_last() {
        let status = |files_done: u32, bytes_done: f64| IndexStatus {
            phase: IndexPhase::Scanning,
            files_done,
            bytes_done,
            bytes_total: 100.0,
            ..IndexStatus::default()
        };
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut l = ScanListing::default();
        assert!(!l.due(&status(0, 0.0), at(0)), "nothing committed yet");
        assert!(l.due(&status(5, 10.0), at(200)));
        assert!(!l.due(&status(9, 30.0), at(700)));
        assert!(l.due(&status(14, 50.0), at(1300)));
        assert!(
            !l.due(&status(20, 100.0), at(2500)),
            "the scan's own event follows the last"
        );
        let idle = IndexStatus {
            phase: IndexPhase::Idle,
            ..status(20, 50.0)
        };
        assert!(!l.due(&idle, at(4000)));
    }
}
