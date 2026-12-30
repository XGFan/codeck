//! Index sync (phase 1): plan from the scan and the `files` rows, compute sessions in
//! parallel, write them batch by batch, then re-bill.

mod compute;
mod plan;
mod write;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use rayon::prelude::*;

use super::session_cache::CachedSession;
use super::{ChangeSet, Engine};
use crate::error::CoreResult;
use crate::index::{reader, writer};
use crate::model::{FileRole, IndexPhase, IndexStatus};
use crate::{project, scan};
use compute::{SessionWork, compute_session};
use plan::{SessionPlan, batches, diff_sidecars, plan_sync};
use write::{rebill_changed, session_exists, update_superseded, write_work};

/// Scope of an index sync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SyncScope {
    /// Scan the data root in full.
    Full,
    /// Scan only the specified Sessions, optionally narrowed to candidate project directories.
    Scoped {
        sessions: BTreeSet<String>,
        dir_hints: BTreeMap<String, BTreeSet<PathBuf>>,
    },
}

impl Engine {
    /// `scope`: what changed (a filesystem batch); the data root is scanned in full without a scope,
    /// before the first sync (no sidecar state to diff against yet) and after a failed sync.
    pub(super) fn sync(
        &self,
        p: Option<&dyn Fn(&IndexStatus)>,
        keep_cache: bool,
        scope: SyncScope,
    ) -> CoreResult<ChangeSet> {
        let _g = self.sync_lock.lock();
        let scope = if self.sidecar_state.lock().is_some()
            && !self.full_scan_next.load(Ordering::Relaxed)
        {
            scope
        } else {
            SyncScope::Full
        };
        // A session that became superseded, stopped being, or changed the session carrying it on
        // hands its agent files over (or gets them back) only on a scan made after that: more
        // passes over those sessions until nothing changes (a few at most). A later pass that
        // fails, or a handover left unfinished, still reports what was changed; the next sync
        // scans everything (also set by `scan_scope`).
        if matches!(scope, SyncScope::Full) {
            self.full_scan_next.store(false, Ordering::Relaxed);
        }
        let empty_hints = BTreeMap::new();
        let watcher_hints = match &scope {
            SyncScope::Scoped { dir_hints, .. } => dir_hints,
            SyncScope::Full => &empty_hints,
        };
        let mut later_failed = false;
        let r = self
            .sync_locked(p, keep_cache, &scope)
            .map(|(mut cs, mut moved)| {
                for _ in 0..MAX_HANDOVER_PASSES {
                    if moved.is_empty() {
                        break;
                    }
                    let pass_scope = SyncScope::Scoped {
                        sessions: std::mem::take(&mut moved),
                        dir_hints: watcher_hints.clone(),
                    };
                    match self.sync_locked(p, keep_cache, &pass_scope) {
                        Ok((more, next)) => {
                            cs.changed.extend(more.changed);
                            cs.removed.extend(more.removed);
                            cs.projects_changed |= more.projects_changed;
                            moved = next;
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "交接被接替 Session 的文件失败");
                            later_failed = true;
                            break;
                        }
                    }
                }
                later_failed |= !moved.is_empty();
                cs.changed.sort();
                cs.changed.dedup();
                cs.removed.sort();
                cs.removed.dedup();
                cs
            });
        if r.is_err() || later_failed {
            self.full_scan_next.store(true, Ordering::Relaxed);
        }
        r
    }

    /// Also returns the sessions whose agent files may now belong elsewhere: those whose
    /// superseded flag or carrying session changed, with the sessions carrying them before and
    /// after.
    fn sync_locked(
        &self,
        p: Option<&dyn Fn(&IndexStatus)>,
        keep_cache: bool,
        scope: &SyncScope,
    ) -> CoreResult<(ChangeSet, BTreeSet<String>)> {
        let p: &dyn Fn(&IndexStatus) = p.unwrap_or(&|_| {});
        let (mut scan, db_files, scanned_scope) = match scope {
            SyncScope::Scoped {
                sessions,
                dir_hints,
            } => {
                let (scan, db, widened) = self.scan_scope(sessions, dir_hints)?;
                (scan, db, Some(widened))
            }
            SyncScope::Full => (
                scan::scan_root(&self.cfg.data_root),
                self.index.read(reader::all_files)?,
                None,
            ),
        };
        let scanned_scope = scanned_scope.as_ref();
        let adopt_before = self.index.read(reader::adoptions)?;
        let mains: HashSet<&String> = scan
            .files
            .iter()
            .filter(|f| f.role == FileRole::Main)
            .map(|f| &f.session_id)
            .collect();
        let adopt: Vec<(String, String)> = adopt_before
            .iter()
            .filter(|(_, to)| mains.contains(to))
            .cloned()
            .collect();
        scan::adopt(&mut scan.files, &mut scan.sidecars, &adopt);
        let (sidecar_dirty, sidecar_now) = {
            let prev = self.sidecar_state.lock();
            match (scanned_scope, prev.as_ref()) {
                (Some(s), Some(prev)) => {
                    let prev = prev
                        .iter()
                        .filter(|(_, v)| s.contains(&v.2))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    diff_sidecars(Some(&prev), &scan, &db_files)
                }
                _ => diff_sidecars(prev.as_ref(), &scan, &db_files),
            }
        };
        let (plans, removed, moved) = plan_sync(&scan, db_files, &sidecar_dirty);
        let with_text = self.index.read(|c| {
            reader::sessions_with_text(c, plans.iter().filter(|p| !p.reparse).map(|p| &p.sid))
        })?;

        let files_total: u32 = plans.iter().map(|p| p.ingest.len() as u32).sum();
        let bytes_total: u64 = plans.iter().map(SessionPlan::ingest_bytes).sum();
        self.set_status(
            |s| {
                s.phase = IndexPhase::Scanning;
                s.files_total = files_total;
                s.files_done = 0;
                s.bytes_total = bytes_total as f64;
                s.bytes_done = 0.0;
                s.error = None;
            },
            p,
        );

        let mut cs = ChangeSet::default();
        // Sessions sharing a message with a removed or rewritten one (billing may move to them).
        let mut neighbors: HashSet<String> = HashSet::new();
        let mut resolver = project::Resolver::for_data_root(&self.cfg.data_root);
        // Session rows are committed batch by batch, billing only at the end: a sync that stops in
        // between leaves the flag set, and the next one re-bills everything.
        let mut rebill_all = false;
        let mut flipped = Vec::new();
        let result = (|| -> CoreResult<()> {
            self.index.write(|conn| {
                let tx = conn.transaction()?;
                rebill_all = writer::rebill_pending(&tx)?;
                if !removed.is_empty() || !plans.is_empty() {
                    writer::set_rebill_pending(&tx, true)?;
                }
                for row in &moved {
                    writer::delete_file(&tx, row.id)?;
                }
                for sid in &removed {
                    self.sessions.lock().take(sid);
                    if session_exists(&tx, sid)?.is_some() {
                        cs.removed.push(sid.clone());
                        cs.projects_changed = true;
                    }
                    neighbors.extend(writer::copy_neighbors(&tx, sid)?);
                    writer::delete_session(&tx, sid)?;
                }
                tx.commit()?;
                Ok(())
            })?;
            for batch in batches(plans) {
                let jobs: Vec<(SessionPlan, Option<CachedSession>, bool)> = {
                    let mut cache = self.sessions.lock();
                    batch
                        .into_iter()
                        .map(|plan| {
                            let cached = cache.take(&plan.sid);
                            let keep = keep_cache || cached.is_some();
                            (plan, cached, keep)
                        })
                        .collect()
                };
                let was_cached: HashSet<String> = jobs
                    .iter()
                    .filter(|(_, c, _)| c.is_some())
                    .map(|(p, _, _)| p.sid.clone())
                    .collect();
                let works: Vec<SessionWork> = jobs
                    .into_par_iter()
                    .map(|(plan, cached, keep)| {
                        let need_main_set = !plan.reparse && with_text.contains(&plan.sid);
                        compute_session(plan, cached, keep, need_main_set)
                    })
                    .collect();
                let (files_done, bytes_done) = works.iter().fold((0u32, 0u64), |(f, b), w| {
                    (f + w.files.len() as u32, b + w.bytes)
                });
                self.index.write(|conn| {
                    let tx = conn.transaction()?;
                    for w in &works {
                        write_work(&tx, w, &mut cs, &mut neighbors, &mut resolver)?;
                    }
                    tx.commit()?;
                    Ok(())
                })?;
                {
                    let mut cache = self.sessions.lock();
                    for w in works {
                        match w.cache {
                            Some(c) if was_cached.contains(&w.sid) => cache.put(w.sid, c),
                            Some(c) => cache.put_cold(w.sid, c),
                            None => {}
                        }
                    }
                }
                self.set_status(
                    |s| {
                        s.files_done += files_done;
                        s.bytes_done += bytes_done as f64;
                    },
                    p,
                );
            }
            self.index.write(|conn| {
                let tx = conn.transaction()?;
                flipped = update_superseded(&tx, &mut cs, rebill_all)?;
                if rebill_all {
                    writer::rebill(&tx, None)?;
                } else {
                    rebill_changed(&tx, &mut cs, neighbors)?;
                }
                writer::set_rebill_pending(&tx, false)?;
                if writer::prune_projects(&tx)? > 0 {
                    cs.projects_changed = true;
                }
                tx.commit()?;
                Ok(())
            })?;
            Ok(())
        })();

        let (total, ready) = self
            .index
            .read(|c| Ok((reader::session_count(c)?, reader::text_ready(c)?)))
            .unwrap_or((0, false));
        self.set_status(
            |s| {
                s.phase = if result.is_ok() {
                    IndexPhase::Idle
                } else {
                    IndexPhase::Error
                };
                s.sessions_total = total;
                s.text_ready = ready;
                s.error = result.as_ref().err().map(ToString::to_string);
            },
            p,
        );
        result?;
        {
            let mut state = self.sidecar_state.lock();
            match (scanned_scope, state.as_mut()) {
                (Some(s), Some(state)) => {
                    state.retain(|_, v| !s.contains(&v.2));
                    state.extend(sidecar_now);
                }
                _ => *state = Some(sidecar_now),
            }
        }
        cs.changed.sort();
        cs.changed.dedup();
        cs.removed.sort();
        let adopt_after = self.index.read(reader::adoptions)?;
        let mut moved: BTreeSet<String> = flipped.into_iter().collect();
        for (old, to) in adopt_before.iter().chain(&adopt_after) {
            let before = adopt_before.iter().find(|(o, _)| o == old).map(|(_, t)| t);
            let after = adopt_after.iter().find(|(o, _)| o == old).map(|(_, t)| t);
            if before != after {
                moved.insert(old.clone());
                moved.insert(to.clone());
            }
        }
        Ok((cs, moved))
    }

    /// The scan of `scope` widened until it holds every session an agent file may move between:
    /// those linked by `continued-in`, the owner of each scanned agent file's row, and the
    /// session whose directory holds each agent file the rows of `scope` record (a file adopted
    /// by a session the links no longer reach). Also returns the `files` rows of the final scope.
    fn scan_scope(
        &self,
        scope: &BTreeSet<String>,
        watcher_hints: &BTreeMap<String, BTreeSet<PathBuf>>,
    ) -> CoreResult<(scan::ScanResult, Vec<reader::FileRecord>, BTreeSet<String>)> {
        let mut scope = if scope.is_empty() {
            BTreeSet::new()
        } else {
            self.index.read(|c| reader::with_continued(c, scope))?
        };
        let mut tries = 0;
        let (found, db) = loop {
            let db = self.index.read(|c| reader::files_of_sessions(c, &scope))?;
            let hints = candidate_project_dirs(&scope, watcher_hints, &db);
            let found = scan::scan_sessions_in_dirs(&self.cfg.data_root, &scope, &hints);
            let scanned: HashSet<&Path> = found.files.iter().map(|f| f.path.as_path()).collect();
            let agent_paths: Vec<String> = found
                .files
                .iter()
                .filter(|f| f.role != FileRole::Main)
                .map(|f| f.path.to_string_lossy().into_owned())
                .collect();
            let mut more = self.index.read(|c| {
                reader::owners_outside(c, agent_paths.iter().map(String::as_str), &scope)
            })?;
            for r in db.iter().filter(|r| r.role != FileRole::Main) {
                let path = Path::new(&r.path);
                if !scanned.contains(path)
                    && path.exists()
                    && let Some(sid) = scan::session_of_agent_path(path)
                    && !scope.contains(&sid)
                {
                    more.insert(sid);
                }
            }
            tries += 1;
            if more.is_empty() {
                break (found, db);
            }
            if tries > MAX_HANDOVER_PASSES {
                // Still not every session involved: the next sync scans everything.
                self.full_scan_next.store(true, Ordering::Relaxed);
                break (found, db);
            }
            scope.extend(more);
            scope = self.index.read(|c| reader::with_continued(c, &scope))?;
        };
        Ok((found, db, scope))
    }
}

