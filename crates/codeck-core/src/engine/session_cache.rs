//! Display caches: assembled Sessions and Subagent Run files kept parsed, validated by a
//! revision over every source and sidecar file, and extended in place on appends.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use transcript::assemble::{
    self, AssembledSession, LoadedFile, SessionSidecar, SubagentMetaFile, WorkflowFiles,
    find::SearchableView,
};
use transcript::parse::{ParsedChunk, parse_bytes};

use super::Engine;
use crate::error::{CoreError, CoreResult};
use crate::index::reader;
use crate::index::schema::HEAD_LEN;
use crate::model::{BranchChoice, FileRole, FindRequest, TranscriptRequest, TranscriptScope};
use crate::scan::{self, FileSource, ScannedFile, SessionDirListing, SidecarKind};

impl Engine {
    /// The Main Line set of a session, from its main files.
    /// Reuses (and extends) a cached parse of the session, so live appends stay cheap.
    pub(super) fn main_set_of(&self, sid: &str) -> CoreResult<HashSet<String>> {
        let ctx = self.session_ctx(sid)?;
        let cached = self.sessions.lock().take(&sid.to_owned());
        let Some(c) = cached else {
            let (_, files) = load_main(&ctx.main, None)?;
            return Ok(assemble::tree::main_set(&assemble::build_skeleton(&files)));
        };
        if let Body::Assembled(a, _) = &c.body
            && a.revision == ctx.revision
        {
            let set = assemble::tree::main_set(&a.skeleton);
            self.sessions.lock().put(sid.to_owned(), c);
            return Ok(set);
        }
        let (states, files) = load_main(&ctx.main, Some(c.into_parts()))?;
        let set = assemble::tree::main_set(&assemble::build_skeleton(&files));
        self.sessions.lock().put(
            sid.to_owned(),
            CachedSession {
                states,
                body: Body::Files(files),
            },
        );
        Ok(set)
    }

    // ---------------------------------------------------------------- display

