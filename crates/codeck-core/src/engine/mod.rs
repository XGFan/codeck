//! Engine facade: the only API desktop calls. Blocking; callers run it off the main thread.
//!
//! Index sync ([`sync`]; phase 1: metadata, phase 2 is the full-text backlog): stat-walk the data
//! root, diff against `files`, light-parse changed files in parallel (rayon), write rows in one
//! transaction per batch, then recompute every dirty session from its skeleton. Appends read only
//! `[parsed_offset, EOF)`; a shrunk, replaced or rewritten file, or a removed file whose session
//! still has other files, triggers a session-level reparse.
//!
//! Display ([`session_cache`]): an LRU of assembled Sessions keyed by session id and validated by
//! a revision hash over (path, size, mtime) of every source and sidecar file. Main files are kept
//! parsed per (dev, ino) with their consumed offset, so a live append parses only the new bytes.
//!
//! Source files are only ever opened with `File::open` (read-only, ADR-0002).

mod changes;
mod session_cache;
mod sync;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use parking_lot::{Mutex, RwLock};
use transcript::assemble::{self, LoadedFile};
use transcript::live;
use transcript::pricing::PriceTable;

use crate::error::{CoreError, CoreResult};
use crate::index::reader;
use crate::index::schema::SCHEMA_VERSION;
use crate::index::writer;
use crate::index::{Index, text};
use crate::model::{
    AppInfo, DataRootSource, Diagnostics, FileRole, FindRequest, FindResult, ImageData,
    ImageRequest, IndexPhase, IndexStatus, JumpRequest, JumpTarget, LiveChanged, LiveEntry,
    LiveState, ProjectSummary, SearchRequest, SearchResponse, SessionDetail, SessionId,
    SessionQuery, SessionSummary, SourceFile, Stats, StatsRequest, TokenTotals, ToolDetail,
    ToolDetailRequest, Transcript, TranscriptChanges, TranscriptRequest, TranscriptScope,
};
use crate::paths::{index_db_path, prices_cache_path, projects_dir, sessions_dir};
use crate::{diag, haa, search, stats, usage};
use changes::Fingerprint;
use session_cache::{CachedSession, FileState, Lru};
use sync::SyncScope;

/// Assembled Sessions kept for display.
const SESSION_CACHE_CAP: usize = 4;
/// Parsed Subagent Run files kept for the Subagent scope.
const AGENT_CACHE_CAP: usize = 4;
/// Transcripts clients may still have, as fingerprints (tens of KB for a long one). A working Session makes about
/// one a second.
const SEEN_CAP: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineConfig {
    /// Read-only Claude Code data root (ADR-0002).
    pub data_root: PathBuf,
    pub data_root_source: DataRootSource,
    /// Read-only agy Worker conversation root.
    pub agy_root: PathBuf,
    /// Read-only haa home directory (`~/.haa`), for haa Worker detection and ownership.
    pub haa_home: PathBuf,
    /// Read-only codex data root (`~/.codex`): a haa Worker's Session that ran on codex is read by its
    /// id when shown (`transcript::codex`), not indexed.
    pub codex_root: PathBuf,
    /// Read-only pi agent directory (`~/.pi/agent`), likewise for a Worker that ran on pi.
    pub pi_root: PathBuf,
    /// App-owned cache dir holding `index.sqlite` (ADR-0003).
    pub cache_dir: PathBuf,
}

/// Session ids affected by a scan or a filesystem batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    pub changed: Vec<String>,
    pub removed: Vec<String>,
    /// A session appeared, disappeared or became (non-)empty, or a project row was added/removed.
    pub projects_changed: bool,
}

pub struct Engine {
    cfg: EngineConfig,
    index: Index,
    /// Also read by the index's `cv_cost` SQL function.
    prices: Arc<RwLock<PriceTable>>,
    status: Mutex<IndexStatus>,
    /// Serializes syncs and rebuilds (the single writer).
    sync_lock: Mutex<()>,
    /// Last snapshot returned by `poll_live`.
    live: Mutex<Option<Vec<LiveEntry>>>,
    /// Cached haa ownership metadata (`usage.jsonl` + `workers.json`).
    haa: Mutex<haa::HaaCache>,
    sessions: Mutex<Lru<String, CachedSession>>,
    agents: Mutex<Lru<(String, String), (FileState, LoadedFile)>>,
    /// By request and revision.
    seen: Mutex<Lru<(TranscriptRequest, f64), Arc<Fingerprint>>>,
    /// Sidecar (size, mtime, session) seen by the last sync; `None` before the first one.
    sidecar_state: Mutex<Option<SidecarState>>,
    /// A sync failed: the next one scans the whole root, whatever its batch names (the sessions
    /// of a failed per-session sync would otherwise wait until they change again).
    full_scan_next: AtomicBool,
    /// Canonical working directory whose process files are excluded from Live Session detection
    /// (the Host's private `plan-usage` probe directory).
    ignore_live_cwd: Option<PathBuf>,
    /// Pids of the Host's headless claude probes, which may run in a user's Project directory.
    ignore_live_pids: Option<ProbePids>,
}

/// The pids of the Host's running headless claude probes: their process files are no Live Sessions.
pub type ProbePids = Arc<Mutex<std::collections::HashSet<u32>>>;

enum TranscriptRefresh {
    Unchanged(TranscriptChanges),
    Rendered(Transcript, Arc<()>),
}

/// Sidecar path → (size, mtime, session id).
type SidecarState = HashMap<PathBuf, (u64, i64, String)>;

