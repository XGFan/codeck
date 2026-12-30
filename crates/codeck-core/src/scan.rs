//! Filesystem discovery under `<root>/projects`: symlink / (dev, ino) dedupe and
//! path → (session, role, agent) mapping. Only `agent-*.jsonl` count as agent transcripts.
//!
//! Layout (per project dir, i.e. each child of `<root>/projects`, symlinks followed): `<sid>.jsonl`
//! is the main file; `<sid>/` holds the agent and sidecar files of [`transcript::layout`].
//!
//! Everything else (`tool-results/`, `memory/`, …) is ignored. Directories and files are visited
//! once per realpath and (dev, ino), so a symlinked project dir or a hard link adds nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::model::FileRole;
use crate::paths::projects_dir;
use transcript::layout::{self, AgentFile};

/// Which agent's data root a transcript file comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FileSource {
    #[default]
    Claude,
    Agy,
    /// A haa Worker's codex rollout (`transcript::codex`): read by Session id for display, never indexed.
    Codex,
    /// A haa Worker's pi session (`transcript::pi`): read by Session id for display, never indexed.
    Pi,
}

/// A transcript file (main or agent), identified by realpath.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedFile {
    /// Canonical path (realpath).
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: i64,
    pub source: FileSource,
    pub role: FileRole,
    pub session_id: String,
    /// File stem without `agent-`; `None` for main files.
    pub agent_id: Option<String>,
    /// `<runId>` for workflow agents.
    pub workflow_run_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarKind {
    /// `agent-<id>.meta.json`.
    AgentMeta {
        agent_id: String,
        role: FileRole,
        workflow_run_id: Option<String>,
    },
    /// `<sid>/workflows/<runId>.json`.
    WorkflowJson { run_id: String },
    /// `<sid>/subagents/workflows/<runId>/journal.jsonl`.
    Journal { run_id: String },
}

/// A non-transcript file that assembly reads (tracked for change detection and revisions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidecarFile {
    pub path: PathBuf,
    pub session_id: String,
    pub kind: SidecarKind,
    pub size: u64,
    pub mtime_ns: i64,
}

#[derive(Clone, Debug, Default)]
pub struct ScanResult {
    pub files: Vec<ScannedFile>,
    pub sidecars: Vec<SidecarFile>,
}

/// Files of one session dir (`<project dir>/<sid>/`).
#[derive(Clone, Debug, Default)]
pub struct SessionDirListing {
    pub agent_files: Vec<ScannedFile>,
    pub sidecars: Vec<SidecarFile>,
}

/// `st_mtime` in nanoseconds.
pub fn mtime_ns(md: &Metadata) -> i64 {
    md.mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(md.mtime_nsec())
}

/// Walks `<root>/projects`. Missing or unreadable entries are skipped.
pub fn scan_root(root: &Path) -> ScanResult {
    let mut out = ScanResult::default();
    let mut seen_files: HashSet<(u64, u64)> = HashSet::new();
    for dir in project_dirs(root) {
        scan_project_dir(&dir, &mut seen_files, &mut out);
    }
    out
}

/// [`scan_root`] limited to the sessions `sids`: their main files and session dirs in every
/// project dir (a session's files may sit in more than one).
///
/// The (dev, ino) dedupe sees only these sessions' files: a file hard-linked into another
/// session, which [`scan_root`] keeps only once (for whichever comes first), is kept here.
pub fn scan_sessions(root: &Path, sids: &BTreeSet<String>) -> ScanResult {
    scan_sessions_in_dirs(root, sids, &BTreeMap::new())
}

/// Like [`scan_sessions`], but restricts each session to its candidate project directories when
/// present (non-empty) in `dir_hints`. Any session in `sids` without candidate directories falls
/// back to scanning all [`project_dirs`] under `root`.
pub fn scan_sessions_in_dirs(
    root: &Path,
    sids: &BTreeSet<String>,
    dir_hints: &BTreeMap<String, BTreeSet<PathBuf>>,
) -> ScanResult {
    if sids.is_empty() {
        return ScanResult::default();
    }
    let mut out = ScanResult::default();
    let mut seen_files: HashSet<(u64, u64)> = HashSet::new();
    scan_claude_sessions_in_dirs(root, sids, dir_hints, &mut seen_files, &mut out);
    out
}