    /// Current on-disk view of a session: main files (stat now), sidecar listing and revision.
    fn session_ctx(&self, sid: &str) -> CoreResult<SessionCtx> {
        let rows = self.index.read(|c| reader::session_files(c, sid))?;
        let mut main: Vec<ScannedFile> = rows
            .iter()
            .filter(|f| f.role == FileRole::Main)
            .filter_map(|f| {
                let md = std::fs::metadata(&f.path).ok()?;
                Some(ScannedFile {
                    path: PathBuf::from(&f.path),
                    dev: md.dev(),
                    ino: md.ino(),
                    size: md.size(),
                    mtime_ns: scan::mtime_ns(&md),
                    source: f.source,
                    role: FileRole::Main,
                    session_id: sid.to_owned(),
                    agent_id: None,
                    workflow_run_id: None,
                })
            })
            .collect();
        if main.is_empty() && self.index.is_read_only() {
            // Nothing keeps this index up to date: a Session too new for it is read from its file.
            let sids = BTreeSet::from([sid.to_owned()]);
            main = scan::scan_sessions(&self.cfg.data_root, &sids)
                .files
                .into_iter()
                .filter(|f| f.role == FileRole::Main)
                .collect();
        }
        if main.is_empty() {
            main.extend(self.raw_worker_file(sid));
        }
        if main.is_empty() {
            return Err(CoreError::NotFound("该 Session".into()));
        }
        sort_main(&mut main);
        // Worker conversations have no `<project dir>/<sid>/` sidecar or Subagent directory.
        let mut dirs: Vec<PathBuf> = Vec::new();
        for f in main.iter().filter(|f| f.source == FileSource::Claude) {
            if let Some(d) = f.path.parent().map(|p| p.join(sid))
                && !dirs.contains(&d)
            {
                dirs.push(d);
            }
        }
        let mut listing = SessionDirListing::default();
        let mut inherited_dirs = Vec::new();
        let session_dir = if dirs.is_empty() {
            PathBuf::new()
        } else {
            let session_dir = dirs.iter().find(|d| d.is_dir()).unwrap_or(&dirs[0]).clone();
            let mut seen = HashSet::new();
            for d in &dirs {
                let l = scan::list_session_dir(d, sid, &mut seen);
                listing.agent_files.extend(l.agent_files);
                listing.sidecars.extend(l.sidecars);
            }
            // The Sessions this one carries on: the agent files and sidecars it lacks come from
            // their directories, as the index has them (`scan::adopt`, same precedence: nearest
            // first), and so do their `tool-results/`.
            let olds = self.index.read(|c| {
                let mut out = Vec::new();
                // Only the listed session at the end of the chain adopts (as the index does).
                let olds = if reader::superseded_by(c, sid)?.is_none() {
                    reader::superseded_into(c, sid)?
                } else {
                    Vec::new()
                };
                for old in &olds {
                    for f in reader::session_files(c, old)? {
                        if f.role == FileRole::Main
                            && f.source == FileSource::Claude
                            && let Some(d) = Path::new(&f.path).parent().map(|p| p.join(old))
                        {
                            out.push((old.clone(), d));
                        }
                    }
                }
                Ok(out)
            })?;
            if !olds.is_empty() {
                let mut adopt: Vec<(String, String)> = Vec::new();
                for (old, _) in &olds {
                    if !adopt.iter().any(|(o, _)| o == old) {
                        adopt.push((old.clone(), sid.to_owned()));
                    }
                }
                for (old, d) in &olds {
                    let l = scan::list_session_dir(d, old, &mut seen);
                    listing.agent_files.extend(l.agent_files);
                    listing.sidecars.extend(l.sidecars);
                    if d.is_dir() && !inherited_dirs.contains(d) {
                        inherited_dirs.push(d.clone());
                    }
                }
                scan::adopt(&mut listing.agent_files, &mut listing.sidecars, &adopt);
                listing.agent_files.retain(|f| f.session_id == sid);
                listing.sidecars.retain(|s| s.session_id == sid);
            }
            session_dir
        };
        let mut h = Fnv::new();
        for f in &main {
            h.file(&f.path, f.size, f.mtime_ns);
        }
        for f in &listing.agent_files {
            h.file(&f.path, f.size, f.mtime_ns);
        }
        for s in &listing.sidecars {
            h.file(&s.path, s.size, s.mtime_ns);
        }
        Ok(SessionCtx {
            main,
            session_dir,
            inherited_dirs,
            listing,
            revision: h.revision(),
        })
    }

    /// Finds a haa Worker conversation by id in the backend files.
    fn raw_worker_file(&self, sid: &str) -> Option<ScannedFile> {
        let (path, source) = transcript::agy::find_transcript(&self.cfg.agy_root, sid)
            .map(|p| (p, FileSource::Agy))
            .or_else(|| {
                transcript::codex::find_rollout(&self.cfg.codex_root, sid)
                    .map(|p| (p, FileSource::Codex))
            })
            .or_else(|| {
                transcript::pi::find_session(&self.cfg.pi_root, sid).map(|p| (p, FileSource::Pi))
            })?;
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let md = std::fs::metadata(&path).ok()?;
        Some(ScannedFile {
            path,
            dev: md.dev(),
            ino: md.ino(),
            size: md.size(),
            mtime_ns: scan::mtime_ns(&md),
            source,
            role: FileRole::Main,
            session_id: sid.to_owned(),
            agent_id: None,
            workflow_run_id: None,
        })
    }

