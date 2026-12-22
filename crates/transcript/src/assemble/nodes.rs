//! Normalization into `model::Node`: merge assistant fragments, pair tool calls with results,
//! classify satellites and hidden entries, apply payload caps.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use super::code_mode::{self, CodeRuns};
use super::subagent::UnrecordedCall;
use super::{EntryKind, LoadedFile, SessionSkeleton, content, prompt};
use crate::model::{
    AgentId, AssistantBlock, ImageRef, Node, NodeBody, NodeId, PersistedRef, PromptOrigin,
    TokenTotals, ToolCall, ToolResult,
};
use crate::raw::{RawBlock, RawEntry, decode_str};

/// tool_result text preview cap (bytes / lines).
pub const RESULT_BYTES: usize = 2 * 1024;
pub const RESULT_LINES: usize = 40;
/// Cap per string value inside a tool input.
pub const INPUT_STRING_BYTES: usize = 4 * 1024;
/// Attachment / system / unknown preview cap.
pub const PREVIEW_BYTES: usize = 1024;
/// `ToolResult.extra_json` cap (whole fields dropped, largest first).
pub const EXTRA_BYTES: usize = 8 * 1024;

pub struct RenderCtx<'a> {
    pub skeleton: &'a SessionSkeleton,
    /// The files the skeleton was built from.
    pub files: &'a [LoadedFile],
    pub include_hidden: bool,
    pub subagent_by_tool: &'a HashMap<String, AgentId>,
    pub workflow_by_tool: &'a HashMap<String, String>,
    pub notification_by_tool: &'a HashMap<String, NodeId>,
    /// `REPL` tool_use id → Agent calls its code made that the main file has no record of.
    pub unrecorded_calls: &'a HashMap<String, Vec<UnrecordedCall>>,
    /// Fork fallback from the index (no `forkedFrom`): display entries up to this node are fork-inherited.
    pub fork_point: Option<usize>,
}

pub struct Rendered {
    pub nodes: Vec<Node>,
    /// Hidden nodes in the display set (emitted only with `include_hidden`).
    pub hidden_count: u32,
}

/// Reusable render state for incremental appends on a single view.
#[derive(Clone, Debug, Default)]
pub struct RenderState {
    pub(crate) display: Vec<usize>,
    pub(crate) shown: Vec<bool>,
    /// Parallel to `skeleton.nodes`: index in `Rendered::nodes`, or `u32::MAX` if not emitted.
    pub(crate) node_pos_by_skeleton: Vec<u32>,
    /// Parallel to `Rendered::nodes`: position in `display` where the node was emitted.
    pub(crate) node_display_pos: Vec<u32>,
    pub(crate) node_count: usize,
    pub(crate) hidden_count: u32,
    pub(crate) inherited_count: u32,
    pub(crate) last_inherited: Option<NodeId>,
    pub(crate) fork_pos: Option<usize>,
    pub(crate) code_runs: CodeRuns,
}

/// Output of an incremental render pass over newly appended display entries and dirty earlier nodes.
pub struct IncrementalRendered {
    pub keep_nodes: usize,
    pub changed: Vec<(usize, Node)>,
    pub added: Vec<Node>,
    pub hidden_count: u32,
    pub rendered_count: usize,
}

/// Renders the display entries (see [`super::tree::display_entries`]) into nodes.
pub fn render(ctx: &RenderCtx<'_>, display: &[usize]) -> Rendered {
    render_with_state(ctx, display).0
}

