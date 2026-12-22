//! Full-text document extraction and the FTS backlog (what gets indexed: docs/spec.md「搜索」).
//!
//! Indexed: human/command prompt text and assistant `text` blocks (64 KB each), tool inputs
//! (16 KB; per-tool fields, else every JSON string leaf), AskUserQuestion answers and notes (as
//! the user's words, on the tool result entry). Never indexed: attachments, meta and system
//! entries, task notifications, compact summaries, thinking, images, other tool outputs.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::error::{CoreError, CoreResult};
use crate::model::FileRole;
use transcript::assemble::{LoadedFile, prompt};
use transcript::parse::{EntryRecord, parse_bytes};
use transcript::raw::RawEntry;

/// Cap of a prompt or assistant text document.
pub const TEXT_CAP: usize = 64 * 1024;
/// Cap of a tool input document.
pub const TOOL_INPUT_CAP: usize = 16 * 1024;
/// Source bytes indexed per write transaction.
pub const BATCH_BYTES: u64 = 32 << 20;
/// On a fresh index, publish a small recent batch before the bulk transactions.
const FIRST_BATCH_BYTES: u64 = 2 << 20;
const FIRST_BATCH_FILES: usize = 8;

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff
        | 0x20000..=0x2fa1f | 0x30000..=0x323af)
}

/// Only literal pairs of Han characters use the auxiliary index. Every other query
/// keeps the existing trigram or substring path.
pub(crate) fn han_pair(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(is_han) && chars.next().is_some_and(is_han) && chars.next().is_none()
}

/// ASCII tokens preserve literal matching even where a Unicode tokenizer case-folds.
pub(crate) fn han_token(a: char, b: char) -> String {
    format!("h{:06x}{:06x}", a as u32, b as u32)
}

pub(super) fn han_pairs(body: &str) -> String {
    if body.is_ascii() {
        return String::new();
    }
    let mut pairs = HashSet::new();
    let mut prev = None;
    for c in body.chars() {
        if is_han(c) {
            if let Some(p) = prev {
                pairs.insert((p, c));
            }
            prev = Some(c);
        } else {
            prev = None;
        }
    }
    let mut out = String::new();
    for (a, b) in pairs {
        use std::fmt::Write;
        write!(out, "h{:06x}{:06x}", a as u32, b as u32).unwrap();
        out.push(' ');
    }
    out
}

/// `msg_text.role`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DocRole {
    User = 0,
    Assistant = 1,
    ToolInput = 2,
}

/// One row of `msg_text`.
#[derive(Clone, Debug, PartialEq)]
pub struct TextDoc {
    pub node_uuid: String,
    pub block_idx: u32,
    pub role: DocRole,
    pub ts_ms: Option<f64>,
    pub agent_id: Option<String>,
    /// Capped: 64 KB for prompts and assistant text, 16 KB for tool inputs.
    pub body: String,
    /// The tool_use id of a tool input document.
    pub tool_use_id: Option<String>,
}