    fn build_sidecar(&self, sid: &str, listing: &SessionDirListing) -> CoreResult<SessionSidecar> {
        let mut metas: BTreeMap<String, SubagentMetaFile> = BTreeMap::new();
        let mut workflows: BTreeMap<String, WorkflowFiles> = BTreeMap::new();
        for f in &listing.agent_files {
            let Some(aid) = f.agent_id.clone() else {
                continue;
            };
            let m = metas
                .entry(aid.clone())
                .or_insert_with(|| SubagentMetaFile {
                    agent_id: aid,
                    role: f.role,
                    workflow_run_id: f.workflow_run_id.clone(),
                    transcript_path: None,
                    meta_json: None,
                });
            m.transcript_path = Some(f.path.clone());
            if let Some(run) = &f.workflow_run_id {
                workflow_entry(&mut workflows, run);
            }
        }
        for s in &listing.sidecars {
            match &s.kind {
                SidecarKind::AgentMeta {
                    agent_id,
                    role,
                    workflow_run_id,
                } => {
                    let m = metas
                        .entry(agent_id.clone())
                        .or_insert_with(|| SubagentMetaFile {
                            agent_id: agent_id.clone(),
                            role: *role,
                            workflow_run_id: workflow_run_id.clone(),
                            transcript_path: None,
                            meta_json: None,
                        });
                    m.meta_json = read_text(&s.path);
                }
                SidecarKind::WorkflowJson { run_id } => {
                    workflow_entry(&mut workflows, run_id).workflow_json = read_text(&s.path);
                }
                SidecarKind::Journal { run_id } => {
                    workflow_entry(&mut workflows, run_id).journal_jsonl = read_text(&s.path);
                }
            }
        }
        let (agent_stats, fork_origin) = self
            .index
            .read(|c| Ok((reader::agent_stats(c, sid)?, reader::fork_origin(c, sid)?)))?;
        Ok(SessionSidecar {
            subagent_metas: metas.into_values().collect(),
            workflows: workflows.into_values().collect(),
            agent_stats,
            fork_origin,
        })
    }

    /// Runs `f` on the assembled session (cached by revision) and, for the Subagent scope, the
    /// Subagent Run's parsed file.
    pub(super) fn with_session<T>(
        &self,
        sid: &str,
        scope: &TranscriptScope,
        f: impl FnOnce(&AssembledSession, Option<&LoadedFile>) -> CoreResult<T>,
    ) -> CoreResult<T> {
        self.with_session_snapshot(sid, scope, |session, agent, _| f(session, agent))
    }

    /// Also exposes the identity of this particular assembly. It changes on every rebuild
    /// (including an index-driven invalidation with identical source file metadata).
    pub(super) fn with_session_snapshot<T>(
        &self,
        sid: &str,
        scope: &TranscriptScope,
        f: impl FnOnce(&AssembledSession, Option<&LoadedFile>, &Arc<()>) -> CoreResult<T>,
    ) -> CoreResult<T> {
        let ctx = self.session_ctx(sid)?;
        let cached = self.sessions.lock().take(&sid.to_owned());
        let entry = match cached {
            Some(c) if c.assembled_revision() == Some(ctx.revision) => c,
            other => {
                let (states, files) = load_main(&ctx.main, other.map(CachedSession::into_parts))?;
                // Only Claude Code Sessions have a sidecar directory.
                let sidecar = if ctx.main.iter().all(|f| f.source != FileSource::Claude) {
                    SessionSidecar::default()
                } else {
                    self.build_sidecar(sid, &ctx.listing)?
                };
                let mut a = assemble::assemble(sid, &ctx.session_dir, files, sidecar);
                a.inherited_dirs = ctx.inherited_dirs.clone();
                a.revision = ctx.revision;
                CachedSession {
                    states,
                    body: Body::Assembled(Box::new(a), Arc::new(())),
                }
            }
        };
        let agent = match scope {
            TranscriptScope::Main => None,
            TranscriptScope::Subagent { agent_id } => Some(self.load_agent(sid, agent_id, &ctx)?),
        };
        let out = match &entry.body {
            Body::Assembled(a, snapshot) => f(a, agent.as_ref().map(|(_, lf)| lf), snapshot),
            Body::Files(_) => Err(CoreError::Internal("Session 缓存状态异常".into())),
        };
        if let (Some(a), TranscriptScope::Subagent { agent_id }) = (agent, scope) {
            self.agents
                .lock()
                .put((sid.to_owned(), agent_id.clone()), a);
        }
        self.sessions.lock().put(sid.to_owned(), entry);
        out
    }

