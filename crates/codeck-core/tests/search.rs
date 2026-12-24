//! Search: query parsing, FTS / LIKE / Mixed search over the phase-2 text index, filters,
//! hit addressing (subagents, abandoned Branches), the tool-output scan, ⌘F and jump resolution.
//! Fixture copies in temp dirs only.
mod common;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use codeck_core::model::{
    AppError, DataRootSource, ErrorCode, FindLocation, FindRequest, JumpRequest, SearchMode,
    SearchRequest, SearchResponse, SearchRole, TranscriptRequest, TranscriptScope,
};
use codeck_core::search::query::{fts_phrase, is_fts_term};
use codeck_core::search::{fts, parse_query};
use codeck_core::{Engine, EngineConfig};
use common::engine::{Env, data_root, open_engine};
use common::{fixture_root, ids};
use rusqlite::Connection;
use serde_json::Value;

/// A data root holding the given fixture scenarios, scanned and fully text-indexed.
fn indexed(scenarios: &[&str]) -> Env {
    Env::indexed(data_root(scenarios))
}

impl Env {
    fn search(&self, query: &str) -> SearchResponse {
        self.engine.search(&req(query)).unwrap()
    }

    fn file(&self, rel: &str) -> PathBuf {
        self.root.path().join("projects").join(rel)
    }
}

fn req(query: &str) -> SearchRequest {
    SearchRequest {
        query: query.to_owned(),
        project_id: None,
        max_sessions: 50,
        hits_per_session: 50,
    }
}

/// (session id, hit node ids) per group, for mode-independent comparisons.
fn shape(r: &SearchResponse) -> Vec<(String, u32, Vec<String>)> {
    r.groups
        .iter()
        .map(|g| {
            let mut ids: Vec<String> = g.hits.iter().map(|h| h.node_id.clone()).collect();
            ids.sort();
            (g.session.id.clone(), g.hit_count, ids)
        })
        .collect()
}

fn snippet_text(r: &SearchResponse) -> Vec<String> {
    r.groups
        .iter()
        .flat_map(|g| &g.hits)
        .map(|h| h.snippet.iter().map(|p| p.text.as_str()).collect())
        .collect()
}

/// uuid of the first entry of `path` whose text content contains `needle`.
fn uuid_with(path: &Path, needle: &str) -> String {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| l.contains(needle))
        .find_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            v["uuid"].as_str().map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("no entry with {needle:?} in {}", path.display()))
}

/// leafUuid of the last `last-prompt` entry.
fn last_leaf(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "last-prompt")
        .filter_map(|v| v["leafUuid"].as_str().map(str::to_owned))
        .next_back()
        .unwrap()
}

fn append_prompt(path: &Path, uuid: &str, parent: &str, sid: &str, text: &str) {
    let line = serde_json::json!({
        "type": "user", "uuid": uuid, "parentUuid": parent, "sessionId": sid,
        "timestamp": "2026-10-07T10:00:00.000Z",
        "message": {"role": "user", "content": text},
    });
    let mut f = OpenOptions::new().append(true).open(path).unwrap();
    writeln!(f, "{line}").unwrap();
}

// ------------------------------------------------------------------ parser

