//! FTS5 trigram search with LIKE fallback for terms shorter than 3 characters.
//!
//! - Positive terms of ≥ 3 characters become an FTS5 phrase expression (`Fts`); shorter terms and
//!   exclusions become `instr(lower(body), lower(?))` predicates on the joined `msg_text`
//!   (`instr(body, ?)` for a term without ASCII letters)
//!   (`Mixed`). Without any FTS-able positive term the scan runs over `msg_text` alone (`Like`),
//!   with FTS-able exclusions as `id NOT IN (… MATCH …)` (`Mixed`).
//! - The LIKE fallback is ASCII-case-insensitive only (SQLite `lower()`); trigram FTS folds case.
//! - Sessions are ordered by their latest hit; each keeps its newest `hits_per_session` hits.
//! - Snippets are a ±60-character window built in Rust (FTS5 `snippet()` with a rowid list costs
//!   ~0.3 ms per row); `snippet()` is used only for rows where the ASCII-case-insensitive window
//!   finds no term because trigram FTS folded a non-ASCII case.
//! - `SearchHit.node_id` is the entry uuid of the indexed fragment; `resolve_jump` maps it to the
//!   display node (a merged assistant message's first fragment).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::time::Instant;

use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};

use super::query::{fts_phrase, is_fts_term, parse_query};
use super::snippet::{self, HIT_END, HIT_START};
use crate::error::{CoreError, CoreResult};
use crate::index::{
    reader,
    text::{han_pair, han_token},
};
use crate::model::{SearchGroup, SearchHit, SearchMode, SearchRequest, SearchResponse, SearchRole};

/// Tokens of context passed to `snippet()` (trigram tokens are characters, so 16 would leave
/// about 16 characters; 64 is FTS5's maximum).
const SNIPPET_TOKENS: u32 = 64;
const DEFAULT_MAX_SESSIONS: u32 = 50;
const DEFAULT_HITS_PER_SESSION: u32 = 5;

/// Searches user input, Claude replies and tool input (tool output is not indexed, ADR-0004).
pub fn run_fts(conn: &Connection, r: &SearchRequest) -> CoreResult<SearchResponse> {
    run(conn, r, false)
}