/// Full render that also returns a [`RenderState`] for subsequent incremental updates.
pub fn render_with_state(ctx: &RenderCtx<'_>, display: &[usize]) -> (Rendered, RenderState) {
    let s = ctx.skeleton;
    let mut shown = vec![false; s.nodes.len()];
    for &i in display {
        shown[i] = true;
    }
    let fork_pos = ctx
        .fork_point
        .and_then(|f| display.iter().position(|&x| x == f));
    let mut emitted_messages: HashSet<&str> = HashSet::new();
    let mut nodes = Vec::with_capacity(display.len());
    let mut node_pos_by_skeleton = vec![u32::MAX; s.nodes.len()];
    let mut node_display_pos = Vec::with_capacity(display.len());
    let mut hidden_count = 0u32;
    let mut inherited_count = 0u32;
    let mut last_inherited = None;
    let runs = if s.has_code_mode {
        code_mode::collect(s, ctx.files, display)
    } else {
        CodeRuns::default()
    };

    for (pos, &i) in display.iter().enumerate() {
        let n = &s.nodes[i];
        if runs.owner.contains_key(&i) {
            continue; // a call Claude's code made: shown in its `REPL` call
        }
        if is_absorbed_tool_result(s, n) {
            continue; // absorbed into its ToolCall
        }
        // Decided before building the body: hidden entries are mostly skipped, and some bodies
        // read the source file.
        let hidden = n.hidden_by_default();
        if hidden {
            hidden_count += 1;
            if !ctx.include_hidden {
                continue;
            }
        }
        let id_idx = match n.entry_type {
            EntryKind::Assistant => match n.message_id.as_deref() {
                Some(m) => {
                    if !emitted_messages.insert(m) {
                        continue;
                    }
                    s.fragments[m][0]
                }
                None => i,
            },
            _ => i,
        };
        let Some(node) = render_node(ctx, i, id_idx, pos, hidden, &shown, &runs, fork_pos) else {
            continue;
        };
        if node.inherited {
            inherited_count += 1;
            last_inherited = Some(node.id.clone());
        }
        let node_idx = nodes.len();
        node_pos_by_skeleton[id_idx] = node_idx as u32;
        node_display_pos.push(pos as u32);
        nodes.push(node);
    }
    let state = RenderState {
        display: display.to_vec(),
        shown,
        node_pos_by_skeleton,
        node_display_pos,
        node_count: nodes.len(),
        hidden_count,
        inherited_count,
        last_inherited,
        fork_pos,
        code_runs: runs,
    };
    (
        Rendered {
            nodes,
            hidden_count,
        },
        state,
    )
}