fn scan_claude_sessions_in_dirs(
    root: &Path,
    sids: &BTreeSet<String>,
    dir_hints: &BTreeMap<String, BTreeSet<PathBuf>>,
    seen_files: &mut HashSet<(u64, u64)>,
    out: &mut ScanResult,
) {
    let mut unhinted: Vec<&str> = Vec::new();
    let mut hinted: Vec<(&str, &BTreeSet<PathBuf>)> = Vec::new();
    for sid in sids {
        match dir_hints.get(sid) {
            Some(dirs) if !dirs.is_empty() => hinted.push((sid.as_str(), dirs)),
            _ => unhinted.push(sid.as_str()),
        }
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut dir_idx: HashMap<(u64, u64), usize> = HashMap::new();
    let mut dir_sids: Vec<BTreeSet<&str>> = Vec::new();

    if !unhinted.is_empty() {
        for (real, dev, ino) in project_dirs_with_ids(root) {
            let idx = dirs.len();
            dirs.push(real);
            dir_idx.insert((dev, ino), idx);
            dir_sids.push(unhinted.iter().copied().collect());
        }
    }

    if !hinted.is_empty() {
        let mut unique_candidates: BTreeSet<&Path> = BTreeSet::new();
        for (_, candidates) in &hinted {
            for c in *candidates {
                unique_candidates.insert(c.as_path());
            }
        }
        let mut resolved: HashMap<&Path, usize> = HashMap::new();
        for candidate in unique_candidates {
            let Ok(real) = fs::canonicalize(candidate) else {
                continue;
            };
            let Ok(md) = fs::metadata(&real) else {
                continue;
            };
            if !md.is_dir() {
                continue;
            }
            let idx = *dir_idx.entry((md.dev(), md.ino())).or_insert_with(|| {
                let idx = dirs.len();
                dirs.push(real);
                dir_sids.push(BTreeSet::new());
                idx
            });
            resolved.insert(candidate, idx);
        }
        for (sid, candidates) in hinted {
            for c in candidates {
                if let Some(&idx) = resolved.get(c.as_path()) {
                    dir_sids[idx].insert(sid);
                }
            }
        }
    }

    for (dir, sids) in dirs.iter().zip(dir_sids) {
        // The order of `scan_project_dir` (sorted names: `<sid>/` before `<sid>.jsonl`).
        for sid in sids {
            let session_dir = dir.join(sid);
            if fs::metadata(&session_dir).is_ok_and(|m| m.is_dir()) {
                let listing = list_session_dir(&session_dir, sid, seen_files);
                out.files.extend(listing.agent_files);
                out.sidecars.extend(listing.sidecars);
            }
            let main = dir.join(format!("{sid}.jsonl"));
            let Ok((real, md)) = project_entry(main) else {
                continue;
            };
            if md.is_file() && seen_files.insert((md.dev(), md.ino())) {
                out.files.push(scanned(
                    real,
                    &md,
                    FileSource::Claude,
                    FileRole::Main,
                    sid,
                    None,
                    None,
                ));
            }
        }
    }
}

/// Realpaths of the project dirs under `<root>/projects`, each directory once.
fn project_dirs(root: &Path) -> Vec<PathBuf> {
    project_dirs_with_ids(root)
        .into_iter()
        .map(|(real, _, _)| real)
        .collect()
}

/// Realpaths and `(dev, ino)` of the project dirs under `<root>/projects`, each directory once.
fn project_dirs_with_ids(root: &Path) -> Vec<(PathBuf, u64, u64)> {
    let Ok(entries) = read_dir_sorted(&projects_dir(root)) else {
        return Vec::new();
    };
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    entries
        .into_iter()
        .filter_map(|entry| {
            let real = fs::canonicalize(&entry).ok()?;
            let md = fs::metadata(&real).ok()?;
            let id = (md.dev(), md.ino());
            (md.is_dir() && seen.insert(id)).then_some((real, id.0, id.1))
        })
        .collect()
}

/// Entries directly below a canonical Project directory already have canonical paths unless
/// that final component is a symlink. Follow links as before, including inode deduplication.
fn project_entry(path: PathBuf) -> std::io::Result<(PathBuf, Metadata)> {
    let md = fs::symlink_metadata(&path)?;
    if md.file_type().is_symlink() {
        let md = fs::metadata(&path)?;
        Ok((fs::canonicalize(&path).unwrap_or(path), md))
    } else {
        Ok((path, md))
    }
}

fn scan_project_dir(dir: &Path, seen: &mut HashSet<(u64, u64)>, out: &mut ScanResult) {
    let Ok(entries) = read_dir_sorted(dir) else {
        return;
    };
    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok((real, md)) = project_entry(path.clone()) else {
            continue;
        };
        if md.is_file() {
            let Some(sid) = name.strip_suffix(".jsonl") else {
                continue;
            };
            if !seen.insert((md.dev(), md.ino())) {
                continue;
            }
            out.files.push(scanned(
                real,
                &md,
                FileSource::Claude,
                FileRole::Main,
                sid,
                None,
                None,
            ));
        } else if md.is_dir() {
            let listing = list_session_dir(&path, name, seen);
            out.files.extend(listing.agent_files);
            out.sidecars.extend(listing.sidecars);
        }
    }
}