/// [`run_fts`]; `force_like` evaluates every term with the LIKE fallback (tests compare modes).
pub fn run(conn: &Connection, r: &SearchRequest, force_like: bool) -> CoreResult<SearchResponse> {
    let started = Instant::now();
    let q = parse_query(&r.query)?;
    let fts = |t: &&String| !force_like && is_fts_term(t);
    let (fts_inc, like_inc): (Vec<&String>, Vec<&String>) = q.include.iter().partition(fts);
    let (fts_exc, like_exc): (Vec<&String>, Vec<&String>) = q.exclude.iter().partition(fts);
    let mode = if !fts_inc.is_empty() {
        if like_inc.is_empty() && like_exc.is_empty() {
            SearchMode::Fts
        } else {
            SearchMode::Mixed
        }
    } else if !fts_exc.is_empty() {
        SearchMode::Mixed
    } else {
        SearchMode::Like
    };
    let mut resp = SearchResponse {
        groups: Vec::new(),
        total_sessions: 0,
        total_hits: 0,
        mode,
        elapsed_ms: 0.0,
        index_complete: reader::text_ready(conn)?,
    };
    let mut args: Vec<Value> = Vec::new();
    let mut conds: Vec<String> = Vec::new();
    let match_expr = (!fts_inc.is_empty()).then(|| {
        let inc: Vec<String> = fts_inc.iter().map(|t| fts_phrase(t)).collect();
        let mut e = format!("({})", inc.join(" AND "));
        if !fts_exc.is_empty() {
            let exc: Vec<String> = fts_exc.iter().map(|t| fts_phrase(t)).collect();
            e = format!("{e} NOT ({})", exc.join(" OR "));
        }
        e
    });
    let from = match &match_expr {
        Some(e) => {
            conds.push("msg_fts MATCH ?".into());
            args.push(Value::Text(e.clone()));
            "msg_fts JOIN msg_text t ON t.id = msg_fts.rowid"
        }
        None => {
            if !fts_exc.is_empty() {
                let exc: Vec<String> = fts_exc.iter().map(|t| fts_phrase(t)).collect();
                conds.push("t.id NOT IN (SELECT rowid FROM msg_fts WHERE msg_fts MATCH ?)".into());
                args.push(Value::Text(exc.join(" OR ")));
            }
            "msg_text t"
        }
    };
    // SQLite's `lower()` folds ASCII only, so a term without ASCII letters matches the same rows
    // without it (and the scan skips lowering every body).
    let instr = |t: &str| {
        if t.bytes().any(|b| b.is_ascii_alphabetic()) {
            "instr(lower(t.body), lower(?))"
        } else {
            "instr(t.body, ?)"
        }
    };
    // Han pairs have exact postings: the writer encodes each literal adjacent pair as
    // an ASCII token, without case/Unicode folding. Drive short-only searches from the
    // postings and do not read bodies until building snippets. A trigram MATCH already
    // restricts candidates, so leave its short predicates on the joined document.
    let short_predicate = |t: &str, include: bool| {
        if !force_like && match_expr.is_none() && han_pair(t) {
            let mut cs = t.chars();
            let op = if include { "IN" } else { "NOT IN" };
            (
                format!("t.id {op} (SELECT rowid FROM msg_han WHERE msg_han MATCH ?)"),
                han_token(cs.next().unwrap(), cs.next().unwrap()),
            )
        } else {
            let op = if include { ">" } else { "=" };
            (format!("{} {op} 0", instr(t)), t.to_owned())
        }
    };
    for (set, include) in [(&like_inc, true), (&like_exc, false)] {
        for t in set {
            let (sql, value) = short_predicate(t, include);
            conds.push(sql);
            args.push(Value::Text(value));
        }
    }
    if let Some(p) = &r.project_id {
        conds.push(reader::project_match(std::slice::from_ref(p), &mut args));
    }
    let max_sessions = nonzero(r.max_sessions, DEFAULT_MAX_SESSIONS) as usize;
    let per_session = nonzero(r.hits_per_session, DEFAULT_HITS_PER_SESSION) as usize;
    let sql = format!(
        "SELECT t.id, t.session_id, coalesce(t.ts_ms, 0)
         FROM {from} JOIN sessions s ON s.id = t.session_id AND s.is_empty = 0 AND s.superseded = 0
         WHERE {conds}",
        conds = conds.join(" AND ")
    );
    // A single pass over matching rows, retaining only each Session's newest hits. Avoid SQLite
    // materializing all hits again for grouping and window ranking; bodies are still fetched only
    // for the final output.
    #[derive(Default)]
    struct Recent {
        hits: BinaryHeap<Reverse<(i64, i64)>>,
        count: u64,
        last: Option<i64>,
    }
    let mut groups: HashMap<String, Recent> = HashMap::new();
    let mut total = 0u64;
    {
        let mut st = conn.prepare(&sql)?;
        let mut rows = st.query(params_from_iter(args))?;
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            let sid_ref = row.get_ref(1)?;
            let sid = sid_ref.as_str().map_err(|_| {
                rusqlite::Error::InvalidColumnType(1, "session_id".into(), sid_ref.data_type())
            })?;
            let ts = row.get(2)?;
            let group = match groups.get_mut(sid) {
                Some(group) => group,
                None => groups.entry(sid.to_owned()).or_default(),
            };
            group.last = Some(group.last.map_or(ts, |old| old.max(ts)));
            group.count += 1;
            total += 1;
            if group.hits.len() < per_session {
                group.hits.push(Reverse((ts, id)));
            } else if let Some(mut smallest) = group.hits.peek_mut()
                && (ts, id) > smallest.0
            {
                *smallest = Reverse((ts, id));
            }
        }
    }
    let count = |n: u64| u32::try_from(n).map_err(|_| CoreError::Internal("搜索结果过多".into()));
    resp.total_sessions = count(groups.len() as u64)?;
    resp.total_hits = count(total)?;
    let mut ranked: Vec<_> = groups.into_iter().collect();
    ranked.sort_unstable_by(|a, b| b.1.last.cmp(&a.1.last).then_with(|| a.0.cmp(&b.0)));
    let mut picked = Vec::new();
    for (sid, group) in ranked.into_iter().take(max_sessions) {
        let n = count(group.count)?;
        // Reverse makes the ascending heap sort return (timestamp, row id) in descending order.
        for Reverse((_, id)) in group.hits.into_sorted_vec() {
            picked.push((id, sid.clone(), n));
        }
    }
    if picked.is_empty() {
        resp.elapsed_ms = started.elapsed().as_secs_f64() * 1e3;
        return Ok(resp);
    }

    let ids = picked
        .iter()
        .map(|p| p.0.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut details: HashMap<i64, SearchHit> = HashMap::new();
    // Rows whose ASCII-case-insensitive window found no term (FTS folded a non-ASCII case).
    let mut unmatched: Vec<i64> = Vec::new();
    {
        let mut st = conn.prepare(&format!(
            "SELECT m.id, m.node_uuid, m.agent_id, m.tool_use_id, m.role, m.ts_ms, m.on_main_line, m.body,
                a.agent_type
             FROM msg_text m
             LEFT JOIN subagents a ON a.session_id = m.session_id AND a.agent_id = m.agent_id
             WHERE m.id IN ({ids})"
        ))?;
        let mut rows = st.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let body: String = row.get(7)?;
            let snippet = snippet::window(&body, &q.include);
            if !snippet.iter().any(|p| p.hit) {
                unmatched.push(id);
            }
            details.insert(
                id,
                SearchHit {
                    node_id: row.get(1)?,
                    agent_id: row.get(2)?,
                    agent_type: row.get(8)?,
                    tool_use_id: row.get(3)?,
                    role: role_from_db(row.get(4)?),
                    timestamp_ms: row.get::<_, Option<i64>>(5)?.map(|v| v as f64),
                    on_main_line: row.get(6)?,
                    snippet,
                },
            );
        }
    }
    if let (Some(e), false) = (&match_expr, unmatched.is_empty()) {
        let ids = unmatched
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut st = conn.prepare(&format!(
            "SELECT rowid, snippet(msg_fts, 0, ?2, ?3, '…', {SNIPPET_TOKENS}) FROM msg_fts
             WHERE msg_fts MATCH ?1 AND rowid IN ({ids})"
        ))?;
        let mut rows = st.query((e, HIT_START.to_string(), HIT_END.to_string()))?;
        while let Some(row) = rows.next()? {
            if let Some(h) = details.get_mut(&row.get::<_, i64>(0)?) {
                h.snippet = snippet::parse_marked(&row.get::<_, String>(1)?);
            }
        }
    }

    let mut sids: Vec<&str> = picked.iter().map(|p| p.1.as_str()).collect();
    sids.dedup();
    let mut summaries = reader::session_summaries(conn, &sids)?;
    for (id, sid, n) in picked {
        let Some(hit) = details.remove(&id) else {
            continue;
        };
        if resp.groups.last().is_none_or(|g| g.session.id != sid) {
            let Some(session) = summaries.remove(&sid) else {
                continue;
            };
            resp.groups.push(SearchGroup {
                session,
                hit_count: n,
                hits: Vec::new(),
            });
        }
        if let Some(g) = resp.groups.last_mut().filter(|g| g.session.id == sid) {
            g.hits.push(hit);
        }
    }
    resp.elapsed_ms = started.elapsed().as_secs_f64() * 1e3;
    Ok(resp)
}

fn nonzero(v: u32, default: u32) -> u32 {
    if v == 0 { default } else { v }
}

fn role_from_db(v: i64) -> SearchRole {
    match v {
        0 => SearchRole::User,
        1 => SearchRole::Assistant,
        _ => SearchRole::ToolInput,
    }
}