/// Incrementally renders only dirty earlier nodes and newly appended display entries.
///
/// Returns `None` when a structural change requires a full re-render (e.g. a `Poll`-only message
/// changed visibility, an earlier unemitted fragment became emitted, or `fork_point` appeared in
/// the appended suffix).
pub fn render_incremental(
    ctx: &RenderCtx<'_>,
    state: &mut RenderState,
    new_display_suffix: &[usize],
    dirty_skeleton_nodes: &[usize],
    old_node_len: usize,
) -> Option<IncrementalRendered> {
    let s = ctx.skeleton;
    if state.shown.len() != old_node_len || state.node_pos_by_skeleton.len() != old_node_len {
        return None;
    }

    let old_display_len = state.display.len();
    let keep_nodes = state.node_count;

    state.shown.resize(s.nodes.len(), false);
    state.node_pos_by_skeleton.resize(s.nodes.len(), u32::MAX);
    state.display.extend_from_slice(new_display_suffix);
    for &i in new_display_suffix {
        state.shown[i] = true;
    }

    // If a fork_point fallback wasn't on the old display and now appears in the suffix, every
    // prefix node would flip `inherited` to `true`, requiring a full render.
    if state.fork_pos.is_none()
        && let Some(fp) = ctx.fork_point
        && new_display_suffix.contains(&fp)
    {
        return None;
    }

    let mut dirty_set: HashSet<usize> = dirty_skeleton_nodes.iter().copied().collect();

    if s.has_code_mode {
        let new_runs = code_mode::collect(s, ctx.files, &state.display);
        if new_runs.quiet_polls != state.code_runs.quiet_polls {
            return None;
        }
        for (&v, owner) in &new_runs.owner {
            if v < old_node_len && state.code_runs.owner.get(&v) != Some(owner) {
                return None;
            }
        }
        // Mark any REPL call whose calls, outcome, or media changed.
        for repl_id in new_runs
            .calls
            .keys()
            .chain(new_runs.outcome.keys())
            .chain(new_runs.media.keys())
            .chain(state.code_runs.calls.keys())
            .chain(state.code_runs.outcome.keys())
            .chain(state.code_runs.media.keys())
        {
            let changed_run = new_runs.calls.get(repl_id) != state.code_runs.calls.get(repl_id)
                || new_runs.outcome.get(repl_id) != state.code_runs.outcome.get(repl_id)
                || new_runs.media.get(repl_id) != state.code_runs.media.get(repl_id);
            if changed_run
                && let Some(&tu) = s.tool_use_at.get(repl_id)
                && tu < old_node_len
            {
                dirty_set.insert(s.display_index(tu));
            }
        }
        // If a dirty node is a virtual call, its owning REPL call must be re-rendered.
        for &d in dirty_skeleton_nodes {
            if let Some(repl_id) = new_runs.owner.get(&d)
                && let Some(&tu) = s.tool_use_at.get(repl_id)
                && tu < old_node_len
            {
                dirty_set.insert(s.display_index(tu));
            }
        }
        state.code_runs = new_runs;
    }

    // Collect dirty earlier nodes that are currently emitted in `0..keep_nodes`.
    let mut dirty_targets: Vec<(usize, usize)> = Vec::new();
    for d in dirty_set {
        if d >= old_node_len {
            continue;
        }
        let pos = state.node_pos_by_skeleton[d];
        if pos != u32::MAX {
            dirty_targets.push((pos as usize, d));
        } else if s.nodes[d].is_assistant()
            && let Some(m) = s.nodes[d].message_id.as_deref()
            && s.fragments[m]
                .iter()
                .any(|&f| f < old_node_len && state.shown[f])
        {
            // An earlier assistant message on display was previously suppressed (e.g. Poll-only)
            // and now gained a new fragment: fall back to full render so ordering stays exact.
            return None;
        }
    }
    dirty_targets.sort_unstable_by_key(|&(pos, _)| pos);
    dirty_targets.dedup_by_key(|&mut (pos, _)| pos);

    let mut changed = Vec::with_capacity(dirty_targets.len());
    for (node_pos, id_idx) in dirty_targets {
        let disp_pos = state.node_display_pos[node_pos] as usize;
        let hidden = s.nodes[id_idx].hidden_by_default();
        let node = render_node(
            ctx,
            id_idx,
            id_idx,
            disp_pos,
            hidden,
            &state.shown,
            &state.code_runs,
            state.fork_pos,
        )?;
        changed.push((node_pos, node));
    }

    // Render newly appended display entries.
    let mut added = Vec::with_capacity(new_display_suffix.len());
    for pos in old_display_len..state.display.len() {
        let i = state.display[pos];
        let n = &s.nodes[i];
        if state.code_runs.owner.contains_key(&i) {
            continue;
        }
        if is_absorbed_tool_result(s, n) {
            continue;
        }
        let hidden = n.hidden_by_default();
        if hidden {
            state.hidden_count += 1;
            if !ctx.include_hidden {
                continue;
            }
        }
        let id_idx = match n.entry_type {
            EntryKind::Assistant => match n.message_id.as_deref() {
                Some(m) => {
                    let first = s.fragments[m][0];
                    if state.node_pos_by_skeleton[first] != u32::MAX {
                        continue;
                    }
                    first
                }
                None => i,
            },
            _ => i,
        };
        let Some(node) = render_node(
            ctx,
            i,
            id_idx,
            pos,
            hidden,
            &state.shown,
            &state.code_runs,
            state.fork_pos,
        ) else {
            continue;
        };
        if node.inherited {
            state.inherited_count += 1;
            state.last_inherited = Some(node.id.clone());
        }
        let node_idx = state.node_count;
        state.node_pos_by_skeleton[id_idx] = node_idx as u32;
        state.node_display_pos.push(pos as u32);
        state.node_count += 1;
        added.push(node);
    }

    let rendered_count = changed.len() + added.len();
    Some(IncrementalRendered {
        keep_nodes,
        changed,
        added,
        hidden_count: state.hidden_count,
        rendered_count,
    })
}

fn is_absorbed_tool_result(s: &SessionSkeleton, n: &super::SkeletonNode) -> bool {
    n.entry_type == EntryKind::User
        && n.is_tool_result
        && !n.is_compact_summary
        && !n.tool_results.is_empty()
        && n.tool_results
            .iter()
            .all(|id| s.tool_use_at.contains_key(id))
}