/// Lists the agent transcripts and sidecars of `<project dir>/<session_id>/`, deduplicating
/// files through `seen` (dev, ino).
pub fn list_session_dir(
    session_dir: &Path,
    session_id: &str,
    seen: &mut HashSet<(u64, u64)>,
) -> SessionDirListing {
    let mut out = SessionDirListing::default();
    collect_agents(
        &layout::subagents_dir(session_dir),
        session_id,
        FileRole::Subagent,
        None,
        seen,
        &mut out,
    );
    if let Ok(runs) = read_dir_sorted(&layout::workflow_agents_dir(session_dir)) {
        for run_dir in runs {
            if !run_dir.is_dir() {
                continue;
            }
            let Some(run_id) = run_dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let run_id = run_id.to_owned();
            collect_agents(
                &run_dir,
                session_id,
                FileRole::WorkflowSubagent,
                Some(&run_id),
                seen,
                &mut out,
            );
            let journal = run_dir.join(layout::JOURNAL);
            if let Some(sc) = sidecar(&journal, session_id, SidecarKind::Journal { run_id }, seen) {
                out.sidecars.push(sc);
            }
        }
    }
    if let Ok(wfs) = read_dir_sorted(&layout::workflows_dir(session_dir)) {
        for p in wfs {
            let Some(run_id) = p
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(layout::workflow_json_run)
            else {
                continue;
            };
            let kind = SidecarKind::WorkflowJson {
                run_id: run_id.to_owned(),
            };
            if let Some(sc) = sidecar(&p, session_id, kind, seen) {
                out.sidecars.push(sc);
            }
        }
    }
    out
}

/// The session whose directory holds an agent file (`<project dir>/<sid>/subagents/…`).
pub fn session_of_agent_path(path: &Path) -> Option<String> {
    let subagents = path
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == "subagents"))?;
    Some(subagents.parent()?.file_name()?.to_str()?.to_owned())
}

/// Gives a session the agent transcripts and sidecars of the sessions it supersedes that it lacks
/// (`adopt`: superseded session → the session carrying it on, nearest first). Moving a Session to
/// the background copies its conversation into the new one but leaves `subagents/`, `workflows/`
/// and `tool-results/` behind, so the copied Agent and Workflow calls are linked, indexed and
/// billed through the new session. A Subagent Run or Workflow Run the new session has itself keeps
/// its own files; among several superseded sessions the nearest (earliest in `adopt`) wins.
pub fn adopt(files: &mut [ScannedFile], sidecars: &mut [SidecarFile], adopt: &[(String, String)]) {
    if adopt.is_empty() {
        return;
    }
    fn file_key(f: &ScannedFile) -> Option<String> {
        (f.role != FileRole::Main)
            .then(|| f.agent_id.as_ref().map(|a| format!("agent:{a}")))
            .flatten()
    }
    fn sidecar_key(s: &SidecarFile) -> String {
        match &s.kind {
            SidecarKind::AgentMeta { agent_id, .. } => format!("agent:{agent_id}"),
            SidecarKind::WorkflowJson { run_id } | SidecarKind::Journal { run_id } => {
                format!("run:{run_id}")
            }
        }
    }
    // superseded session → (precedence, target); the target's own files rank before all.
    let rank: HashMap<&str, (usize, &str)> = adopt
        .iter()
        .enumerate()
        .map(|(i, (old, to))| (old.as_str(), (i + 1, to.as_str())))
        .collect();
    let targets: HashSet<&str> = adopt.iter().map(|(_, to)| to.as_str()).collect();
    // (target, key) → (precedence, session whose files provide it).
    let mut owner: HashMap<(String, String), (usize, String)> = HashMap::new();
    let keyed = files
        .iter()
        .filter_map(|f| Some((f.session_id.clone(), file_key(f)?)))
        .chain(
            sidecars
                .iter()
                .map(|s| (s.session_id.clone(), sidecar_key(s))),
        )
        .collect::<Vec<_>>();
    for (sid, key) in &keyed {
        let (r, to) = if targets.contains(sid.as_str()) {
            (0, sid.as_str())
        } else if let Some(&(r, to)) = rank.get(sid.as_str()) {
            (r, to)
        } else {
            continue;
        };
        let e = owner
            .entry((to.to_owned(), key.clone()))
            .or_insert_with(|| (r, sid.clone()));
        if r < e.0 {
            *e = (r, sid.clone());
        }
    }
    let take = |sid: &mut String, key: String| {
        if let Some(&(_, to)) = rank.get(sid.as_str())
            && owner.get(&(to.to_owned(), key)).map(|o| &o.1) == Some(sid)
        {
            *sid = to.to_owned();
        }
    };
    for f in files.iter_mut() {
        if let Some(key) = file_key(f) {
            take(&mut f.session_id, key);
        }
    }
    for s in sidecars.iter_mut() {
        let key = sidecar_key(s);
        take(&mut s.session_id, key);
    }
}

