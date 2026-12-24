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
};
use transcript::parse::{ParsedChunk, parse_bytes};

use super::Engine;
use crate::error::{CoreError, CoreResult};
use crate::index::reader;
use crate::index::schema::HEAD_LEN;
use crate::model::{FileRole, TranscriptScope};
use crate::scan::{self, FileSource, ScannedFile, SessionDirListing, SidecarKind};

impl Engine {
    /// The Main Line set of a session, from its main files.
    /// Reuses (and extends) a cached parse of the session, so live appends stay cheap.
    pub(super) fn main_set_of(&self, sid: &str) -> CoreResult<HashSet<String>> {
        let ctx = self.session_ctx(sid)?;
        enum Lookup {
            Miss,
            Hit(Arc<CachedSession>),
            Stale(Arc<CachedSession>, u64),
        }
        let key = sid.to_owned();
        let lookup = {
            let mut cache = self.sessions.lock();
            if let Some(c) = cache.get_cloned(&key) {
                if c.assembled_revision() == Some(ctx.revision) {
                    Lookup::Hit(c)
                } else {
                    drop(c);
                    let old = cache.take(&key).expect("entry just found in session cache");
                    Lookup::Stale(old, cache.epoch())
                }
            } else {
                Lookup::Miss
            }
        };
        let (old, epoch) = match lookup {
            Lookup::Miss => {
                let (_, files) = load_main(&ctx.main, None)?;
                return Ok(assemble::tree::main_set(&assemble::build_skeleton(&files)));
            }
            Lookup::Hit(c) => {
                if let Body::Assembled(a, _) = &c.body {
                    return Ok(assemble::tree::main_set(&a.skeleton));
                }
                unreachable!("assembled_revision() == Some(_) implies Body::Assembled");
            }
            Lookup::Stale(old, epoch) => (old, epoch),
        };
        let prev = Arc::try_unwrap(old).ok().map(CachedSession::into_parts);
        let (states, files) = load_main(&ctx.main, prev)?;
        let set = assemble::tree::main_set(&assemble::build_skeleton(&files));
        let entry = Arc::new(CachedSession {
            states,
            body: Body::Files(files),
        });
        self.sessions.lock().put_if_current(key, entry, epoch);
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
        let key = sid.to_owned();
        let entry = {
            let (hit, stale, epoch) = {
                let mut cache = self.sessions.lock();
                if let Some(c) = cache.get_cloned(&key) {
                    if c.assembled_revision() == Some(ctx.revision) {
                        (Some(c), None, 0)
                    } else {
                        drop(c);
                        let old = cache.take(&key);
                        (None, old, cache.epoch())
                    }
                } else {
                    (None, None, cache.epoch())
                }
            };
            match hit {
                Some(c) => c,
                None => {
                    let prev = stale
                        .and_then(|c| Arc::try_unwrap(c).ok())
                        .map(CachedSession::into_parts);
                    let (states, files) = load_main(&ctx.main, prev)?;
                    // Only Claude Code Sessions have a sidecar directory.
                    let sidecar = if ctx.main.iter().all(|f| f.source != FileSource::Claude) {
                        SessionSidecar::default()
                    } else {
                        self.build_sidecar(sid, &ctx.listing)?
                    };
                    let mut a = assemble::assemble(sid, &ctx.session_dir, files, sidecar);
                    a.inherited_dirs = ctx.inherited_dirs.clone();
                    a.revision = ctx.revision;
                    let built = Arc::new(CachedSession {
                        states,
                        body: Body::Assembled(Box::new(a), Arc::new(())),
                    });
                    self.sessions
                        .lock()
                        .put_if_current(key, Arc::clone(&built), epoch);
                    built
                }
            }
        };
        let agent = match scope {
            TranscriptScope::Main => None,
            TranscriptScope::Subagent { agent_id } => Some(self.load_agent(sid, agent_id, &ctx)?),
        };
        match &entry.body {
            Body::Assembled(a, snapshot) => f(a, agent.as_deref().map(|(_, lf)| lf), snapshot),
            Body::Files(_) => Err(CoreError::Internal("Session 缓存状态异常".into())),
        }
    }