    fn load_agent(
        &self,
        sid: &str,
        agent_id: &str,
        ctx: &SessionCtx,
    ) -> CoreResult<(FileState, LoadedFile)> {
        let Some(file) = ctx
            .listing
            .agent_files
            .iter()
            .find(|f| f.agent_id.as_deref() == Some(agent_id))
        else {
            return Err(CoreError::NotFound("该 Subagent".into()));
        };
        let key = (sid.to_owned(), agent_id.to_owned());
        let cached = self.agents.lock().take(&key);
        Ok(load_one(file, cached)?)
    }

    /// Returns the cached [`SearchableView`] for this request and session snapshot, building and
    /// caching it on a miss.
    pub(super) fn find_view_for(
        &self,
        r: &FindRequest,
        s: &AssembledSession,
        agent: Option<&LoadedFile>,
        snapshot: &Arc<()>,
    ) -> CoreResult<Arc<SearchableView>> {
        let key = FindViewKey {
            session_id: r.session_id.clone(),
            scope: r.scope.clone(),
            branch_choices: r.branch_choices.clone(),
            include_hidden: r.include_hidden,
        };
        if let Some(cached) = self.find_views.lock().get(&key)
            && Arc::ptr_eq(&cached.snapshot, snapshot)
        {
            return Ok(Arc::clone(&cached.view));
        }
        let view = Arc::new(SearchableView::build(
            s,
            &TranscriptRequest {
                session_id: r.session_id.clone(),
                scope: r.scope.clone(),
                branch_choices: r.branch_choices.clone(),
                include_hidden: r.include_hidden,
            },
            agent,
        )?);
        self.find_views.lock().put(
            key,
            CachedFindView {
                snapshot: Arc::clone(snapshot),
                view: Arc::clone(&view),
            },
        );
        Ok(view)
    }

    /// Reads a persisted tool-output file (capped at `DETAIL_BYTES`), returning its lowercased
    /// contents from the byte-budgeted LRU when `(path, size, mtime_ns)` is unchanged.
    ///
    /// Preserves `O_NOFOLLOW | O_NONBLOCK` and regular-file checks. A single output larger than
    /// the cache budget is returned directly without evicting existing cache entries.
    pub(super) fn read_persisted_output(&self, path: &Path) -> Option<Arc<String>> {
        let md = std::fs::symlink_metadata(path).ok()?;
        if !md.is_file() {
            return None;
        }
        let key = PersistedOutputKey {
            path: path.to_path_buf(),
            size: md.len(),
            mtime_ns: scan::mtime_ns(&md),
        };
        if let Some(hit) = self.persisted_outputs.lock().get(&key) {
            return Some(hit);
        }
        let (text, _, size, mtime_ns) = assemble::content::read_capped_with_mtime(path).ok()?;
        let lowered = Arc::new(text.to_lowercase());
        let actual_key = PersistedOutputKey {
            path: path.to_path_buf(),
            size,
            mtime_ns,
        };
        self.persisted_outputs
            .lock()
            .put(actual_key, Arc::clone(&lowered));
        Some(lowered)
    }
}

// -------------------------------------------------------------------- caches

/// A tiny most-recently-used-first cache.
pub(super) struct Lru<K, V> {
    pub(super) cap: usize,
    pub(super) items: Vec<(K, V)>,
}

impl<K: PartialEq, V> Lru<K, V> {
    pub(super) fn new(cap: usize) -> Self {
        Lru {
            cap,
            items: Vec::new(),
        }
    }

    pub(super) fn get(&mut self, k: &K) -> Option<&V> {
        let i = self.items.iter().position(|(key, _)| key == k)?;
        self.items[..=i].rotate_right(1);
        Some(&self.items[0].1)
    }

    pub(super) fn take(&mut self, k: &K) -> Option<V> {
        let i = self.items.iter().position(|(key, _)| key == k)?;
        Some(self.items.remove(i).1)
    }

    pub(super) fn put(&mut self, k: K, v: V) {
        self.items.retain(|(key, _)| *key != k);
        self.items.insert(0, (k, v));
        self.items.truncate(self.cap);
    }