/// Unions watcher project-directory hints with project directories extracted from existing
/// SQLite `files` rows for every session in `scope`.
fn candidate_project_dirs(
    scope: &BTreeSet<String>,
    watcher_hints: &BTreeMap<String, BTreeSet<PathBuf>>,
    db: &[reader::FileRecord],
) -> BTreeMap<String, BTreeSet<PathBuf>> {
    let mut out: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
    for sid in scope {
        if let Some(dirs) = watcher_hints.get(sid)
            && !dirs.is_empty()
        {
            out.entry(sid.clone())
                .or_default()
                .extend(dirs.iter().cloned());
        }
    }
    for r in db {
        if r.source != scan::FileSource::Claude {
            continue;
        }
        let path = Path::new(&r.path);
        if r.role == FileRole::Main {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".jsonl"))
                == Some(r.session_id.as_str())
                && let Some(dir) = path.parent()
                && scope.contains(&r.session_id)
            {
                out.entry(r.session_id.clone())
                    .or_default()
                    .insert(dir.to_path_buf());
            }
        } else if let Some(subagents) = path
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == "subagents"))
            && let Some(session_dir) = subagents.parent()
            && let Some(proj_dir) = session_dir.parent()
        {
            if scope.contains(&r.session_id) {
                out.entry(r.session_id.clone())
                    .or_default()
                    .insert(proj_dir.to_path_buf());
            }
            if let Some(dir_sid) = session_dir.file_name().and_then(|n| n.to_str())
                && scope.contains(dir_sid)
            {
                out.entry(dir_sid.to_owned())
                    .or_default()
                    .insert(proj_dir.to_path_buf());
            }
        }
    }
    out
}