#[test]
fn parser_phrases_exclusions_and_errors() {
    let q = parse_query(r#"retry "exponential backoff" -flaky -"dead code""#).unwrap();
    assert_eq!(q.include, ["retry", "exponential backoff"]);
    assert_eq!(q.exclude, ["flaky", "dead code"]);
    // Inner quotes of a word are literal; an unterminated phrase runs to the end; "-" alone is a term.
    let q = parse_query(r#"key="v" - "open end"#).unwrap();
    assert_eq!(q.include, [r#"key="v""#, "-", "open end"]);

    let err: AppError = parse_query("-foo -\"bar baz\"").unwrap_err().into();
    assert_eq!(err.code, ErrorCode::InvalidQuery);
    assert_eq!(err.message, "至少需要一个包含词");
    assert!(parse_query("  \"\" ").is_err());

    // Quote doubling and the 3-character trigram threshold (characters, not bytes).
    assert_eq!(fts_phrase(r#"key="v""#), r#""key=""v""""#);
    assert!(is_fts_term("abc") && is_fts_term("重试吧"));
    assert!(!is_fts_term("ab") && !is_fts_term("重试"));
}

// ------------------------------------------------------------------ FTS / LIKE

#[test]
fn fts_and_like_agree_on_ascii() {
    let env = indexed(&["basic", "branch", "subagents", "persisted_and_images"]);
    let db = env.db();
    for q in [
        "retry",
        "Summary",
        "property tests",
        "\"exponential backoff\"",
        "lorem -ipsum",
        "tests -unit",
    ] {
        let a = fts::run(&db, &req(q), false).unwrap();
        let b = fts::run(&db, &req(q), true).unwrap();
        assert_eq!(b.mode, SearchMode::Like);
        assert_ne!(a.mode, SearchMode::Like, "{q}");
        assert!(a.total_hits > 0, "{q} finds something");
        assert_eq!(shape(&a), shape(&b), "{q}");
        assert_eq!(
            (a.total_hits, a.total_sessions),
            (b.total_hits, b.total_sessions)
        );
    }
}

#[test]
fn search_hits_snippets_and_case() {
    let env = indexed(&["basic"]);
    let r = env.search("EXPONENTIAL backoff");
    assert_eq!(r.mode, SearchMode::Fts);
    assert!(r.index_complete);
    assert_eq!(r.groups.len(), 1);
    let g = &r.groups[0];
    assert_eq!(g.session.id, ids::BASIC);
    let roles: Vec<SearchRole> = g.hits.iter().map(|h| h.role).collect();
    assert!(roles.contains(&SearchRole::Assistant), "{roles:?}");
    let hit = g.hits.iter().find(|h| h.role == SearchRole::User).unwrap();
    assert!(hit.on_main_line && hit.agent_id.is_none());
    let marked: Vec<&str> = hit
        .snippet
        .iter()
        .filter(|p| p.hit)
        .map(|p| p.text.as_str())
        .collect();
    assert!(
        marked.iter().any(|t| t.eq_ignore_ascii_case("exponential")),
        "{marked:?}"
    );

    // Short term → LIKE window around the hit.
    let r = env.search("ok");
    assert_eq!(r.mode, SearchMode::Like);
    // Mixed: FTS term + short term.
    let r = env.search("retry ok");
    assert_eq!(r.mode, SearchMode::Mixed);
    // All-short positive + FTS-able exclusion (`Mixed`).
    let only_short = env.search("it");
    let excluded = env.search("it -retry");
    assert_eq!(excluded.mode, SearchMode::Mixed);
    assert!(excluded.total_hits < only_short.total_hits);
    for s in snippet_text(&excluded) {
        assert!(!s.to_lowercase().contains("retry"), "{s}");
    }
    // Invalid query surfaces as an error.
    assert!(env.engine.search(&req("-retry")).is_err());
}

#[test]
fn project_filter_tool_inputs_and_grouping_limits() {
    let env = indexed(&["basic", "branch"]);
    let db = env.db();
    let project: String = db
        .query_row(
            "SELECT project_id FROM sessions WHERE id=?1",
            [ids::BASIC],
            |r| r.get(0),
        )
        .unwrap();
    // "test" appears in both sessions.
    let all = env.search("test");
    assert_eq!(all.groups.len(), 2);
    let r = env
        .engine
        .search(&SearchRequest {
            project_id: Some(project),
            ..req("test")
        })
        .unwrap();
    assert_eq!(r.groups.len(), 1);
    assert_eq!(r.groups[0].session.id, ids::BASIC);

    // The Bash command only exists as a tool input, which is searched too.
    let r = env.search("\"cargo test --lib\"");
    assert_eq!(r.total_hits, 1);
    let hit = &r.groups[0].hits[0];
    assert_eq!(hit.role, SearchRole::ToolInput);
    assert!(
        hit.tool_use_id
            .as_deref()
            .is_some_and(|t| t.starts_with("toolu_"))
    );

    // Grouping limits: one session, one hit, totals still complete.
    let r = env
        .engine
        .search(&SearchRequest {
            max_sessions: 1,
            hits_per_session: 1,
            ..req("test")
        })
        .unwrap();
    assert_eq!(r.groups.len(), 1);
    assert_eq!(r.groups[0].hits.len(), 1);
    assert_eq!(
        (r.total_sessions, r.total_hits),
        (all.total_sessions, all.total_hits)
    );
    assert!(r.groups[0].hit_count > 1 || all.groups.iter().all(|g| g.hit_count == 1));
}

#[test]
fn capped_search_keeps_exact_totals_and_breaks_timestamp_ties() {
    let env = indexed(&["basic", "branch"]);
    let index = codeck_core::index::Index::open(
        &codeck_core::paths::index_db_path(env.cache.path()),
        env.root.path(),
        Default::default(),
    )
    .unwrap();
    index.write(|db| {
    for (sid, node, ts) in [
        (ids::BASIC, "old", Some(-10)),
        (ids::BASIC, "null", None),
        (ids::BASIC, "tie-first", Some(100)),
        (ids::BASIC, "tie-second", Some(100)),
        (ids::BRANCH, "other-session", Some(100)),
    ] {
        db.execute(
            "INSERT INTO msg_text(file_id, session_id, node_uuid, block_idx, role, ts_ms, body)
             VALUES ((SELECT id FROM files WHERE session_id=?1 LIMIT 1), ?1, ?2, 0, 0, ?3, 'synthrank body')",
            rusqlite::params![sid, node, ts],
        ).unwrap();
    }
        Ok(())
    }).unwrap();
    let db = env.db();
    for force_like in [false, true] {
        let request = SearchRequest {
            max_sessions: 2,
            hits_per_session: 3,
            ..req("synthrank")
        };
        let r = fts::run(&db, &request, force_like).unwrap();
        assert_eq!((r.total_sessions, r.total_hits), (2, 5));
        let mut order = [ids::BASIC, ids::BRANCH];
        order.sort_unstable();
        assert_eq!(
            r.groups
                .iter()
                .map(|g| g.session.id.as_str())
                .collect::<Vec<_>>(),
            order
        );
        let group = r
            .groups
            .iter()
            .find(|g| g.session.id == ids::BASIC)
            .unwrap();
        assert_eq!(group.hit_count, 4);
        assert_eq!(
            group
                .hits
                .iter()
                .map(|h| h.node_id.as_str())
                .collect::<Vec<_>>(),
            ["tie-second", "tie-first", "null"]
        );

        let request = SearchRequest {
            max_sessions: 1,
            hits_per_session: 1,
            ..request
        };
        let r = fts::run(&db, &request, force_like).unwrap();
        assert_eq!((r.total_sessions, r.total_hits), (2, 5));
        assert_eq!(r.groups.len(), 1);
        assert_eq!(r.groups[0].session.id, order[0]);
        assert_eq!(r.groups[0].hits.len(), 1);
    }
}

#[test]
fn subagent_hit_carries_agent_and_jumps_into_scope() {
    let env = indexed(&["subagents"]);
    let agent_file = env.file(&format!(
        "{}/{}/subagents/agent-a11b19d522e5e3835.jsonl",
        ids::SUBAGENTS_DIR,
        ids::SUBAGENTS
    ));
    let r = env.search("\"dolore et aliquip ut d\"");
    let hit = r
        .groups
        .iter()
        .flat_map(|g| &g.hits)
        .find(|h| h.agent_id.as_deref() == Some("a11b19d522e5e3835"))
        .expect("hit inside the subagent file");
    assert!(hit.on_main_line);
    assert_eq!(hit.agent_type.as_deref(), Some("codex:codex-rescue"));
    let t = env
        .engine
        .resolve_jump(&JumpRequest {
            session_id: ids::SUBAGENTS.to_owned(),
            node_id: hit.node_id.clone(),
            agent_id: hit.agent_id.clone(),
            tool_use_id: None,
        })
        .unwrap();
    assert!(t.in_subagent);
    assert_eq!(
        t.scope,
        TranscriptScope::Subagent {
            agent_id: "a11b19d522e5e3835".into()
        }
    );
    assert_eq!(t.agent_path, ["a11b19d522e5e3835"]);
    assert_eq!(t.node_id, uuid_with(&agent_file, "dolore et aliquip ut d"));

    // Nested run: agent path runs outermost → innermost.
    let nested_file = env.file(&format!(
        "{}/{}/subagents/agent-a1e2a06b87a0850ff.jsonl",
        ids::SUBAGENTS_DIR,
        ids::SUBAGENTS
    ));
    let first_uuid = uuid_with(&nested_file, "\"uuid\"");
    let t = env
        .engine
        .resolve_jump(&JumpRequest {
            session_id: ids::SUBAGENTS.to_owned(),
            node_id: first_uuid,
            agent_id: Some("a1e2a06b87a0850ff".into()),
            tool_use_id: None,
        })
        .unwrap();
    assert_eq!(
        t.agent_path,
        ["agui-impl-16f075d476ac2e52", "a1e2a06b87a0850ff"]
    );
}

#[test]
fn abandoned_branch_hit_is_off_main_line_and_jump_selects_it() {
    let env = indexed(&["branch"]);
    let main = env.file(&format!("{}/{}.jsonl", ids::BRANCH_DIR, ids::BRANCH));
    for (query, text) in [
        ("\"Now add unit tests\"", "Now add unit tests"),
        ("\"draft one\"", "Summary, draft one."),
    ] {
        let r = env.search(query);
        assert_eq!(r.total_hits, 1, "{query}");
        let hit = &r.groups[0].hits[0];
        assert!(!hit.on_main_line, "{query}");
        assert_eq!(hit.node_id, uuid_with(&main, text));
        let t = env
            .engine
            .resolve_jump(&JumpRequest {
                session_id: ids::BRANCH.to_owned(),
                node_id: hit.node_id.clone(),
                agent_id: None,
                tool_use_id: None,
            })
            .unwrap();
        assert!(t.in_abandoned_branch && !t.in_subagent && !t.needs_hidden);
        assert_eq!(t.branch_choices.len(), 1, "{query}");
        // The choices really select the target.
        let tr = env
            .engine
            .get_transcript(&TranscriptRequest {
                session_id: ids::BRANCH.to_owned(),
                scope: TranscriptScope::Main,
                branch_choices: t.branch_choices.clone(),
                include_hidden: false,
            })
            .unwrap();
        assert!(tr.nodes.iter().any(|n| n.id == t.node_id), "{query}");
    }
    // A Main Line hit needs no choice.
    let r = env.search("\"draft two\"");
    let hit = &r.groups[0].hits[0];
    assert!(hit.on_main_line);
    let t = env
        .engine
        .resolve_jump(&JumpRequest {
            session_id: ids::BRANCH.to_owned(),
            node_id: hit.node_id.clone(),
            agent_id: None,
            tool_use_id: None,
        })
        .unwrap();
    assert!(t.branch_choices.is_empty() && !t.in_abandoned_branch);
}

#[test]
fn jump_maps_absorbed_results_and_flags_hidden() {
    let env = indexed(&["basic"]);
    let main = env.file(&format!("{}/{}.jsonl", ids::BASIC_DIR, ids::BASIC));
    let jump = |node_id: String, tool: Option<&str>| {
        env.engine
            .resolve_jump(&JumpRequest {
                session_id: ids::BASIC.to_owned(),
                node_id,
                agent_id: None,
                tool_use_id: tool.map(str::to_owned),
            })
            .unwrap()
    };
    // The failed Bash result is absorbed by its tool call's assistant node.
    let result_uuid = uuid_with(&main, "cannot find value");
    let t = jump(result_uuid, None);
    assert_eq!(
        t.tool_use_id.as_deref(),
        Some("toolu_e2ccd9f8e29e53a88b3896")
    );
    assert_eq!(t.node_id, uuid_with(&main, "Running the tests."));
    assert!(!t.needs_hidden);
    // A meta prompt is hidden by default.
    let t = jump(
        uuid_with(&main, "The task tools have not been used recently."),
        None,
    );
    assert!(t.needs_hidden);
    // Unknown ids are NotFound.
    assert!(
        env.engine
            .resolve_jump(&JumpRequest {
                session_id: ids::BASIC.to_owned(),
                node_id: "nope".into(),
                agent_id: None,
                tool_use_id: None,
            })
            .is_err()
    );
}

#[test]
fn ask_answers_are_user_hits_that_jump_to_the_call() {
    let env = indexed(&["basic"]);
    let ask = "toolu_0118zFb2snzn5S8uBwkUiEUn";
    let r = env.search("consectetur adipis");
    let hits: Vec<_> = r
        .groups
        .iter()
        .flat_map(|g| &g.hits)
        .filter(|h| h.tool_use_id.as_deref() == Some(ask) && h.role == SearchRole::User)
        .collect();
    assert_eq!(hits.len(), 1);
    let t = env
        .engine
        .resolve_jump(&JumpRequest {
            session_id: ids::BASIC.to_owned(),
            node_id: hits[0].node_id.clone(),
            agent_id: None,
            tool_use_id: hits[0].tool_use_id.clone(),
        })
        .unwrap();
    assert_eq!(t.tool_use_id.as_deref(), Some(ask));
    // The call's message is displayed under its first fragment.
    assert_eq!(t.node_id, "e690b132-a297-4571-8770-7a7fe24e9456");
}

#[test]
fn append_makes_new_text_searchable_including_cjk_and_quotes() {
    let env = indexed(&["basic"]);
    let main =
        fs::canonicalize(env.file(&format!("{}/{}.jsonl", ids::BASIC_DIR, ids::BASIC))).unwrap();
    assert_eq!(env.search("重试").total_hits, 0);
    append_prompt(
        &main,
        "u-appended-1",
        &last_leaf(&main),
        ids::BASIC,
        r#"给重试逻辑加上 jitter，配置 key="retry" 保持不变"#,
    );
    env.engine
        .apply_changes(std::slice::from_ref(&main))
        .unwrap();
    env.engine
        .index_text_backlog(&|_| {}, &AtomicBool::new(false))
        .unwrap();

    let two = env.search("重试");
    assert_eq!(two.mode, SearchMode::Like);
    assert_eq!(two.total_hits, 1);
    let hit = &two.groups[0].hits[0];
    assert_eq!(hit.node_id, "u-appended-1");
    assert!(
        hit.on_main_line,
        "the appended prompt extends the Main Line"
    );
    assert!(hit.snippet.iter().any(|p| p.hit && p.text == "重试"));
    // Short terms with and without ASCII letters together, and as an exclusion.
    assert_eq!(env.search("JI 重试").total_hits, 1);
    assert_eq!(env.search("jitter -重试").total_hits, 0);
    assert_eq!(env.search("jitter -试重").total_hits, 1);

    let three = env.search("重试逻");
    assert_eq!(three.mode, SearchMode::Fts);
    assert_eq!(three.total_hits, 1);
    // Inner quotes are doubled in the FTS phrase.
    assert_eq!(env.search(r#"key="retry""#).total_hits, 1);
    assert_eq!(env.search(r#"key="retryx""#).total_hits, 0);
}

#[test]
fn backlog_commits_a_transaction_even_when_asked_to_yield() {
    let root = fixture_root("basic");
    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();
    let r = engine.search(&req("retry")).unwrap();
    assert!(!r.index_complete && r.total_hits == 0);
    // A yield request is honoured only after a commit, so the backlog never starves; the
    // fixture fits in one transaction, so it completes.
    engine
        .index_text_backlog(&|_| {}, &AtomicBool::new(true))
        .unwrap();
    let r = engine.search(&req("retry")).unwrap();
    assert!(r.index_complete && r.total_hits > 0);
    assert!(engine.index_status().text_ready);
}

// ------------------------------------------------------------------ ⌘F

#[test]
fn find_in_session_covers_text_inputs_and_full_outputs() {
    let env = indexed(&["persisted_and_images", "basic"]);
    let find = |sid: &str, query: &str| {
        env.engine
            .find_in_session(&FindRequest {
                session_id: sid.to_owned(),
                scope: TranscriptScope::Main,
                branch_choices: Vec::new(),
                include_hidden: false,
                query: query.to_owned(),
            })
            .unwrap()
    };
    // Only in the persisted file (beyond the inline preview).
    let r = find(ids::PERSISTED, "08:00:59.463");
    assert_eq!(r.total, 1);
    assert_eq!(
        r.matches[0].location,
        FindLocation::ToolOutput {
            tool_use_id: "toolu_01YSyvoRkw4Y1Uz3WMi4zHxr".into()
        }
    );
    // Prompt text, assistant text and a tool input (TodoWrite "Add retry loop"), case-insensitive.
    let r = find(ids::BASIC, "RETRY");
    let locs: Vec<&FindLocation> = r.matches.iter().map(|m| &m.location).collect();
    assert!(locs.contains(&&FindLocation::Text));
    assert!(
        locs.iter()
            .any(|l| matches!(l, FindLocation::ToolInput { .. }))
    );
    assert_eq!(r.total, r.matches.iter().map(|m| m.count).sum::<u32>());
    assert_eq!(find(ids::BASIC, "  ").total, 0);
}

// ------------------------------------------------------------------ real-root measurement

/// Full text index time, DB size and query latencies on a real data root (read-only, temp
/// cache). `CODECK_BENCH_ROOT=~/.claude cargo test -p codeck-core --release --test search -- --ignored --nocapture`
#[test]
#[ignore]
fn measure_real_root() {
    let root = std::env::var("CODECK_BENCH_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dirs_home().join(".claude"));
    // `CV_BENCH_CACHE` keeps the index for repeated query runs; default is a fresh temp dir.
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir =
        std::env::var("CV_BENCH_CACHE").map_or_else(|_| tmp.path().to_path_buf(), PathBuf::from);
    let engine = Engine::open(EngineConfig {
        data_root: root.clone(),
        data_root_source: DataRootSource::Settings,
        agy_root: cache_dir.join("__agy"),
        codex_root: cache_dir.join("__haa").join("__codex"),
        pi_root: cache_dir.join("__haa").join("__pi"),
        haa_home: cache_dir.join("__haa"),
        cache_dir: cache_dir.clone(),
    })
    .unwrap();
    let t = std::time::Instant::now();
    engine.scan_all(&|_| {}).unwrap();
    println!("metadata scan: {:.2}s", t.elapsed().as_secs_f64());
    let db_path = cache_dir.join("index.sqlite");
    let size = |p: &Path| {
        ["", "-wal"]
            .iter()
            .map(|s| fs::metadata(format!("{}{s}", p.display())).map_or(0, |m| m.len()))
            .sum::<u64>() as f64
            / 1e6
    };
    println!("db after metadata: {:.1} MB", size(&db_path));
    let t = std::time::Instant::now();
    engine
        .index_text_backlog(&|_| {}, &AtomicBool::new(false))
        .unwrap();
    println!("text index: {:.2}s", t.elapsed().as_secs_f64());
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let (rows, bytes): (i64, i64) = db
        .query_row(
            "SELECT count(*), coalesce(sum(length(CAST(body AS BLOB))), 0) FROM msg_text",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    println!(
        "msg_text: {rows} rows, {:.1} MB text; db: {:.1} MB",
        bytes as f64 / 1e6,
        size(&db_path)
    );
    for q in [
        "error",
        "retry backoff",
        "\"cargo test\"",
        "重试",
        "搜索",
        "ok -error",
        "数据库连接",
    ] {
        let mut best = f64::MAX;
        let mut r = None;
        for _ in 0..3 {
            let resp = engine
                .search(&SearchRequest {
                    hits_per_session: 5,
                    ..req(q)
                })
                .unwrap();
            best = best.min(resp.elapsed_ms);
            r = Some(resp);
        }
        let r = r.unwrap();
        println!(
            "query {q:<16} mode {:?}: {:.1} ms, {} hits in {} sessions",
            r.mode, best, r.total_hits, r.total_sessions
        );
    }
}

fn dirs_home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap())
}

#[test]
fn han_pair_search_preserves_exact_matches_and_updates_on_rewrite() {
    let env = indexed(&["basic"]);
    let main =
        fs::canonicalize(env.file(&format!("{}/{}.jsonl", ids::BASIC_DIR, ids::BASIC))).unwrap();
    let original = fs::read(&main).unwrap();
    let leaf = last_leaf(&main);
    for (id, text) in [
        ("u-han-1", "狙击测试测试 部署 𠀀𠀁"),
        ("u-han-2", "测试没有部署之外的词"),
        ("u-han-3", "测　试 试测 𠀀a𠀁"),
    ] {
        append_prompt(&main, id, &leaf, ids::BASIC, text);
    }
    let sync = || {
        env.engine
            .apply_changes(std::slice::from_ref(&main))
            .unwrap();
        env.engine
            .index_text_backlog(&|_| {}, &AtomicBool::new(false))
            .unwrap();
    };
    sync();
    let db = env.db();
    for q in [
        "测试",
        "𠀀𠀁",
        "测试 部署",
        "测试 -部署",
        "测试 -𠀀𠀁",
        r#""测　试""#,
        "狙击",
    ] {
        let mut fast = env.search(q);
        let mut slow = fts::run(&db, &req(q), true).unwrap();
        fast.elapsed_ms = 0.0;
        slow.elapsed_ms = 0.0;
        slow.mode = fast.mode;
        assert_eq!(
            serde_json::to_value(fast).unwrap(),
            serde_json::to_value(slow).unwrap(),
            "{q}"
        );
    }
    assert_eq!(env.search("测试").total_hits, 2);
    assert_eq!(env.search("𠀀𠀁").total_hits, 1);
    fs::write(&main, original).unwrap();
    sync();
    assert_eq!(env.search("测试").total_hits, 0);
    append_prompt(&main, "u-han-4", &leaf, ids::BASIC, "重跑部署");
    sync();
    assert_eq!(env.search("部署").total_hits, 1);
    assert_eq!(env.search("测试").total_hits, 0);
}

#[test]
fn first_batch_exposes_recent_han_hits_and_exact_partial_coverage() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("projects").join("-synthetic-recent");
    fs::create_dir_all(&folder).unwrap();
    let session = |i: usize| format!("12345678-1234-4234-a234-{i:012x}");
    for i in 0..12 {
        let id = session(i);
        let entry = serde_json::json!({
            "type":"user","uuid":format!("u{i}"),"sessionId":id,"cwd":"/synthetic/recent",
            "timestamp":format!("2026-10-07T10:{i:02}:00.000Z"),
            "message":{"role":"user","content":"首批测试"}
        });
        fs::write(folder.join(format!("{id}.jsonl")), format!("{entry}\n")).unwrap();
    }
    let cache = tempfile::tempdir().unwrap();
    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();
    let cancel = AtomicBool::new(true);
    assert!(engine.index_text_backlog(&|_| {}, &cancel).is_err());
    let partial = engine.search(&req("测试")).unwrap();
    assert!(!partial.index_complete);
    assert_eq!(partial.total_hits, 8);
    assert_eq!(partial.groups[0].session.id, session(11));
    assert_eq!(partial.groups[7].session.id, session(4));
    engine
        .index_text_backlog(&|_| {}, &AtomicBool::new(false))
        .unwrap();
    let final_results = engine.search(&req("测试")).unwrap();
    assert!(final_results.index_complete);
    assert_eq!(final_results.total_hits, 12);
}

// ------------------------------------------------------------------ ⌘F caching & benchmark

/// Reads `/proc/thread-self/io` `rchar` on Linux for per-thread disk-read accounting.
fn proc_rchar() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = fs::read_to_string("/proc/thread-self/io").ok()?;
        text.lines()
            .find_map(|l| l.strip_prefix("rchar:"))
            .and_then(|v| v.trim().parse::<u64>().ok())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Measures the thread-local `rchar` delta of `f`, subtracting the tiny read of
/// `/proc/thread-self/io` itself.
fn measure_rchar<T>(f: impl FnOnce() -> T) -> (T, Option<u64>) {
    let base_a = proc_rchar();
    let base_b = proc_rchar();
    let self_overhead = base_a.zip(base_b).map(|(a, b)| b.saturating_sub(a));
    let before = proc_rchar();
    let out = f();
    let after = proc_rchar();
    let delta = before
        .zip(after)
        .zip(self_overhead)
        .map(|((b, a), ov)| a.saturating_sub(b).saturating_sub(ov));
    (out, delta)
}

/// Writes a synthetic Claude session with `turns` user/assistant pairs and `num_persisted`
/// persisted tool-output files of `persisted_bytes` bytes each.
fn write_persisted_bench_session(
    root: &Path,
    sid: &str,
    turns: usize,
    num_persisted: usize,
    persisted_bytes: usize,
) -> (PathBuf, Vec<PathBuf>) {
    let project_dir = root.join("projects").join("-synthetic-find-bench");
    let tool_results_dir = project_dir.join(sid).join("tool-results");
    fs::create_dir_all(&tool_results_dir).unwrap();

    let mut persisted_paths = Vec::with_capacity(num_persisted);
    let marker = "FINAL_SENTINEL\n";
    let pad_line = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ__\n";
    for i in 0..num_persisted {
        let name = format!("tool-out-{i:03}.txt");
        let path = tool_results_dir.join(&name);
        let mut buf = String::with_capacity(persisted_bytes);
        while buf.len() + pad_line.len() + marker.len() <= persisted_bytes {
            buf.push_str(pad_line);
        }
        buf.push_str(marker);
        while buf.len() < persisted_bytes {
            buf.push('z');
        }
        fs::write(&path, &buf).unwrap();
        persisted_paths.push(path);
    }

    let jsonl_path = project_dir.join(format!("{sid}.jsonl"));
    let mut out = String::new();
    let mut parent: Option<String> = None;
    let step = (turns / num_persisted.max(1)).max(1);
    let mut persisted_idx = 0usize;

    for t in 0..turns {
        let u_id = format!("u-{t:04}");
        let a_id = format!("a-{t:04}");
        let u_entry = serde_json::json!({
            "type": "user",
            "uuid": u_id,
            "parentUuid": parent,
            "sessionId": sid,
            "cwd": "/synthetic/find-bench",
            "timestamp": format!("2026-10-08T00:{:02}:{:02}.000Z", (t / 60) % 60, t % 60),
            "message": { "role": "user", "content": format!("User turn {t}: check logs for status") }
        });
        out.push_str(&u_entry.to_string());
        out.push('\n');

        let attach_persisted = persisted_idx < num_persisted && (t % step == 0 || t == turns - 1);
        if attach_persisted {
            let tool_id = format!("toolu_bench_{persisted_idx:03}");
            let fname = format!("tool-out-{persisted_idx:03}.txt");
            let tr_id = format!("tr-{t:04}");
            let a_entry = serde_json::json!({
                "type": "assistant",
                "uuid": a_id,
                "parentUuid": u_id,
                "sessionId": sid,
                "timestamp": format!("2026-10-08T00:{:02}:{:02}.200Z", (t / 60) % 60, t % 60),
                "message": {
                    "id": format!("msg-{t:04}"),
                    "role": "assistant",
                    "content": [
                        { "type": "thinking", "thinking": format!("Inspecting output {persisted_idx}") },
                        { "type": "tool_use", "id": tool_id, "name": "Bash", "input": { "command": format!("cat {fname}"), "meta": { "idx": persisted_idx, "tag": "bench_tag" } } },
                        { "type": "text", "text": format!("Ran command for {fname}") }
                    ]
                }
            });
            let tr_entry = serde_json::json!({
                "type": "user",
                "uuid": tr_id,
                "parentUuid": a_id,
                "sessionId": sid,
                "timestamp": format!("2026-10-08T00:{:02}:{:02}.500Z", (t / 60) % 60, t % 60),
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": tool_id,
                        "content": format!("<persisted-output>\nOutput too large. Full output saved to: /tmp/tool-results/{fname}\nPreview:\npreview line {persisted_idx}\n</persisted-output>")
                    }]
                }
            });
            out.push_str(&a_entry.to_string());
            out.push('\n');
            out.push_str(&tr_entry.to_string());
            out.push('\n');
            parent = Some(tr_id);
            persisted_idx += 1;
        } else {
            let a_entry = serde_json::json!({
                "type": "assistant",
                "uuid": a_id,
                "parentUuid": u_id,
                "sessionId": sid,
                "timestamp": format!("2026-10-08T00:{:02}:{:02}.500Z", (t / 60) % 60, t % 60),
                "message": {
                    "id": format!("msg-{t:04}"),
                    "role": "assistant",
                    "content": [{ "type": "text", "text": format!("Assistant reply {t}: everything looks normal.") }]
                }
            });
            out.push_str(&a_entry.to_string());
            out.push('\n');
            parent = Some(a_id);
        }
    }
    fs::write(&jsonl_path, &out).unwrap();
    (jsonl_path, persisted_paths)
}

#[test]
fn find_in_session_caches_views_and_persisted_outputs_across_keystrokes_and_appends() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let sid = "11111111-2222-4333-8444-555555555555";
    let file_bytes = 256 * 1024; // 256 KiB each, 1.5 MiB total
    let (jsonl_path, persisted_paths) =
        write_persisted_bench_session(root.path(), sid, 24, 6, file_bytes);

    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();

    let find = |q: &str| {
        engine
            .find_in_session(&FindRequest {
                session_id: sid.to_owned(),
                scope: TranscriptScope::Main,
                branch_choices: Vec::new(),
                include_hidden: false,
                query: q.to_owned(),
            })
            .unwrap()
    };

    // Cold first query populates the searchable view and persisted output cache.
    let r_cold = find("f");
    assert!(r_cold.total >= 6);

    // Warm incremental keystrokes must not re-read persisted files from disk.
    let (_, warm_rchar) = measure_rchar(|| {
        for q in ["fi", "fin", "fina", "final", "final_sentinel"] {
            let r = find(q);
            assert!(
                r.total >= 6,
                "query {q:?} should match all 6 persisted files"
            );
        }
    });
    if let Some(delta) = warm_rchar {
        assert_eq!(
            delta, 0,
            "warm queries should read 0 bytes from disk (rchar delta={delta} bytes)"
        );
    }

    // Live append invalidates the searchable view immediately while keeping unchanged persisted
    // outputs cached (zero disk reads for the 6 x 256 KiB persisted files).
    let last_uuid = "a-0023";
    let appended = serde_json::json!({
        "type": "user",
        "uuid": "u-appended",
        "parentUuid": last_uuid,
        "sessionId": sid,
        "cwd": "/synthetic/find-bench",
        "timestamp": "2026-10-08T01:00:00.000Z",
        "message": { "role": "user", "content": "LIVE_APPEND_UNIQUE_TOKEN" }
    });
    let mut f = OpenOptions::new().append(true).open(&jsonl_path).unwrap();
    writeln!(f, "{appended}").unwrap();
    drop(f);

    let ((r_new, r_sentinel), append_rchar) =
        measure_rchar(|| (find("live_append_unique_token"), find("final_sentinel")));
    assert_eq!(r_new.total, 1);
    assert_eq!(r_new.matches[0].node_id, "u-appended");
    assert_eq!(r_sentinel.total, 6);
    if let Some(delta) = append_rchar {
        assert!(
            delta < 16 * 1024,
            "live-append refresh should reuse cached persisted outputs (rchar delta={delta} bytes)"
        );
    }

    // Modifying a persisted file with the same byte size and bumped mtime_ns invalidates its cache entry.
    let target = &persisted_paths[0];
    let old_text = fs::read_to_string(target).unwrap();
    let new_text = old_text.replacen("FINAL_SENTINEL", "REWRITTEN_MARK", 1);
    assert_eq!(old_text.len(), new_text.len());
    fs::write(target, &new_text).unwrap();
    let file = OpenOptions::new().write(true).open(target).unwrap();
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    file.set_modified(future).unwrap();
    drop(file);

    assert_eq!(find("final_sentinel").total, 5);
    assert_eq!(find("rewritten_mark").total, 1);
}

#[test]
fn find_in_session_persisted_cache_budget_and_oversized_fallback() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let sid = "22222222-3333-4444-8555-666666666666";
    // 3 persisted files: 2 small (120 KiB each) + 1 oversized (400 KiB), cache budget = 300 KiB.
    let (_, persisted_paths) = write_persisted_bench_session(root.path(), sid, 6, 3, 120 * 1024);
    let oversized_text = format!("{}OVERSIZED_ONLY_MARKER\n", "p".repeat(400 * 1024));
    fs::write(&persisted_paths[2], &oversized_text).unwrap();

    let engine =
        open_engine(root.path(), cache.path()).with_persisted_output_cache_bytes(300 * 1024);
    engine.scan_all(&|_| {}).unwrap();

    let find = |q: &str| {
        engine
            .find_in_session(&FindRequest {
                session_id: sid.to_owned(),
                scope: TranscriptScope::Main,
                branch_choices: Vec::new(),
                include_hidden: false,
                query: q.to_owned(),
            })
            .unwrap()
    };

    // Oversized file is still searchable via direct read_capped fallback, and small files still match.
    assert_eq!(find("oversized_only_marker").total, 1);
    assert_eq!(find("final_sentinel").total, 2);
}

#[test]
fn find_in_session_keys_by_scope_branch_and_hidden() {
    let env = indexed(&["subagents", "branch"]);
    let find_opts = |sid: &str, scope: TranscriptScope, include_hidden: bool, query: &str| {
        env.engine
            .find_in_session(&FindRequest {
                session_id: sid.to_owned(),
                scope,
                branch_choices: Vec::new(),
                include_hidden,
                query: query.to_owned(),
            })
            .unwrap()
    };
    let t = env
        .engine
        .get_transcript(&TranscriptRequest {
            session_id: ids::SUBAGENTS.to_owned(),
            scope: TranscriptScope::Main,
            branch_choices: Vec::new(),
            include_hidden: false,
        })
        .unwrap();
    let agent_id = t.subagents[0].agent_id.clone();

    let main_res = find_opts(ids::SUBAGENTS, TranscriptScope::Main, false, "the");
    let sub_res = find_opts(
        ids::SUBAGENTS,
        TranscriptScope::Subagent {
            agent_id: agent_id.clone(),
        },
        false,
        "the",
    );
    let hidden_res = find_opts(ids::SUBAGENTS, TranscriptScope::Main, true, "the");
    // Repeat calls hit cache and must return identical results per key.
    assert_eq!(
        main_res,
        find_opts(ids::SUBAGENTS, TranscriptScope::Main, false, "the")
    );
    assert_eq!(
        sub_res,
        find_opts(
            ids::SUBAGENTS,
            TranscriptScope::Subagent { agent_id },
            false,
            "the",
        )
    );
    assert_eq!(
        hidden_res,
        find_opts(ids::SUBAGENTS, TranscriptScope::Main, true, "the")
    );
    assert_ne!(main_res, sub_res);
}

#[test]
fn find_in_session_supports_worker_sessions_agy_codex_and_pi() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let agy_root = root.path().join("agy");
    let codex_root = root.path().join("codex");
    let pi_root = root.path().join("pi");
    let haa_home = root.path().join("haa");

    // Agy session
    let agy_sid = "agy-find-test";
    let agy_dir = agy_root
        .join("brain")
        .join(agy_sid)
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&agy_dir).unwrap();
    fs::write(
        agy_dir.join("transcript_full.jsonl"),
        concat!(
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-27T00:00:00Z","content":"<USER_REQUEST>AGY_UNIQUE_PROMPT</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-27T00:00:01Z","content":"AGY_UNIQUE_REPLY"}"#,
            "\n",
        ),
    )
    .unwrap();

    // Codex session
    let codex_sid = "019a1111-2222-7333-8444-555555555555";
    let codex_dir = codex_root.join("sessions/2026/11/27");
    fs::create_dir_all(&codex_dir).unwrap();
    fs::write(
        codex_dir.join(format!("rollout-2026-11-27T00-00-00-{codex_sid}.jsonl")),
        concat!(
            r#"{"timestamp":"2026-11-27T00:00:00Z","type":"session_meta","payload":{"id":"019a1111-2222-7333-8444-555555555555","cwd":"/tmp"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-27T00:00:01Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","id":"u1","content":[{"type":"text","text":"CODEX_UNIQUE_PROMPT"}]}}}"#,
            "\n",
            r#"{"timestamp":"2026-11-27T00:00:02Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","id":"m1","content":[{"type":"Text","text":"CODEX_UNIQUE_REPLY"}],"phase":"final_answer"}}}"#,
            "\n",
        ),
    )
    .unwrap();

    // Pi session
    let pi_sid = "pi-find-test";
    let pi_dir = pi_root.join("sessions/--tmp--");
    fs::create_dir_all(&pi_dir).unwrap();
    fs::write(
        pi_dir.join(format!("2026-11-27T00-00-00-000Z_{pi_sid}.jsonl")),
        concat!(
            r#"{"type":"session","version":3,"id":"pi-find-test","timestamp":"2026-11-27T00:00:00Z","cwd":"/tmp"}"#,
            "\n",
            r#"{"type":"message","id":"m1","parentId":null,"timestamp":"2026-11-27T00:00:01Z","message":{"role":"user","content":[{"type":"text","text":"PI_UNIQUE_PROMPT"}]}}"#,
            "\n",
            r#"{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-11-27T00:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"PI_UNIQUE_REPLY"}]}}"#,
            "\n",
        ),
    )
    .unwrap();

    let engine = Engine::open(EngineConfig {
        data_root: root.path().join("claude"),
        data_root_source: DataRootSource::Settings,
        agy_root,
        codex_root,
        pi_root,
        haa_home,
        cache_dir: cache.path().to_path_buf(),
    })
    .unwrap();

    for (sid, q) in [
        (agy_sid, "agy_unique"),
        (codex_sid, "codex_unique"),
        (pi_sid, "pi_unique"),
    ] {
        let req = FindRequest {
            session_id: sid.to_owned(),
            scope: TranscriptScope::Main,
            branch_choices: Vec::new(),
            include_hidden: false,
            query: q.to_owned(),
        };
        let first = engine.find_in_session(&req).unwrap();
        let second = engine.find_in_session(&req).unwrap();
        assert_eq!(first.total, 2, "worker {sid} should match prompt + reply");
        assert_eq!(first, second);
    }
}

/// Repeatable release benchmark: 400-turn session with 20 x 2 MiB (40 MiB) persisted outputs.
/// Run with:
/// `cargo test -p codeck-core --release --test search benchmark_find_in_session_400_turns_40mib -- --ignored --nocapture`
#[test]
#[ignore]
fn benchmark_find_in_session_400_turns_40mib() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let sid = "40000000-0000-4000-8000-000000000400";
    let (jsonl_path, _) = write_persisted_bench_session(root.path(), sid, 400, 20, 2 * 1024 * 1024);

    let engine = open_engine(root.path(), cache.path());
    engine.scan_all(&|_| {}).unwrap();

    // Warm the session assembly cache so the benchmark isolates find_in_session work.
    let _ = engine
        .get_transcript(&TranscriptRequest {
            session_id: sid.to_owned(),
            scope: TranscriptScope::Main,
            branch_choices: Vec::new(),
            include_hidden: false,
        })
        .unwrap();

    let queries = ["f", "fi", "fin", "fina", "final", "final_sentinel"];
    let make_req = |q: &str| FindRequest {
        session_id: sid.to_owned(),
        scope: TranscriptScope::Main,
        branch_choices: Vec::new(),
        include_hidden: false,
        query: q.to_owned(),
    };

    // Uncached baseline using transcript::assemble::find::find directly.
    let loaded = transcript::assemble::LoadedFile {
        path: jsonl_path.clone(),
        role: codeck_core::model::FileRole::Main,
        agent_id: None,
        records: transcript::parse::parse_bytes(&fs::read(&jsonl_path).unwrap(), 0).records,
    };
    let session_dir = jsonl_path.parent().unwrap().join(sid);
    let assembled = transcript::assemble::assemble(
        sid,
        &session_dir,
        vec![loaded],
        transcript::assemble::SessionSidecar::default(),
    );
    let ((baseline_results, base_elapsed), base_rchar) = measure_rchar(|| {
        let t_base = std::time::Instant::now();
        let mut results = Vec::new();
        for q in queries {
            results.push(transcript::assemble::find::find(&assembled, &make_req(q), None).unwrap());
        }
        (results, t_base.elapsed())
    });

    // Cached Engine::find_in_session: cold first query + 5 warm queries.
    let ((cold_res, cold_elapsed), cold_rchar) = measure_rchar(|| {
        let t_cold = std::time::Instant::now();
        let res = engine.find_in_session(&make_req(queries[0])).unwrap();
        (res, t_cold.elapsed())
    });
    assert_eq!(cold_res, baseline_results[0]);

    let (warm_elapsed, warm_rchar) = measure_rchar(|| {
        let t_warm = std::time::Instant::now();
        for (idx, q) in queries[1..].iter().enumerate() {
            let res = engine.find_in_session(&make_req(q)).unwrap();
            assert_eq!(res, baseline_results[idx + 1]);
        }
        t_warm.elapsed()
    });

    // Live-append refresh query (append turn 400 and search).
    let appended = serde_json::json!({
        "type": "user",
        "uuid": "u-0400",
        "parentUuid": "a-0399",
        "sessionId": sid,
        "cwd": "/synthetic/find-bench",
        "timestamp": "2026-10-08T02:00:00.000Z",
        "message": { "role": "user", "content": "Live append turn with FINAL_SENTINEL" }
    });
    let mut f = OpenOptions::new().append(true).open(&jsonl_path).unwrap();
    writeln!(f, "{appended}").unwrap();
    drop(f);

    let ((append_res, append_elapsed), append_rchar) = measure_rchar(|| {
        let t_append = std::time::Instant::now();
        let res = engine.find_in_session(&make_req("final_sentinel")).unwrap();
        (res, t_append.elapsed())
    });
    assert_eq!(append_res.total, baseline_results[5].total + 1);

    let total_cached = cold_elapsed + warm_elapsed;
    let avg_warm_ms = warm_elapsed.as_secs_f64() * 1000.0 / 5.0;
    println!(
        "UNCACHED (6 queries): total={:.2} ms ({:.2} ms/query), rchar={:.2} MiB",
        base_elapsed.as_secs_f64() * 1000.0,
        base_elapsed.as_secs_f64() * 1000.0 / 6.0,
        base_rchar.unwrap_or(0) as f64 / (1024.0 * 1024.0),
    );
    println!(
        "CACHED cold (1st query): {:.2} ms, rchar={:.2} MiB",
        cold_elapsed.as_secs_f64() * 1000.0,
        cold_rchar.unwrap_or(0) as f64 / (1024.0 * 1024.0),
    );
    println!(
        "CACHED warm (5 queries): total={:.2} ms ({:.2} ms/query), rchar={} bytes",
        warm_elapsed.as_secs_f64() * 1000.0,
        avg_warm_ms,
        warm_rchar.unwrap_or(0),
    );
    println!(
        "CACHED total (6 queries): {:.2} ms ({:.2} ms/query)",
        total_cached.as_secs_f64() * 1000.0,
        total_cached.as_secs_f64() * 1000.0 / 6.0,
    );
    println!(
        "LIVE APPEND refresh (1 query): {:.2} ms, rchar={} bytes",
        append_elapsed.as_secs_f64() * 1000.0,
        append_rchar.unwrap_or(0),
    );

    if let Some(wr) = warm_rchar {
        assert_eq!(wr, 0, "warm queries should read 0 bytes from disk");
    }
    if let Some(cr) = cold_rchar {
        assert!(
            cr <= 41 * 1024 * 1024,
            "cold query should read persisted files at most once (got {cr} bytes)"
        );
    }
    assert!(
        avg_warm_ms < 10.0,
        "warm per-query latency should be < 10 ms (got {avg_warm_ms:.2} ms)"
    );
}
