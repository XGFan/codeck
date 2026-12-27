//! Index: scan dedupe, incremental appends, session-level reparses, removals and schema
//! rebuilds. Fixture copies in temp dirs only; assertions read the index tables directly so they
//! hold independently of assembly (`summarize` only feeds the session row's derived columns).
mod common;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use codeck_core::ChangeSet;
use common::engine::{Env, open_engine};
use common::{fixture_root, ids};
use rusqlite::{Connection, params};

fn scanned(scenario: &str) -> Env {
    Env::scanned(fixture_root(scenario))
}

impl Env {
    /// Canonical path of a main file (temp dirs live under a symlinked /var on macOS).
    fn main_file(&self, dir: &str, sid: &str) -> PathBuf {
        fs::canonicalize(
            self.root
                .path()
                .join("projects")
                .join(dir)
                .join(format!("{sid}.jsonl")),
        )
        .unwrap()
    }

    fn apply(&self, path: &Path) -> ChangeSet {
        self.engine
            .apply_changes(&[path.to_path_buf()])
            .expect("apply_changes")
    }
}

fn count(conn: &Connection, sql: &str, arg: &str) -> i64 {
    conn.query_row(sql, [arg], |r| r.get(0)).unwrap()
}

fn messages(conn: &Connection, sid: &str) -> i64 {
    count(
        conn,
        "SELECT count(*) FROM messages WHERE session_id=?1",
        sid,
    )
}