#[allow(clippy::too_many_arguments)]
fn render_node(
    ctx: &RenderCtx<'_>,
    i: usize,
    id_idx: usize,
    pos: usize,
    hidden: bool,
    shown: &[bool],
    runs: &CodeRuns,
    fork_pos: Option<usize>,
) -> Option<Node> {
    let s = ctx.skeleton;
    let n = &s.nodes[i];
    let e = s.entry(ctx.files, i);
    let body = match n.entry_type {
        EntryKind::Assistant => {
            let frags: &[usize] = match n.message_id.as_deref() {
                Some(m) => &s.fragments[m],
                None => std::slice::from_ref(&i),
            };
            assistant_body(ctx, frags, shown, runs)?
        }
        EntryKind::User if n.is_compact_summary => NodeBody::CompactSummary {
            text: prompt::user_text(e),
        },
        EntryKind::User if n.is_tool_result => {
            let text = n
                .tool_results
                .iter()
                .find_map(|id| {
                    e.blocks()
                        .iter()
                        .find(|b| b.tool_use_id.as_ref() == Some(id))
                })
                .map(|b| result_content(b.content.as_deref()).0)
                .unwrap_or_default();
            NodeBody::ToolResult {
                text: cap_text(&text, PREVIEW_BYTES, RESULT_LINES).0,
            }
        }
        EntryKind::User => {
            let mut text = prompt::user_text(e);
            let origin = prompt::classify(e, &text);
            if origin == PromptOrigin::Coordinator {
                text = prompt::coordinator_body(&text);
            }
            let mut images = prompt_images(e, &n.uuid);
            if !n.is_meta {
                // A slash command's pasted images arrive in the meta entry after it (with the
                // skill text), which is hidden: show them on the command.
                for &c in &s.children[i] {
                    let child = &s.nodes[c];
                    if child.entry_type == EntryKind::User && child.is_meta {
                        images.extend(prompt_images(s.entry(ctx.files, c), &child.uuid));
                    }
                }
            }
            NodeBody::UserPrompt {
                relayed: prompt::relayed_messages(&origin, &text),
                images,
                text,
                origin,
            }
        }
        EntryKind::System if n.is_compact_boundary() => {
            let meta = e.compact_metadata.as_ref();
            NodeBody::CompactBoundary {
                trigger: meta.and_then(|m| m.trigger.clone()),
                pre_tokens: meta.and_then(|m| m.pre_tokens),
            }
        }
        EntryKind::System => {
            let subtype = n.subtype.clone().unwrap_or_default();
            let mut text = system_text(ctx, i, e);
            if text.trim().is_empty() {
                text.clear();
            }
            NodeBody::System {
                subtype,
                level: e.level.clone(),
                text,
            }
        }
        EntryKind::Attachment => {
            let (attachment_type, text) = attachment_preview(e.attachment.as_deref());
            NodeBody::Attachment {
                attachment_type,
                text,
            }
        }
        EntryKind::Other => {
            let (path, offset) = s.location(ctx.files, i);
            NodeBody::Unknown {
                entry_type: e.entry_type().to_owned(),
                raw_json: raw_line(path, offset)
                    .map(|l| cap_json(&l, PREVIEW_BYTES).0)
                    .unwrap_or_else(|| "{}".to_owned()),
            }
        }
    };
    let head = &s.nodes[id_idx];
    Some(Node {
        id: head.uuid.clone(),
        timestamp_ms: head.timestamp_ms,
        hidden,
        inherited: head.forked || fork_pos.is_some_and(|fp| pos <= fp),
        body,
    })
}