    fn load_agent(
        &self,
        sid: &str,
        agent_id: &str,
        ctx: &SessionCtx,
    ) -> CoreResult<Arc<(FileState, LoadedFile)>> {
        let Some(file) = ctx
            .listing
            .agent_files
            .iter()
            .find(|f| f.agent_id.as_deref() == Some(agent_id))
        else {
            return Err(CoreError::NotFound("该 Subagent".into()));
        };
        let key = (sid.to_owned(), agent_id.to_owned());
        let (cached, mut epoch) = {
            let mut cache = self.agents.lock();
            (cache.get_cloned(&key), cache.epoch())
        };
        let prev = match cached {
            Some(entry) => {
                if file.source == FileSource::Claude
                    && entry.0.matches(file)
                    && file.size == entry.0.consumed
                {
                    return Ok(entry);
                }
                let taken = {
                    let mut cache = self.agents.lock();
                    epoch = cache.epoch();
                    cache.take_if(&key, |v| Arc::ptr_eq(v, &entry))
                };
                drop(entry);
                taken.and_then(|arc| Arc::try_unwrap(arc).ok())
            }
            None => None,
        };
        let loaded = Arc::new(load_one(file, prev)?);
        self.agents
            .lock()
            .put_if_current(key, Arc::clone(&loaded), epoch);
        Ok(loaded)
    }
}

// -------------------------------------------------------------------- caches

/// A tiny most-recently-used-first cache.
pub(super) struct Lru<K, V> {
    pub(super) cap: usize,
    pub(super) items: Vec<(K, V)>,
    epoch: u64,
}

impl<K: PartialEq, V> Lru<K, V> {
    pub(super) fn new(cap: usize) -> Self {
        Lru {
            cap,
            items: Vec::new(),
            epoch: 0,
        }
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) fn bump_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub(super) fn clear(&mut self) {
        self.items.clear();
        self.bump_epoch();
    }

    pub(super) fn get_cloned(&mut self, k: &K) -> Option<V>
    where
        V: Clone,
    {
        let i = self.items.iter().position(|(key, _)| key == k)?;
        self.items[..=i].rotate_right(1);
        Some(self.items[0].1.clone())
    }

    pub(super) fn take(&mut self, k: &K) -> Option<V> {
        let i = self.items.iter().position(|(key, _)| key == k)?;
        Some(self.items.remove(i).1)
    }

    pub(super) fn take_if(&mut self, k: &K, pred: impl FnOnce(&V) -> bool) -> Option<V> {
        let i = self.items.iter().position(|(key, _)| key == k)?;
        if pred(&self.items[i].1) {
            Some(self.items.remove(i).1)
        } else {
            None
        }
    }

    pub(super) fn invalidate(&mut self, k: &K) -> Option<V> {
        self.bump_epoch();
        self.take(k)
    }

    pub(super) fn put(&mut self, k: K, v: V) {
        self.items.retain(|(key, _)| *key != k);
        self.items.insert(0, (k, v));
        self.items.truncate(self.cap);
    }

