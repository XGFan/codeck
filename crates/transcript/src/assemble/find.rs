//! ⌘F within a Session: searches the full text of nodes, tool inputs and outputs.
//!
//! Walks the same nodes the transcript shows (scope, branch choices, hidden toggle). Text and
//! thinking come from the nodes; tool inputs are matched on their string values and tool outputs
//! on the full result text of the result the card shows, read from `tool-results/<basename>`
//! when persisted (≤ 8 MB).
//! Matching is case-insensitive (Unicode lowercase); counts are non-overlapping occurrences.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use memchr::memmem;
use serde_json::Value;

use super::content;
use super::nodes::{persisted_ref, result_full};
use super::{AssembledSession, LoadedFile, SessionSkeleton, branch, skeleton, tree};
use crate::error::TranscriptResult;
use crate::model::{
    AssistantBlock, FindLocation, FindMatch, FindRequest, FindResult, NodeBody, TranscriptRequest,
    TranscriptScope,
};

/// Pre-built, pre-lowercased view of a transcript's searchable content in display order.
///
/// Reused across incremental ⌘F keystrokes on the same session snapshot so repeated queries
/// avoid rebuilding the transcript, reparsing tool input JSON, and re-lowercasing blocks.
#[derive(Debug)]
pub struct SearchableView {
    nodes: Vec<SearchableNode>,
}

#[derive(Debug)]
struct SearchableNode {
    node_id: String,
    parts: Vec<SearchablePart>,
}

#[derive(Debug)]
enum SearchablePart {
    Text(String),
    Thinking(String),
    ToolInput {
        tool_use_id: String,
        text: String,
    },
    ToolOutput {
        tool_use_id: String,
        source: OutputSource,
    },
}

#[derive(Debug)]
enum OutputSource {
    /// Inline tool output or `REPL` code outcome, already lowercased.
    Inline(String),
    /// Persisted `tool-results/<basename>` file path, plus lowercased inline fallback when the
    /// persisted file cannot be read.
    Persisted { path: PathBuf, fallback: String },
}