/// `None` when the message held only `Poll` calls that are not shown
/// ([`code_mode::is_hidden_poll`]: their result is a `REPL` call's outcome).
fn assistant_body(
    ctx: &RenderCtx<'_>,
    frags: &[usize],
    shown: &[bool],
    runs: &CodeRuns,
) -> Option<NodeBody> {
    let s = ctx.skeleton;
    let node_id = &s.nodes[frags[0]].uuid;
    let mut blocks = Vec::new();
    let mut model = None;
    let mut usage: Option<TokenTotals> = None;
    let mut is_api_error = false;
    let mut message_id = None;
    let mut polls = false;
    for &f in frags {
        let n = &s.nodes[f];
        let e = s.entry(ctx.files, f);
        message_id = message_id.or_else(|| n.message_id.clone());
        model = model.or_else(|| n.model.clone());
        is_api_error |= n.is_api_error;
        if let Some(u) = &n.usage {
            usage.get_or_insert_with(TokenTotals::default).max_with(u);
        }
        for (bi, b) in e.blocks().iter().enumerate() {
            match b.block_type() {
                "text" => blocks.push(AssistantBlock::Text {
                    text: b.text_str().unwrap_or_default(),
                }),
                "thinking" => {
                    if let Some(t) = b.thinking_str().filter(|t| !t.trim().is_empty()) {
                        // Narration is what the TUI shows as text (see `RawBlock::is_narration`).
                        blocks.push(if b.is_narration() {
                            AssistantBlock::Text { text: t }
                        } else {
                            AssistantBlock::Thinking { text: t }
                        });
                    }
                }
                "redacted_thinking" => {}
                "tool_use" if code_mode::is_hidden_poll(ctx, b, shown, runs) => polls = true,
                "tool_use" => blocks.extend(
                    code_mode::expand_tool_call(ctx, b, shown, node_id, runs)
                        .into_iter()
                        .map(AssistantBlock::ToolCall),
                ),
                other => {
                    let (path, offset) = s.location(ctx.files, f);
                    blocks.push(AssistantBlock::Unknown {
                        block_type: other.to_owned(),
                        raw_json: raw_block(path, offset, bi)
                            .map(|raw| cap_json(&raw, PREVIEW_BYTES).0)
                            .unwrap_or_else(|| "{}".to_owned()),
                    });
                }
            }
        }
    }
    if polls && blocks.is_empty() {
        return None;
    }
    Some(NodeBody::Assistant {
        message_id,
        model,
        blocks,
        usage,
        is_api_error,
    })
}

/// One `tool_use` block with its result; `via_code`: the `REPL` call whose code made it.
pub(super) fn tool_call(
    ctx: &RenderCtx<'_>,
    b: &RawBlock,
    shown: &[bool],
    node_id: &str,
    via_code: Option<&str>,
) -> ToolCall {
    let s = ctx.skeleton;
    let id = b.id.clone().unwrap_or_default();
    let name = b.name.clone().unwrap_or_default();
    let (input_json, input_truncated) = match b.input.as_deref() {
        Some(raw) => cap_json(raw.get(), INPUT_STRING_BYTES),
        None => ("{}".to_owned(), false),
    };
    let result = s
        .tool_result_block(ctx.files, &id, Some(shown))
        .map(|(_, e, block)| tool_result(e, block, &name, node_id, &id));
    ToolCall {
        subagent_id: ctx.subagent_by_tool.get(&id).cloned(),
        workflow_run_id: ctx.workflow_by_tool.get(&id).cloned(),
        notification_node_id: ctx.notification_by_tool.get(&id).cloned(),
        code: None,
        via_code: via_code.map(str::to_owned),
        tool_use_id: id,
        name,
        input_json,
        input_truncated,
        result,
    }
}

/// Builds a capped `ToolResult` from the tool_result `block` of entry `e`.
pub fn tool_result(
    e: &RawEntry,
    block: &RawBlock,
    tool_name: &str,
    node_id: &str,
    tool_use_id: &str,
) -> ToolResult {
    let (full, images) = result_full(e, block);
    let (text, truncated) = cap_text(&full, RESULT_BYTES, RESULT_LINES);
    ToolResult {
        is_error: block.is_error == Some(true),
        timestamp_ms: e.timestamp_ms(),
        images: images
            .into_iter()
            .enumerate()
            .map(|(k, (media_type, bytes))| ImageRef {
                node_id: node_id.to_owned(),
                ordinal: k as u32,
                media_type,
                bytes,
                tool_use_id: Some(tool_use_id.to_owned()),
            })
            .collect(),
        total_bytes: full.len() as f64,
        truncated,
        persisted: persisted_ref(e, &full),
        extra_json: extra_json(e.tool_use_result.as_deref(), tool_name),
        text,
    }
}

/// The path a `<persisted-output>` preview (a tool result too large to keep inline) says the
/// full output was saved to. Callers use only its basename ([`content::persisted_basename`]):
/// a tool's own output could imitate the preview.
pub fn persisted_output_path(text: &str) -> Option<&str> {
    if !text.trim_start().starts_with("<persisted-output>") {
        return None;
    }
    let marker = "saved to: ";
    let start = text.find(marker)? + marker.len();
    Some(text[start..].lines().next()?.trim()).filter(|p| !p.is_empty())
}