    /// Keeps `v` only if there is room: it evicts nothing (a sync warming the cache with the
    /// sessions it parsed must not push out the ones being read).
    pub(super) fn put_cold(&mut self, k: K, v: V) {
        self.items.retain(|(key, _)| *key != k);
        if self.items.len() < self.cap {
            self.items.push((k, v));
        }
    }
}

/// Cache key for a pre-built [`SearchableView`].
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FindViewKey {
    pub(super) session_id: String,
    pub(super) scope: TranscriptScope,
    pub(super) branch_choices: Vec<BranchChoice>,
    pub(super) include_hidden: bool,
}

/// Cached [`SearchableView`] paired with the assembly snapshot token it was built from.
pub(super) struct CachedFindView {
    pub(super) snapshot: Arc<()>,
    pub(super) view: Arc<SearchableView>,
}

/// Cache key for a lowercased persisted tool output file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PersistedOutputKey {
    pub(super) path: PathBuf,
    pub(super) size: u64,
    pub(super) mtime_ns: i64,
}

/// Bounded, byte-budgeted LRU cache for lowercased persisted tool output text.
pub(super) struct PersistedOutputCache {
    max_bytes: usize,
    total_bytes: usize,
    /// Most-recently-used first.
    items: Vec<(PersistedOutputKey, Arc<String>)>,
}

impl PersistedOutputCache {
    pub(super) fn new(max_bytes: usize) -> Self {
        PersistedOutputCache {
            max_bytes,
            total_bytes: 0,
            items: Vec::new(),
        }
    }

    pub(super) fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[cfg(test)]
    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn get(&mut self, key: &PersistedOutputKey) -> Option<Arc<String>> {
        let i = self.items.iter().position(|(k, _)| k == key)?;
        self.items[..=i].rotate_right(1);
        Some(Arc::clone(&self.items[0].1))
    }

    /// Inserts `text` under `key`, evicting least-recently-used entries to stay within `max_bytes`.
    /// Returns `false` without evicting anything if `text.len() > max_bytes`.
    pub(super) fn put(&mut self, key: PersistedOutputKey, text: Arc<String>) -> bool {
        let bytes = text.len();
        if bytes > self.max_bytes {
            return false;
        }
        let mut i = 0;
        while i < self.items.len() {
            if self.items[i].0.path == key.path {
                let (_, removed) = self.items.remove(i);
                self.total_bytes -= removed.len();
            } else {
                i += 1;
            }
        }
        while self.total_bytes + bytes > self.max_bytes {
            let Some((_, evicted)) = self.items.pop() else {
                break;
            };
            self.total_bytes -= evicted.len();
        }
        self.items.insert(0, (key, text));
        self.total_bytes += bytes;
        true
    }
}

/// Parse state of one cached file (extended in place while a Claude Code file only grows).
#[derive(Clone, Debug)]
pub(super) struct FileState {
    pub(super) path: PathBuf,
    pub(super) dev: u64,
    pub(super) ino: u64,
    /// Absolute offset just past the last consumed `\n`.
    pub(super) consumed: u64,
    /// `\n` count in `[0, consumed)` (absolute line numbers of appended records).
    pub(super) lines: u32,
    pub(super) failed: u32,
    pub(super) first_error: Option<String>,
    /// First ≤ [`HEAD_LEN`] bytes, to detect an in-place rewrite.
    pub(super) head: Vec<u8>,
}

impl FileState {
    /// Same file (dev, ino, head bytes) that has not shrunk below what was parsed.
    pub(super) fn matches(&self, f: &ScannedFile) -> bool {
        self.dev == f.dev
            && self.ino == f.ino
            && f.size >= self.consumed
            && read_head(&f.path, self.head.len()).is_ok_and(|h| h == self.head)
    }
}

pub(super) enum Body {
    Files(Vec<LoadedFile>),
    Assembled(Box<AssembledSession>, Arc<()>),
}

/// Parsed main files of a session, optionally assembled.
pub(super) struct CachedSession {
    /// Parallel to the main files.
    pub(super) states: Vec<FileState>,
    pub(super) body: Body,
}