/// Derives the [`SyncScope`] of a filesystem batch:
/// - Claude Code `projects/<dir>/<sid>.jsonl` or `projects/<dir>/<sid>/…` (ignoring `<root>/sessions`)
///   names `<sid>`.
/// - Any other path (or no recognized paths) falls back to [`SyncScope::Full`].
///
/// Changes no batch reports are caught by the next full scan: after a failed sync, after a
/// watcher error (the worker queues a Rescan), and at the latest by the periodic Rescan, the
/// last resort.
fn changed_sessions(root: &Path, paths: &[PathBuf]) -> SyncScope {
    let projects = projects_dir(root);
    let real_projects = projects.canonicalize().ok();
    let sessions = sessions_dir(root);
    let mut out = BTreeSet::new();
    for p in paths.iter().filter(|p| !p.starts_with(&sessions)) {
        let Some(rel) = p
            .strip_prefix(&projects)
            .ok()
            .or_else(|| p.strip_prefix(real_projects.as_ref()?).ok())
        else {
            return SyncScope::Full;
        };
        let Some(comps) = rel
            .components()
            .map(|c| match c {
                Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect::<Option<Vec<&str>>>()
        else {
            return SyncScope::Full;
        };
        let sid = match comps.as_slice() {
            [_, name] => match name.strip_suffix(".jsonl") {
                Some(s) => s,
                None => return SyncScope::Full,
            },
            [_, sid, _, ..] => sid,
            _ => return SyncScope::Full,
        };
        out.insert(sid.to_owned());
    }
    if out.is_empty() {
        SyncScope::Full
    } else {
        SyncScope::Scoped(out)
    }
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine").field("cfg", &self.cfg).finish()
    }
}

impl Engine {
    /// Creates the cache dir and opens (or recreates) the index. Never writes under the data root.
    #[allow(clippy::disallowed_methods, reason = "the app's own cache")]
    pub fn open(cfg: EngineConfig) -> CoreResult<Self> {
        std::fs::create_dir_all(&cfg.cache_dir)?;
        let prices = Arc::new(RwLock::new(
            std::fs::read_to_string(prices_cache_path(&cfg.cache_dir))
                .ok()
                .and_then(|j| PriceTable::from_litellm(&j))
                .unwrap_or_else(PriceTable::embedded),
        ));
        let index = Index::open(
            &index_db_path(&cfg.cache_dir),
            &cfg.data_root,
            prices.clone(),
        )?;
        Self::over(cfg, index, prices)
    }

    /// Opens the existing index for reading only; nothing on disk is created, written or deleted
    /// (see [`Index::open_read_only`]). No sync, watcher or price download: the index stays as the
    /// last writer left it. A Session it does not know is read straight from its file.
    pub fn open_read_only(cfg: EngineConfig) -> CoreResult<Self> {
        let index = Index::open_read_only(&index_db_path(&cfg.cache_dir), &cfg.data_root)?;
        let prices = Arc::new(RwLock::new(PriceTable::embedded()));
        Self::over(cfg, index, prices)
    }

    fn over(cfg: EngineConfig, index: Index, prices: Arc<RwLock<PriceTable>>) -> CoreResult<Self> {
        let (sessions_total, text_ready) =
            index.read(|c| Ok((reader::session_count(c)?, reader::text_ready(c)?)))?;
        Ok(Engine {
            cfg,
            index,
            prices,
            status: Mutex::new(IndexStatus {
                sessions_total,
                text_ready,
                ..IndexStatus::default()
            }),
            sync_lock: Mutex::new(()),
            live: Mutex::new(None),
            haa: Mutex::new(haa::HaaCache::default()),
            sessions: Mutex::new(Lru::new(SESSION_CACHE_CAP)),
            agents: Mutex::new(Lru::new(AGENT_CACHE_CAP)),
            seen: Mutex::new(Lru::new(SEEN_CAP)),
            sidecar_state: Mutex::new(None),
            full_scan_next: AtomicBool::new(false),
            ignore_live_cwd: None,
            ignore_live_pids: None,
        })
    }

    /// Excludes process files whose `cwd` equals `dir` (canonical path) from Live Session detection.
    pub fn with_ignored_live_cwd(mut self, dir: Option<PathBuf>) -> Self {
        self.ignore_live_cwd = dir;
        self
    }

    /// Excludes process files of the pids in `pids` (shared with the Host's probes) from Live
    /// Session detection.
    pub fn with_ignored_live_pids(mut self, pids: ProbePids) -> Self {
        self.ignore_live_pids = Some(pids);
        self
    }

    pub fn app_info(&self) -> AppInfo {
        AppInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            data_root: self.cfg.data_root.display().to_string(),
            data_root_source: self.cfg.data_root_source,
            data_root_exists: self.cfg.data_root.is_dir(),
            cache_dir: self.cfg.cache_dir.display().to_string(),
            schema_version: SCHEMA_VERSION,
        }
    }

    pub fn index_status(&self) -> IndexStatus {
        self.status.lock().clone()
    }

    /// When the index was last written (the newer of the database and its `-wal`).
    pub fn indexed_at(&self) -> Option<std::time::SystemTime> {
        let mut wal = self.index.path.as_os_str().to_owned();
        wal.push("-wal");
        [self.index.path.clone(), PathBuf::from(wal)]
            .iter()
            .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
            .max()
    }

    /// Phase 1: stat walk + metadata parse of changed files.
    pub fn scan_all(&self, p: &dyn Fn(&IndexStatus)) -> CoreResult<ChangeSet> {
        self.sync(Some(p), false, SyncScope::Full)
    }

    /// Phase 2: full-text backlog (`index::text`). `on_main_line` is set at insert time from
    /// the session's Main Line set (`assemble::tree::main_set`).
    pub fn index_text_backlog(
        &self,
        p: &dyn Fn(&IndexStatus),
        cancel: &AtomicBool,
    ) -> CoreResult<()> {
        let main_set = |sid: &str, loaded: Option<LoadedFile>| {
            if let Some(file) = loaded {
                return Some(assemble::tree::main_set(&assemble::build_skeleton(&[file])));
            }
            match self.main_set_of(sid) {
                Ok(set) => Some(set),
                Err(e) => {
                    tracing::warn!(
                        session = sid,
                        "构建 Main Line 失败，暂不索引该 Session 的全文：{e}"
                    );
                    None
                }
            }
        };
        // files/bytes done/total describe the text backlog while the phase is IndexingText.
        let progress = |c: text::TextProgress| {
            self.set_status(
                |s| {
                    s.phase = IndexPhase::IndexingText;
                    s.files_done = c.files_done;
                    s.files_total = c.files_total;
                    s.bytes_done = c.bytes_done as f64;
                    s.bytes_total = c.bytes_total as f64;
                },
                p,
            );
        };
        let res = text::index_pending(
            &self.index,
            |f| {
                let _g = self.sync_lock.lock();
                self.index.write(|conn| f(conn))
            },
            &main_set,
            &progress,
            cancel,
            text::BATCH_BYTES,
        );
        let ready = self.index.read(reader::text_ready).unwrap_or(false);
        self.set_status(
            |s| {
                s.phase = match &res {
                    // Yielded to another job; the worker resumes the backlog afterwards.
                    Err(CoreError::Cancelled) if !ready => IndexPhase::IndexingText,
                    Err(e) if !matches!(e, CoreError::Cancelled) => IndexPhase::Error,
                    _ => IndexPhase::Idle,
                };
                s.text_ready = ready;
                s.error = match &res {
                    Err(e) if !matches!(e, CoreError::Cancelled) => Some(e.to_string()),
                    _ => None,
                };
            },
            p,
        );
        res
    }

    /// Applies a debounced filesystem batch. Paths only under `<root>/sessions` affect liveness
    /// (see `poll_live`), not the index; anything else re-runs the stat diff, limited to the
    /// sessions the paths name when every path names one.
    pub fn apply_changes(&self, paths: &[PathBuf]) -> CoreResult<ChangeSet> {
        let sessions = sessions_dir(&self.cfg.data_root);
        if !paths.is_empty() && paths.iter().all(|p| p.starts_with(&sessions)) {
            return Ok(ChangeSet::default());
        }
        let scope = changed_sessions(&self.cfg.data_root, paths);
        self.sync(None, true, scope)
    }

    /// Returns the new Live Session snapshot when it changed since the last poll.
    /// Safe to call from several threads: the snapshot is taken under the lock, so an older one
    /// never replaces a newer one.
    /// The Live Sessions now, leaving alone what `poll_live` compares against (for the Host's keep-alive).
    pub fn live_now(&self) -> CoreResult<Vec<LiveEntry>> {
        Ok(self
            .live_map()?
            .into_iter()
            .map(|(session_id, state)| LiveEntry { session_id, state })
            .collect())
    }

    pub fn poll_live(&self) -> CoreResult<Option<LiveChanged>> {
        let mut last = self.live.lock();
        let snapshot: Vec<LiveEntry> = self
            .live_map()?
            .into_iter()
            .map(|(session_id, state)| LiveEntry { session_id, state })
            .collect();
        let changed = match last.as_ref() {
            Some(prev) => *prev != snapshot,
            None => !snapshot.is_empty(),
        };
        *last = Some(snapshot.clone());
        Ok(changed.then_some(LiveChanged { live: snapshot }))
    }

    /// When the price list was last fetched online (the cache file's mtime).
    pub fn prices_fetched_at(&self) -> Option<std::time::SystemTime> {
        std::fs::metadata(prices_cache_path(&self.cfg.cache_dir))
            .and_then(|m| m.modified())
            .ok()
    }

    /// Adopts a price list fetched online (LiteLLM's JSON): caches its `claude-*` entries and,
    /// when they differ from the current table, re-prices every message. Returns whether costs
    /// may have changed.
    #[allow(clippy::disallowed_methods, reason = "the app's own cache")]
    pub fn update_prices(&self, litellm_json: &str) -> CoreResult<bool> {
        let Some(table) = PriceTable::from_litellm(litellm_json) else {
            return Err(CoreError::Internal("价格表格式无法识别".into()));
        };
        std::fs::write(
            prices_cache_path(&self.cfg.cache_dir),
            table.to_litellm_json(),
        )?;
        if *self.prices.read() == table {
            return Ok(false);
        }
        let _g = self.sync_lock.lock();
        *self.prices.write() = table;
        self.index.write(|conn| {
            let tx = conn.transaction()?;
            writer::reprice_all(&tx)?;
            tx.commit()?;
            Ok(())
        })?;
        Ok(true)
    }

    /// Replays the Host's ledger of claude's API requests ([`usage`]) from where the last call
    /// stopped; returns the Sessions it added requests to. A rebuilt index replays it from the start.
    pub fn ingest_usage(&self, ledger: &Path) -> CoreResult<Vec<SessionId>> {
        let _g = self.sync_lock.lock();
        self.index.write(|conn| {
            let tx = conn.transaction()?;
            let sessions = usage::ingest(&tx, ledger)?;
            tx.commit()?;
            Ok(sessions)
        })
    }

    /// As in ledger replay and repricing: the current rates first, the OTel estimate only
    /// when neither model name is priced. A transcript's historical cost is unrelated.
    pub fn api_request_cost(&self, r: &usage::ApiRequest) -> Option<f64> {
        let n = |v: Option<i64>| v.unwrap_or(0) as f64;
        let tokens = transcript::pricing::Usage::from_tokens(
            r.input_tokens as f64,
            r.output_tokens as f64,
            n(r.cache_read_tokens),
            n(r.cache_creation_tokens),
            n(r.cache_creation_1h_tokens),
            r.fast,
        );
        let prices = self.prices.read();
        prices
            .cost(r.model.as_deref(), &tokens, None)
            .or_else(|| prices.cost(r.canonical_model.as_deref(), &tokens, None))
            .or(r.estimated_cost_usd)
    }

    /// Drops and recreates the index, then runs a full scan. Everything is new to the fresh
    /// index, so the change set always reports `projects_changed`.
    pub fn rebuild(&self, p: &dyn Fn(&IndexStatus)) -> CoreResult<ChangeSet> {
        {
            let _g = self.sync_lock.lock();
            self.index.reset()?;
            *self.sessions.lock() = Lru::new(SESSION_CACHE_CAP);
            *self.agents.lock() = Lru::new(AGENT_CACHE_CAP);
            *self.sidecar_state.lock() = None;
        }
        let mut cs = self.scan_all(p)?;
        cs.projects_changed = true;
        Ok(cs)
    }

    pub fn list_projects(&self) -> CoreResult<Vec<ProjectSummary>> {
        self.index.read(reader::list_projects)
    }

    pub fn list_sessions(&self, q: &SessionQuery) -> CoreResult<Vec<SessionSummary>> {
        let rows = self.index.read(|c| reader::list_sessions(c, q))?;
        self.decorate(rows)
    }

    /// The listed Sessions among `ids`, as an unfiltered `list_sessions` gives them (newest first); a
    /// superseded, empty or unknown one is left out. Clients patch their list with it after a change.
    pub fn session_summaries(&self, ids: &[String]) -> CoreResult<Vec<SessionSummary>> {
        let rows = self.index.read(|c| reader::listed_summaries(c, ids))?;
        self.decorate(rows)
    }

    /// Adds what the index does not hold: the Live state and the haa Workers.
    fn decorate(&self, mut rows: Vec<SessionSummary>) -> CoreResult<Vec<SessionSummary>> {
        let live = self.live_map()?;
        for s in &mut rows {
            s.live = live.get(&s.id).cloned();
        }
        self.attach_haa_workers(&mut rows);
        Ok(rows)
    }

    /// Fills each summary's `haa_workers` from haa's Task records (read once per call).
    fn attach_haa_workers(&self, rows: &mut [SessionSummary]) {
        let mut cache = self.haa.lock();
        let workers = cache.workers(&self.cfg.haa_home);
        for s in rows {
            if let Some(w) = workers.get(&s.id) {
                s.haa_workers = w.clone();
            }
        }
    }

    pub fn get_session(&self, id: &str) -> CoreResult<SessionDetail> {
        let live = self.live_map()?;
        let (row, files, forks, failed, model_costs, superseded_by) = self.index.read(|c| {
            let Some(row) = reader::session_detail(c, id)? else {
                return Err(CoreError::NotFound("该 Session".into()));
            };
            let files = reader::session_files(c, id)?;
            let forks = reader::fork_children(c, id)?;
            let failed = files.iter().map(|f| f.failed_lines).sum::<u64>();
            let model_costs = reader::model_costs(c, id)?;
            let superseded_by = reader::superseded_by(c, id)?;
            Ok((row, files, forks, failed, model_costs, superseded_by))
        })?;
        let mut summary = row.summary;
        summary.live = live.get(id).cloned();
        self.attach_haa_workers(std::slice::from_mut(&mut summary));
        let tokens_subagents = TokenTotals {
            input: summary.tokens.input - row.tokens_main.input,
            output: summary.tokens.output - row.tokens_main.output,
            cache_read: summary.tokens.cache_read - row.tokens_main.cache_read,
            cache_creation: summary.tokens.cache_creation - row.tokens_main.cache_creation,
        };
        let resume_command = format!("claude --resume {}", shell_quote(id));
        let haa_tasks = self.haa.lock().tasks_for(&self.cfg.haa_home, id).to_vec();
        Ok(SessionDetail {
            summary,
            cwd_missing: row.cwd.as_deref().is_some_and(|c| !Path::new(c).is_dir()),
            cwd: row.cwd,
            project_path: row.project_path,
            project_missing: row.project_missing,
            duration_ms: row.duration_ms,
            models: row.models,
            tokens_main: row.tokens_main,
            tokens_subagents,
            model_costs,
            versions: row.versions,
            files: files
                .iter()
                .map(|f| SourceFile {
                    path: f.path.clone(),
                    size: f.size as f64,
                    role: f.role,
                })
                .collect(),
            forks,
            superseded_by,
            failed_lines: failed as u32,
            resume_command,
            haa_tasks,
        })
    }

    pub fn get_transcript(&self, r: &TranscriptRequest) -> CoreResult<Transcript> {
        let (t, snapshot) =
            self.with_session_snapshot(&r.session_id, &r.scope, |s, agent, snapshot| {
                Ok((assemble::transcript(s, r, agent)?, Arc::clone(snapshot)))
            })?;
        Ok(self.remember_transcript(r, t, &snapshot).0)
    }

    /// What changed since the Transcript with revision `since`; `None` when that one is not known (any more).
    pub fn get_transcript_changes(
        &self,
        r: &TranscriptRequest,
        since: f64,
    ) -> CoreResult<Option<TranscriptChanges>> {
        let base = {
            let key = (r.clone(), since);
            let mut seen = self.seen.lock();
            let Some(base) = seen.take(&key) else {
                return Ok(None);
            };
            // Back in front: other clients may have it too.
            seen.put(key, Arc::clone(&base));
            base
        };
        let view = self.with_session_snapshot(&r.session_id, &r.scope, |s, agent, snapshot| {
            // A Subagent view also depends on its separately loaded file. Use the same
            // full diff path for it, and for any newly assembled main view.
            if matches!(r.scope, TranscriptScope::Main)
                && let Some(unchanged) = base.unchanged(since, snapshot)
            {
                return Ok(TranscriptRefresh::Unchanged(unchanged));
            }
            let t = assemble::transcript(s, r, agent)?;
            Ok(TranscriptRefresh::Rendered(t, Arc::clone(snapshot)))
        })?;
        let delta = match view {
            TranscriptRefresh::Unchanged(delta) => delta,
            TranscriptRefresh::Rendered(t, snapshot) => {
                let (t, now) = self.remember_transcript(r, t, &snapshot);
                now.changes_since(&base, t)
            }
        };
        Ok(Some(delta))
    }

    fn remember_transcript(
        &self,
        r: &TranscriptRequest,
        mut t: Transcript,
        snapshot: &Arc<()>,
    ) -> (Transcript, Arc<Fingerprint>) {
        let now = Arc::new(Fingerprint::of(&t, snapshot));
        t.revision = now.revision();
        (self.seen.lock()).put((r.clone(), t.revision), Arc::clone(&now));
        (t, now)
    }

    pub fn get_tool_detail(&self, r: &ToolDetailRequest) -> CoreResult<ToolDetail> {
        self.with_session(&r.session_id, &r.scope, |s, agent| {
            Ok(assemble::content::tool_detail(s, r, agent)?)
        })
    }

    pub fn get_image(&self, r: &ImageRequest) -> CoreResult<ImageData> {
        self.with_session(&r.session_id, &r.scope, |s, agent| {
            Ok(assemble::content::image(s, r, agent)?)
        })
    }

    pub fn resolve_jump(&self, r: &JumpRequest) -> CoreResult<JumpTarget> {
        self.with_session(&r.session_id, &TranscriptScope::Main, |s, _| {
            Ok(assemble::jump::jump(s, r)?)
        })
    }

    pub fn find_in_session(&self, r: &FindRequest) -> CoreResult<FindResult> {
        self.with_session(&r.session_id, &r.scope, |s, agent| {
            Ok(assemble::find::find(s, r, agent)?)
        })
    }

    pub fn search(&self, r: &SearchRequest) -> CoreResult<SearchResponse> {
        let live = self.live_map()?;
        let mut resp = self.index.read(|c| search::run_fts(c, r))?;
        for g in &mut resp.groups {
            g.session.live = live.get(&g.session.id).cloned();
        }
        Ok(resp)
    }

    pub fn stats(&self, r: &StatsRequest) -> CoreResult<Stats> {
        self.index.read(|c| stats::compute(c, r))
    }

    pub fn diagnostics(&self) -> CoreResult<Diagnostics> {
        self.index.read(diag::compute)
    }

    /// Main file (or the agent file when `agent_id` is set) of a Session, for "在 Finder 中显示".
    pub fn session_file_path(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
    ) -> CoreResult<PathBuf> {
        let files = self.index.read(|c| reader::session_files(c, session_id))?;
        let found = match agent_id {
            None => files.iter().find(|f| f.role == FileRole::Main),
            Some(a) => files.iter().find(|f| f.agent_id.as_deref() == Some(a)),
        };
        found
            .map(|f| PathBuf::from(&f.path))
            .ok_or_else(|| CoreError::NotFound("该 Session 的文件".into()))
    }

    /// Paths to complete `partial` with in a Session started in `cwd`: directories (`/add-dir`), or files too (`@`).
    pub fn complete_paths(&self, cwd: Option<&str>, partial: &str, files: bool) -> Vec<String> {
        crate::slash::complete_paths(cwd.map(Path::new), partial, files)
    }

    // ---------------------------------------------------------------- live & haa

    /// Reads `<root>/sessions/*.json` for all Live Session checks, dropping process files from the
    /// Host's private probe directory before `live::detect`.
    fn read_process_files(&self) -> Vec<live::ProcessFile> {
        let mut pfs = live::read_process_files(&sessions_dir(&self.cfg.data_root));
        if let Some(ignored) = &self.ignore_live_cwd {
            pfs.retain(|pf| !matches_ignored_cwd(pf.cwd.as_deref(), ignored));
        }
        if let Some(pids) = &self.ignore_live_pids {
            let pids = pids.lock();
            pfs.retain(|pf| pf.pid.is_none_or(|p| !pids.contains(&p)));
        }
        pfs
    }

    fn live_map(&self) -> CoreResult<BTreeMap<String, LiveState>> {
        let pfs = self.read_process_files();
        let mut live = live::detect(&pfs);
        // A superseded Session's process stays as the foreground of the one it was moved into; the
        // conversation is Live there, under the Session that carries it on.
        let superseded = self
            .index
            .read(|c| reader::superseded_among(c, live.keys()))?;
        live.retain(|id, _| !superseded.contains(id));
        Ok(live)
    }

    /// Whether a Claude Code process is running `session_id` now (read afresh, not the last poll).
    pub fn is_live(&self, session_id: &str) -> bool {
        let pfs = self.read_process_files();
        live::detect(&pfs).contains_key(session_id)
    }

    // ---------------------------------------------------------------- status

    fn set_status(&self, f: impl FnOnce(&mut IndexStatus), p: &dyn Fn(&IndexStatus)) {
        let snapshot = {
            let mut s = self.status.lock();
            f(&mut s);
            s.clone()
        };
        p(&snapshot);
    }
}