/// Extra sync passes for agent files changing session, and widenings of a scoped scan.
const MAX_HANDOVER_PASSES: usize = 3;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::engine::EngineConfig;
    use crate::model::DataRootSource;

    fn test_engine(data_root: PathBuf, cache_dir: PathBuf) -> Engine {
        let missing = cache_dir.join("__missing");
        Engine::open(EngineConfig {
            data_root,
            data_root_source: DataRootSource::Settings,
            agy_root: missing.join("agy"),
            codex_root: missing.join("codex"),
            pi_root: missing.join("pi"),
            haa_home: missing.join("haa"),
            cache_dir,
        })
        .unwrap()
    }

    fn user_line(sid: &str, uuid: &str, text: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"{uuid}","parentUuid":null,"timestamp":"2026-10-07T10:00:00.000Z","sessionId":"{sid}","message":{{"role":"user","content":"{text}"}}}}"#
        ) + "\n"
    }

    #[test]
    fn scoped_sync_unions_watcher_hints_with_sqlite_dirs_and_detects_deletions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let proj_a = root.join("projects/-a");
        let proj_b = root.join("projects/-b");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();

        let file_a = proj_a.join("s1.jsonl");
        let file_b = proj_b.join("s1.jsonl");
        fs::write(&file_a, user_line("s1", "u1", "from a")).unwrap();

        let engine = test_engine(root.clone(), tmp.path().join("cache"));
        engine.scan_all(&|_| {}).unwrap();
        assert_eq!(engine.get_session("s1").unwrap().files.len(), 1);

        // Session splits into a second project dir: watcher only reports `-b/s1.jsonl`, while
        // `-a/s1.jsonl` comes from SQLite `files`. Both must remain indexed.
        fs::write(&file_b, user_line("s1", "u2", "from b")).unwrap();
        let cs = engine.apply_changes(std::slice::from_ref(&file_b)).unwrap();
        assert_eq!(cs.changed, vec!["s1".to_owned()]);
        let files = engine.get_session("s1").unwrap().files;
        assert_eq!(files.len(), 2);

        // Deleting `-b/s1.jsonl` with a watcher event for `-b/s1.jsonl` removes only `-b/s1.jsonl`
        // and keeps `-a/s1.jsonl`.
        fs::remove_file(&file_b).unwrap();
        let cs = engine.apply_changes(std::slice::from_ref(&file_b)).unwrap();
        assert_eq!(cs.changed, vec!["s1".to_owned()]);
        let files = engine.get_session("s1").unwrap().files;
        assert_eq!(files.len(), 1);
        assert_eq!(
            PathBuf::from(&files[0].path),
            file_a.canonicalize().unwrap()
        );

        // Deleting the last file `-a/s1.jsonl` removes the session completely.
        fs::remove_file(&file_a).unwrap();
        let cs = engine.apply_changes(std::slice::from_ref(&file_a)).unwrap();
        assert_eq!(cs.removed, vec!["s1".to_owned()]);
    }

    #[test]
    fn scan_scope_falls_back_when_widened_session_has_no_hints_or_sqlite_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let proj_a = root.join("projects/-a");
        let proj_b = root.join("projects/-b");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();

        let file_a = proj_a.join("s1.jsonl");
        let file_b = proj_b.join("s2.jsonl");
        fs::write(&file_a, user_line("s1", "u1", "first")).unwrap();

        let engine = test_engine(root.clone(), tmp.path().join("cache"));
        engine.scan_all(&|_| {}).unwrap();

        // Create `s2.jsonl` on disk without indexing it yet (no SQLite rows and no watcher hint).
        fs::write(&file_b, user_line("s2", "u2", "second")).unwrap();

        let scope = BTreeSet::from(["s1".to_owned(), "s2".to_owned()]);
        let watcher_hints = BTreeMap::from([("s1".to_owned(), BTreeSet::from([proj_a.clone()]))]);
        let (found, _, _) = engine.scan_scope(&scope, &watcher_hints).unwrap();
        let paths: BTreeSet<PathBuf> = found.files.into_iter().map(|f| f.path).collect();
        assert_eq!(
            paths,
            BTreeSet::from([
                file_a.canonicalize().unwrap(),
                file_b.canonicalize().unwrap(),
            ])
        );
    }

    #[test]
    fn scoped_sync_over_many_projects_probes_only_hinted_and_sqlite_known_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let projects = root.join("projects");
        for i in 0..120 {
            let dir = projects.join(format!("-p{i:03}"));
            fs::create_dir_all(&dir).unwrap();
            if i == 0 {
                fs::write(dir.join("s1.jsonl"), user_line("s1", "u1", "initial")).unwrap();
            }
        }

        let engine = test_engine(root.clone(), tmp.path().join("cache"));
        engine.scan_all(&|_| {}).unwrap();

        // Add a hinted split file in `-p001` and an unhinted decoy file in `-p050`.
        let file_p000 = projects.join("-p000/s1.jsonl");
        let file_p001 = projects.join("-p001/s1.jsonl");
        let file_p050 = projects.join("-p050/s1.jsonl");
        fs::write(&file_p001, user_line("s1", "u2", "hinted")).unwrap();
        fs::write(&file_p050, user_line("s1", "u3", "decoy")).unwrap();

        // Make `<root>/projects` execute-only so any `read_dir(<root>/projects)` fails.
        fs::set_permissions(&projects, fs::Permissions::from_mode(0o111)).unwrap();
        let res = engine.apply_changes(std::slice::from_ref(&file_p001));
        fs::set_permissions(&projects, fs::Permissions::from_mode(0o755)).unwrap();

        let cs = res.unwrap();
        assert_eq!(cs.changed, vec!["s1".to_owned()]);
        let files: BTreeSet<PathBuf> = engine
            .get_session("s1")
            .unwrap()
            .files
            .into_iter()
            .map(|f| PathBuf::from(f.path))
            .collect();
        assert_eq!(
            files,
            BTreeSet::from([
                file_p000.canonicalize().unwrap(),
                file_p001.canonicalize().unwrap(),
            ])
        );
    }
}