fn collect_agents(
    dir: &Path,
    session_id: &str,
    role: FileRole,
    run_id: Option<&str>,
    seen: &mut HashSet<(u64, u64)>,
    out: &mut SessionDirListing,
) {
    let Ok(entries) = read_dir_sorted(dir) else {
        return;
    };
    for p in entries {
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(file) = layout::agent_file(name) else {
            continue;
        };
        if let AgentFile::Meta(agent_id) = file {
            let kind = SidecarKind::AgentMeta {
                agent_id: agent_id.to_owned(),
                role,
                workflow_run_id: run_id.map(str::to_owned),
            };
            if let Some(sc) = sidecar(&p, session_id, kind, seen) {
                out.sidecars.push(sc);
            }
        } else if let AgentFile::Transcript(agent_id) = file {
            let Ok(md) = fs::metadata(&p) else {
                continue;
            };
            if !md.is_file() || !seen.insert((md.dev(), md.ino())) {
                continue;
            }
            let real = fs::canonicalize(&p).unwrap_or(p.clone());
            out.agent_files.push(scanned(
                real,
                &md,
                FileSource::Claude,
                role,
                session_id,
                Some(agent_id.to_owned()),
                run_id.map(str::to_owned),
            ));
        }
    }
}

fn sidecar(
    path: &Path,
    session_id: &str,
    kind: SidecarKind,
    seen: &mut HashSet<(u64, u64)>,
) -> Option<SidecarFile> {
    let md = fs::metadata(path).ok()?;
    if !md.is_file() || !seen.insert((md.dev(), md.ino())) {
        return None;
    }
    Some(SidecarFile {
        path: fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
        session_id: session_id.to_owned(),
        kind,
        size: md.size(),
        mtime_ns: mtime_ns(&md),
    })
}

fn scanned(
    path: PathBuf,
    md: &Metadata,
    source: FileSource,
    role: FileRole,
    session_id: &str,
    agent_id: Option<String>,
    workflow_run_id: Option<String>,
) -> ScannedFile {
    ScannedFile {
        path,
        dev: md.dev(),
        ino: md.ino(),
        size: md.size(),
        mtime_ns: mtime_ns(md),
        source,
        role,
        session_id: session_id.to_owned(),
        agent_id,
        workflow_run_id,
    }
}