fn matches_ignored_cwd(cwd: Option<&str>, ignored: &Path) -> bool {
    let Some(cwd) = cwd else {
        return false;
    };
    let p = Path::new(cwd);
    if p == ignored {
        return true;
    }
    // Avoid a filesystem syscall for normal Sessions; only canonicalize when the leaf directory
    // name matches (e.g. `/var/.../plan-usage` vs `/private/var/.../plan-usage` on macOS).
    p.file_name() == ignored.file_name() && p.canonicalize().ok().as_deref() == Some(ignored)
}

/// Quotes a session id for pasting into a shell; ids come from file names, so anything beyond
/// the usual UUID alphabet is single-quoted.
fn shell_quote(id: &str) -> String {
    if !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        id.to_owned()
    } else {
        format!("'{}'", id.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    #[test]
    fn resume_command_quotes_unusual_ids() {
        assert_eq!(
            super::shell_quote("6f1c2d3e-4a5b-4c6d-8e7f-0a1b2c3d4e5f"),
            "6f1c2d3e-4a5b-4c6d-8e7f-0a1b2c3d4e5f"
        );
        assert_eq!(super::shell_quote("x; rm -rf ~"), "'x; rm -rf ~'");
        assert_eq!(super::shell_quote("a'b"), "'a'\\''b'");
    }

    use super::*;

    #[test]
    fn open_creates_cache_dir_and_reports_app_info() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("cache");
        let engine = Engine::open(EngineConfig {
            data_root: tmp.path().join("missing-root"),
            data_root_source: DataRootSource::Default,
            agy_root: tmp.path().join("missing-agy"),
            codex_root: tmp.path().join("missing-haa").join("__codex"),
            pi_root: tmp.path().join("missing-haa").join("__pi"),
            haa_home: tmp.path().join("missing-haa"),
            cache_dir: cache_dir.clone(),
        })
        .unwrap();
        assert!(cache_dir.is_dir());
        let info = engine.app_info();
        assert!(!info.data_root_exists);
        assert_eq!(info.schema_version, SCHEMA_VERSION);
        assert_eq!(engine.scan_all(&|_| {}).unwrap(), ChangeSet::default());
    }

    #[test]
    fn text_backlog_commits_before_yielding_and_reports_its_own_progress() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subagents");
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig {
            data_root: root,
            data_root_source: DataRootSource::Settings,
            agy_root: tmp.path().join("__agy"),
            codex_root: tmp.path().join("__haa").join("__codex"),
            pi_root: tmp.path().join("__haa").join("__pi"),
            haa_home: tmp.path().join("__haa"),
            cache_dir: tmp.path().to_path_buf(),
        })
        .unwrap();
        engine.scan_all(&|_| {}).unwrap();
        let counts = |e: &Engine| {
            e.index
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT (SELECT count(*) FROM msg_text),
                                (SELECT count(*) FROM files WHERE text_offset >= parsed_offset),
                                (SELECT count(*) FROM files)",
                        [],
                        |r| {
                            Ok((
                                r.get::<_, u32>(0)?,
                                r.get::<_, u32>(1)?,
                                r.get::<_, u32>(2)?,
                            ))
                        },
                    )?)
                })
                .unwrap()
        };
        let (rows, done, files) = counts(&engine);
        assert_eq!((rows, done), (0, 0));
        assert!(files > 2);

        // Asked to yield before starting, with one file per transaction: exactly one commits.
        let seen = Mutex::new(Vec::new());
        let res = text::index_pending(
            &engine.index,
            |f| engine.index.write(|conn| f(conn)),
            &|_, _| Some(HashSet::new()),
            &|c| seen.lock().push(c),
            &AtomicBool::new(true),
            1,
        );
        assert!(matches!(res, Err(CoreError::Cancelled)));
        let (rows, done, _) = counts(&engine);
        assert!(rows > 0, "the first transaction committed");
        assert_eq!(done, 1);
        let seen = seen.into_inner();
        assert_eq!(seen.len(), 2);
        assert_eq!((seen[0].files_done, seen[0].files_total), (0, files));
        assert_eq!((seen[1].files_done, seen[1].files_total), (1, files));
        assert!(seen[1].bytes_done > 0 && seen[1].bytes_done < seen[1].bytes_total);

        // The resumed backlog reports phase-2 progress over all files and finishes.
        let statuses = Mutex::new(Vec::new());
        engine
            .index_text_backlog(
                &|s| statuses.lock().push(s.clone()),
                &AtomicBool::new(false),
            )
            .unwrap();
        let statuses = statuses.into_inner();
        let first = &statuses[0];
        assert_eq!(first.phase, IndexPhase::IndexingText);
        assert_eq!((first.files_done, first.files_total), (1, files));
        let last = statuses.last().unwrap();
        assert_eq!(last.phase, IndexPhase::Idle);
        assert!(last.text_ready);
        assert_eq!((last.files_done, last.files_total), (files, files));
        assert_eq!(last.bytes_done, last.bytes_total);
        assert_eq!(counts(&engine).1, files);
    }

    #[test]
    fn text_backlog_leaves_a_session_pending_when_its_main_line_fails() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subagents");
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig {
            data_root: root,
            data_root_source: DataRootSource::Settings,
            agy_root: tmp.path().join("__agy"),
            codex_root: tmp.path().join("__haa").join("__codex"),
            pi_root: tmp.path().join("__haa").join("__pi"),
            haa_home: tmp.path().join("__haa"),
            cache_dir: tmp.path().to_path_buf(),
        })
        .unwrap();
        engine.scan_all(&|_| {}).unwrap();
        let seen = Mutex::new(Vec::new());
        text::index_pending(
            &engine.index,
            |f| engine.index.write(|conn| f(conn)),
            &|_, _| None,
            &|c| seen.lock().push(c),
            &AtomicBool::new(false),
            text::BATCH_BYTES,
        )
        .unwrap();
        let (rows, ready) = engine
            .index
            .read(|c| {
                let rows: u32 = c.query_row("SELECT count(*) FROM msg_text", [], |r| r.get(0))?;
                Ok((rows, reader::text_ready(c)?))
            })
            .unwrap();
        assert_eq!((rows, ready), (0, false));
        let last = *seen.lock().last().unwrap();
        assert_eq!((last.files_done, last.bytes_done), (0, 0));
    }

    #[test]
    fn live_filter_ignores_probe_cwd_but_keeps_other_sdk_cli_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("root");
        let sessions = sessions_dir(&data_root);
        std::fs::create_dir_all(&sessions).unwrap();

        let cache_dir = tmp.path().join("cache");
        let probe_dir = crate::paths::plan_usage_dir(&cache_dir);
        std::fs::create_dir_all(&probe_dir).unwrap();
        let probe_canonical = probe_dir.canonicalize().unwrap();

        let other_dir = tmp.path().join("user-sdk-project");
        std::fs::create_dir_all(&other_dir).unwrap();
        let other_canonical = other_dir.canonicalize().unwrap();

        let pid = std::process::id();
        // Probe process file: sdk-cli in the Host's private probe directory.
        std::fs::write(
            sessions.join("1001.json"),
            serde_json::json!({
                "pid": pid,
                "sessionId": "probe-session",
                "status": "idle",
                "kind": "interactive",
                "entrypoint": "sdk-cli",
                "cwd": probe_canonical.display().to_string(),
            })
            .to_string(),
        )
        .unwrap();
        // Same probe directory written through the non-canonical symlink path (e.g. `/var` on macOS).
        std::fs::write(
            sessions.join("1002.json"),
            serde_json::json!({
                "pid": pid,
                "sessionId": "probe-session-raw-path",
                "status": "busy",
                "kind": "interactive",
                "entrypoint": "sdk-cli",
                "cwd": probe_dir.display().to_string(),
            })
            .to_string(),
        )
        .unwrap();
        // Unrelated `claude -p` / sdk-cli Session in a user project must still be Live.
        std::fs::write(
            sessions.join("1003.json"),
            serde_json::json!({
                "pid": pid,
                "sessionId": "other-sdk-session",
                "status": "busy",
                "kind": "interactive",
                "entrypoint": "sdk-cli",
                "cwd": other_canonical.display().to_string(),
            })
            .to_string(),
        )
        .unwrap();

        let engine = Engine::open(EngineConfig {
            data_root,
            data_root_source: DataRootSource::Settings,
            agy_root: tmp.path().join("__agy"),
            codex_root: tmp.path().join("__haa").join("__codex"),
            pi_root: tmp.path().join("__haa").join("__pi"),
            haa_home: tmp.path().join("__haa"),
            cache_dir,
        })
        .unwrap()
        .with_ignored_live_cwd(Some(probe_canonical));

        let live = engine.live_now().unwrap();
        let ids: Vec<&str> = live.iter().map(|e| e.session_id.as_str()).collect();
        assert_eq!(ids, vec!["other-sdk-session"]);

        let polled = engine.poll_live().unwrap().expect("live set non-empty");
        let polled_ids: Vec<&str> = polled.live.iter().map(|e| e.session_id.as_str()).collect();
        assert_eq!(polled_ids, vec!["other-sdk-session"]);

        assert!(!engine.is_live("probe-session"));
        assert!(!engine.is_live("probe-session-raw-path"));
        assert!(engine.is_live("other-sdk-session"));

        // A probe running in a user's Project is told by its pid while it runs.
        let pids = ProbePids::default();
        let engine = engine.with_ignored_live_pids(pids.clone());
        assert!(engine.is_live("other-sdk-session"));
        pids.lock().insert(pid);
        assert!(!engine.is_live("other-sdk-session"));
        pids.lock().remove(&pid);
        assert!(engine.is_live("other-sdk-session"));
    }

    #[test]
    fn main_line_calculation_skips_list_session_dir_and_matches_tree_main_set() {
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("root");
        let proj_a = data_root.join("projects/-proj-a");
        let proj_b = data_root.join("projects/-proj-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();

        // Single-file session with an abandoned branch, merged assistant fragments, absorbed tool
        // result, and a subagent directory on disk that must not be walked.
        let sid_single = "11111111-1111-4111-8111-111111111111";
        let single_path = proj_a.join(format!("{sid_single}.jsonl"));
        let single_lines = concat!(
            r#"{"type":"user","uuid":"u1","parentUuid":null,"sessionId":"11111111-1111-4111-8111-111111111111","cwd":"/proj/a","timestamp":"2026-12-01T00:00:01Z","message":{"role":"user","content":"root prompt"}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"a-old","parentUuid":"u1","sessionId":"11111111-1111-4111-8111-111111111111","cwd":"/proj/a","timestamp":"2026-12-01T00:00:02Z","message":{"id":"m-old","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"abandoned reply"}]}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"a1-f1","parentUuid":"u1","sessionId":"11111111-1111-4111-8111-111111111111","cwd":"/proj/a","timestamp":"2026-12-01T00:00:03Z","message":{"id":"m-main","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"main part one"}]}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"a1-f2","parentUuid":"a1-f1","sessionId":"11111111-1111-4111-8111-111111111111","cwd":"/proj/a","timestamp":"2026-12-01T00:00:04Z","message":{"id":"m-main","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"echo hi"}}]}}"#,
            "\n",
            r#"{"type":"user","uuid":"tr1","parentUuid":"a1-f2","sessionId":"11111111-1111-4111-8111-111111111111","cwd":"/proj/a","timestamp":"2026-12-01T00:00:05Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"hi"}]}}"#,
            "\n",
        );
        std::fs::write(&single_path, single_lines).unwrap();
        let sub_dir = proj_a.join(sid_single).join("subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(
            sub_dir.join("agent-sub1.jsonl"),
            r#"{"type":"user","uuid":"su1","parentUuid":null,"sessionId":"11111111-1111-4111-8111-111111111111","cwd":"/proj/a","timestamp":"2026-12-01T00:00:06Z","message":{"role":"user","content":"subagent prompt"}}"#,
        )
        .unwrap();

        // Multi-file session (copied into two project dirs, one copy has an extra turn).
        let sid_multi = "22222222-2222-4222-8222-222222222222";
        let multi_base = concat!(
            r#"{"type":"user","uuid":"mu1","parentUuid":null,"sessionId":"22222222-2222-4222-8222-222222222222","cwd":"/proj/a","timestamp":"2026-12-01T00:01:01Z","message":{"role":"user","content":"multi root"}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"ma-old","parentUuid":"mu1","sessionId":"22222222-2222-4222-8222-222222222222","cwd":"/proj/a","timestamp":"2026-12-01T00:01:02Z","message":{"id":"mm-old","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"multi abandoned"}]}}"#,
            "\n",
        );
        let multi_ext = format!(
            "{multi_base}{}\n",
            r#"{"type":"assistant","uuid":"ma-new","parentUuid":"mu1","sessionId":"22222222-2222-4222-8222-222222222222","cwd":"/proj/b","timestamp":"2026-12-01T00:01:03Z","message":{"id":"mm-new","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"multi main"}]}}"#,
        );
        std::fs::write(proj_a.join(format!("{sid_multi}.jsonl")), multi_base).unwrap();
        std::fs::write(proj_b.join(format!("{sid_multi}.jsonl")), &multi_ext).unwrap();

        let engine = Engine::open(EngineConfig {
            data_root,
            data_root_source: DataRootSource::Settings,
            agy_root: tmp.path().join("__agy"),
            codex_root: tmp.path().join("__haa").join("__codex"),
            pi_root: tmp.path().join("__haa").join("__pi"),
            haa_home: tmp.path().join("__haa"),
            cache_dir: tmp.path().join("cache"),
        })
        .unwrap();
        engine.scan_all(&|_| {}).unwrap();

        // Direct main_set_of must never call scan::list_session_dir for single- or multi-file sessions.
        let before = crate::scan::list_session_dir_calls();
        let single_direct = engine.main_set_of(sid_single).unwrap();
        let multi_direct = engine.main_set_of(sid_multi).unwrap();
        assert_eq!(
            crate::scan::list_session_dir_calls(),
            before,
            "main_set_of must not call scan::list_session_dir"
        );

        // Reference main sets from assemble::tree::main_set.
        let load_ref = |paths: &[PathBuf]| {
            let files: Vec<LoadedFile> = paths
                .iter()
                .map(|p| {
                    let bytes = std::fs::read(p).unwrap();
                    LoadedFile {
                        path: p.clone(),
                        role: FileRole::Main,
                        agent_id: None,
                        records: transcript::parse::parse_bytes(&bytes, 0).records,
                    }
                })
                .collect();
            assemble::tree::main_set(&assemble::build_skeleton(&files))
        };
        let expected_single = load_ref(std::slice::from_ref(&single_path));
        let expected_multi = load_ref(&[
            proj_a.join(format!("{sid_multi}.jsonl")),
            proj_b.join(format!("{sid_multi}.jsonl")),
        ]);
        assert_eq!(single_direct, expected_single);
        assert_eq!(multi_direct, expected_multi);
        assert!(expected_single.contains("u1"));
        assert!(expected_single.contains("a1-f1"));
        assert!(expected_single.contains("a1-f2"));
        assert!(expected_single.contains("tr1"));
        assert!(!expected_single.contains("a-old"));
        assert!(expected_multi.contains("ma-new"));
        assert!(!expected_multi.contains("ma-old"));

        // Cold-start index_pending uses inline LoadedFile for single-file sessions and fallback for multi-file.
        let inline_calls = Mutex::new(Vec::<(String, bool)>::new());
        text::index_pending(
            &engine.index,
            |f| {
                let _g = engine.sync_lock.lock();
                engine.index.write(|c| f(c))
            },
            &|sid, loaded| {
                inline_calls.lock().push((sid.to_owned(), loaded.is_some()));
                if let Some(file) = loaded {
                    Some(assemble::tree::main_set(&assemble::build_skeleton(&[file])))
                } else {
                    engine.main_set_of(sid).ok()
                }
            },
            &|_| {},
            &AtomicBool::new(false),
            text::BATCH_BYTES,
        )
        .unwrap();
        let calls = inline_calls.into_inner();
        assert!(calls.contains(&(sid_single.to_owned(), true)));
        assert!(calls.contains(&(sid_multi.to_owned(), false)));

        let msg_flags = |sid: &str| -> HashMap<String, bool> {
            engine
                .index
                .read(|c| {
                    let mut st = c.prepare(
                        "SELECT node_uuid, on_main_line FROM msg_text
                         WHERE session_id=?1 AND agent_id IS NULL",
                    )?;
                    let rows = st.query_map([sid], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
                    })?;
                    Ok(rows.collect::<Result<HashMap<_, _>, _>>()?)
                })
                .unwrap()
        };
        let single_flags = msg_flags(sid_single);
        for (uuid, on_main) in &single_flags {
            assert_eq!(*on_main, expected_single.contains(uuid), "single {uuid}");
        }
        let multi_flags = msg_flags(sid_multi);
        for (uuid, on_main) in &multi_flags {
            assert_eq!(*on_main, expected_multi.contains(uuid), "multi {uuid}");
        }

        // Incremental append (from > 0) uses main_set_of without walking session dirs and matches tree::main_set.
        let appended = concat!(
            r#"{"type":"user","uuid":"u2","parentUuid":"tr1","sessionId":"11111111-1111-4111-8111-111111111111","cwd":"/proj/a","timestamp":"2026-12-01T00:00:10Z","message":{"role":"user","content":"follow up"}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"a2","parentUuid":"u2","sessionId":"11111111-1111-4111-8111-111111111111","cwd":"/proj/a","timestamp":"2026-12-01T00:00:11Z","message":{"id":"m-2","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"follow up reply"}]}}"#,
            "\n",
        );
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&single_path)
                .unwrap();
            f.write_all(appended.as_bytes()).unwrap();
        }
        engine
            .apply_changes(std::slice::from_ref(&single_path))
            .unwrap();
        let before_inc = crate::scan::list_session_dir_calls();
        let inc_direct = engine.main_set_of(sid_single).unwrap();
        assert_eq!(crate::scan::list_session_dir_calls(), before_inc);
        engine
            .index_text_backlog(&|_| {}, &AtomicBool::new(false))
            .unwrap();
        let expected_inc = load_ref(&[single_path]);
        assert_eq!(inc_direct, expected_inc);
        let inc_flags = msg_flags(sid_single);
        assert_eq!(inc_flags.get("u2"), Some(&true));
        assert_eq!(inc_flags.get("a2"), Some(&true));
        for (uuid, on_main) in &inc_flags {
            assert_eq!(*on_main, expected_inc.contains(uuid), "inc {uuid}");
        }
    }

    #[test]
    fn apply_changes_runs_during_parallel_parse_and_skips_stale_rewritten_or_deleted_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("root");
        let proj = data_root.join("projects/-proj-conc");
        std::fs::create_dir_all(&proj).unwrap();

        let make_line = |sid: &str, uuid: &str, parent: Option<&str>, ts: &str, text: &str| {
            serde_json::json!({
                "type": "user",
                "uuid": uuid,
                "parentUuid": parent,
                "sessionId": sid,
                "cwd": "/proj/conc",
                "timestamp": ts,
                "message": {"role": "user", "content": text},
            })
            .to_string()
        };

        let s1 = "aaaaaaaa-0001-4000-8000-000000000001";
        let s2 = "aaaaaaaa-0002-4000-8000-000000000002";
        let s3 = "aaaaaaaa-0003-4000-8000-000000000003";
        let s4 = "aaaaaaaa-0004-4000-8000-000000000004";
        let p1 = proj.join(format!("{s1}.jsonl"));
        let p2 = proj.join(format!("{s2}.jsonl"));
        let p3 = proj.join(format!("{s3}.jsonl"));
        let p4 = proj.join(format!("{s4}.jsonl"));

        // s1 is newest so it runs in batch 0 (first batch with batch_bytes = 1).
        std::fs::write(
            &p1,
            format!(
                "{}\n",
                make_line(s1, "u1", None, "2026-12-01T00:04:00Z", "s1 original")
            ),
        )
        .unwrap();
        std::fs::write(
            &p2,
            format!(
                "{}\n",
                make_line(s2, "u2", None, "2026-12-01T00:03:00Z", "s2 stale original")
            ),
        )
        .unwrap();
        std::fs::write(
            &p3,
            format!(
                "{}\n",
                make_line(
                    s3,
                    "u3",
                    None,
                    "2026-12-01T00:02:00Z",
                    "s3 deleted original"
                )
            ),
        )
        .unwrap();
        std::fs::write(
            &p4,
            format!(
                "{}\n",
                make_line(s4, "u4", None, "2026-12-01T00:01:00Z", "s4 original")
            ),
        )
        .unwrap();

        let engine = Arc::new(
            Engine::open(EngineConfig {
                data_root,
                data_root_source: DataRootSource::Settings,
                agy_root: tmp.path().join("__agy"),
                codex_root: tmp.path().join("__haa").join("__codex"),
                pi_root: tmp.path().join("__haa").join("__pi"),
                haa_home: tmp.path().join("__haa"),
                cache_dir: tmp.path().join("cache"),
            })
            .unwrap(),
        );
        engine.scan_all(&|_| {}).unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let gated = AtomicBool::new(false);

        let bg_engine = Arc::clone(&engine);
        let handle = std::thread::spawn(move || {
            text::index_pending(
                &bg_engine.index,
                |f| {
                    let _g = bg_engine.sync_lock.lock();
                    bg_engine.index.write(|c| f(c))
                },
                &|sid, loaded| {
                    // Pause inside batch 0's parallel parse to prove apply_changes does not block.
                    if sid == s1 && !gated.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        let _ = entered_tx.send(());
                        let _ = release_rx
                            .lock()
                            .recv_timeout(std::time::Duration::from_secs(5));
                    }
                    if let Some(file) = loaded {
                        Some(assemble::tree::main_set(&assemble::build_skeleton(&[file])))
                    } else {
                        bg_engine.main_set_of(sid).ok()
                    }
                },
                &|_| {},
                &AtomicBool::new(false),
                1,
            )
        });

        // Wait until batch 0 is inside parallel parsing.
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("background parse started");

        // 1. Live append on s4 must complete immediately without waiting for batch 0 parse.
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&p4).unwrap();
            writeln!(
                f,
                "{}",
                make_line(
                    s4,
                    "u4b",
                    Some("u4"),
                    "2026-12-01T00:05:00Z",
                    "s4 live append"
                )
            )
            .unwrap();
        }
        let cs4 = engine.apply_changes(std::slice::from_ref(&p4)).unwrap();
        assert!(cs4.changed.contains(&s4.to_owned()));

        // 2. Rewrite s2 and delete s3 while index_pending still has them queued in later batches.
        std::fs::write(
            &p2,
            format!(
                "{}\n",
                make_line(
                    s2,
                    "u2-new",
                    None,
                    "2026-12-01T00:06:00Z",
                    "s2 fresh rewritten"
                )
            ),
        )
        .unwrap();
        std::fs::remove_file(&p3).unwrap();
        let cs23 = engine.apply_changes(&[p2.clone(), p3.clone()]).unwrap();
        assert!(cs23.changed.contains(&s2.to_owned()));
        assert!(cs23.removed.contains(&s3.to_owned()));

        // Release batch 0 so index_pending finishes all remaining batches.
        let _ = release_tx.send(());
        handle.join().unwrap().unwrap();

        // Verify no stale rows were inserted for rewritten s2 or deleted s3.
        let bodies = |sid: &str| -> Vec<String> {
            engine
                .index
                .read(|c| {
                    let mut st =
                        c.prepare("SELECT body FROM msg_text WHERE session_id=?1 ORDER BY id")?;
                    let rows = st.query_map([sid], |r| r.get::<_, String>(0))?;
                    Ok(rows.collect::<Result<Vec<_>, _>>()?)
                })
                .unwrap()
        };
        assert_eq!(bodies(s1), vec!["s1 original"]);
        assert!(
            bodies(s2).is_empty(),
            "stale pre-rewrite rows must not be inserted for rewritten s2"
        );
        assert!(
            bodies(s3).is_empty(),
            "deleted s3 must have no msg_text rows"
        );

        // Running index_text_backlog again indexes the freshly rewritten s2 and appended s4.
        engine
            .index_text_backlog(&|_| {}, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(bodies(s2), vec!["s2 fresh rewritten"]);
        assert!(bodies(s3).is_empty());
        assert_eq!(bodies(s4), vec!["s4 original", "s4 live append"]);
    }
}
