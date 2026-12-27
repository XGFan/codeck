//! Index sync (phase 1): plan from the scan and the `files` rows, compute sessions in
//! parallel, write them batch by batch, then re-bill.

mod compute;
mod plan;
mod write;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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
    /// Scan only the specified Sessions.
    Scoped(BTreeSet<String>),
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
        let mut later_failed = false;
        let r = self
            .sync_locked(p, keep_cache, &scope)
            .map(|(mut cs, mut moved)| {
                for _ in 0..MAX_HANDOVER_PASSES {
                    if moved.is_empty() {
                        break;
                    }
                    let pass_scope = SyncScope::Scoped(std::mem::take(&mut moved));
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
            SyncScope::Scoped(sessions) => {
                let (scan, db, widened) = self.scan_scope(sessions)?;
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
                let mut works: Vec<SessionWork> = jobs
                    .into_par_iter()
                    .map(|(plan, cached, keep)| {
                        let need_main_set = !plan.reparse && with_text.contains(&plan.sid);
                        compute_session(plan, cached, keep, need_main_set)
                    })
                    .collect();
                let (files_done, bytes_done) = works.iter().fold((0u32, 0u64), |(f, b), w| {
                    (f + w.files.len() as u32, b + w.bytes)
                });
                self.resolve_edited_projects(&mut works, &mut resolver)?;
                self.index.write(|conn| {
                    let tx = conn.transaction()?;
                    for w in &works {
                        write_work(&tx, w, &mut cs, &mut neighbors)?;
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

    /// Pre-resolves edited Projects for gated sessions before opening the SQLite write transaction.
    /// Sessions without edit-relevant changes (non-reparse, existing row, same start `project_id`,
    /// no new edit tool calls or tool errors) are skipped (`edited_projects` stays `None`).
    fn resolve_edited_projects(
        &self,
        works: &mut [SessionWork],
        resolver: &mut project::Resolver,
    ) -> CoreResult<()> {
        let mut to_resolve: Vec<(usize, Vec<reader::EditedToolCall>)> = Vec::new();
        let need_read = works
            .iter()
            .any(|w| w.recompute && !w.reparse && w.summary.is_some());
        if need_read {
            self.index.read(|conn| {
                for (idx, w) in works.iter().enumerate() {
                    if !w.recompute {
                        continue;
                    }
                    let Some(s) = &w.summary else { continue };
                    if w.reparse {
                        to_resolve.push((idx, Vec::new()));
                        continue;
                    }
                    let existing_pid = reader::session_project_id(conn, &w.sid)?;
                    let dirty = existing_pid.as_deref() != Some(s.project.id.as_str())
                        || w.has_edit_changes();
                    if dirty {
                        let existing_calls = reader::edited_tool_calls(conn, &w.sid)?;
                        to_resolve.push((idx, existing_calls));
                    }
                }
                Ok(())
            })?;
        } else {
            for (idx, w) in works.iter().enumerate() {
                if w.recompute && w.summary.is_some() {
                    to_resolve.push((idx, Vec::new()));
                }
            }
        }
        for (idx, existing_calls) in to_resolve {
            let w = &mut works[idx];
            let Some(s) = &w.summary else { continue };
            let mut calls: HashMap<&str, (&str, bool)> = existing_calls
                .iter()
                .map(|c| (c.tool_use_id.as_str(), (c.file_path.as_str(), c.is_error)))
                .collect();
            for f in &w.files {
                for t in &f.rows.tool_calls {
                    if let Some(path) = &t.file_path {
                        calls
                            .entry(t.tool_use_id.as_str())
                            .or_insert((path.as_str(), false));
                    }
                }
                for err_id in &f.rows.tool_errors {
                    if let Some(entry) = calls.get_mut(err_id.as_str()) {
                        entry.1 = true;
                    }
                }
            }
            let mut seen_paths: HashSet<&str> = HashSet::new();
            let mut rows: BTreeMap<String, writer::ProjectRow> = BTreeMap::new();
            for (path, is_err) in calls.into_values() {
                if !is_err
                    && seen_paths.insert(path)
                    && let Some(p) = resolver.edit_project(path, &s.project)
                {
                    rows.entry(p.id.clone()).or_insert(p);
                }
            }
            w.edited_projects = Some(rows.into_values().collect());
        }
        Ok(())
    }

    /// The scan of `scope` widened until it holds every session an agent file may move between:
    /// those linked by `continued-in`, the owner of each scanned agent file's row, and the
    /// session whose directory holds each agent file the rows of `scope` record (a file adopted
    /// by a session the links no longer reach). Also returns the `files` rows of the final scope.
    fn scan_scope(
        &self,
        scope: &BTreeSet<String>,
    ) -> CoreResult<(scan::ScanResult, Vec<reader::FileRecord>, BTreeSet<String>)> {
        let mut scope = if scope.is_empty() {
            BTreeSet::new()
        } else {
            self.index.read(|c| reader::with_continued(c, scope))?
        };
        let mut tries = 0;
        let (found, db) = loop {
            let found = scan::scan_sessions(&self.cfg.data_root, &scope);
            let db = self.index.read(|c| reader::files_of_sessions(c, &scope))?;
            let scanned: HashSet<&std::path::Path> =
                found.files.iter().map(|f| f.path.as_path()).collect();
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
                let path = std::path::Path::new(&r.path);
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

/// Extra sync passes for agent files changing session, and widenings of a scoped scan.
const MAX_HANDOVER_PASSES: usize = 3;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::compute::{FileOut, SessionSummaryOut, SessionWork};
    use super::*;
    use crate::engine::EngineConfig;
    use crate::index::writer::{FileRows, ProjectRow, ToolCallRow};
    use crate::model::DataRootSource;
    use crate::scan::{FileSource, ScannedFile};
    use transcript::assemble::SessionAggregates;

    fn dummy_work(sid: &str, reparse: bool, project: ProjectRow, rows: FileRows) -> SessionWork {
        SessionWork {
            sid: sid.to_owned(),
            reparse,
            recompute: true,
            files: vec![FileOut {
                file: ScannedFile {
                    path: PathBuf::from("/tmp/s.jsonl"),
                    dev: 1,
                    ino: 1,
                    size: 10,
                    mtime_ns: 1,
                    source: FileSource::Claude,
                    role: FileRole::Main,
                    session_id: sid.to_owned(),
                    agent_id: None,
                    workflow_run_id: None,
                },
                rows,
                head: Vec::new(),
                parsed_offset: 10,
                line_count: 1,
                failed_lines: 0,
                first_error: None,
            }],
            stat_only: Vec::new(),
            summary: Some(SessionSummaryOut {
                agg: SessionAggregates::default(),
                project,
                mtime_ms: 0.0,
            }),
            edited_projects: None,
            agents: Vec::new(),
            subagent_count: 0,
            main_set: None,
            cache: None,
            bytes: 10,
        }
    }

    #[test]
    fn resolve_edited_projects_gates_on_edit_relevant_changes() {
        let work = tempfile::tempdir().unwrap();
        let ws = fs::canonicalize(work.path()).unwrap().join("ws");
        let api = ws.join("api");
        fs::create_dir_all(api.join(".git")).unwrap();
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig {
            data_root: root.path().to_path_buf(),
            data_root_source: DataRootSource::Settings,
            agy_root: cache.path().join("__agy"),
            codex_root: cache.path().join("__codex"),
            pi_root: cache.path().join("__pi"),
            haa_home: cache.path().join("__haa"),
            cache_dir: cache.path().to_path_buf(),
        })
        .unwrap();

        let start = ProjectRow {
            id: ws.to_string_lossy().into_owned(),
            path: ws.to_string_lossy().into_owned(),
            display_name: "ws".into(),
            missing: false,
        };
        let sid = "sess-gate";

        // 1. New session (not in DB yet): gated -> resolves edited_projects to Some([]).
        let mut works = vec![dummy_work(sid, false, start.clone(), FileRows::default())];
        let mut resolver = project::Resolver::for_data_root(root.path());
        engine
            .resolve_edited_projects(&mut works, &mut resolver)
            .unwrap();
        assert_eq!(works[0].edited_projects, Some(Vec::new()));

        // Seed the session row and an existing edit tool call in the DB.
        engine
            .index
            .write(|conn| {
                let mut cs = ChangeSet::default();
                let mut neighbors = HashSet::new();
                write_work(conn, &works[0], &mut cs, &mut neighbors)?;
                Ok(())
            })
            .unwrap();

        // 2. Non-edit append on existing session with same start project: skipped -> None!
        let non_edit_rows = FileRows {
            tool_calls: vec![ToolCallRow {
                tool_use_id: "tu-read".into(),
                name: "Read".into(),
                ts_ms: None,
                file_path: None,
            }],
            ..FileRows::default()
        };
        let mut works = vec![dummy_work(sid, false, start.clone(), non_edit_rows)];
        engine
            .resolve_edited_projects(&mut works, &mut resolver)
            .unwrap();
        assert_eq!(works[0].edited_projects, None);

        // 3. Edit tool call append: gated -> resolves api.
        let edit_rows = FileRows {
            tool_calls: vec![ToolCallRow {
                tool_use_id: "tu-edit".into(),
                name: "Edit".into(),
                ts_ms: None,
                file_path: Some(api.join("a.rs").to_string_lossy().into_owned()),
            }],
            ..FileRows::default()
        };
        let mut works = vec![dummy_work(sid, false, start.clone(), edit_rows)];
        engine
            .resolve_edited_projects(&mut works, &mut resolver)
            .unwrap();
        assert_eq!(
            works[0]
                .edited_projects
                .as_ref()
                .map(|v| v.iter().map(|p| p.id.as_str()).collect::<Vec<_>>()),
            Some(vec![api.to_string_lossy().as_ref()])
        );

        // 4. Tool error append: gated -> resolves.
        let err_rows = FileRows {
            tool_errors: vec!["tu-edit".into()],
            ..FileRows::default()
        };
        let mut works = vec![dummy_work(sid, false, start.clone(), err_rows)];
        engine
            .resolve_edited_projects(&mut works, &mut resolver)
            .unwrap();
        assert!(works[0].edited_projects.is_some());

        // 5. Start project_id changed: gated -> resolves.
        let mut other_start = start.clone();
        other_start.id = api.to_string_lossy().into_owned();
        other_start.path = other_start.id.clone();
        let mut works = vec![dummy_work(sid, false, other_start, FileRows::default())];
        engine
            .resolve_edited_projects(&mut works, &mut resolver)
            .unwrap();
        assert!(works[0].edited_projects.is_some());

        // 6. Reparse: gated -> resolves.
        let mut works = vec![dummy_work(sid, true, start, FileRows::default())];
        engine
            .resolve_edited_projects(&mut works, &mut resolver)
            .unwrap();
        assert!(works[0].edited_projects.is_some());
    }
}