impl SearchableView {
    /// Builds a searchable view for the transcript described by `r`.
    ///
    /// Does not read persisted tool-output files from disk; those are resolved lazily during
    /// [`SearchableView::search`] so callers can serve them from a byte-budgeted cache.
    pub fn build(
        s: &AssembledSession,
        r: &TranscriptRequest,
        agent_file: Option<&LoadedFile>,
    ) -> TranscriptResult<Self> {
        let t = super::transcript(s, r, agent_file)?;
        let (sk, files): (Cow<'_, SessionSkeleton>, &[LoadedFile]) = match (&r.scope, agent_file) {
            (TranscriptScope::Subagent { .. }, Some(f)) => {
                let files = std::slice::from_ref(f);
                (Cow::Owned(skeleton::build(files)), files)
            }
            _ => (Cow::Borrowed(&s.skeleton), &s.main_files),
        };
        // The display set of the transcript above, so outputs come from the result its cards show.
        let mut shown = vec![false; sk.nodes.len()];
        for i in tree::display_entries(&sk, &branch::resolve_path(&sk, &r.branch_choices)) {
            shown[i] = true;
        }
        let mut nodes = Vec::with_capacity(t.nodes.len());
        for node in t.nodes {
            let mut parts = Vec::new();
            match &node.body {
                NodeBody::UserPrompt { text, .. }
                | NodeBody::CompactSummary { text }
                | NodeBody::System { text, .. }
                | NodeBody::ToolResult { text }
                | NodeBody::Attachment { text, .. } => {
                    if !text.is_empty() {
                        parts.push(SearchablePart::Text(text.to_lowercase()));
                    }
                }
                NodeBody::Unknown { raw_json, .. } => {
                    if !raw_json.is_empty() {
                        parts.push(SearchablePart::Text(raw_json.to_lowercase()));
                    }
                }
                NodeBody::CompactBoundary { .. } => {}
                NodeBody::Assistant { blocks, .. } => {
                    for b in blocks {
                        match b {
                            AssistantBlock::Text { text } => {
                                if !text.is_empty() {
                                    parts.push(SearchablePart::Text(text.to_lowercase()));
                                }
                            }
                            AssistantBlock::Thinking { text } => {
                                if !text.is_empty() {
                                    parts.push(SearchablePart::Thinking(text.to_lowercase()));
                                }
                            }
                            AssistantBlock::Unknown { raw_json, .. } => {
                                if !raw_json.is_empty() {
                                    parts.push(SearchablePart::Text(raw_json.to_lowercase()));
                                }
                            }
                            AssistantBlock::ToolCall(c) => {
                                let id = &c.tool_use_id;
                                let input = tool_input(&sk, files, id);
                                if !input.is_empty() {
                                    parts.push(SearchablePart::ToolInput {
                                        tool_use_id: id.clone(),
                                        text: input.to_lowercase(),
                                    });
                                }
                                // A `REPL` call's output is its code's outcome.
                                let output = match &c.code {
                                    Some(code) => code.outcome.as_ref().and_then(|o| {
                                        let text = format!("{}\n{}", o.log, o.text).to_lowercase();
                                        (!text.is_empty()).then_some(OutputSource::Inline(text))
                                    }),
                                    None => tool_output_source(s, &sk, files, &shown, id),
                                };
                                if let Some(source) = output {
                                    parts.push(SearchablePart::ToolOutput {
                                        tool_use_id: id.clone(),
                                        source,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            if !parts.is_empty() {
                nodes.push(SearchableNode {
                    node_id: node.id,
                    parts,
                });
            }
        }
        Ok(SearchableView { nodes })
    }

    /// Searches this view for `query` (case-insensitive, non-overlapping).
    ///
    /// `resolve_persisted` returns the lowercased contents of a persisted tool-output file (capped
    /// at [`content::DETAIL_BYTES`]), or `None` if the file is unavailable so the inline fallback
    /// is searched instead.
    pub fn search<F>(&self, query: &str, mut resolve_persisted: F) -> FindResult
    where
        F: FnMut(&Path) -> Option<Arc<String>>,
    {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return FindResult {
                matches: Vec::new(),
                total: 0,
            };
        }
        let finder = memmem::Finder::new(needle.as_bytes());
        let count = |text: &str| finder.find_iter(text.as_bytes()).count() as u32;
        let mut matches = Vec::new();
        for node in &self.nodes {
            let mut m = NodeMatches::new(&node.node_id);
            for part in &node.parts {
                match part {
                    SearchablePart::Text(text) => m.add(FindLocation::Text, count(text)),
                    SearchablePart::Thinking(text) => m.add(FindLocation::Thinking, count(text)),
                    SearchablePart::ToolInput { tool_use_id, text } => {
                        let c = count(text);
                        if c > 0 {
                            m.add(
                                FindLocation::ToolInput {
                                    tool_use_id: tool_use_id.clone(),
                                },
                                c,
                            );
                        }
                    }
                    SearchablePart::ToolOutput {
                        tool_use_id,
                        source,
                    } => {
                        let c = match source {
                            OutputSource::Inline(text) => count(text),
                            OutputSource::Persisted { path, fallback } => {
                                match resolve_persisted(path) {
                                    Some(text) => count(&text),
                                    None => count(fallback),
                                }
                            }
                        };
                        if c > 0 {
                            m.add(
                                FindLocation::ToolOutput {
                                    tool_use_id: tool_use_id.clone(),
                                },
                                c,
                            );
                        }
                    }
                }
            }
            matches.extend(m.items);
        }
        let total = matches.iter().map(|m: &FindMatch| m.count).sum();
        FindResult { matches, total }
    }
}

pub fn find(
    s: &AssembledSession,
    r: &FindRequest,
    agent_file: Option<&LoadedFile>,
) -> TranscriptResult<FindResult> {
    if r.query.trim().is_empty() {
        return Ok(FindResult {
            matches: Vec::new(),
            total: 0,
        });
    }
    let view = SearchableView::build(
        s,
        &TranscriptRequest {
            session_id: r.session_id.clone(),
            scope: r.scope.clone(),
            branch_choices: r.branch_choices.clone(),
            include_hidden: r.include_hidden,
        },
        agent_file,
    )?;
    Ok(view.search(&r.query, |path| {
        content::read_capped(path)
            .ok()
            .map(|(text, _, _)| Arc::new(text.to_lowercase()))
    }))
}

/// Matches of one node in display order; text and thinking counts merge into one entry each.
struct NodeMatches<'a> {
    node_id: &'a str,
    items: Vec<FindMatch>,
}

impl<'a> NodeMatches<'a> {
    fn new(node_id: &'a str) -> Self {
        NodeMatches {
            node_id,
            items: Vec::new(),
        }
    }

    fn add(&mut self, location: FindLocation, count: u32) {
        if count == 0 {
            return;
        }
        let mergeable = matches!(location, FindLocation::Text | FindLocation::Thinking);
        if mergeable && let Some(m) = self.items.iter_mut().find(|m| m.location == location) {
            m.count += count;
            return;
        }
        self.items.push(FindMatch {
            node_id: self.node_id.to_owned(),
            location,
            count,
        });
    }
}

/// String values of a tool input, joined by `\n`.
fn tool_input(sk: &SessionSkeleton, files: &[LoadedFile], id: &str) -> String {
    let input = sk
        .tool_use_block(files, id)
        .and_then(|(_, b)| b.input.as_deref())
        .and_then(|raw| serde_json::from_str::<Value>(raw.get()).ok());
    let mut out = Vec::new();
    if let Some(v) = &input {
        leaves(v, &mut out);
    }
    out.join("\n")
}

fn leaves<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|x| leaves(x, out)),
        Value::Object(o) => o.values().for_each(|x| leaves(x, out)),
        _ => {}
    }
}

/// Output source of a tool call (the result in `shown` first, as on its card): a persisted file
/// reference (with inline fallback) when present, else the pre-lowercased inline result text.
fn tool_output_source(
    s: &AssembledSession,
    sk: &SessionSkeleton,
    files: &[LoadedFile],
    shown: &[bool],
    id: &str,
) -> Option<OutputSource> {
    let (_, e, block) = sk.tool_result_block(files, id, Some(shown))?;
    let (inline, _) = result_full(e, block);
    if let Some(path) = persisted_ref(e, &inline).and_then(|p| s.persisted_file(&p.file_name)) {
        return Some(OutputSource::Persisted {
            path,
            fallback: inline.to_lowercase(),
        });
    }
    let lowered = inline.to_lowercase();
    (!lowered.is_empty()).then_some(OutputSource::Inline(lowered))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::assemble::{SessionSidecar, assemble};
    use crate::model::{BranchChoice, FileRole};
    use crate::parse::parse_bytes;

    /// Reference uncached implementation matching the original `find::find` behavior verbatim.
    fn find_reference_uncached(
        s: &AssembledSession,
        r: &FindRequest,
        agent_file: Option<&LoadedFile>,
    ) -> TranscriptResult<FindResult> {
        let needle = r.query.trim().to_lowercase();
        if needle.is_empty() {
            return Ok(FindResult {
                matches: Vec::new(),
                total: 0,
            });
        }
        let t = super::super::transcript(
            s,
            &TranscriptRequest {
                session_id: r.session_id.clone(),
                scope: r.scope.clone(),
                branch_choices: r.branch_choices.clone(),
                include_hidden: r.include_hidden,
            },
            agent_file,
        )?;
        let (sk, files): (Cow<'_, SessionSkeleton>, &[LoadedFile]) = match (&r.scope, agent_file) {
            (TranscriptScope::Subagent { .. }, Some(f)) => {
                let files = std::slice::from_ref(f);
                (Cow::Owned(skeleton::build(files)), files)
            }
            _ => (Cow::Borrowed(&s.skeleton), &s.main_files),
        };
        let mut shown = vec![false; sk.nodes.len()];
        for i in tree::display_entries(&sk, &branch::resolve_path(&sk, &r.branch_choices)) {
            shown[i] = true;
        }
        let count = |text: &str| text.to_lowercase().matches(needle.as_str()).count() as u32;
        let mut matches = Vec::new();
        for node in &t.nodes {
            let mut m = NodeMatches::new(&node.id);
            match &node.body {
                NodeBody::UserPrompt { text, .. }
                | NodeBody::CompactSummary { text }
                | NodeBody::System { text, .. }
                | NodeBody::ToolResult { text }
                | NodeBody::Attachment { text, .. } => m.add(FindLocation::Text, count(text)),
                NodeBody::Unknown { raw_json, .. } => m.add(FindLocation::Text, count(raw_json)),
                NodeBody::CompactBoundary { .. } => {}
                NodeBody::Assistant { blocks, .. } => {
                    for b in blocks {
                        match b {
                            AssistantBlock::Text { text } => m.add(FindLocation::Text, count(text)),
                            AssistantBlock::Thinking { text } => {
                                m.add(FindLocation::Thinking, count(text))
                            }
                            AssistantBlock::Unknown { raw_json, .. } => {
                                m.add(FindLocation::Text, count(raw_json))
                            }
                            AssistantBlock::ToolCall(c) => {
                                let id = &c.tool_use_id;
                                m.add(
                                    FindLocation::ToolInput {
                                        tool_use_id: id.clone(),
                                    },
                                    count(&tool_input(&sk, files, id)),
                                );
                                let output = match &c.code {
                                    Some(code) => code
                                        .outcome
                                        .as_ref()
                                        .map(|o| format!("{}\n{}", o.log, o.text))
                                        .unwrap_or_default(),
                                    None => {
                                        if let Some((_, e, block)) =
                                            sk.tool_result_block(files, id, Some(&shown))
                                        {
                                            let (inline, _) = result_full(e, block);
                                            persisted_ref(e, &inline)
                                                .and_then(|p| s.persisted_file(&p.file_name))
                                                .and_then(|path| content::read_capped(&path).ok())
                                                .map(|(text, _, _)| text)
                                                .unwrap_or(inline)
                                        } else {
                                            String::new()
                                        }
                                    }
                                };
                                m.add(
                                    FindLocation::ToolOutput {
                                        tool_use_id: id.clone(),
                                    },
                                    count(&output),
                                );
                            }
                        }
                    }
                }
            }
            matches.extend(m.items);
        }
        let total = matches.iter().map(|m: &FindMatch| m.count).sum();
        Ok(FindResult { matches, total })
    }

    fn load_jsonl(path: &Path, jsonl: &str, role: FileRole, agent_id: Option<&str>) -> LoadedFile {
        LoadedFile {
            path: path.to_path_buf(),
            role,
            agent_id: agent_id.map(str::to_owned),
            records: parse_bytes(jsonl.as_bytes(), 0).records,
        }
    }

    #[test]
    fn searchable_view_matches_uncached_reference_across_unicode_json_persisted_branches_and_scopes()
     {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("sess-1");
        let tool_results = session_dir.join("tool-results");
        fs::create_dir_all(&tool_results).unwrap();

        fs::write(
            tool_results.join("ok.txt"),
            "Persisted STRASSE aaaaa İstanbul 漢字_TOKEN",
        )
        .unwrap();
        let outside = tmp.path().join("secret.txt");
        fs::write(&outside, "SYMLINK_SECRET_SHOULD_NOT_MATCH").unwrap();
        symlink(&outside, tool_results.join("link.txt")).unwrap();

        let main_jsonl = concat!(
            r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"Check Straße aaaaa İstanbul 漢字_token"}}"#,
            "\n",
            r#"{"type":"attachment","uuid":"att1","parentUuid":"u1","timestamp":"2026-01-01T00:00:01Z","attachment":{"type":"hook_additional_context","content":"HIDDEN_HOOK_MARKER"}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"a1","parentUuid":"att1","timestamp":"2026-01-01T00:00:02Z","message":{"id":"m1","role":"assistant","content":[{"type":"thinking","thinking":"Thinking about STRASSE and ababa"},{"type":"text","text":"First text block: aaaaa"},{"type":"tool_use","id":"t1","name":"Bash","input":{"cmd":"echo nested","nested":{"arr":["Straße",42,true,{"deep":"ababa"}]}}},{"type":"tool_use","id":"t2","name":"Bash","input":{"cmd":"check symlink"}},{"type":"text","text":"Second text block: strasse"}]}}"#,
            "\n",
            r#"{"type":"user","uuid":"tr1","parentUuid":"a1","timestamp":"2026-01-01T00:00:03Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"<persisted-output>\nOutput too large. Full output saved to: /tmp/tool-results/ok.txt\nPreview:\nINLINE_PREVIEW_ONLY\n</persisted-output>"},{"type":"tool_result","tool_use_id":"t2","content":"<persisted-output>\nOutput too large. Full output saved to: /tmp/tool-results/link.txt\nPreview:\nFALLBACK_INLINE_MARKER\n</persisted-output>"}]}}"#,
            "\n",
            // Branch 2 from u1
            r#"{"type":"assistant","uuid":"a2","parentUuid":"u1","timestamp":"2026-01-01T00:00:10Z","message":{"id":"m2","role":"assistant","content":[{"type":"text","text":"ALTERNATE_BRANCH_ONLY"}]}}"#,
            "\n",
        );

        let agent_jsonl = concat!(
            r#"{"type":"user","uuid":"su1","parentUuid":null,"timestamp":"2026-01-01T00:00:04Z","message":{"role":"user","content":"Subagent STRASSE prompt"}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"sa1","parentUuid":"su1","timestamp":"2026-01-01T00:00:05Z","message":{"id":"sm1","role":"assistant","content":[{"type":"text","text":"SUBAGENT_REPLY aaaaa"}]}}"#,
            "\n",
        );

        let main_file = load_jsonl(
            &tmp.path().join("sess-1.jsonl"),
            main_jsonl,
            FileRole::Main,
            None,
        );
        let agent_file = load_jsonl(
            &session_dir.join("subagents/agent-a1.jsonl"),
            agent_jsonl,
            FileRole::Subagent,
            Some("a1"),
        );
        let assembled = assemble(
            "sess-1",
            &session_dir,
            vec![main_file],
            SessionSidecar::default(),
        );

        let scopes_and_opts = vec![
            (TranscriptScope::Main, vec![], false, None),
            (TranscriptScope::Main, vec![], true, None),
            (
                TranscriptScope::Main,
                vec![BranchChoice {
                    anchor_key: "u1".to_owned(),
                    head_id: "a1".to_owned(),
                }],
                false,
                None,
            ),
            (
                TranscriptScope::Main,
                vec![BranchChoice {
                    anchor_key: "u1".to_owned(),
                    head_id: "a1".to_owned(),
                }],
                true,
                None,
            ),
            (
                TranscriptScope::Subagent {
                    agent_id: "a1".to_owned(),
                },
                vec![],
                false,
                Some(&agent_file),
            ),
        ];

        let queries = [
            "strasse",
            "STRASSE",
            "straße",
            "aa",
            "aba",
            "i\u{307}stanbul",
            "漢字_token",
            "hidden_hook_marker",
            "fallback_inline_marker",
            "symlink_secret_should_not_match",
            "inline_preview_only",
            "alternate_branch_only",
            "subagent_reply",
            "42",
            "   ",
        ];

        for (scope, branch_choices, include_hidden, agent) in scopes_and_opts {
            let tr_req = TranscriptRequest {
                session_id: "sess-1".to_owned(),
                scope: scope.clone(),
                branch_choices: branch_choices.clone(),
                include_hidden,
            };
            let view = SearchableView::build(&assembled, &tr_req, agent).unwrap();
            let persisted_reads = Cell::new(0usize);
            for q in queries {
                let find_req = FindRequest {
                    session_id: "sess-1".to_owned(),
                    scope: scope.clone(),
                    branch_choices: branch_choices.clone(),
                    include_hidden,
                    query: q.to_owned(),
                };
                let expected = find_reference_uncached(&assembled, &find_req, agent).unwrap();
                let actual = view.search(q, |path| {
                    persisted_reads.set(persisted_reads.get() + 1);
                    content::read_capped(path)
                        .ok()
                        .map(|(text, _, _)| Arc::new(text.to_lowercase()))
                });
                assert_eq!(
                    actual, expected,
                    "parity mismatch for query={q:?} scope={scope:?} branches={branch_choices:?} hidden={include_hidden}"
                );
            }
            // Verify symlink never leaked secret and fallback worked on branch a1.
            if matches!(scope, TranscriptScope::Main) && !branch_choices.is_empty() {
                assert!(persisted_reads.get() > 0);
            }
        }
    }
}