/// Searchable documents of one entry (human/command prompts, assistant text, tool inputs).
pub fn extract_docs(rec: &EntryRecord, agent_id: Option<&str>) -> Vec<TextDoc> {
    let e = &rec.entry;
    let Some(uuid) = e.uuid.as_deref() else {
        return Vec::new();
    };
    let doc = |block_idx: usize, role, body: String, tool_use_id| TextDoc {
        node_uuid: uuid.to_owned(),
        block_idx: block_idx as u32,
        role,
        ts_ms: e.timestamp_ms(),
        agent_id: agent_id.map(str::to_owned),
        body,
        tool_use_id,
    };
    let mut out = Vec::new();
    match e.entry_type() {
        "user" => {
            let text = prompt::user_text(e);
            if prompt::is_human_prompt(e) && !text.trim().is_empty() {
                out.push(doc(0, DocRole::User, cap(text, TEXT_CAP), None));
            }
            if let Some((bi, body, tool_use_id)) = answer_doc(e) {
                out.push(doc(bi, DocRole::User, cap(body, TEXT_CAP), tool_use_id));
            }
        }
        "assistant" => {
            for (bi, b) in e.blocks().iter().enumerate() {
                match b.block_type() {
                    // Narration thinking blocks are text to the reader, so they are searched like it.
                    "text" | "thinking" => {
                        if let Some(t) = b.assistant_text().filter(|t| !t.trim().is_empty()) {
                            out.push(doc(bi, DocRole::Assistant, cap(t, TEXT_CAP), None));
                        }
                    }
                    "tool_use" => {
                        let name = b.name.as_deref().unwrap_or("");
                        let input = b
                            .input
                            .as_deref()
                            .and_then(|raw| serde_json::from_str::<Value>(raw.get()).ok());
                        let body = input.map(|v| tool_input_text(name, &v)).unwrap_or_default();
                        if !body.trim().is_empty() {
                            out.push(doc(
                                bi,
                                DocRole::ToolInput,
                                cap(body, TOOL_INPUT_CAP),
                                b.id.clone(),
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

/// AskUserQuestion answers and notes of a tool result entry: `(tool_result block index, text,
/// tool_use_id)`. Recognized by the `toolUseResult` shape (`questions` + `answers`), since the
/// result entry does not name its tool.
fn answer_doc(e: &RawEntry) -> Option<(usize, String, Option<String>)> {
    let raw = e.tool_use_result.as_deref()?;
    if !raw.get().starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(raw.get()).ok()?;
    let questions = v.get("questions")?;
    let answers = v.get("answers")?.as_object()?;
    let notes = v.get("annotations").and_then(Value::as_object);
    // In question order; answers keyed by anything else follow.
    let mut keys: Vec<&str> = questions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| q.get("question")?.as_str())
        .collect();
    let rest: Vec<&str> = answers
        .keys()
        .map(String::as_str)
        .filter(|k| !keys.contains(k))
        .collect();
    keys.extend(rest);
    let mut parts: Vec<&str> = Vec::new();
    for k in keys {
        parts.extend(answers.get(k).and_then(Value::as_str));
        parts.extend(notes.and_then(|n| n.get(k)?.get("notes")?.as_str()));
    }
    let body = parts.join("\n");
    if body.trim().is_empty() {
        return None;
    }
    let (bi, b) = e
        .blocks()
        .iter()
        .enumerate()
        .find(|(_, b)| b.block_type() == "tool_result")?;
    Some((bi, body, b.tool_use_id.clone()))
}

/// Indexed text of a tool input: the tool's key fields, else every string leaf.
fn tool_input_text(name: &str, input: &Value) -> String {
    let fields: &[&str] = match name {
        "Bash" => &["command", "description"],
        "Edit" => &["file_path", "old_string", "new_string"],
        "Write" => &["file_path", "content"],
        "Read" => &["file_path"],
        "Glob" => &["pattern", "path"],
        "Grep" => &["pattern", "path", "glob"],
        "Agent" | "Task" => &["description", "prompt"],
        _ => &[],
    };
    let mut parts: Vec<&str> = Vec::new();
    if fields.is_empty() {
        string_leaves(input, &mut parts);
    } else {
        parts.extend(fields.iter().filter_map(|f| input.get(*f)?.as_str()));
    }
    parts.join("\n")
}

fn string_leaves<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|x| string_leaves(x, out)),
        Value::Object(o) => o.values().for_each(|x| string_leaves(x, out)),
        _ => {}
    }
}

/// Truncates to at most `max` bytes on a char boundary.
fn cap(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    s
}

/// A `files` row with a text backlog.
struct Pending {
    id: i64,
    path: String,
    dev: u64,
    ino: u64,
    head: Vec<u8>,
    session_id: String,
    agent_id: Option<String>,
    is_main: bool,
    single_main_file: bool,
    from: u64,
    to: u64,
}

/// Phase-2 coverage over every `files` row: a file is done when `text_offset >= parsed_offset`.
/// Totals stay stable while a backlog is interrupted and resumed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextProgress {
    pub files_done: u32,
    pub files_total: u32,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

/// Callback returning the Main Line uuid set for a session (or `None` on failure).
/// Single-file main sessions starting at byte offset 0 pass their already-parsed `LoadedFile`.
pub type MainSetFn<'a> = &'a (dyn Fn(&str, Option<LoadedFile>) -> Option<HashSet<String>> + Sync);

type ParsedPending = (Vec<TextDoc>, Option<Option<HashSet<String>>>);

/// Indexes `[text_offset, parsed_offset)` of every file with a backlog. `main_set` returns the
/// Main Line uuid set of a session so `on_main_line` is set at insert time, or `None` when it
/// cannot be built: that session's files in the batch are then skipped and stay pending.
/// For a single-file main session starting at byte offset 0, `main_set` receives the already-parsed
/// `LoadedFile` so it can build the skeleton directly without re-reading disk.
/// `progress` receives the coverage after every transaction.
///
/// Pending rows and initial coverage are read through `index.read` without holding write locks.
/// File reads, JSONL parsing, `extract_docs`, and `main_set` run in parallel on Rayon before
/// `commit` acquires the write locks for each batch's SQLite transaction. `cancel` is checked
/// after each batch commits and before starting the next batch parse, so the first batch always
/// makes forward progress even when `cancel` starts as `true`; `Err(Cancelled)` leaves the rest
/// pending. Rows use `ON CONFLICT DO NOTHING`, so copies of a Session index each uuid once.
pub fn index_pending(
    index: &super::Index,
    mut commit: impl FnMut(&mut dyn FnMut(&mut Connection) -> CoreResult<()>) -> CoreResult<()>,
    main_set: MainSetFn<'_>,
    progress: &dyn Fn(TextProgress),
    cancel: &AtomicBool,
    batch_bytes: u64,
) -> CoreResult<()> {
    let (pending, mut cov) = index.read(|conn| Ok((pending_files(conn)?, coverage(conn)?)))?;
    progress(cov);
    let mut rest = pending.as_slice();
    let mut first = cov.bytes_done == 0;
    while !rest.is_empty() {
        let mut n = 0;
        let mut bytes = 0u64;
        let limit = if first {
            batch_bytes.min(FIRST_BATCH_BYTES)
        } else {
            batch_bytes
        };
        let files = if first { FIRST_BATCH_FILES } else { usize::MAX };
        while n < rest.len() && n < files {
            let next = rest[n].to - rest[n].from;
            if n > 0 && (bytes >= limit || (first && bytes + next > limit) || next > limit) {
                break;
            }
            bytes += next;
            n += 1;
        }
        first = false;
        let (batch, tail) = rest.split_at(n);
        rest = tail;

        let parsed: Vec<ParsedPending> = batch
            .par_iter()
            .map(|p| parse_and_maybe_main_set(p, main_set))
            .collect();

        let mut sets: HashMap<&str, Option<HashSet<String>>> = HashMap::new();
        let mut need_fallback: Vec<&str> = Vec::new();
        for (p, (docs, inline_set)) in batch.iter().zip(&parsed) {
            if let Some(set) = inline_set {
                sets.insert(p.session_id.as_str(), set.clone());
            } else if p.is_main
                && !docs.is_empty()
                && !sets.contains_key(p.session_id.as_str())
                && !need_fallback.contains(&p.session_id.as_str())
            {
                need_fallback.push(p.session_id.as_str());
            }
        }
        if !need_fallback.is_empty() {
            let fallback: Vec<(&str, Option<HashSet<String>>)> = need_fallback
                .into_par_iter()
                .map(|sid| (sid, main_set(sid, None)))
                .collect();
            for (sid, set) in fallback {
                sets.insert(sid, set);
            }
        }

        commit(&mut |conn| {
            let tx = conn.transaction()?;
            {
                let mut check = tx.prepare_cached(
                    "SELECT path, session_id, dev, ino, head, text_offset, parsed_offset
                     FROM files WHERE id=?1",
                )?;
                let mut ins = tx.prepare_cached(
                    "INSERT INTO msg_text(file_id, session_id, agent_id, node_uuid, block_idx, role,
                        ts_ms, on_main_line, body, tool_use_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ON CONFLICT DO NOTHING",
                )?;
                let mut upd = tx.prepare_cached("UPDATE files SET text_offset=?2 WHERE id=?1")?;
                for (p, (file_docs, _)) in batch.iter().zip(&parsed) {
                    let set = sets.get(p.session_id.as_str());
                    if matches!(set, Some(None)) {
                        // Stays pending and out of the coverage.
                        continue;
                    }
                    let row = check
                        .query_row([p.id], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, i64>(2)? as u64,
                                r.get::<_, i64>(3)? as u64,
                                r.get::<_, Vec<u8>>(4)?,
                                r.get::<_, i64>(5)? as u64,
                                r.get::<_, i64>(6)? as u64,
                            ))
                        })
                        .optional()?;
                    let Some((path, sid, dev, ino, head, text_offset, parsed_offset)) = row else {
                        continue;
                    };
                    if path != p.path
                        || sid != p.session_id
                        || dev != p.dev
                        || ino != p.ino
                        || !head.starts_with(&p.head)
                        || text_offset != p.from
                        || parsed_offset < p.to
                    {
                        continue;
                    }
                    let set = set.and_then(Option::as_ref);
                    for d in file_docs {
                        let on_main = !p.is_main || set.is_some_and(|s| s.contains(&d.node_uuid));
                        ins.execute(params![
                            p.id,
                            p.session_id,
                            d.agent_id,
                            d.node_uuid,
                            d.block_idx,
                            d.role as u8,
                            d.ts_ms.map(|t| t as i64),
                            on_main,
                            d.body,
                            d.tool_use_id,
                        ])?;
                    }
                    upd.execute(params![p.id, p.to as i64])?;
                }
            }
            cov = coverage(&tx)?;
            tx.commit()?;
            Ok(())
        })?;
        progress(cov);
        if !rest.is_empty() && cancel.load(Ordering::Relaxed) {
            return Err(CoreError::Cancelled);
        }
    }
    Ok(())
}

fn pending_files(conn: &Connection) -> CoreResult<Vec<Pending>> {
    let mut st = conn.prepare(&format!(
        "SELECT f.id, f.path, f.dev, f.ino, f.head, f.session_id, f.agent_id, f.role,
                f.text_offset, f.parsed_offset,
                (SELECT count(*) FROM files m
                 WHERE m.session_id = f.session_id
                   AND m.source = '{src}'
                   AND m.role = {main})
         FROM files f LEFT JOIN sessions s ON s.id = f.session_id
         WHERE f.source = '{src}' AND f.text_offset < f.parsed_offset
         ORDER BY s.last_active_ms DESC, f.session_id, f.role, f.id",
        src = super::schema::SOURCE_CLAUDE,
        main = super::schema::ROLE_MAIN,
    ))?;
    let rows = st.query_map([], |r| {
        let is_main = r.get::<_, i64>(7)? == super::schema::ROLE_MAIN;
        let main_count = r.get::<_, i64>(10)?;
        Ok(Pending {
            id: r.get(0)?,
            path: r.get(1)?,
            dev: r.get::<_, i64>(2)? as u64,
            ino: r.get::<_, i64>(3)? as u64,
            head: r.get(4)?,
            session_id: r.get(5)?,
            agent_id: r.get(6)?,
            is_main,
            single_main_file: is_main && main_count == 1,
            from: r.get::<_, i64>(8)? as u64,
            to: r.get::<_, i64>(9)? as u64,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn coverage(conn: &Connection) -> CoreResult<TextProgress> {
    Ok(conn.query_row(
        "SELECT count(*), coalesce(sum(text_offset >= parsed_offset), 0),
                coalesce(sum(parsed_offset), 0), coalesce(sum(min(text_offset, parsed_offset)), 0)
         FROM files",
        [],
        |r| {
            Ok(TextProgress {
                files_total: r.get(0)?,
                files_done: r.get(1)?,
                bytes_total: r.get::<_, i64>(2)? as u64,
                bytes_done: r.get::<_, i64>(3)? as u64,
            })
        },
    )?)
}

/// Reads `[from, to)` of a pending file, extracts its documents, and — for a single-file main
/// session starting at byte offset 0 — derives its Main Line set directly from the parsed records.
/// An unreadable file yields none (its offset still advances; a later rewrite triggers a session reparse).
fn parse_and_maybe_main_set(p: &Pending, main_set: MainSetFn<'_>) -> ParsedPending {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut f = File::open(&p.path)?;
        f.seek(SeekFrom::Start(p.from))?;
        let mut buf = Vec::with_capacity((p.to - p.from) as usize);
        f.take(p.to - p.from).read_to_end(&mut buf)?;
        Ok(buf)
    };
    let Ok(buf) = read() else {
        tracing::warn!(path = %p.path, "读取会话文件失败，跳过全文索引");
        return (Vec::new(), None);
    };
    let chunk = parse_bytes(&buf, p.from);
    let docs: Vec<TextDoc> = chunk
        .records
        .iter()
        .flat_map(|r| extract_docs(r, p.agent_id.as_deref()))
        .collect();
    let inline_set = if p.is_main && !docs.is_empty() && p.from == 0 && p.single_main_file {
        let loaded = LoadedFile {
            path: PathBuf::from(&p.path),
            role: FileRole::Main,
            agent_id: None,
            records: chunk.records,
        };
        Some(main_set(&p.session_id, Some(loaded)))
    } else {
        None
    };
    (docs, inline_set)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn docs(line: &str) -> Vec<TextDoc> {
        let chunk = parse_bytes(format!("{line}\n").as_bytes(), 0);
        extract_docs(&chunk.records[0], Some("a1"))
    }

    #[test]
    fn extracts_prompts_text_and_tool_inputs() {
        let d = docs(r#"{"type":"user","uuid":"u1","message":{"content":"find the bug"}}"#);
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].role, d[0].body.as_str()),
            (DocRole::User, "find the bug")
        );
        assert_eq!(d[0].agent_id.as_deref(), Some("a1"));

        let d = docs(
            r#"{"type":"assistant","uuid":"a","message":{"id":"m","content":[{"type":"thinking","thinking":"secret"},{"type":"text","text":"Looking"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls -la","description":"List","timeout":5}},{"type":"tool_use","id":"t2","name":"Zed","input":{"a":{"b":["x","y"]},"n":1}}]}}"#,
        );
        assert_eq!(d.len(), 3);
        assert_eq!((d[0].block_idx, d[0].body.as_str()), (1, "Looking"));
        assert_eq!(d[1].body, "ls -la\nList");
        assert_eq!(d[1].tool_use_id.as_deref(), Some("t1"));
        assert_eq!(d[2].body, "x\ny");
    }

    #[test]
    fn indexes_narration_as_assistant_text_but_not_thinking() {
        let d = docs(
            r#"{"type":"assistant","uuid":"a","message":{"id":"m","content":[{"type":"thinking","thinking":"Looking at the layout.","signature":"CAQSLwoRCBMYAjgBQgluYXJyYXRpb24SDAABAgMEBQYHCAkKCxoMDA0ODxAREhMUFRYX"},{"type":"thinking","thinking":"secret","signature":"CAQSLgoRCBMYAjgBQgh0aGlua2luZxIMAAECAwQFBgcICQoLGgwMDQ4PEBESExQVFhc="}]}}"#,
        );
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].role, d[0].block_idx, d[0].body.as_str()),
            (DocRole::Assistant, 0, "Looking at the layout.")
        );
    }

    #[test]
    fn skips_non_indexed_entries() {
        for line in [
            r#"{"type":"user","uuid":"u","isMeta":true,"message":{"content":"meta"}}"#,
            r#"{"type":"user","uuid":"u","isCompactSummary":true,"message":{"content":"summary"}}"#,
            r#"{"type":"user","uuid":"u","message":{"content":"<task-notification><summary>s</summary></task-notification>"}}"#,
            r#"{"type":"user","uuid":"u","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":"out"}]}}"#,
            r#"{"type":"attachment","uuid":"u","attachment":{"type":"x","content":"hook"}}"#,
            r#"{"type":"system","uuid":"u","content":"sys"}"#,
        ] {
            assert!(docs(line).is_empty(), "{line}");
        }
    }

    #[test]
    fn indexes_ask_answers_as_user_words() {
        let d = docs(
            r#"{"type":"user","uuid":"r","message":{"content":[{"type":"tool_result","tool_use_id":"t9","content":"User has answered"}]},"toolUseResult":{"questions":[{"question":"Q1"},{"question":"Q2"}],"answers":{"Q2":"自定义的命名","Q1":"429 + Retry-After"},"annotations":{"Q1":{"notes":"记得加 Retry-After 头","preview":"x"}}}}"#,
        );
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].role, DocRole::User);
        assert_eq!(d[0].tool_use_id.as_deref(), Some("t9"));
        assert_eq!(
            d[0].body,
            "429 + Retry-After\n记得加 Retry-After 头\n自定义的命名"
        );

        // Other tools' structured results stay out.
        let d = docs(
            r#"{"type":"user","uuid":"r","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":"ok"}]},"toolUseResult":{"stdout":"answers","stderr":""}}"#,
        );
        assert!(d.is_empty());
    }

    #[test]
    fn caps_on_char_boundary() {
        let s = cap("é".repeat(40_000), TEXT_CAP);
        assert!(s.len() <= TEXT_CAP && s.len() > TEXT_CAP - 2);
    }
}