/// (id, parsed_offset, text_offset, line_count, size) of a file row.
fn file_row(conn: &Connection, path: &Path) -> (i64, i64, i64, i64, i64) {
    conn.query_row(
        "SELECT id, parsed_offset, text_offset, line_count, size FROM files WHERE path=?1",
        [path.to_string_lossy()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
    .unwrap()
}

/// Marks a file row so a session-level reparse (which recreates the row) is detectable.
fn set_sentinel(conn: &Connection, path: &Path) {
    conn.execute(
        "UPDATE files SET text_offset = 7 WHERE path=?1",
        params![path.to_string_lossy()],
    )
    .unwrap();
}

fn append(path: &Path, text: &str) {
    let mut f = OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

fn prompt_line(uuid: &str, parent: &str, text: &str) -> String {
    format!(
        r#"{{"type":"user","uuid":"{uuid}","parentUuid":"{parent}","timestamp":"2026-10-07T10:00:00.000Z","sessionId":"{sid}","message":{{"role":"user","content":"{text}"}}}}"#,
        sid = ids::BASIC
    ) + "\n"
}

fn assistant_line(uuid: &str, parent: &str, msg_id: &str) -> String {
    format!(
        r#"{{"type":"assistant","uuid":"{uuid}","parentUuid":"{parent}","timestamp":"2026-10-07T10:00:01.000Z","sessionId":"{sid}","message":{{"id":"{msg_id}","role":"assistant","model":"claude-test","content":[{{"type":"text","text":"ok"}}],"usage":{{"input_tokens":1,"output_tokens":2}}}}}}"#,
        sid = ids::BASIC
    ) + "\n"
}

#[test]
fn symlinked_dir_and_copies_index_one_session_each() {
    let env = scanned("copies");
    let db = env.db();
    let sessions: i64 = db
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sessions, 2, "one row per session id");
    let main_files: Vec<String> = db
        .prepare("SELECT path FROM files WHERE role=0 ORDER BY path")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(main_files.len(), 4, "2 real copies per session");
    assert!(
        main_files.iter().all(|p| !p.contains(ids::COPIES_LINK)),
        "symlinked project dir is deduplicated by realpath: {main_files:?}"
    );
    // Union by key across copies: the superset has 4 prompts + 4 assistant messages.
    assert_eq!(messages(&db, ids::COPIES_SUPERSET), 8);
    assert_eq!(messages(&db, ids::COPIES_IDENTICAL), 4);
    let changed = env.engine.apply_changes(&[]).unwrap();
    assert_eq!(
        changed,
        ChangeSet::default(),
        "a rescan without changes is a no-op"
    );
}

#[test]
fn append_is_incremental() {
    let env = scanned("basic");
    let db = env.db();
    let path = env.main_file(ids::BASIC_DIR, ids::BASIC);
    let (id, offset, _, lines, _) = file_row(&db, &path);
    let msgs = messages(&db, ids::BASIC);
    set_sentinel(&db, &path);

    append(
        &path,
        &(prompt_line(
            "t-u1",
            "0bd99c42-5d43-5421-bf13-548ddfe11016",
            "appended prompt",
        ) + &assistant_line("t-a1", "t-u1", "msg_t1")),
    );
    let cs = env.apply(&path);
    assert_eq!(cs.changed, vec![ids::BASIC.to_owned()]);

    let size = fs::metadata(&path).unwrap().len() as i64;
    let (id2, offset2, sentinel, lines2, _) = file_row(&db, &path);
    assert_eq!(id2, id, "file row kept");
    assert_eq!(sentinel, 7, "no session reparse (row not recreated)");
    assert!(offset2 > offset);
    assert_eq!(offset2, size);
    assert_eq!(lines2, lines + 2);
    assert_eq!(messages(&db, ids::BASIC), msgs + 2);
    let out_tok: i64 = db
        .query_row(
            "SELECT out_tok FROM messages WHERE session_id=?1 AND key='msg_t1'",
            [ids::BASIC],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(out_tok, 2);
}

#[test]
fn last_prompt_is_the_latest_user_input_not_the_latest_reply() {
    use codeck_core::model::SessionQuery;
    let env = scanned("basic");
    let path = env.main_file(ids::BASIC_DIR, ids::BASIC);
    append(
        &path,
        &(prompt_line(
            "t-u1",
            "0bd99c42-5d43-5421-bf13-548ddfe11016",
            "later prompt",
        ) + &assistant_line("t-a1", "t-u1", "msg_t1")),
    );
    env.apply(&path);
    let list = env.engine.list_sessions(&SessionQuery::default()).unwrap();
    let s = list.iter().find(|s| s.id == ids::BASIC).unwrap();
    // prompt_line is stamped 10:00:00, the reply a second later.
    let prompt_ms = 1_791_367_200_000.0;
    assert_eq!(s.last_prompt_ms, prompt_ms);
    assert_eq!(s.last_active_ms, prompt_ms + 1000.0);
}

#[test]
fn truncate_triggers_full_reparse() {
    let env = scanned("basic");
    let db = env.db();
    let path = env.main_file(ids::BASIC_DIR, ids::BASIC);
    let msgs = messages(&db, ids::BASIC);
    set_sentinel(&db, &path);

    let text = fs::read_to_string(&path).unwrap();
    let kept: String = text.split_inclusive('\n').take(20).collect();
    fs::write(&path, &kept).unwrap();
    let cs = env.apply(&path);
    assert_eq!(cs.changed, vec![ids::BASIC.to_owned()]);

    let (_, offset, sentinel, lines, size) = file_row(&db, &path);
    assert_eq!(sentinel, 0, "row recreated by the session reparse");
    assert_eq!(offset, kept.len() as i64);
    assert_eq!(size, kept.len() as i64);
    assert_eq!(lines, 20);
    assert!(messages(&db, ids::BASIC) < msgs);
}

#[test]
fn inode_replace_triggers_full_reparse() {
    let env = scanned("basic");
    let db = env.db();
    let path = env.main_file(ids::BASIC_DIR, ids::BASIC);
    let (_, _, _, lines, _) = file_row(&db, &path);
    let msgs = messages(&db, ids::BASIC);
    set_sentinel(&db, &path);

    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str(&prompt_line(
        "t-u2",
        "0bd99c42-5d43-5421-bf13-548ddfe11016",
        "after replace",
    ));
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, &text).unwrap();
    fs::rename(&tmp, &path).unwrap();
    env.apply(&path);

    let (_, offset, sentinel, lines2, _) = file_row(&db, &path);
    assert_eq!(sentinel, 0, "new inode: session reparsed");
    assert_eq!(offset, text.len() as i64);
    assert_eq!(lines2, lines + 1);
    assert_eq!(messages(&db, ids::BASIC), msgs + 1);
}

#[test]
fn partial_trailing_line_is_picked_up_after_completion() {
    let env = scanned("basic");
    let db = env.db();
    let path = env.main_file(ids::BASIC_DIR, ids::BASIC);
    let (_, offset, _, _, _) = file_row(&db, &path);
    let msgs = messages(&db, ids::BASIC);

    let line = prompt_line(
        "t-u3",
        "0bd99c42-5d43-5421-bf13-548ddfe11016",
        "slowly written",
    );
    let (head, tail) = line.split_at(line.len() / 2);
    append(&path, head);
    env.apply(&path);
    let (_, offset_mid, _, _, size_mid) = file_row(&db, &path);
    assert_eq!(offset_mid, offset, "an incomplete line is not consumed");
    assert_eq!(size_mid, fs::metadata(&path).unwrap().len() as i64);
    assert_eq!(messages(&db, ids::BASIC), msgs);

    append(&path, tail);
    env.apply(&path);
    let (_, offset_end, _, _, _) = file_row(&db, &path);
    assert_eq!(offset_end, fs::metadata(&path).unwrap().len() as i64);
    assert_eq!(messages(&db, ids::BASIC), msgs + 1);
}

#[test]
fn schema_or_root_mismatch_rebuilds() {
    let root = fixture_root("basic");
    let cache = tempfile::tempdir().unwrap();
    let files = |c: &Connection| -> i64 {
        c.query_row("SELECT count(*) FROM files", [], |r| r.get(0))
            .unwrap()
    };
    {
        let engine = open_engine(root.path(), cache.path());
        engine.scan_all(&|_| {}).unwrap();
    }
    let db_path = cache.path().join("index.sqlite");
    {
        let c = Connection::open(&db_path).unwrap();
        assert_eq!(files(&c), 1);
        c.pragma_update(None, "user_version", 999).unwrap();
    }
    {
        let engine = open_engine(root.path(), cache.path());
        let c = Connection::open(&db_path).unwrap();
        let v: u32 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, codeck_core::index::schema::SCHEMA_VERSION);
        assert_eq!(files(&c), 0, "version mismatch: index recreated");
        let cs = engine.scan_all(&|_| {}).unwrap();
        assert_eq!(cs.changed, vec![ids::BASIC.to_owned()]);
        assert_eq!(files(&c), 1);
    }
    let other_root = fixture_root("live");
    let _engine = open_engine(other_root.path(), cache.path());
    let c = Connection::open(&db_path).unwrap();
    assert_eq!(files(&c), 0, "data root mismatch: index recreated");
}

#[test]
fn deleted_file_removes_session() {
    let env = scanned("basic");
    let db = env.db();
    let path = env.main_file(ids::BASIC_DIR, ids::BASIC);
    fs::remove_file(&path).unwrap();
    let cs = env.apply(&path);
    assert_eq!(cs.removed, vec![ids::BASIC.to_owned()]);
    assert!(cs.projects_changed);
    for table in [
        "sessions WHERE id",
        "files WHERE session_id",
        "messages WHERE session_id",
    ] {
        assert_eq!(
            count(&db, &format!("SELECT count(*) FROM {table}=?1"), ids::BASIC),
            0,
            "{table}"
        );
    }
    let projects: i64 = db
        .query_row("SELECT count(*) FROM projects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(projects, 0, "project without sessions is pruned");
}

#[test]
fn deleted_copy_with_surviving_sibling_keeps_session() {
    let env = scanned("copies");
    let db = env.db();
    // Drop the superset copy: the session is reparsed from the 2-turn prefix copy (rows that cannot be merged go through a session-level reparse).
    let big = env.main_file(ids::COPIES_DIR, ids::COPIES_SUPERSET);
    fs::remove_file(&big).unwrap();
    let cs = env.apply(&big);
    assert_eq!(cs.changed, vec![ids::COPIES_SUPERSET.to_owned()]);
    assert!(cs.removed.is_empty());
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM sessions WHERE id=?1",
            ids::COPIES_SUPERSET
        ),
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM files WHERE session_id=?1",
            ids::COPIES_SUPERSET
        ),
        1
    );
    assert_eq!(
        messages(&db, ids::COPIES_SUPERSET),
        4,
        "rows of the removed copy are gone"
    );

    // Drop one of two identical copies: nothing is lost.
    let old = env.main_file(ids::COPIES_DIR_OLD, ids::COPIES_IDENTICAL);
    fs::remove_file(&old).unwrap();
    env.apply(&old);
    assert_eq!(messages(&db, ids::COPIES_IDENTICAL), 4);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM sessions WHERE id=?1",
            ids::COPIES_IDENTICAL
        ),
        1
    );
}

