//! Display caches: assembled Sessions and Subagent Run files kept parsed, validated by a
//! revision over every source and sidecar file, and extended in place on appends.

use std::borrow::Borrow;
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
        let cached = self.worker_paths.lock().get(sid).cloned();
        if let Some((path, source)) = cached {
            if let Ok(md) = std::fs::metadata(&path)
                && md.is_file()
            {
                return Some(scanned_worker_file(sid, path, source, &md));
            }
            self.worker_paths
                .lock()
                .remove_if(sid, |(cached_path, _)| *cached_path == path);
        }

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
        if !md.is_file() {
            return None;
        }
        self.worker_paths
            .lock()
            .put(sid.to_owned(), (path.clone(), source));
        Some(scanned_worker_file(sid, path, source, &md))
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

    pub(super) fn take(&mut self, k: &K) -> Option<V> {
        let i = self.items.iter().position(|(key, _)| key == k)?;
        Some(self.items.remove(i).1)
    }

    pub(super) fn get<Q>(&mut self, k: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: ?Sized + PartialEq,
    {
        let i = self.items.iter().position(|(key, _)| key.borrow() == k)?;
        if i > 0 {
            let item = self.items.remove(i);
            self.items.insert(0, item);
        }
        Some(&self.items[0].1)
    }

    pub(super) fn remove_if<Q>(&mut self, k: &Q, pred: impl FnOnce(&V) -> bool) -> bool
    where
        K: Borrow<Q>,
        Q: ?Sized + PartialEq,
    {
        let Some(i) = self.items.iter().position(|(key, _)| key.borrow() == k) else {
            return false;
        };
        if pred(&self.items[i].1) {
            self.items.remove(i);
            true
        } else {
            false
        }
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

fn scanned_worker_file(
    sid: &str,
    path: PathBuf,
    source: FileSource,
    md: &std::fs::Metadata,
) -> ScannedFile {
    ScannedFile {
        path,
        dev: md.dev(),
        ino: md.ino(),
        size: md.size(),
        mtime_ns: scan::mtime_ns(md),
        source,
        role: FileRole::Main,
        session_id: sid.to_owned(),
        agent_id: None,
        workflow_run_id: None,
    }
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

    fn test_engine(tmp: &Path) -> Engine {
        Engine::open(crate::EngineConfig {
            data_root: tmp.join("claude"),
            data_root_source: crate::model::DataRootSource::Settings,
            agy_root: tmp.join("agy"),
            codex_root: tmp.join("codex"),
            pi_root: tmp.join("pi"),
            haa_home: tmp.join("haa"),
            cache_dir: tmp.join("cache"),
        })
        .unwrap()
    }

    #[test]
    fn lru_get_promotes_and_remove_if_checks_predicate() {
        let mut l = Lru::new(2);
        l.put("a".to_owned(), 1);
        l.put("b".to_owned(), 2);
        assert_eq!(l.get("a"), Some(&1));
        // "a" was promoted to front, so inserting "c" evicts "b".
        l.put("c".to_owned(), 3);
        assert_eq!(l.get("b"), None);
        assert_eq!(l.get("a"), Some(&1));
        assert!(!l.remove_if("a", |&v| v == 99));
        assert_eq!(l.get("a"), Some(&1));
        assert!(l.remove_if("a", |&v| v == 1));
        assert_eq!(l.get("a"), None);
    }

    #[test]
    fn worker_path_cache_hits_without_rescanning_for_codex_and_pi() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = test_engine(tmp.path());

        // Codex worker in an older day directory.
        let codex_old_dir = tmp.path().join("codex/sessions/2026/01/01");
        std::fs::create_dir_all(&codex_old_dir).unwrap();
        let codex_old = codex_old_dir.join("rollout-2026-01-01T00-00-00-codex-1.jsonl");
        std::fs::write(&codex_old, "{}\n").unwrap();
        let codex_old_canon = std::fs::canonicalize(&codex_old).unwrap();

        let first = engine.raw_worker_file("codex-1").unwrap();
        assert_eq!(first.path, codex_old_canon);
        assert_eq!(first.source, FileSource::Codex);

        // Place a newer rollout with the same id that `codex::find_rollout` would prefer if it scanned.
        let codex_new_dir = tmp.path().join("codex/sessions/2026/12/31");
        std::fs::create_dir_all(&codex_new_dir).unwrap();
        let codex_new = codex_new_dir.join("rollout-2026-12-31T00-00-00-codex-1.jsonl");
        std::fs::write(&codex_new, "{}\n").unwrap();

        // Second lookup must hit the cached path without running a directory walk.
        let second = engine.raw_worker_file("codex-1").unwrap();
        assert_eq!(second.path, codex_old_canon);
        assert_eq!(second.source, FileSource::Codex);

        // Pi worker in a later project directory.
        let pi_dir_b = tmp.path().join("pi/sessions/proj-b");
        std::fs::create_dir_all(&pi_dir_b).unwrap();
        let pi_b = pi_dir_b.join("2026-01-01_pi-1.jsonl");
        std::fs::write(&pi_b, "{}\n").unwrap();
        let pi_b_canon = std::fs::canonicalize(&pi_b).unwrap();

        let first_pi = engine.raw_worker_file("pi-1").unwrap();
        assert_eq!(first_pi.path, pi_b_canon);
        assert_eq!(first_pi.source, FileSource::Pi);

        // Place an earlier-sorted project directory that `pi::find_session` would return first if it scanned.
        let pi_dir_a = tmp.path().join("pi/sessions/proj-a");
        std::fs::create_dir_all(&pi_dir_a).unwrap();
        let pi_a = pi_dir_a.join("2026-01-01_pi-1.jsonl");
        std::fs::write(&pi_a, "{}\n").unwrap();

        let second_pi = engine.raw_worker_file("pi-1").unwrap();
        assert_eq!(second_pi.path, pi_b_canon);
        assert_eq!(second_pi.source, FileSource::Pi);
    }

    #[test]
    fn worker_path_cache_invalidates_on_codex_archive_move() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = test_engine(tmp.path());

        let day_dir = tmp.path().join("codex/sessions/2026/05/10");
        std::fs::create_dir_all(&day_dir).unwrap();
        let live_path = day_dir.join("rollout-2026-05-10T10-00-00-codex-arch.jsonl");
        std::fs::write(&live_path, "{}\n").unwrap();
        let live_canon = std::fs::canonicalize(&live_path).unwrap();

        let first = engine.raw_worker_file("codex-arch").unwrap();
        assert_eq!(first.path, live_canon);
        assert_eq!(
            engine.worker_paths.lock().get("codex-arch"),
            Some(&(live_canon.clone(), FileSource::Codex))
        );

        // Simulate codex archiving and compressing the rollout into `archived_sessions/`.
        std::fs::remove_file(&live_path).unwrap();
        let archived_dir = tmp.path().join("codex/archived_sessions");
        std::fs::create_dir_all(&archived_dir).unwrap();
        let archived_path = archived_dir.join("rollout-2026-05-10T10-00-00-codex-arch.jsonl.zst");
        std::fs::write(&archived_path, b"compressed").unwrap();
        let archived_canon = std::fs::canonicalize(&archived_path).unwrap();

        let second = engine.raw_worker_file("codex-arch").unwrap();
        assert_eq!(second.path, archived_canon);
        assert_eq!(second.source, FileSource::Codex);
        assert_eq!(
            engine.worker_paths.lock().get("codex-arch"),
            Some(&(archived_canon, FileSource::Codex))
        );
    }

    #[test]
    fn worker_path_cache_evicts_deleted_and_does_not_cache_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = test_engine(tmp.path());

        // Missing worker is not cached, so a newly created file is found immediately.
        assert!(engine.raw_worker_file("pi-del").is_none());
        assert_eq!(engine.worker_paths.lock().get("pi-del"), None);

        let pi_dir = tmp.path().join("pi/sessions/proj-1");
        std::fs::create_dir_all(&pi_dir).unwrap();
        let pi_path = pi_dir.join("2026-05-10_pi-del.jsonl");
        std::fs::write(&pi_path, "{}\n").unwrap();
        let pi_canon = std::fs::canonicalize(&pi_path).unwrap();

        let found = engine.raw_worker_file("pi-del").unwrap();
        assert_eq!(found.path, pi_canon);
        assert_eq!(
            engine.worker_paths.lock().get("pi-del"),
            Some(&(pi_canon, FileSource::Pi))
        );

        // Deleting the file returns None and removes the stale entry from `worker_paths`.
        std::fs::remove_file(&pi_path).unwrap();
        assert!(engine.raw_worker_file("pi-del").is_none());
        assert_eq!(engine.worker_paths.lock().get("pi-del"), None);
    }

    #[test]
    fn worker_path_cache_evicts_non_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = test_engine(tmp.path());

        let pi_dir = tmp.path().join("pi/sessions/proj-1");
        std::fs::create_dir_all(&pi_dir).unwrap();
        let pi_path = pi_dir.join("2026-05-10_pi-dir.jsonl");
        std::fs::write(&pi_path, "{}\n").unwrap();

        assert!(engine.raw_worker_file("pi-dir").is_some());

        // Replace regular file with a directory at the same path.
        std::fs::remove_file(&pi_path).unwrap();
        std::fs::create_dir(&pi_path).unwrap();

        assert!(engine.raw_worker_file("pi-dir").is_none());
        assert_eq!(engine.worker_paths.lock().get("pi-dir"), None);
    }

    #[test]
    #[ignore = "synthetic 6-month tree benchmark; run with --release -- --ignored --nocapture"]
    fn worker_path_cache_benchmark_6_month_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let codex_sessions = tmp.path().join("codex/sessions");
        let codex_archived = tmp.path().join("codex/archived_sessions");
        let pi_sessions = tmp.path().join("pi/sessions");
        std::fs::create_dir_all(&codex_archived).unwrap();

        // 180 codex day directories with 1500 rollouts.
        let mut rollout_idx = 0usize;
        for day in 0..180usize {
            let month = 1 + (day / 30);
            let dom = 1 + (day % 30);
            let dir = codex_sessions.join(format!("2026/{month:02}/{dom:02}"));
            std::fs::create_dir_all(&dir).unwrap();
            let count = if day < 60 { 9 } else { 8 };
            for _ in 0..count {
                rollout_idx += 1;
                let file = dir.join(format!(
                    "rollout-2026-{month:02}-{dom:02}T00-00-00-codex-{rollout_idx:04}.jsonl"
                ));
                std::fs::write(&file, "").unwrap();
            }
        }
        assert_eq!(rollout_idx, 1500);

        // 200 archived codex rollouts.
        for i in 0..200usize {
            let file =
                codex_archived.join(format!("rollout-2025-12-01T00-00-00-arch-{i:04}.jsonl.zst"));
            std::fs::write(&file, "").unwrap();
        }

        // 40 pi project directories with 400 files; target worker is in the last directory.
        let target_sid = "pi-target-last";
        for p in 0..40usize {
            let dir = pi_sessions.join(format!("proj-{p:02}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..10usize {
                let name = if p == 39 && f == 9 {
                    format!("2026-06-30_{target_sid}.jsonl")
                } else {
                    format!("2026-06-30_pi-{p:02}-{f:02}.jsonl")
                };
                std::fs::write(dir.join(name), "{}\n").unwrap();
            }
        }

        let engine = test_engine(tmp.path());

        // Cold lookup (uncached full scan).
        let t0 = std::time::Instant::now();
        let cold = engine.raw_worker_file(target_sid).unwrap();
        let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(cold.source, FileSource::Pi);

        // 100 cached repeat lookups.
        let mut times_ms = Vec::with_capacity(100);
        for _ in 0..100 {
            let start = std::time::Instant::now();
            let hit = engine.raw_worker_file(target_sid).unwrap();
            times_ms.push(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(hit.path, cold.path);
        }
        times_ms.sort_by(f64::total_cmp);
        let median_ms = times_ms[times_ms.len() / 2];
        eprintln!("cold_ms={cold_ms:.3} cached_median_ms={median_ms:.5}");
        assert!(
            median_ms < 0.05,
            "expected cached median < 0.05 ms, got {median_ms:.5} ms"
        );
    }
}