/// A `<persisted-output>` result or `toolUseResult.persistedOutputPath` gives a
/// basename-only reference (the absolute path is never used).
pub fn persisted_ref(e: &RawEntry, text: &str) -> Option<PersistedRef> {
    let has_field = e.tool_use_result.as_deref().is_some_and(|r| {
        memchr::memmem::find(r.get().as_bytes(), b"\"persistedOutputPath\"").is_some()
    });
    let fields = has_field.then(|| e.tool_use_result_fields()).flatten();
    let from_field = fields
        .as_ref()
        .and_then(|f| f.persisted_output_path.clone());
    let path = from_field.or_else(|| persisted_output_path(text).map(str::to_owned))?;
    Some(PersistedRef {
        file_name: content::persisted_basename(&path)?,
        size_bytes: fields.and_then(|f| f.persisted_output_size).unwrap_or(0.0),
    })
}

#[derive(Deserialize)]
struct ContentItem<'a> {
    #[serde(rename = "type", default, borrow)]
    item_type: Option<&'a RawValue>,
    #[serde(default, borrow)]
    text: Option<&'a RawValue>,
    #[serde(default, borrow)]
    source: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ImageSource<'a> {
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default, borrow)]
    data: Option<Cow<'a, str>>,
}

/// Full text and images of the tool_result `block` of `e`. A call Claude's code made (Code Mode)
/// usually has empty content: its text comes from `toolUseResult` ([`code_mode::virtual_output`]).
pub fn result_full(e: &RawEntry, block: &RawBlock) -> (String, Vec<(String, f64)>) {
    let (text, images) = result_content(block.content.as_deref());
    if text.is_empty()
        && images.is_empty()
        && let Some(t) = code_mode::virtual_output(e)
    {
        return (t, images);
    }
    (text, images)
}

/// Full text (text items joined by `\n`) and images `(media_type, bytes)` of a tool_result
/// `content` (a string or an array of blocks).
pub fn result_content(raw: Option<&RawValue>) -> (String, Vec<(String, f64)>) {
    let Some(raw) = raw else {
        return (String::new(), Vec::new());
    };
    let s = raw.get();
    if s.starts_with('"') {
        return (decode_str(Some(raw)).unwrap_or_default(), Vec::new());
    }
    let mut text = String::new();
    let mut images = Vec::new();
    if let Ok(items) = serde_json::from_str::<Vec<ContentItem<'_>>>(s) {
        for it in items {
            match it.item_type.and_then(|t| decode_str(Some(t))).as_deref() {
                Some("text") => {
                    if let Some(t) = decode_str(it.text) {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&t);
                    }
                }
                Some("image") => images.push(image_info(it.source)),
                _ => {}
            }
        }
    }
    (text, images)
}

/// `(media_type, decoded byte estimate)` of an image `source`.
pub fn image_info(source: Option<&RawValue>) -> (String, f64) {
    let src = source.and_then(|s| serde_json::from_str::<ImageSource<'_>>(s.get()).ok());
    let media_type = src
        .as_ref()
        .and_then(|s| s.media_type.clone())
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    let bytes = src
        .and_then(|s| s.data)
        .map(|d| (d.trim_end_matches('=').len() * 3 / 4) as f64)
        .unwrap_or(0.0);
    (media_type, bytes)
}

fn prompt_images(e: &RawEntry, node_id: &str) -> Vec<ImageRef> {
    e.blocks()
        .iter()
        .filter(|b| b.block_type() == "image")
        .enumerate()
        .map(|(k, b)| {
            let (media_type, bytes) = image_info(b.source.as_deref());
            ImageRef {
                node_id: node_id.to_owned(),
                ordinal: k as u32,
                media_type,
                bytes,
                tool_use_id: None,
            }
        })
        .collect()
}

/// toolUseResult fields kept per tool.
fn extra_fields(tool: &str) -> &'static [&'static str] {
    match tool {
        "Bash" => &[
            "stdout",
            "stderr",
            "interrupted",
            "returnCodeInterpretation",
            "backgroundTaskId",
        ],
        "AskUserQuestion" => &["questions", "answers", "annotations"],
        "Edit" => &["structuredPatch"],
        t if t.starts_with("Task") && t != "Task" => &["task", "statusChange"],
        _ => &[],
    }
}