#[test]
fn agent_files_and_sidecars_are_classified() {
    let env = scanned("workflow");
    let db = env.db();
    let by_role = |role: i64| -> i64 {
        db.query_row("SELECT count(*) FROM files WHERE role=?1", [role], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(by_role(0), 1);
    assert_eq!(by_role(2), 5, "only agent-*.jsonl are agent transcripts");
    let runs: i64 = db
        .query_row(
            "SELECT count(DISTINCT workflow_run_id) FROM subagents WHERE session_id=?1",
            [ids::WORKFLOW],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(runs, 2);

    let env = scanned("subagents");
    let db = env.db();
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM subagents WHERE session_id=?1",
            ids::SUBAGENTS
        ),
        5
    );
    // Session totals = main + Σ agents; the agent part comes from the index alone.
    let (total, main): (i64, i64) = db
        .query_row(
            "SELECT out_tok, main_out_tok FROM sessions WHERE id=?1",
            [ids::SUBAGENTS],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let agents: i64 = db
        .query_row(
            "SELECT sum(out_tok) FROM messages WHERE session_id=?1 AND agent_id != ''",
            [ids::SUBAGENTS],
            |r| r.get(0),
        )
        .unwrap();
    assert!(agents > 0);
    assert_eq!(total - main, agents);
}

/// Engine read API over the index. Titles/counts come from `assemble::summarize`.
#[test]
fn engine_lists_projects_sessions_and_detail() {
    use codeck_core::model::{SessionQuery, SessionSort};
    let env = scanned("fork");
    let projects = env.engine.list_projects().unwrap();
    assert_eq!(projects.len(), 1);
    let p = &projects[0];
    assert_eq!(
        p.id, "/Users/dev/code/tidepool",
        "raw cwd when the directory is gone"
    );
    assert_eq!(p.display_name, "tidepool");
    assert!(p.missing);
    assert_eq!(p.session_count, 2);

    let q = SessionQuery {
        project_ids: vec![p.id.clone()],
        sort: SessionSort::Created,
        descending: false,
        ..SessionQuery::default()
    };
    let list = env.engine.list_sessions(&q).unwrap();
    let order: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(order, vec![ids::FORK_ORIGIN, ids::FORK_CHILD]);
    let child = &list[1];
    assert_eq!(
        child.fork_origin.as_ref().map(|o| o.session_id.as_str()),
        Some(ids::FORK_ORIGIN)
    );
    let other = SessionQuery {
        project_ids: vec!["/nowhere".into()],
        ..SessionQuery::default()
    };
    assert!(env.engine.list_sessions(&other).unwrap().is_empty());

    let detail = env.engine.get_session(ids::FORK_ORIGIN).unwrap();
    assert_eq!(
        detail.resume_command,
        format!("claude --resume {}", ids::FORK_ORIGIN)
    );
    // The fixture's cwd (`/Users/dev/...`) is not on this machine.
    assert!(detail.cwd.is_some() && detail.cwd_missing);
    assert_eq!(detail.files.len(), 1);
    assert_eq!(detail.forks.len(), 1);
    assert_eq!(detail.forks[0].session_id, ids::FORK_CHILD);
    assert!(env.engine.get_session("missing-id").is_err());
    let path = env.engine.session_file_path(ids::FORK_CHILD, None).unwrap();
    assert_eq!(path, env.main_file(ids::FORK_DIR, ids::FORK_CHILD));
}

/// Live follow: the cached parse is extended by the appended bytes and the revision changes.
/// Node shapes come from assembly.
#[test]
fn transcript_follows_appends() {
    use codeck_core::model::{TranscriptRequest, TranscriptScope};
    let env = scanned("basic");
    let req = TranscriptRequest {
        session_id: ids::BASIC.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden: false,
    };
    let t1 = env.engine.get_transcript(&req).unwrap();
    assert_eq!(
        env.engine.get_transcript(&req).unwrap().revision,
        t1.revision
    );

    let path = env.main_file(ids::BASIC_DIR, ids::BASIC);
    append(
        &path,
        &(prompt_line("t-u4", "0bd99c42-5d43-5421-bf13-548ddfe11016", "follow me")
            + &assistant_line("t-a4", "t-u4", "msg_t4")),
    );
    env.apply(&path);
    let t2 = env.engine.get_transcript(&req).unwrap();
    assert_ne!(t2.revision, t1.revision);
    assert_eq!(t2.nodes.len(), t1.nodes.len() + 2);
    assert_eq!(t2.nodes.last().unwrap().id, "t-a4");
}

/// What a client has plus the changes since is the current Transcript: after an append, when a call's result comes in
/// later, and when the Main Line leaves earlier nodes (a rewind).
#[test]
fn transcript_changes_bring_a_client_up_to_date() {
    use codeck_core::model::{Transcript, TranscriptChanges, TranscriptRequest, TranscriptScope};
    fn apply(mut t: Transcript, c: TranscriptChanges) -> Transcript {
        t.nodes.truncate(c.keep as usize);
        for (i, n) in c.changed {
            t.nodes[i as usize] = n;
        }
        t.nodes.extend(c.added);
        Transcript {
            revision: c.revision,
            hidden_count: c.hidden_count,
            inherited: c.inherited,
            branch_points: c.branch_points.unwrap_or(t.branch_points),
            subagents: c.subagents.unwrap_or(t.subagents),
            workflows: c.workflows.unwrap_or(t.workflows),
            orphan_subagent_ids: c.orphan_subagent_ids.unwrap_or(t.orphan_subagent_ids),
            ..t
        }
    }
    let env = scanned("basic");
    let req = TranscriptRequest {
        session_id: ids::BASIC.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden: false,
    };
    let path = env.main_file(ids::BASIC_DIR, ids::BASIC);
    let leaf = "0bd99c42-5d43-5421-bf13-548ddfe11016";
    let call = assistant_line("t-a5", "t-u5", "msg_t5").replace(
        r#"{"type":"text","text":"ok"}"#,
        r#"{"type":"tool_use","id":"toolu_t5","name":"Read","input":{"file_path":"/r/a.rs"}}"#,
    );
    let result = prompt_line("t-r5", "t-a5", "").replace(
        r#""content":"""#,
        r#""content":[{"type":"tool_result","tool_use_id":"toolu_t5","content":"fn main() {}"}]"#,
    );
    let first = env.engine.get_transcript(&req).unwrap();
    let n = first.nodes.len();
    let mut have = first.clone();
    // (lines written, then: nodes kept, changed, added)
    for (lines, expected) in [
        (prompt_line("t-u5", leaf, "read it") + &call, (n, 0, 2)),
        (result, (n + 2, 1, 0)),
        (prompt_line("t-u6", leaf, "something else"), (n, 0, 1)),
        (String::new(), (n + 1, 0, 0)),
    ] {
        append(&path, &lines);
        env.apply(&path);
        let c = (env.engine.get_transcript_changes(&req, have.revision))
            .unwrap()
            .expect("the client's Transcript is known");
        assert_eq!((c.keep as usize, c.changed.len(), c.added.len()), expected);
        have = apply(have, c);
        assert_eq!(have, env.engine.get_transcript(&req).unwrap());
    }
    // Another client, still at the first.
    let c = env.engine.get_transcript_changes(&req, first.revision);
    assert_eq!(apply(first, c.unwrap().unwrap()), have);
    assert_eq!(env.engine.get_transcript_changes(&req, 1.0).unwrap(), None);
}

/// A no-op preserves non-node metadata, and an append is visible even before index/watch sync.
#[test]
fn transcript_refresh_checks_source_and_preserves_fork_metadata() {
    use codeck_core::model::{TranscriptRequest, TranscriptScope};

    let env = scanned("fork");
    let req = TranscriptRequest {
        session_id: ids::FORK_CHILD.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden: true,
    };
    let first = env.engine.get_transcript(&req).unwrap();
    assert!(first.inherited.is_some());
    for _ in 0..2 {
        let delta = env
            .engine
            .get_transcript_changes(&req, first.revision)
            .unwrap()
            .unwrap();
        assert_eq!(delta.revision, first.revision);
        assert_eq!(delta.keep as usize, first.nodes.len());
        assert_eq!(delta.hidden_count, first.hidden_count);
        assert_eq!(delta.inherited, first.inherited);
        assert!(delta.changed.is_empty() && delta.added.is_empty());
        assert!(delta.branch_points.is_none() && delta.subagents.is_none());
        assert!(delta.workflows.is_none() && delta.orphan_subagent_ids.is_none());
    }

    let path = env.main_file(ids::FORK_DIR, ids::FORK_CHILD);
    let size = fs::metadata(&path).unwrap().len();
    let line = prompt_line("fork-new", &first.nodes.last().unwrap().id, "fresh prompt")
        .replace(ids::BASIC, ids::FORK_CHILD);
    append(&path, &line);
    let delta = env
        .engine
        .get_transcript_changes(&req, first.revision)
        .unwrap()
        .unwrap();
    assert_ne!(delta.revision, first.revision);
    let current = env.engine.get_transcript(&req).unwrap();
    assert_eq!(delta.revision, current.revision);
    assert_eq!(delta.added.last().unwrap().id, "fork-new");

    // A disk rewrite must also bypass the no-op path.
    OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(size)
        .unwrap();
    let delta = env
        .engine
        .get_transcript_changes(&req, current.revision)
        .unwrap()
        .unwrap();
    assert_eq!(delta.revision, first.revision);
    assert_eq!(delta.keep as usize, first.nodes.len());
    assert!(delta.added.is_empty() && delta.changed.is_empty());
}

/// Rebuild rescans with progress and reports everything as changed (no second scan needed).
#[test]
fn rebuild_rescans_and_reports_changes() {
    use codeck_core::model::{IndexPhase, SessionQuery};
    let env = scanned("subagents");
    let phases = std::cell::RefCell::new(Vec::new());
    let cs = env
        .engine
        .rebuild(&|s| phases.borrow_mut().push(s.phase))
        .unwrap();
    assert!(cs.projects_changed);
    assert_eq!(cs.changed, vec![ids::SUBAGENTS.to_owned()]);
    assert!(phases.borrow().contains(&IndexPhase::Scanning));
    let sessions = env.engine.list_sessions(&SessionQuery::default()).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(env.engine.scan_all(&|_| {}).unwrap(), ChangeSet::default());
}

/// A sidecar rewritten while the app was closed is picked up by the first scan after start.
#[test]
fn sidecar_changed_while_closed_is_picked_up() {
    let root = fixture_root("subagents");
    let cache = tempfile::tempdir().unwrap();
    let t0 = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let set_mtime = |p: &Path, t| {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    };
    let subagents = root
        .path()
        .join("projects")
        .join(ids::SUBAGENTS_DIR)
        .join(ids::SUBAGENTS)
        .join("subagents");
    for e in fs::read_dir(&subagents).unwrap() {
        set_mtime(&e.unwrap().path(), t0);
    }
    let main = subagents.parent().unwrap().with_extension("jsonl");
    set_mtime(&main, t0);
    open_engine(root.path(), cache.path())
        .scan_all(&|_| {})
        .unwrap();
    // Restart without changes: nothing is recomputed.
    let restarted = || {
        open_engine(root.path(), cache.path())
            .scan_all(&|_| {})
            .unwrap()
    };
    assert_eq!(restarted(), ChangeSet::default());

    let meta = subagents.join("agent-a87b5e24025a157e4.meta.json");
    fs::write(
        &meta,
        r#"{"agentType":"renamed","description":"quis ullamc","spawnDepth":1,"toolUseId":"toolu_01CZKpZhFGtnywQwyH8oUrsj"}"#,
    )
    .unwrap();
    set_mtime(&meta, t0 + std::time::Duration::from_secs(60));
    assert_eq!(restarted().changed, vec![ids::SUBAGENTS.to_owned()]);
    let db = Connection::open(cache.path().join("index.sqlite")).unwrap();
    let agent_type: String = db
        .query_row(
            "SELECT agent_type FROM subagents WHERE agent_id='a87b5e24025a157e4'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(agent_type, "renamed");
}

/// One-line Session entry for `sid` in `cwd`; `content` is the message's JSON content.
fn entry_line(ty: &str, uuid: &str, parent: &str, sid: &str, cwd: &Path, content: &str) -> String {
    let parent = if parent.is_empty() {
        "null".to_owned()
    } else {
        format!(r#""{parent}""#)
    };
    let msg = if ty == "user" {
        format!(r#"{{"role":"user","content":{content}}}"#)
    } else {
        format!(
            r#"{{"id":"m-{uuid}","role":"assistant","model":"claude-test","content":{content},"usage":{{"input_tokens":1,"output_tokens":1}}}}"#
        )
    };
    format!(
        r#"{{"type":"{ty}","uuid":"{uuid}","parentUuid":{parent},"timestamp":"2026-10-07T10:00:00.000Z","sessionId":"{sid}","cwd":"{cwd}","message":{msg}}}"#,
        cwd = cwd.display()
    ) + "\n"
}

fn edit_block(tool: &str, file: &Path) -> String {
    format!(
        r#"[{{"type":"tool_use","id":"tu-{tool}-{n}","name":"{tool}","input":{{"file_path":"{f}"}}}}]"#,
        n = file.file_name().unwrap().to_string_lossy(),
        f = file.display()
    )
}

/// A Session started in a workspace (not a repository) belongs to it and to every repository its
/// main file or Subagents edited; appended edits extend the set.
#[test]
fn session_belongs_to_its_start_project_and_the_projects_it_edited() {
    use codeck_core::model::SessionQuery;
    let work = tempfile::tempdir().unwrap();
    let ws = fs::canonicalize(work.path()).unwrap().join("ws");
    for repo in ["api", "web", "lib"] {
        fs::create_dir_all(ws.join(repo).join(".git")).unwrap();
    }
    let root = tempfile::tempdir().unwrap();
    let sid = "11111111-2222-3333-4444-555555555555";
    let dir = root.path().join("projects/-ws");
    fs::create_dir_all(dir.join(sid).join("subagents")).unwrap();
    let main = dir.join(format!("{sid}.jsonl"));
    fs::write(
        &main,
        entry_line("user", "u1", "", sid, &ws, r#""fix it""#)
            + &entry_line(
                "assistant",
                "a1",
                "u1",
                sid,
                &ws,
                &edit_block("Edit", &ws.join("api/src/a.rs")),
            )
            // A rejected write changes nothing.
            + &entry_line(
                "assistant",
                "f1",
                "a1",
                sid,
                &ws,
                &edit_block("Write", &ws.join("lib/fail.rs")),
            )
            + &entry_line(
                "user",
                "f2",
                "f1",
                sid,
                &ws,
                r#"[{"type":"tool_result","tool_use_id":"tu-Write-fail.rs","is_error":true,"content":"denied"}]"#,
            ),
    )
    .unwrap();
    fs::write(
        dir.join(sid).join("subagents/agent-x1.jsonl"),
        entry_line(
            "assistant",
            "x1",
            "",
            sid,
            &ws,
            &edit_block("Write", &ws.join("web/index.ts")),
        ),
    )
    .unwrap();
    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();

    let id = |name: &str| ws.join(name).to_string_lossy().into_owned();
    let in_project = |p: &str| {
        let q = SessionQuery {
            project_ids: vec![p.to_owned()],
            ..SessionQuery::default()
        };
        engine
            .list_sessions(&q)
            .unwrap()
            .iter()
            .map(|s| s.id.clone())
            .collect::<Vec<_>>()
    };
    let all = engine.list_sessions(&SessionQuery::default()).unwrap();
    assert_eq!(all[0].project_id, ws.to_string_lossy());
    let mut edited = all[0].edited_project_ids.clone();
    edited.sort();
    assert_eq!(edited, vec![id("api"), id("web")]);
    for p in [ws.to_string_lossy().into_owned(), id("api"), id("web")] {
        assert_eq!(in_project(&p), vec![sid.to_owned()], "{p}");
    }
    assert!(in_project(&id("lib")).is_empty());
    let mut projects: Vec<(String, u32)> = engine
        .list_projects()
        .unwrap()
        .into_iter()
        .map(|p| (p.display_name, p.session_count))
        .collect();
    projects.sort();
    assert_eq!(
        projects,
        vec![("api".into(), 1), ("web".into(), 1), ("ws".into(), 1)]
    );

    append(
        &main,
        &entry_line(
            "assistant",
            "a2",
            "a1",
            sid,
            &ws,
            &edit_block("MultiEdit", &ws.join("lib/x.rs")),
        ),
    );
    engine.apply_changes(std::slice::from_ref(&main)).unwrap();
    assert_eq!(in_project(&id("lib")), vec![sid.to_owned()]);

    // Rewritten without the main-file edits: those Projects drop out and are pruned.
    fs::write(&main, entry_line("user", "u1", "", sid, &ws, r#""fix it""#)).unwrap();
    engine.apply_changes(std::slice::from_ref(&main)).unwrap();
    assert!(in_project(&id("api")).is_empty());
    assert!(in_project(&id("lib")).is_empty());
    let mut names: Vec<String> = engine
        .list_projects()
        .unwrap()
        .into_iter()
        .map(|p| p.display_name)
        .collect();
    names.sort();
    assert_eq!(names, vec!["web", "ws"]);

    // A folder removed with no Session written since.
    let missing = || {
        let ps = engine.list_projects().unwrap();
        ps.iter().find(|p| p.id == id("web")).unwrap().missing
    };
    assert!(!missing());
    fs::remove_dir_all(ws.join("web")).unwrap();
    assert!(missing());
}

/// What a sync writes, without row ids (they follow insert order).
fn index_dump(conn: &Connection) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT * FROM sessions ORDER BY id",
        "SELECT path, dev, ino, role, session_id, agent_id, size, mtime_ns, head, parsed_offset,
            line_count, failed_lines, first_error FROM files ORDER BY path",
        "SELECT * FROM projects ORDER BY id",
        "SELECT * FROM messages ORDER BY session_id, agent_id, key",
        "SELECT * FROM tool_calls ORDER BY session_id, tool_use_id",
        "SELECT * FROM session_projects ORDER BY session_id, project_id",
        "SELECT * FROM subagents ORDER BY session_id, agent_id",
        "SELECT session_id, node_uuid, block_idx, on_main_line FROM msg_text
            ORDER BY session_id, node_uuid, block_idx",
    ] {
        let mut st = conn.prepare(sql).unwrap();
        let n = st.column_count();
        let rows = st
            .query_map([], |r| {
                (0..n)
                    .map(|i| r.get::<_, rusqlite::types::Value>(i))
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap();
        out.extend(rows.map(|r| format!("{:?}", r.unwrap())));
    }
    out
}

#[test]
fn filesystem_batches_index_like_a_full_scan() {
    // `copies` puts the same sessions in two project dirs; `subagents` adds agent files.
    let env = Env::indexed(common::engine::data_root(&["basic", "copies", "subagents"]));
    let projects = env.root.path().join("projects");
    let basic = projects
        .join(ids::BASIC_DIR)
        .join(format!("{}.jsonl", ids::BASIC));
    let agent = projects
        .join(ids::SUBAGENTS_DIR)
        .join(ids::SUBAGENTS)
        .join("subagents/agent-a11b19d522e5e3835.jsonl");
    let new_dir = projects.join("-Users-dev-code-fresh");
    let fresh = new_dir.join("0f0f0f0f-0000-4000-8000-000000000001.jsonl");
    let old_copy = projects
        .join(ids::COPIES_DIR_OLD)
        .join(format!("{}.jsonl", ids::COPIES_SUPERSET));
    let no_cancel = AtomicBool::new(false);
    let check = |step: &str| {
        env.engine.index_text_backlog(&|_| {}, &no_cancel).unwrap();
        let cache = tempfile::tempdir().unwrap();
        let full = open_engine(env.root.path(), cache.path());
        full.scan_all(&|_| {}).unwrap();
        full.index_text_backlog(&|_| {}, &no_cancel).unwrap();
        let oracle = Connection::open(cache.path().join("index.sqlite")).unwrap();
        assert_eq!(index_dump(&env.db()), index_dump(&oracle), "after {step}");
    };

    append(&basic, &prompt_line("u-new", "", "another prompt"));
    env.apply(&basic);
    check("a main-file append");
    let last = fs::read_to_string(&agent)
        .unwrap()
        .lines()
        .last()
        .unwrap()
        .to_owned();
    append(&agent, &format!("{last}\n"));
    env.apply(&agent);
    check("an agent-file append");
    fs::create_dir_all(&new_dir).unwrap();
    fs::write(&fresh, prompt_line("u-fresh", "", "a new session")).unwrap();
    env.apply(&fresh);
    check("a new session in a new project dir");
    fs::remove_file(&old_copy).unwrap();
    env.apply(&old_copy);
    check("one copy of a session removed");
    fs::remove_file(&basic).unwrap();
    env.apply(&basic);
    check("a session removed");
}

#[test]
fn after_a_failed_sync_the_next_batch_scans_everything() {
    let env = Env::scanned(common::engine::data_root(&["basic", "branch"]));
    let db = env.db();
    let basic = env.main_file(ids::BASIC_DIR, ids::BASIC);
    let branch = env.main_file(ids::BRANCH_DIR, ids::BRANCH);
    let before = messages(&db, ids::BRANCH);
    db.execute_batch(&format!(
        "CREATE TRIGGER fail BEFORE INSERT ON messages WHEN NEW.session_id = '{}'
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        ids::BASIC
    ))
    .unwrap();
    append(&basic, &prompt_line("u-fail", "", "not written"));
    assert!(
        env.engine
            .apply_changes(std::slice::from_ref(&basic))
            .is_err()
    );
    // A change no batch reports, then a batch naming only the failed session.
    append(
        &branch,
        &prompt_line("u-unreported", "", "picked up by the full scan"),
    );
    db.execute_batch("DROP TRIGGER fail").unwrap();
    env.apply(&basic);
    assert_eq!(messages(&db, ids::BRANCH), before + 1);
}

#[test]
fn incremental_append_gates_edited_projects_and_handles_tool_errors() {
    use codeck_core::model::SessionQuery;
    let work = tempfile::tempdir().unwrap();
    let ws = fs::canonicalize(work.path()).unwrap().join("ws");
    for repo in ["api", "web", "lib"] {
        fs::create_dir_all(ws.join(repo).join(".git")).unwrap();
    }
    let root = tempfile::tempdir().unwrap();
    let sid = "22222222-3333-4444-5555-666666666666";
    let dir = root.path().join("projects/-ws");
    fs::create_dir_all(&dir).unwrap();
    let main = dir.join(format!("{sid}.jsonl"));

    let edit_with_id = |id: &str, file: &Path| {
        format!(
            r#"[{{"type":"tool_use","id":"{id}","name":"Edit","input":{{"file_path":"{f}"}}}}]"#,
            f = file.display()
        )
    };
    let tool_err = |id: &str| {
        format!(
            r#"[{{"type":"tool_result","tool_use_id":"{id}","is_error":true,"content":"failed"}}]"#
        )
    };

    fs::write(
        &main,
        entry_line("user", "u1", "", sid, &ws, r#""edit repos""#)
            + &entry_line(
                "assistant",
                "a1",
                "u1",
                sid,
                &ws,
                &edit_with_id("tu-api-1", &ws.join("api/a.rs")),
            )
            + &entry_line(
                "assistant",
                "a2",
                "a1",
                sid,
                &ws,
                &edit_with_id("tu-api-2", &ws.join("api/a.rs")),
            )
            + &entry_line(
                "assistant",
                "a3",
                "a2",
                sid,
                &ws,
                &edit_with_id("tu-lib-1", &ws.join("lib/b.rs")),
            )
            + &entry_line(
                "assistant",
                "a4",
                "a3",
                sid,
                &ws,
                &edit_with_id("tu-web-1", &ws.join("web/c.rs")),
            )
            + &entry_line(
                "assistant",
                "a5",
                "a4",
                sid,
                &ws,
                &edit_with_id("tu-web-2", &ws.join("web/d.rs")),
            ),
    )
    .unwrap();

    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();

    let id = |name: &str| ws.join(name).to_string_lossy().into_owned();
    let edited_ids = || {
        let mut v = engine
            .list_sessions(&SessionQuery::default())
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
            .edited_project_ids;
        v.sort();
        v
    };
    assert_eq!(edited_ids(), vec![id("api"), id("lib"), id("web")]);

    // 1. Non-edit append: projects_changed stays false and edited_project_ids is preserved.
    append(
        &main,
        &(entry_line("user", "u2", "a5", sid, &ws, r#""just chatting""#)
            + &entry_line(
                "assistant",
                "a6",
                "u2",
                sid,
                &ws,
                r#"[{"type":"text","text":"ok"}]"#,
            )),
    );
    let cs = engine.apply_changes(std::slice::from_ref(&main)).unwrap();
    assert!(!cs.projects_changed);
    assert_eq!(edited_ids(), vec![id("api"), id("lib"), id("web")]);

    // 2. Appending is_error:true for the sole `lib` edit removes `lib` from session_projects.
    append(
        &main,
        &entry_line("user", "u3", "a6", sid, &ws, &tool_err("tu-lib-1")),
    );
    let cs = engine.apply_changes(std::slice::from_ref(&main)).unwrap();
    assert!(cs.projects_changed);
    assert_eq!(edited_ids(), vec![id("api"), id("web")]);

    // 3. Appending is_error:true for one of two `api/a.rs` edits keeps `api`.
    append(
        &main,
        &entry_line("user", "u4", "u3", sid, &ws, &tool_err("tu-api-1")),
    );
    let cs = engine.apply_changes(std::slice::from_ref(&main)).unwrap();
    assert!(!cs.projects_changed);
    assert_eq!(edited_ids(), vec![id("api"), id("web")]);

    // 4. Appending is_error:true for `web/c.rs` keeps `web` (since `web/d.rs` is still valid),
    //    then failing `web/d.rs` removes `web`.
    append(
        &main,
        &entry_line("user", "u5", "u4", sid, &ws, &tool_err("tu-web-1")),
    );
    let cs = engine.apply_changes(std::slice::from_ref(&main)).unwrap();
    assert!(!cs.projects_changed);
    assert_eq!(edited_ids(), vec![id("api"), id("web")]);

    append(
        &main,
        &entry_line("user", "u6", "u5", sid, &ws, &tool_err("tu-web-2")),
    );
    let cs = engine.apply_changes(std::slice::from_ref(&main)).unwrap();
    assert!(cs.projects_changed);
    assert_eq!(edited_ids(), vec![id("api")]);

    // 5. Incremental DB state matches a fresh full-scan oracle identically.
    let oracle_cache = tempfile::tempdir().unwrap();
    let oracle_engine = open_engine(root.path(), oracle_cache.path());
    oracle_engine.scan_all(&|_| {}).unwrap();
    let db = Connection::open(cache.path().join("index.sqlite")).unwrap();
    let oracle = Connection::open(oracle_cache.path().join("index.sqlite")).unwrap();
    assert_eq!(index_dump(&db), index_dump(&oracle));
}