impl CachedSession {
    pub(super) fn assembled_revision(&self) -> Option<f64> {
        match &self.body {
            Body::Assembled(a, _) => Some(a.revision),
            Body::Files(_) => None,
        }
    }

    pub(super) fn into_parts(self) -> (Vec<FileState>, Vec<LoadedFile>) {
        let files = match self.body {
            Body::Files(f) => f,
            Body::Assembled(mut a, _) => std::mem::take(&mut a.main_files),
        };
        (self.states, files)
    }
}

pub(super) struct SessionCtx {
    /// Largest first.
    pub(super) main: Vec<ScannedFile>,
    pub(super) session_dir: PathBuf,
    /// Directories of the Sessions this one carries on (see `AssembledSession::inherited_dirs`).
    pub(super) inherited_dirs: Vec<PathBuf>,
    pub(super) listing: SessionDirListing,
    pub(super) revision: f64,
}

/// FNV-1a over (path, size, mtime) of a session's files, as an exact f64 (53 bits).
pub(super) struct Fnv(u64);

impl Fnv {
    pub(super) fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    pub(super) fn bytes(&mut self, b: &[u8]) {
        for x in b {
            self.0 ^= u64::from(*x);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    pub(super) fn file(&mut self, path: &Path, size: u64, mtime_ns: i64) {
        self.bytes(path.as_os_str().as_encoded_bytes());
        self.bytes(&size.to_le_bytes());
        self.bytes(&mtime_ns.to_le_bytes());
    }

    pub(super) fn revision(&self) -> f64 {
        (self.0 & ((1u64 << 53) - 1)) as f64
    }
}

// -------------------------------------------------------------------- file reading

/// Reads `[from, EOF)` and parses its complete lines; also returns the `\n` count consumed.
pub(super) fn read_chunk(path: &Path, from: u64) -> io::Result<(ParsedChunk, u32)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len <= from {
        return Ok((
            ParsedChunk {
                consumed_to: from,
                ..ParsedChunk::default()
            },
            0,
        ));
    }
    file.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::with_capacity((len - from) as usize);
    file.read_to_end(&mut buf)?;
    let chunk = parse_bytes(&buf, from);
    let consumed = (chunk.consumed_to - from) as usize;
    let newlines = memchr::memchr_iter(b'\n', &buf[..consumed]).count() as u32;
    Ok((chunk, newlines))
}

/// First ≤ [`HEAD_LEN`] bytes.
pub(super) fn read_head(path: &Path, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(len);
    File::open(path)?.take(len as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

pub(super) fn read_text(path: &Path) -> Option<String> {
    let mut s = String::new();
    File::open(path).ok()?.read_to_string(&mut s).ok()?;
    Some(s)
}

pub(super) fn load_fresh(f: &ScannedFile) -> io::Result<(FileState, LoadedFile)> {
    let head = read_head(&f.path, HEAD_LEN)?;
    match f.source {
        FileSource::Claude => {
            let (chunk, lines) = read_chunk(&f.path, 0)?;
            Ok((
                FileState {
                    path: f.path.clone(),
                    dev: f.dev,
                    ino: f.ino,
                    consumed: chunk.consumed_to,
                    lines,
                    failed: chunk.failed,
                    first_error: chunk.first_error,
                    head,
                },
                LoadedFile {
                    path: f.path.clone(),
                    role: f.role,
                    agent_id: f.agent_id.clone(),
                    records: chunk.records,
                },
            ))
        }
        FileSource::Agy => {
            let parsed = transcript::agy::read(&f.path)?;
            let adapted = transcript::agy::adapt(&f.session_id, &parsed);
            Ok((
                FileState {
                    path: f.path.clone(),
                    dev: f.dev,
                    ino: f.ino,
                    consumed: parsed.consumed_to,
                    lines: parsed.lines,
                    failed: parsed.failed,
                    first_error: parsed.first_error,
                    head,
                },
                LoadedFile {
                    path: f.path.clone(),
                    role: f.role,
                    agent_id: None,
                    records: adapted.records,
                },
            ))
        }
        FileSource::Codex | FileSource::Pi => {
            let (chunk, lines) = if f.source == FileSource::Codex {
                transcript::codex::read(&f.path, &f.session_id)?
            } else {
                transcript::pi::read(&f.path, &f.session_id)?
            };
            Ok((
                FileState {
                    path: f.path.clone(),
                    dev: f.dev,
                    ino: f.ino,
                    consumed: chunk.consumed_to,
                    lines,
                    failed: chunk.failed,
                    first_error: chunk.first_error,
                    head,
                },
                LoadedFile {
                    path: f.path.clone(),
                    role: f.role,
                    agent_id: None,
                    records: chunk.records,
                },
            ))
        }
    }
}

/// Appends records written since `st.consumed`.
pub(super) fn extend_loaded(st: &mut FileState, lf: &mut LoadedFile) -> io::Result<()> {
    let (chunk, lines) = read_chunk(&st.path, st.consumed)?;
    let base = st.lines;
    lf.records.extend(chunk.records.into_iter().map(|mut r| {
        r.line_no += base;
        r
    }));
    st.lines += lines;
    st.failed += chunk.failed;
    if st.first_error.is_none() {
        st.first_error = chunk.first_error;
    }
    st.consumed = chunk.consumed_to;
    if st.head.len() < HEAD_LEN {
        st.head = read_head(&st.path, HEAD_LEN)?;
    }
    Ok(())
}

pub(super) type CachedFiles = HashMap<PathBuf, (FileState, LoadedFile)>;

pub(super) fn cached_files(cached: Option<(Vec<FileState>, Vec<LoadedFile>)>) -> CachedFiles {
    cached
        .map(|(s, f)| {
            s.into_iter()
                .zip(f)
                .map(|(s, f)| (s.path.clone(), (s, f)))
                .collect()
        })
        .unwrap_or_default()
}

/// Parses `f`, extending its cached parse when a Claude Code file only grew.
/// Other agents' files are always re-read in full: an earlier agy `step_index` can be overwritten
/// later in the file, and a codex or pi file is adapted as a whole (results pair with earlier calls).
pub(super) fn load_one(
    f: &ScannedFile,
    cached: Option<(FileState, LoadedFile)>,
) -> io::Result<(FileState, LoadedFile)> {
    if f.source != FileSource::Claude {
        return load_fresh(f);
    }
    match cached {
        Some((mut st, mut lf)) if st.matches(f) => {
            extend_loaded(&mut st, &mut lf)?;
            Ok((st, lf))
        }
        _ => load_fresh(f),
    }
}

/// Parsed main files (in `main` order), reusing and extending cached ones.
pub(super) fn load_main(
    main: &[ScannedFile],
    cached: Option<(Vec<FileState>, Vec<LoadedFile>)>,
) -> io::Result<(Vec<FileState>, Vec<LoadedFile>)> {
    let mut old = cached_files(cached);
    let mut states = Vec::with_capacity(main.len());
    let mut files = Vec::with_capacity(main.len());
    for f in main {
        let (st, lf) = load_one(f, old.remove(&f.path))?;
        states.push(st);
        files.push(lf);
    }
    Ok((states, files))
}

pub(super) fn sort_main(main: &mut [ScannedFile]) {
    main.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
}

pub(super) fn workflow_entry<'a>(
    map: &'a mut BTreeMap<String, WorkflowFiles>,
    run_id: &str,
) -> &'a mut WorkflowFiles {
    map.entry(run_id.to_owned())
        .or_insert_with(|| WorkflowFiles {
            run_id: run_id.to_owned(),
            workflow_json: None,
            journal_jsonl: None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_keeps_most_recent() {
        let mut l = Lru::new(2);
        l.put(1, "a");
        l.put(2, "b");
        l.put(3, "c");
        assert_eq!(l.take(&1), None);
        assert_eq!(l.take(&3), Some("c"));
    }

    #[test]
    fn lru_cold_put_evicts_nothing() {
        let mut l = Lru::new(2);
        l.put_cold(1, "a");
        l.put(2, "b");
        l.put_cold(3, "c");
        assert_eq!(l.take(&3), None);
        assert_eq!(l.take(&2), Some("b"));
        assert_eq!(l.take(&1), Some("a"));
    }

    #[test]
    fn persisted_output_cache_enforces_byte_budget_lru_and_oversized_fallback() {
        let key = |name: &str, size: u64, mtime_ns: i64| PersistedOutputKey {
            path: PathBuf::from(format!("/tmp/{name}")),
            size,
            mtime_ns,
        };
        let mut cache = PersistedOutputCache::new(10);
        let k1 = key("a.txt", 4, 1);
        let k2 = key("b.txt", 4, 1);
        let k3 = key("c.txt", 4, 1);

        assert!(cache.put(k1.clone(), Arc::new("aaaa".to_owned())));
        assert!(cache.put(k2.clone(), Arc::new("bbbb".to_owned())));
        assert_eq!(cache.total_bytes(), 8);
        assert_eq!(cache.len(), 2);

        // Touch k1 so k2 becomes least-recently-used.
        assert_eq!(cache.get(&k1).as_deref().map(String::as_str), Some("aaaa"));

        // Inserting k3 (4 bytes) exceeds 10 bytes (8 + 4 > 10), so k2 is evicted.
        assert!(cache.put(k3.clone(), Arc::new("cccc".to_owned())));
        assert_eq!(cache.total_bytes(), 8);
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k3).is_some());

        // Updating k1's mtime_ns replaces its previous revision without leaking bytes.
        let k1_v2 = key("a.txt", 5, 2);
        assert!(cache.put(k1_v2.clone(), Arc::new("aaaaa".to_owned())));
        assert_eq!(cache.total_bytes(), 9);
        assert!(cache.get(&k1).is_none());
        assert_eq!(
            cache.get(&k1_v2).as_deref().map(String::as_str),
            Some("aaaaa")
        );

        // A single entry exceeding max_bytes is not cached and does NOT evict existing entries.
        let k_big = key("huge.txt", 11, 1);
        assert!(!cache.put(k_big.clone(), Arc::new("x".repeat(11))));
        assert_eq!(cache.total_bytes(), 9);
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&k1_v2).is_some());
        assert!(cache.get(&k3).is_some());
    }

    #[test]
    fn agy_load_one_rereads_in_full() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("transcript_full.jsonl");
        let initial = concat!(
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-27T00:00:00Z","content":"<USER_REQUEST>first prompt</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-27T00:00:01Z","content":"hi","tool_calls":[{"name":"mcp_haa_report","args":{"status":"done"}},{"name":"brand_new_tool","args":{}}]}"#,
            "\n",
        );
        std::fs::write(&path, initial).unwrap();
        let make_scanned = || {
            let md = std::fs::metadata(&path).unwrap();
            ScannedFile {
                path: path.clone(),
                dev: md.dev(),
                ino: md.ino(),
                size: md.size(),
                mtime_ns: scan::mtime_ns(&md),
                source: FileSource::Agy,
                role: FileRole::Main,
                session_id: "agy-conv-1".to_owned(),
                agent_id: None,
                workflow_run_id: None,
            }
        };

        let (st1, lf1) = load_one(&make_scanned(), None).unwrap();
        assert_eq!(lf1.records.len(), 2);
        // Append a line overriding step_index 0: agy must re-read in full to replace the earlier record.
        let appended = format!(
            "{initial}{}\n",
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-27T00:00:00Z","content":"<USER_REQUEST>revised prompt</USER_REQUEST>"}"#
        );
        std::fs::write(&path, appended).unwrap();
        let (st2, lf2) = load_one(&make_scanned(), Some((st1, lf1))).unwrap();
        assert_eq!(lf2.records.len(), 2);
        assert_eq!(
            transcript::assemble::prompt::user_text(&lf2.records[0].entry),
            "revised prompt"
        );
        assert_eq!(st2.lines, 3);
    }
}