/// The tool's subset of an object `toolUseResult`; whole fields are dropped (largest
/// first) until it fits [`EXTRA_BYTES`]. Strings are never sliced.
pub fn extra_json(raw: Option<&RawValue>, tool: &str) -> Option<String> {
    let wanted = extra_fields(tool);
    let raw = raw?;
    if wanted.is_empty() || !raw.get().starts_with('{') {
        return None;
    }
    let map: HashMap<String, &RawValue> = serde_json::from_str(raw.get()).ok()?;
    let mut fields: Vec<(&str, &RawValue)> = wanted
        .iter()
        .filter_map(|k| map.get(*k).map(|v| (*k, *v)))
        .filter(|(_, v)| v.get() != "null")
        .collect();
    let size = |f: &[(&str, &RawValue)]| -> usize {
        2 + f
            .iter()
            .map(|(k, v)| k.len() + v.get().len() + 4)
            .sum::<usize>()
    };
    while !fields.is_empty() && size(&fields) > EXTRA_BYTES {
        let largest = fields
            .iter()
            .enumerate()
            .max_by_key(|(_, (_, v))| v.get().len())
            .map(|(i, _)| i)
            .unwrap_or(0);
        fields.remove(largest);
    }
    if fields.is_empty() {
        return None;
    }
    let body: Vec<String> = fields
        .iter()
        .map(|(k, v)| format!("\"{k}\":{}", v.get()))
        .collect();
    Some(format!("{{{}}}", body.join(",")))
}

/// Caps `s` at `max_bytes` (char boundary) and `max_lines` lines; returns `(text, truncated)`.
pub fn cap_text(s: &str, max_bytes: usize, max_lines: usize) -> (String, bool) {
    let mut cut = s.len();
    if let Some((i, _)) = s.match_indices('\n').nth(max_lines.saturating_sub(1)) {
        cut = i;
    }
    if cut > max_bytes {
        cut = max_bytes;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
    }
    if cut >= s.len() {
        (s.to_owned(), false)
    } else {
        (s[..cut].to_owned(), true)
    }
}

/// Re-serializes JSON with every string value capped at `max_string` bytes (always valid JSON).
/// Returns `(json, truncated)`; inputs too short to need a cap are returned verbatim.
pub fn cap_json(raw: &str, max_string: usize) -> (String, bool) {
    if raw.len() <= max_string {
        return (raw.to_owned(), false);
    }
    let Ok(mut v) = serde_json::from_str::<Value>(raw) else {
        let (t, _) = cap_text(raw, max_string, usize::MAX);
        return (Value::String(t).to_string(), true);
    };
    let truncated = cap_strings(&mut v, max_string);
    if !truncated {
        return (raw.to_owned(), false);
    }
    (v.to_string(), true)
}

fn cap_strings(v: &mut Value, max: usize) -> bool {
    match v {
        Value::String(s) if s.len() > max => {
            let mut cut = max;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            s.truncate(cut);
            true
        }
        Value::Array(a) => a.iter_mut().fold(false, |t, x| cap_strings(x, max) | t),
        Value::Object(o) => o.values_mut().fold(false, |t, x| cap_strings(x, max) | t),
        _ => false,
    }
}

#[derive(Deserialize)]
struct AttachmentPreview<'a> {
    #[serde(rename = "type", default)]
    attachment_type: Option<String>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
    #[serde(default, borrow)]
    stdout: Option<&'a RawValue>,
}

/// `(attachment.type, ≤ 1 KB preview)`: `content` (string or string list), else `stdout`, else
/// the JSON itself.
fn attachment_preview(raw: Option<&RawValue>) -> (String, String) {
    let Some(raw) = raw else {
        return (String::new(), String::new());
    };
    let p = serde_json::from_str::<AttachmentPreview<'_>>(raw.get()).ok();
    let kind = p
        .as_ref()
        .and_then(|p| p.attachment_type.clone())
        .unwrap_or_default();
    let text = p
        .as_ref()
        .and_then(|p| {
            let from_content = p.content.and_then(|c| {
                decode_str(Some(c)).or_else(|| {
                    serde_json::from_str::<Vec<Value>>(c.get())
                        .ok()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                })
            });
            from_content
                .filter(|t| !t.is_empty())
                .or_else(|| decode_str(p.stdout).filter(|t| !t.is_empty()))
        })
        .unwrap_or_else(|| raw.get().to_owned());
    (kind, cap_text(&text, PREVIEW_BYTES, usize::MAX).0)
}