    /// Inserts `(k, v)` only if no invalidation/clear occurred since `expected_epoch`
    /// and no newer entry for `k` was inserted in the meantime.
    pub(super) fn put_if_current(&mut self, k: K, v: V, expected_epoch: u64) -> bool {
        if self.epoch != expected_epoch || self.items.iter().any(|(key, _)| key == &k) {
            return false;
        }
        self.put(k, v);
        true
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

/// Parsed subagent file cached alongside its incremental read state.
pub(super) type CachedAgent = (FileState, LoadedFile);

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
    fn lru_get_cloned_promotes_without_removing() {
        let mut l = Lru::new(3);
        let a = Arc::new("a");
        let b = Arc::new("b");
        let c = Arc::new("c");
        l.put(1, Arc::clone(&a));
        l.put(2, Arc::clone(&b));
        l.put(3, Arc::clone(&c));
        // Order is now [3, 2, 1]. Promoting 1 moves it to index 0: [1, 3, 2].
        let got = l.get_cloned(&1).unwrap();
        assert!(Arc::ptr_eq(&got, &a));
        let keys: Vec<i32> = l.items.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, vec![1, 3, 2]);
        // Subsequent get_cloned still finds it.
        let got2 = l.get_cloned(&1).unwrap();
        assert!(Arc::ptr_eq(&got2, &a));
        // Inserting a 4th item evicts the least-recently-used key (2), keeping 1 and 3.
        l.put(4, Arc::new("d"));
        let keys: Vec<i32> = l.items.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, vec![4, 1, 3]);
    }

    #[test]
    fn lru_put_if_current_guards_against_stale_writes_and_clears() {
        let mut l = Lru::new(4);
        let e0 = l.epoch();
        assert!(l.put_if_current("s1", "v1", e0));
        // A slower rebuild with the same epoch must not overwrite the newer entry for "s1".
        assert!(!l.put_if_current("s1", "stale", e0));
        assert_eq!(l.get_cloned(&"s1"), Some("v1"));

        // Invalidating bumps epoch and prevents reinsertion of a removed key.
        let e1 = l.epoch();
        assert_eq!(l.invalidate(&"s1"), Some("v1"));
        assert!(!l.put_if_current("s1", "reinserted", e1));
        assert_eq!(l.get_cloned(&"s1"), None);

        // Clearing (Engine::rebuild) bumps epoch and prevents stale reinsertion.
        let e2 = l.epoch();
        l.clear();
        assert!(!l.put_if_current("s2", "pre-rebuild", e2));
        assert!(l.items.is_empty());
    }

    fn make_test_engine(data_root: PathBuf, cache_dir: PathBuf) -> Engine {
        Engine::open(crate::engine::EngineConfig {
            data_root,
            data_root_source: crate::model::DataRootSource::Settings,
            agy_root: cache_dir.join("__agy"),
            codex_root: cache_dir.join("__haa").join("__codex"),
            pi_root: cache_dir.join("__haa").join("__pi"),
            haa_home: cache_dir.join("__haa"),
            cache_dir,
        })
        .unwrap()
    }

    #[test]
    fn concurrent_session_reads_share_snapshot_without_reparse() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subagents");
        let tmp = tempfile::tempdir().unwrap();
        let engine = Arc::new(make_test_engine(root, tmp.path().to_path_buf()));
        engine.scan_all(&|_| {}).unwrap();
        let sid = engine
            .list_sessions(&crate::model::SessionQuery::default())
            .unwrap()
            .into_iter()
            .next()
            .expect("fixture has at least one session")
            .id;

        // Warm the session cache and capture its assembly snapshot identity.
        let warm_snap = engine
            .with_session_snapshot(&sid, &TranscriptScope::Main, |_, _, snap| {
                Ok(Arc::clone(snap))
            })
            .unwrap();

        // Overlap 4 concurrent readers inside the callback via a barrier.
        // If Lru::take checkout returned, concurrent readers would miss the cache and
        // reassemble with a distinct Arc<()> snapshot pointer.
        let threads = 4;
        let barrier = Arc::new(std::sync::Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let engine = Arc::clone(&engine);
                let sid = sid.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    engine
                        .with_session_snapshot(&sid, &TranscriptScope::Main, |_, _, snap| {
                            barrier.wait();
                            Ok(Arc::clone(snap))
                        })
                        .unwrap()
                })
            })
            .collect();

        for h in handles {
            let snap = h.join().unwrap();
            assert!(
                Arc::ptr_eq(&snap, &warm_snap),
                "concurrent reader reassembled instead of sharing cached Arc snapshot"
            );
        }
    }

    #[test]
    fn concurrent_subagent_reads_share_cached_agent_without_reparse() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subagents");
        let tmp = tempfile::tempdir().unwrap();
        let engine = Arc::new(make_test_engine(root, tmp.path().to_path_buf()));
        engine.scan_all(&|_| {}).unwrap();
        let sessions = engine
            .list_sessions(&crate::model::SessionQuery::default())
            .unwrap();
        let (sid, agent_id) = sessions
            .into_iter()
            .find_map(|s| {
                let ctx = engine.session_ctx(&s.id).ok()?;
                ctx.listing
                    .agent_files
                    .iter()
                    .find_map(|f| f.agent_id.clone())
                    .map(|aid| (s.id, aid))
            })
            .expect("subagents fixture has a session with a subagent");
        let scope = TranscriptScope::Subagent {
            agent_id: agent_id.clone(),
        };

        let (warm_snap, warm_agent_ptr) = engine
            .with_session_snapshot(&sid, &scope, |_, agent, snap| {
                let ptr = agent.expect("subagent loaded") as *const LoadedFile as usize;
                Ok((Arc::clone(snap), ptr))
            })
            .unwrap();

        let threads = 4;
        let barrier = Arc::new(std::sync::Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let engine = Arc::clone(&engine);
                let sid = sid.clone();
                let scope = scope.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    engine
                        .with_session_snapshot(&sid, &scope, |_, agent, snap| {
                            barrier.wait();
                            let ptr = agent.expect("subagent loaded") as *const LoadedFile as usize;
                            Ok((Arc::clone(snap), ptr))
                        })
                        .unwrap()
                })
            })
            .collect();

        for h in handles {
            let (snap, ptr) = h.join().unwrap();
            assert!(Arc::ptr_eq(&snap, &warm_snap));
            assert_eq!(
                ptr, warm_agent_ptr,
                "concurrent subagent reader reparsed instead of sharing cached Arc"
            );
        }
    }

    #[test]
    fn append_sync_invalidation_and_rebuild_preserve_staleness_semantics() {
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("data");
        let cache_dir = tmp.path().join("cache");
        let proj = data_root.join("projects").join("-tmp-demo");
        std::fs::create_dir_all(&proj).unwrap();
        let sid = "11111111-1111-4111-8111-111111111111";
        let main_path = proj.join(format!("{sid}.jsonl"));

        let line1 = format!(
            r#"{{"type":"user","uuid":"u1","parentUuid":null,"sessionId":"{sid}","timestamp":"2026-01-01T00:00:00Z","cwd":"/tmp/demo","message":{{"role":"user","content":"hello"}}}}"#
        );
        let line2 = format!(
            r#"{{"type":"assistant","uuid":"a1","parentUuid":"u1","sessionId":"{sid}","timestamp":"2026-01-01T00:00:01Z","message":{{"id":"m1","role":"assistant","model":"claude-sonnet-4-5","content":[{{"type":"text","text":"world"}}],"usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
        );
        let line3 = format!(
            r#"{{"type":"user","uuid":"u2","parentUuid":"a1","sessionId":"{sid}","timestamp":"2026-01-01T00:00:02Z","cwd":"/tmp/demo","message":{{"role":"user","content":"follow up"}}}}"#
        );
        std::fs::write(&main_path, format!("{line1}\n")).unwrap();

        let engine = Arc::new(make_test_engine(data_root, cache_dir));
        engine.scan_all(&|_| {}).unwrap();

        // 1. Warm cache.
        let (snap1, count1) = engine
            .with_session_snapshot(sid, &TranscriptScope::Main, |s, _, snap| {
                Ok((Arc::clone(snap), s.main_files[0].records.len()))
            })
            .unwrap();
        assert_eq!(count1, 1);

        // 2. Unshared append extends incrementally and produces a fresh snapshot Arc<()>.
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&main_path)
                .unwrap();
            writeln!(f, "{line2}").unwrap();
        }
        let (snap2, count2) = engine
            .with_session_snapshot(sid, &TranscriptScope::Main, |s, _, snap| {
                Ok((Arc::clone(snap), s.main_files[0].records.len()))
            })
            .unwrap();
        assert_eq!(count2, 2);
        assert!(!Arc::ptr_eq(&snap1, &snap2));

        // 3. Shared append while another reader still holds snap2 falls back to fresh load cleanly.
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let reader_handle = {
            let engine = Arc::clone(&engine);
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                engine
                    .with_session_snapshot(sid, &TranscriptScope::Main, |s, _, snap| {
                        entered.wait();
                        release.wait();
                        Ok((Arc::clone(snap), s.main_files[0].records.len()))
                    })
                    .unwrap()
            })
        };
        entered.wait();
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&main_path)
                .unwrap();
            writeln!(f, "{line3}").unwrap();
        }
        let (snap3, count3) = engine
            .with_session_snapshot(sid, &TranscriptScope::Main, |s, _, snap| {
                Ok((Arc::clone(snap), s.main_files[0].records.len()))
            })
            .unwrap();
        release.wait();
        let (held_snap, held_count) = reader_handle.join().unwrap();
        assert!(Arc::ptr_eq(&held_snap, &snap2));
        assert_eq!(held_count, 2);
        assert_eq!(count3, 3);
        assert!(!Arc::ptr_eq(&snap2, &snap3));

        // 4. sync invalidation replaces Body::Assembled with Body::Files, forcing a new snapshot.
        engine.apply_changes(&[main_path]).unwrap();
        let snap4 = engine
            .with_session_snapshot(sid, &TranscriptScope::Main, |_, _, snap| {
                Ok(Arc::clone(snap))
            })
            .unwrap();
        assert!(!Arc::ptr_eq(&snap3, &snap4));

        // 5. Engine::rebuild clears both caches cleanly and produces a fresh snapshot afterwards.
        engine.rebuild(&|_| {}).unwrap();
        assert!(engine.agents.lock().items.is_empty());
        let snap5 = engine
            .with_session_snapshot(sid, &TranscriptScope::Main, |_, _, snap| {
                Ok(Arc::clone(snap))
            })
            .unwrap();
        assert!(!Arc::ptr_eq(&snap4, &snap5));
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