fn read_dir_sorted(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    v.sort();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_layout_and_dedupes_symlinked_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let proj = root.join("projects/-p");
        let sid = "s1";
        fs::create_dir_all(proj.join(sid).join("subagents/workflows/wf1")).unwrap();
        fs::create_dir_all(proj.join(sid).join("workflows")).unwrap();
        fs::create_dir_all(proj.join(sid).join("tool-results")).unwrap();
        fs::write(proj.join("s1.jsonl"), "{}\n").unwrap();
        fs::write(proj.join(sid).join("subagents/agent-a1.jsonl"), "{}\n").unwrap();
        fs::write(proj.join(sid).join("subagents/agent-a1.meta.json"), "{}").unwrap();
        let wf = proj.join(sid).join("subagents/workflows/wf1");
        fs::write(wf.join("agent-w1.jsonl"), "{}\n").unwrap();
        fs::write(wf.join("journal.jsonl"), "{}\n").unwrap();
        fs::write(proj.join(sid).join("workflows/wf1.json"), "{}").unwrap();
        fs::write(proj.join(sid).join("tool-results/x.txt"), "x").unwrap();
        std::os::unix::fs::symlink("-p", root.join("projects/-q")).unwrap();

        let r = scan_root(root);
        let roles: Vec<_> = r
            .files
            .iter()
            .map(|f| (f.role, f.agent_id.clone(), f.workflow_run_id.clone()))
            .collect();
        assert_eq!(
            roles,
            vec![
                (FileRole::Subagent, Some("a1".into()), None),
                (
                    FileRole::WorkflowSubagent,
                    Some("w1".into()),
                    Some("wf1".into())
                ),
                (FileRole::Main, None, None),
            ]
        );
        assert!(r.files.iter().all(|f| f.session_id == "s1"));
        assert_eq!(r.sidecars.len(), 3);
    }

    #[test]
    fn direct_entries_and_linked_main_files_keep_canonical_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let projects = tmp.path().join("projects");
        let a = projects.join("-a");
        let b = projects.join("-b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let linked = tmp.path().join("external.jsonl");
        fs::write(&linked, "{}\n").unwrap();
        std::os::unix::fs::symlink(&linked, a.join("linked.jsonl")).unwrap();
        std::os::unix::fs::symlink(&linked, b.join("linked.jsonl")).unwrap();
        let direct = a.join("direct.jsonl");
        fs::write(&direct, "{}\n").unwrap();
        let expected = [
            direct.canonicalize().unwrap(),
            linked.canonicalize().unwrap(),
        ];
        for scan in [
            scan_root(tmp.path()),
            scan_sessions(
                tmp.path(),
                &BTreeSet::from(["direct".into(), "linked".into()]),
            ),
        ] {
            assert_eq!(
                scan.files.iter().map(|f| &f.path).collect::<Vec<_>>(),
                expected.iter().collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn adopt_takes_only_what_the_carrying_session_lacks() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("projects/-p");
        for (sid, agents) in [
            ("new", &["x"][..]),
            ("old", &["x", "y"]),
            ("older", &["y", "z"]),
        ] {
            fs::create_dir_all(proj.join(sid).join("subagents")).unwrap();
            fs::write(proj.join(format!("{sid}.jsonl")), "{}\n").unwrap();
            for a in agents {
                let dir = proj.join(sid).join("subagents");
                fs::write(dir.join(format!("agent-{a}.jsonl")), format!("{sid}{a}\n")).unwrap();
                fs::write(dir.join(format!("agent-{a}.meta.json")), sid).unwrap();
            }
        }
        let mut r = scan_root(tmp.path());
        let to_new = |s: &str| (s.to_owned(), "new".to_owned());
        // "older" is listed first (nearer), so it wins over "old" for a run both hold.
        adopt(
            &mut r.files,
            &mut r.sidecars,
            &[to_new("older"), to_new("old")],
        );
        let owner = |agent: &str| {
            let f = r
                .files
                .iter()
                .filter(|f| f.agent_id.as_deref() == Some(agent));
            let s = r.sidecars.iter().filter(
                |s| matches!(&s.kind, SidecarKind::AgentMeta { agent_id, .. } if agent_id == agent),
            );
            let mut v: Vec<(String, String)> = f
                .map(|f| (f.path.to_string_lossy().into_owned(), f.session_id.clone()))
                .chain(s.map(|s| (s.path.to_string_lossy().into_owned(), s.session_id.clone())))
                .map(|(p, sid)| (p.split("/-p/").nth(1).unwrap().to_owned(), sid))
                .collect();
            v.sort();
            v
        };
        let pair = |p: &str, s: &str| (p.to_owned(), s.to_owned());
        // The carrying session's own run stays its own; the old copy of it is left alone.
        assert_eq!(
            owner("x"),
            vec![
                pair("new/subagents/agent-x.jsonl", "new"),
                pair("new/subagents/agent-x.meta.json", "new"),
                pair("old/subagents/agent-x.jsonl", "old"),
                pair("old/subagents/agent-x.meta.json", "old"),
            ]
        );
        // Transcript and meta move together; of two superseded sessions the nearer one (listed
        // first, not first in scan order) wins.
        assert_eq!(
            owner("y"),
            vec![
                pair("old/subagents/agent-y.jsonl", "old"),
                pair("old/subagents/agent-y.meta.json", "old"),
                pair("older/subagents/agent-y.jsonl", "new"),
                pair("older/subagents/agent-y.meta.json", "new"),
            ]
        );
        assert_eq!(
            owner("z"),
            vec![
                pair("older/subagents/agent-z.jsonl", "new"),
                pair("older/subagents/agent-z.meta.json", "new"),
            ]
        );
    }

    #[test]
    fn scan_sessions_in_dirs_handles_split_session_and_symlink_dedupe() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let proj_a = root.join("projects/-a");
        let proj_b = root.join("projects/-b");
        let proj_c = root.join("projects/-c");
        fs::create_dir_all(proj_a.join("s1/subagents")).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        fs::create_dir_all(&proj_c).unwrap();
        fs::write(proj_a.join("s1.jsonl"), "{}\n").unwrap();
        fs::write(proj_a.join("s1/subagents/agent-a1.jsonl"), "{}\n").unwrap();
        fs::write(proj_b.join("s1.jsonl"), "{}\n").unwrap();
        // Decoy copy in an unhinted directory must not be visited when s1 is hinted.
        fs::write(proj_c.join("s1.jsonl"), "{}\n").unwrap();
        // Symlinked alias to -a.
        let link_a = root.join("projects/-a-link");
        std::os::unix::fs::symlink("-a", &link_a).unwrap();

        let sids = BTreeSet::from(["s1".to_owned()]);
        let hints = BTreeMap::from([(
            "s1".to_owned(),
            BTreeSet::from([proj_a.clone(), link_a, proj_b.clone()]),
        )]);
        let res = scan_sessions_in_dirs(root, &sids, &hints);
        let expected = vec![
            proj_a
                .join("s1/subagents/agent-a1.jsonl")
                .canonicalize()
                .unwrap(),
            proj_a.join("s1.jsonl").canonicalize().unwrap(),
            proj_b.join("s1.jsonl").canonicalize().unwrap(),
        ];
        assert_eq!(
            res.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn scan_sessions_in_dirs_falls_back_for_unhinted_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let proj_a = root.join("projects/-a");
        let proj_b = root.join("projects/-b");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        fs::write(proj_a.join("hinted.jsonl"), "{}\n").unwrap();
        fs::write(proj_b.join("unhinted.jsonl"), "{}\n").unwrap();

        let sids = BTreeSet::from(["hinted".to_owned(), "unhinted".to_owned()]);
        let hints = BTreeMap::from([("hinted".to_owned(), BTreeSet::from([proj_a.clone()]))]);
        let res = scan_sessions_in_dirs(root, &sids, &hints);
        let expected = vec![
            proj_a.join("hinted.jsonl").canonicalize().unwrap(),
            proj_b.join("unhinted.jsonl").canonicalize().unwrap(),
        ];
        assert_eq!(
            res.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn scan_sessions_in_dirs_does_not_enumerate_unrelated_project_dirs() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let projects = root.join("projects");
        for i in 0..120 {
            let dir = projects.join(format!("-p{i:03}"));
            fs::create_dir_all(&dir).unwrap();
            if i == 0 || i == 77 {
                fs::write(dir.join("s1.jsonl"), "{}\n").unwrap();
            }
        }
        // Remove read permission from `<root>/projects` (execute-only): `read_dir` fails with
        // EACCES while direct path traversal to hinted directories still succeeds.
        fs::set_permissions(&projects, fs::Permissions::from_mode(0o111)).unwrap();

        let sids = BTreeSet::from(["s1".to_owned()]);
        let hinted_dir = projects.join("-p000");
        let hints = BTreeMap::from([("s1".to_owned(), BTreeSet::from([hinted_dir.clone()]))]);
        let res = scan_sessions_in_dirs(root, &sids, &hints);

        // Restore permissions before asserting so tempdir cleanup always succeeds.
        fs::set_permissions(&projects, fs::Permissions::from_mode(0o755)).unwrap();

        let expected = vec![hinted_dir.join("s1.jsonl").canonicalize().unwrap()];
        assert_eq!(
            res.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
            expected
        );
    }
}