/// Keys left out of a system entry's fallback preview.
const ENVELOPE_KEYS: &[&str] = &[
    "type",
    "subtype",
    "uuid",
    "parentUuid",
    "logicalParentUuid",
    "sessionId",
    "cwd",
    "version",
    "gitBranch",
    "timestamp",
    "userType",
    "entrypoint",
    "isSidechain",
    "isMeta",
    "level",
    "slug",
    "forkedFrom",
    "content",
];

/// ≤ 1 KB preview of a system entry: its `content` string, else its non-envelope fields as JSON.
fn system_text(ctx: &RenderCtx<'_>, i: usize, e: &RawEntry) -> String {
    if let Some(t) = decode_str(e.content.as_deref()) {
        return cap_text(&t, PREVIEW_BYTES, usize::MAX).0;
    }
    let (path, offset) = ctx.skeleton.location(ctx.files, i);
    let Some(line) = raw_line(path, offset) else {
        return String::new();
    };
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(&line) else {
        return String::new();
    };
    for k in ENVELOPE_KEYS {
        map.remove(*k);
    }
    if map.is_empty() {
        return String::new();
    }
    cap_text(&Value::Object(map).to_string(), PREVIEW_BYTES, usize::MAX).0
}

/// The source line at `offset` (read-only positional reads; for rare generic views only).
pub fn raw_line(path: &Path, offset: u64) -> Option<String> {
    use std::os::unix::fs::FileExt;
    const CHUNK: usize = 64 * 1024;
    const MAX: usize = 64 * 1024 * 1024;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    let mut pos = offset;
    loop {
        let n = f.read_at(&mut chunk, pos).ok()?;
        if n == 0 {
            break;
        }
        if let Some(nl) = memchr::memchr(b'\n', &chunk[..n]) {
            buf.extend_from_slice(&chunk[..nl]);
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        pos += n as u64;
        if buf.len() > MAX {
            return None;
        }
    }
    String::from_utf8(buf).ok()
}

/// `message.content[index]` of the source line at `offset`, as JSON.
fn raw_block(path: &Path, offset: u64, index: usize) -> Option<String> {
    let line = raw_line(path, offset)?;
    let v: Value = serde_json::from_str(&line).ok()?;
    Some(v.get("message")?.get("content")?.get(index)?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_output_path_reads_the_saved_path() {
        let text = "<persisted-output>\nOutput too large (42.4KB). Full output saved to: /a/b/tool-results/x.txt\n\nPreview (first 2KB):\nFULL";
        assert_eq!(persisted_output_path(text), Some("/a/b/tool-results/x.txt"));
        assert_eq!(
            persisted_output_path("see <persisted-output> saved to: /a/b"),
            None
        );
        assert_eq!(
            persisted_output_path("<persisted-output>\nOutput too large (1KB).\n"),
            None
        );
    }

    #[test]
    fn caps_text_by_bytes_and_lines() {
        let many = (0..100)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let (t, tr) = cap_text(&many, RESULT_BYTES, RESULT_LINES);
        assert!(tr);
        assert_eq!(t.lines().count(), RESULT_LINES);
        let (t, tr) = cap_text(&"é".repeat(2000), RESULT_BYTES, RESULT_LINES);
        assert!(tr && t.len() <= RESULT_BYTES);
        assert_eq!(cap_text("short", 10, 2), ("short".to_owned(), false));
    }

    #[test]
    fn caps_json_strings_keeps_valid_json() {
        let raw = format!(r#"{{"a":"{}","b":1}}"#, "x".repeat(5000));
        let (j, tr) = cap_json(&raw, INPUT_STRING_BYTES);
        assert!(tr);
        let v: Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v["a"].as_str().unwrap().len(), INPUT_STRING_BYTES);
        assert_eq!(v["b"], 1);
    }

    #[test]
    fn extra_json_drops_largest_fields() {
        let raw = format!(
            r#"{{"stdout":"{}","stderr":"oops","interrupted":false,"other":1}}"#,
            "y".repeat(20_000)
        );
        let raw = RawValue::from_string(raw).unwrap();
        let j = extra_json(Some(&raw), "Bash").unwrap();
        let v: Value = serde_json::from_str(&j).unwrap();
        assert!(v.get("stdout").is_none());
        assert_eq!(v["stderr"], "oops");
        assert!(v.get("other").is_none());
        assert!(extra_json(Some(&raw), "Read").is_none());
    }
}
