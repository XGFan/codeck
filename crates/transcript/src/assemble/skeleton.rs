//! Skeleton building: merge copies by uuid, effective parents (compact boundaries relinked),
//! then the derived tree facts (children, subtree maxima, anchors, heads, Main Line).

use std::collections::{BTreeSet, HashMap, HashSet};

use super::{EntryKind, LoadedFile, SessionSkeleton, SkeletonNode, code_mode, prompt, tree};
use crate::known::RUN_STARTING_TOOLS;
use crate::model::{PromptOrigin, TokenTotals};
use crate::raw::RawEntry;

/// Per-file facts collected during the merge, resolved after all files are read.
#[derive(Clone, Debug, Default)]
pub(crate) struct FileFacts {
    /// `leafUuid` of each `last-prompt`, with the record index of that line.
    pub(crate) last_leaves: Vec<(String, usize)>,
    pub(crate) custom_title: Option<String>,
    pub(crate) ai_title: Option<String>,
    pub(crate) continued_in: Option<String>,
    /// Nearest preceding uuid-bearing entry of this file.
    pub(crate) prev_in_file: Option<usize>,
    /// Contiguous range `[start, end)` in `SessionSkeleton::nodes` owned by this ranked file.
    pub(crate) node_range: (usize, usize),
}

/// Result of incrementally extending a [`SessionSkeleton`] with newly appended records.
#[derive(Clone, Debug, Default)]
pub struct ExtendDelta {
    /// Number of skeleton nodes before the append.
    pub old_node_len: usize,
    /// Length of `main_path` before the append.
    pub old_main_path_len: usize,
    /// Last node of `main_path` before the append.
    pub old_main_tail: Option<usize>,
    /// Longest common prefix length between the previous `main_path` and the new `main_path`.
    /// Equal to `old_main_path_len` when `main_path` only extended at the tail.
    pub main_path_common_prefix: usize,
    /// Earlier skeleton node indices (`< old_node_len`) whose rendered output may have changed
    /// (new assistant fragment, newly absorbed tool_result, or slash-command meta child).
    pub dirty_nodes: Vec<usize>,
    /// True if a newly added `tool_use` matches a previously unabsorbed `tool_result` node.
    pub absorbed_earlier_tool_result: bool,
    /// True if a newly appended satellite hangs off an earlier node before the old tail.
    pub satellite_inserted_before_tail: bool,
    /// True if any newly appended node could change subagent/workflow/notification links.
    pub links_affected: bool,
}

/// Raw parent references of a node, resolved once the whole map is known.
struct ParentRefs {
    parent_uuid: Option<String>,
    logical_parent_uuid: Option<String>,
    /// Nearest preceding uuid-bearing entry of the same file (fallback parent of a compact boundary or a dangling `logicalParentUuid`).
    prev_in_file: Option<usize>,
}

/// The Session's title from its main file alone: the last `custom-title` (set by the person),
/// else the last `ai-title` — the same rule [`build`] applies. Only lines that can hold one are
/// parsed, so a running Session's title is cheap to re-read.
pub fn read_title(main: &std::path::Path) -> Option<String> {
    TitleTail::default().read(main)
}

/// [`read_title`] for a file that keeps growing: each call reads only what was appended since the
/// last one (from the start again when the file got shorter).
#[derive(Debug, Default, Clone)]
pub struct TitleTail {
    /// End of the last complete line read.
    offset: u64,
    custom: Option<String>,
    ai: Option<String>,
}

impl TitleTail {
    pub fn read(&mut self, main: &std::path::Path) -> Option<String> {
        use std::io::{BufRead, Seek};
        let mut f = std::fs::File::open(main).ok()?;
        if f.metadata().ok()?.len() < self.offset {
            *self = TitleTail::default();
        }
        f.seek(std::io::SeekFrom::Start(self.offset)).ok()?;
        let mut r = std::io::BufReader::new(f);
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = match r.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            self.take(&line);
            // A last line still being written is read again next time.
            if !line.ends_with(b"\n") {
                break;
            }
            self.offset += n as u64;
        }
        self.custom.clone().or_else(|| self.ai.clone())
    }

    fn take(&mut self, line: &[u8]) {
        if !line.windows(7).any(|w| w == b"-title\"") {
            return;
        }
        let Ok(e) = serde_json::from_slice::<RawEntry>(line) else {
            return;
        };
        let pick = |v: Option<String>| v.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        match e.entry_type() {
            "custom-title" => self.custom = pick(e.custom_title).or(self.custom.take()),
            "ai-title" => self.ai = pick(e.ai_title).or(self.ai.take()),
            _ => {}
        }
    }
}

pub fn build(files: &[LoadedFile]) -> SessionSkeleton {
    // Largest file first (size ≈ offset of the last record); stable for equal sizes.
    let mut ranked: Vec<usize> = (0..files.len()).collect();
    ranked.sort_by_key(|&i| {
        std::cmp::Reverse(files[i].records.last().map(|r| r.offset).unwrap_or(0))
    });

    let mut s = SessionSkeleton::default();
    let mut refs: Vec<ParentRefs> = Vec::new();
    let mut facts: Vec<FileFacts> = Vec::with_capacity(files.len());
    // Per node: written by a Subagent into the main file (older Claude Code versions).
    let mut sidechain: Vec<bool> = Vec::new();
    let mut versions = BTreeSet::new();

    for (rank, &fi) in ranked.iter().enumerate() {
        let mut f = FileFacts::default();
        let start_node = s.nodes.len();
        let mut prev: Option<usize> = None;
        for (ri, rec) in files[fi].records.iter().enumerate() {
            let e = &rec.entry;
            if let Some(v) = e.version.as_deref().filter(|v| !v.is_empty())
                && !versions.contains(v)
            {
                versions.insert(v.to_owned());
            }
            match e.entry_type() {
                "last-prompt" => {
                    if let Some(l) = &e.leaf_uuid {
                        f.last_leaves.push((l.clone(), ri));
                    }
                }
                "custom-title" => {
                    if let Some(t) = e.custom_title.as_deref().filter(|t| !t.trim().is_empty()) {
                        f.custom_title = Some(t.trim().to_owned());
                    }
                }
                "ai-title" => {
                    if let Some(t) = e.ai_title.as_deref().filter(|t| !t.trim().is_empty()) {
                        f.ai_title = Some(t.trim().to_owned());
                    }
                }
                "continued-in" => {
                    if let Some(id) = e
                        .continued_in_session_id
                        .as_deref()
                        .filter(|i| !i.is_empty())
                    {
                        f.continued_in = Some(id.to_owned());
                    }
                }
                _ => {}
            }
            let Some(uuid) = e.uuid.as_deref() else {
                continue;
            };
            if let Some(&existing) = s.by_uuid.get(uuid) {
                if s.nodes[existing].file as usize == fi {
                    s.duplicate_uuids += 1;
                }
                prev = Some(existing);
                continue;
            }
            let idx = s.nodes.len();
            let node = node_of(e, uuid, fi, ri, rank as u32, rec.offset);
            if node
                .tool_uses
                .iter()
                .any(|(_, n)| code_mode::is_plumbing(n))
            {
                s.has_code_mode = true;
            }
            let t = node.timestamp_ms.unwrap_or(f64::MIN);
            if s.best_timestamp.is_none_or(|(bt, _)| t >= bt) {
                s.best_timestamp = Some((t, idx));
            }
            s.nodes.push(node);
            sidechain.push(e.is_sidechain == Some(true));
            s.by_uuid.insert(uuid.to_owned(), idx);
            refs.push(ParentRefs {
                parent_uuid: e.parent_uuid.clone(),
                logical_parent_uuid: e.logical_parent_uuid.clone(),
                prev_in_file: prev,
            });
            prev = Some(idx);
            if s.cwd.is_none() {
                s.cwd = e.cwd.clone().filter(|c| !c.is_empty());
            }
            if let Some(b) = e.git_branch.as_deref().filter(|b| !b.is_empty()) {
                s.git_branch = Some(b.to_owned());
            }
            if s.fork_origin_id.is_none() {
                s.fork_origin_id = e.forked_from.as_ref().and_then(|f| f.session_id.clone());
            }
        }
        f.prev_in_file = prev;
        f.node_range = (start_node, s.nodes.len());
        facts.push(f);
    }
    s.file_ranks = ranked;
    s.file_facts = facts;
    s.sidechain = sidechain;
    s.versions = versions.into_iter().collect();
    s.custom_title = s.file_facts.iter().find_map(|f| f.custom_title.clone());
    s.ai_title = s.file_facts.iter().find_map(|f| f.ai_title.clone());
    s.continued_in_id = s.file_facts.iter().find_map(|f| f.continued_in.clone());

    // First human prompt in title form.
    for (i, n) in s.nodes.iter().enumerate() {
        if n.is_human {
            let e = s.entry(files, i);
            let text = prompt::user_text(e);
            let origin = prompt::classify(e, &text);
            s.first_prompt = Some(prompt::title_text(&origin, &text));
            break;
        }
    }

    resolve_parents(&mut s, &refs);
    s.parents_compact = s
        .nodes
        .iter()
        .map(|n| n.parent.map_or(u32::MAX, |p| p as u32))
        .collect();
    index_messages(&mut s);
    tree::derive(&mut s);

    let leaf = choose_leaf(&s);
    if let Some(leaf) = leaf {
        let leaf = tree::descend(&s, leaf);
        s.main_path = tree::root_path(&s, leaf);
    }
    s.on_main = vec![false; s.nodes.len()];
    for &i in &s.main_path {
        s.on_main[i] = true;
    }
    s
}

/// Incrementally extends `s` with newly appended records in `files` (records at index
/// `old_record_lens[fi]..files[fi].records.len()`).
///
/// Returns `None` when a full rebuild is required (e.g. file ranking changed, a non-last-ranked
/// file grew in a multi-file session, an appended record resolves an earlier dangling `parentUuid`,
/// or an appended record introduces a forward/self parent reference or out-of-order
/// `logicalParentUuid`).
pub fn extend(
    s: &mut SessionSkeleton,
    files: &[LoadedFile],
    old_record_lens: &[usize],
) -> Option<ExtendDelta> {
    if files.len() != s.file_ranks.len() || files.len() != old_record_lens.len() || files.is_empty()
    {
        return None;
    }

    // Verify file ranking is unchanged and only the last-ranked file grew (so new records strictly
    // append to the end of merged file order).
    let mut new_ranked: Vec<usize> = (0..files.len()).collect();
    new_ranked.sort_by_key(|&i| {
        std::cmp::Reverse(files[i].records.last().map(|r| r.offset).unwrap_or(0))
    });
    if new_ranked != s.file_ranks {
        return None;
    }
    let last_rank = s.file_ranks.len() - 1;
    for (rank, &fi) in s.file_ranks.iter().enumerate() {
        let old_len = old_record_lens[fi];
        let new_len = files[fi].records.len();
        if new_len < old_len {
            return None;
        }
        if rank != last_rank && new_len != old_len {
            return None;
        }
    }

    let fi = s.file_ranks[last_rank];
    let old_rec_len = old_record_lens[fi];
    let new_records = &files[fi].records[old_rec_len..];

    let old_node_len = s.nodes.len();
    let old_main_path_len = s.main_path.len();
    let old_main_tail = s.main_path.last().copied();

    // Pre-validate that no appended uuid satisfies an earlier dangling parent_uuid, and no
    // appended record introduces a forward/self parent or out-of-order logicalParentUuid.
    // We check against both existing `s.by_uuid` and the new batch's uuids.
    let mut batch_uuids: HashMap<&str, usize> = HashMap::new();
    let mut next_idx = old_node_len;
    for rec in new_records {
        let Some(uuid) = rec.entry.uuid.as_deref() else {
            continue;
        };
        if s.unresolved_parent_uuids.contains(uuid) {
            return None;
        }
        if !s.by_uuid.contains_key(uuid) && !batch_uuids.contains_key(uuid) {
            batch_uuids.insert(uuid, next_idx);
            next_idx += 1;
        }
    }
    // Check parent_uuid / logical_parent_uuid for forward or self references within the batch.
    let mut check_idx = old_node_len;
    let mut seen_in_batch: HashSet<&str> = HashSet::new();
    for rec in new_records {
        let e = &rec.entry;
        let Some(uuid) = e.uuid.as_deref() else {
            continue;
        };
        if s.by_uuid.contains_key(uuid) || !seen_in_batch.insert(uuid) {
            continue;
        }
        if let Some(pu) = e.parent_uuid.as_deref()
            && let Some(&p) = batch_uuids.get(pu)
            && p >= check_idx
        {
            return None;
        }
        if let Some(lu) = e.logical_parent_uuid.as_deref() {
            let resolved = s
                .by_uuid
                .get(lu)
                .copied()
                .or_else(|| batch_uuids.get(lu).copied());
            if let Some(p) = resolved
                && p >= check_idx
            {
                return None;
            }
        }
        check_idx += 1;
    }

    // All validation passed; now mutate `s` in place.
    let mut prev = s.file_facts[last_rank].prev_in_file;
    let mut dirty_set: HashSet<usize> = HashSet::new();
    let mut absorbed_earlier_tool_result = false;
    let mut links_affected = false;

    for (offset_ri, rec) in new_records.iter().enumerate() {
        let ri = old_rec_len + offset_ri;
        let e = &rec.entry;
        if let Some(v) = e.version.as_deref().filter(|v| !v.is_empty())
            && let Err(pos) = s.versions.binary_search_by(|x| x.as_str().cmp(v))
        {
            s.versions.insert(pos, v.to_owned());
        }
        match e.entry_type() {
            "last-prompt" => {
                if let Some(l) = &e.leaf_uuid {
                    s.file_facts[last_rank].last_leaves.push((l.clone(), ri));
                }
            }
            "custom-title" => {
                if let Some(t) = e.custom_title.as_deref().filter(|t| !t.trim().is_empty()) {
                    s.file_facts[last_rank].custom_title = Some(t.trim().to_owned());
                }
            }
            "ai-title" => {
                if let Some(t) = e.ai_title.as_deref().filter(|t| !t.trim().is_empty()) {
                    s.file_facts[last_rank].ai_title = Some(t.trim().to_owned());
                }
            }
            "continued-in" => {
                if let Some(id) = e
                    .continued_in_session_id
                    .as_deref()
                    .filter(|i| !i.is_empty())
                {
                    s.file_facts[last_rank].continued_in = Some(id.to_owned());
                }
            }
            _ => {}
        }
        let Some(uuid) = e.uuid.as_deref() else {
            continue;
        };
        if let Some(&existing) = s.by_uuid.get(uuid) {
            if s.nodes[existing].file as usize == fi {
                s.duplicate_uuids += 1;
            }
            prev = Some(existing);
            continue;
        }
        let idx = s.nodes.len();
        let mut node = node_of(e, uuid, fi, ri, last_rank as u32, rec.offset);

        // Resolve parent (guaranteed < idx or None because of pre-validation).
        let by_parent = e
            .parent_uuid
            .as_deref()
            .and_then(|u| s.by_uuid.get(u).copied())
            .filter(|&p| p != idx);
        if by_parent.is_none()
            && let Some(pu) = e.parent_uuid.as_deref()
        {
            s.unresolved_parent_uuids.insert(pu.to_owned());
        }
        let parent = by_parent.or_else(|| {
            let logical = e
                .logical_parent_uuid
                .as_deref()
                .and_then(|u| s.by_uuid.get(u).copied())
                .filter(|&p| p < idx);
            if logical.is_some() {
                logical
            } else if e.logical_parent_uuid.is_some() || node.is_compact_boundary() {
                prev
            } else {
                None
            }
        });
        node.parent = parent;

        // Track code mode & timestamp.
        if node
            .tool_uses
            .iter()
            .any(|(_, n)| code_mode::is_plumbing(n))
        {
            s.has_code_mode = true;
        }
        let t = node.timestamp_ms.unwrap_or(f64::MIN);
        if s.best_timestamp.is_none_or(|(bt, _)| t >= bt) {
            s.best_timestamp = Some((t, idx));
        }

        // Metadata fields.
        if s.cwd.is_none() {
            s.cwd = e.cwd.clone().filter(|c| !c.is_empty());
        }
        if let Some(b) = e.git_branch.as_deref().filter(|b| !b.is_empty()) {
            s.git_branch = Some(b.to_owned());
        }
        if s.fork_origin_id.is_none() {
            s.fork_origin_id = e.forked_from.as_ref().and_then(|f| f.session_id.clone());
        }
        if s.first_prompt.is_none() && node.is_human {
            let text = prompt::user_text(e);
            let origin = prompt::classify(e, &text);
            s.first_prompt = Some(prompt::title_text(&origin, &text));
        }

        // Index messages, fragments, tool_uses, tool_results and compute dirty earlier nodes.
        if let Some(m) = &node.message_id {
            let frags = s.fragments.entry(m.clone()).or_default();
            if let Some(&first) = frags.first()
                && first < old_node_len
            {
                dirty_set.insert(first);
            }
            frags.push(idx);
        }
        for (id, name) in &node.tool_uses {
            if !s.tool_use_at.contains_key(id) {
                s.tool_use_at.insert(id.clone(), idx);
                if let Some(prev_results) = s.results_for.get(id)
                    && prev_results.iter().any(|&r| r < old_node_len)
                {
                    absorbed_earlier_tool_result = true;
                }
            }
            if RUN_STARTING_TOOLS.contains(&name.as_str())
                || name == "SendMessage"
                || name == "REPL"
            {
                links_affected = true;
            }
        }
        for id in &node.tool_results {
            s.results_for.entry(id.clone()).or_default().push(idx);
            if let Some(&tu_node) = s.tool_use_at.get(id) {
                if tu_node < old_node_len {
                    dirty_set.insert(s.display_index(tu_node));
                }
                if s.nodes.get(tu_node).is_some_and(|u| {
                    u.tool_uses.iter().any(|(tid, name)| {
                        tid == id
                            && (RUN_STARTING_TOOLS.contains(&name.as_str()) || name == "Workflow")
                    })
                }) {
                    links_affected = true;
                }
            }
        }
        if !links_affected
            && node.entry_type == EntryKind::User
            && !node.is_tool_result
            && !node.is_human
        {
            let tagged_notice = e.origin.as_ref().and_then(|o| o.kind.as_deref())
                == Some("task-notification")
                || e.content_text()
                    .is_some_and(|t| t.trim_start().starts_with("<task-notification>"));
            if tagged_notice
                || e.content_text()
                    .is_some_and(|t| t.contains("<teammate-message"))
            {
                links_affected = true;
            }
        }
        // Slash command pasted images: a meta user child updates its non-meta user parent.
        if node.entry_type == EntryKind::User
            && node.is_meta
            && let Some(p) = parent
            && p < old_node_len
            && s.nodes[p].entry_type == EntryKind::User
            && !s.nodes[p].is_meta
        {
            dirty_set.insert(p);
        }

        // Compute is_head.
        node.is_head = node.is_human
            || (node.is_assistant()
                && !code_mode::is_made_by_code(&node)
                && match &node.message_id {
                    Some(m) => s.fragments[m][0] == idx,
                    None => true,
                });

        s.nodes.push(node);
        s.sidechain.push(e.is_sidechain == Some(true));
        s.by_uuid.insert(uuid.to_owned(), idx);
        s.parents_compact
            .push(parent.map_or(u32::MAX, |p| p as u32));
        prev = Some(idx);
    }

    s.file_facts[last_rank].prev_in_file = prev;
    s.file_facts[last_rank].node_range.1 = s.nodes.len();
    s.custom_title = s.file_facts.iter().find_map(|f| f.custom_title.clone());
    s.ai_title = s.file_facts.iter().find_map(|f| f.ai_title.clone());
    s.continued_in_id = s.file_facts.iter().find_map(|f| f.continued_in.clone());

    let new_node_len = s.nodes.len();
    // Extend tree arrays for `old_node_len..new_node_len`.
    s.children.resize_with(new_node_len, Vec::new);
    s.anchor.resize(new_node_len, None);
    s.subtree_max.resize(new_node_len, 0);
    s.subtree_assistants.resize(new_node_len, 0);
    s.on_main.resize(new_node_len, false);

    for i in old_node_len..new_node_len {
        s.subtree_max[i] = i;
        s.subtree_assistants[i] = u32::from(s.nodes[i].is_head && s.nodes[i].is_assistant());
        if let Some(p) = s.nodes[i].parent {
            s.children[p].push(i);
            s.anchor[i] = if s.nodes[p].is_conversational() {
                Some(p)
            } else {
                s.anchor[p]
            };
        }
        if s.nodes[i].is_head {
            let group = s.heads_by_anchor.entry(s.anchor[i]).or_default();
            group.push(i);
            if group.len() == 2 {
                s.multi_head_anchors.insert(s.anchor[i]);
            }
        }
    }

    // Propagate subtree_max and subtree_assistants bottom-up within the new batch first,
    // then walk up existing ancestors once per batch root.
    for i in (old_node_len..new_node_len).rev() {
        if let Some(p) = s.nodes[i].parent
            && p >= old_node_len
        {
            s.subtree_max[p] = s.subtree_max[p].max(s.subtree_max[i]);
            s.subtree_assistants[p] += s.subtree_assistants[i];
        }
    }
    for i in old_node_len..new_node_len {
        if let Some(p) = s.nodes[i].parent
            && p < old_node_len
        {
            let add_max = s.subtree_max[i];
            let add_asst = s.subtree_assistants[i];
            let mut cur = p;
            loop {
                s.subtree_max[cur] = s.subtree_max[cur].max(add_max);
                s.subtree_assistants[cur] += add_asst;
                let next = s.parents_compact[cur];
                if next == u32::MAX {
                    break;
                }
                cur = next as usize;
            }
        }
    }

    // Update main_path and on_main incrementally.
    let main_path_common_prefix = update_main_path(s);

    // Check if any newly appended off-main satellite hangs off an earlier node before old_main_tail.
    let mut satellite_inserted_before_tail = false;
    for i in old_node_len..new_node_len {
        if !s.on_main[i]
            && s.nodes[i].is_satellite_type()
            && let Some(p) = s.nodes[i].parent
            && p < old_node_len
            && Some(p) != old_main_tail
        {
            satellite_inserted_before_tail = true;
            break;
        }
    }

    let mut dirty_nodes: Vec<usize> = dirty_set.into_iter().collect();
    dirty_nodes.sort_unstable();

    Some(ExtendDelta {
        old_node_len,
        old_main_path_len,
        old_main_tail,
        main_path_common_prefix,
        dirty_nodes,
        absorbed_earlier_tool_result,
        satellite_inserted_before_tail,
        links_affected,
    })
}

/// Updates `s.main_path` and `s.on_main` after an append, returning the longest common prefix
/// length with the previous `s.main_path`.
fn update_main_path(s: &mut SessionSkeleton) -> usize {
    let Some(leaf) = choose_leaf(s) else {
        for &v in &s.main_path {
            s.on_main[v] = false;
        }
        s.main_path.clear();
        return 0;
    };
    let leaf = tree::descend(s, leaf);
    if s.main_path.last() == Some(&leaf) {
        return s.main_path.len();
    }
    // Walk up from `leaf` until we meet the existing `main_path` or a root.
    let mut tail = Vec::new();
    let mut cur = leaf;
    let meet = loop {
        if s.on_main[cur] {
            break Some(cur);
        }
        tail.push(cur);
        match s.nodes[cur].parent {
            Some(p) if tail.len() <= s.nodes.len() => cur = p,
            _ => break None,
        }
    };
    tail.reverse();

    match meet {
        Some(v) => {
            // Fast path: pure extension from the current tail.
            let common = if s.main_path.last() == Some(&v) {
                s.main_path.len()
            } else {
                let pos = s
                    .main_path
                    .iter()
                    .rposition(|&x| x == v)
                    .expect("on_main node is on main_path");
                let keep = pos + 1;
                for &old in &s.main_path[keep..] {
                    s.on_main[old] = false;
                }
                s.main_path.truncate(keep);
                keep
            };
            for &x in &tail {
                s.on_main[x] = true;
            }
            s.main_path.extend(tail);
            common
        }
        None => {
            for &old in &s.main_path {
                s.on_main[old] = false;
            }
            for &x in &tail {
                s.on_main[x] = true;
            }
            s.main_path = tail;
            0
        }
    }
}

fn node_of(
    e: &RawEntry,
    uuid: &str,
    file: usize,
    record: usize,
    rank: u32,
    offset: u64,
) -> SkeletonNode {
    let entry_type = EntryKind::of(e.entry_type());
    let msg = e.message.as_ref();
    let is_tool_result = entry_type == EntryKind::User && e.is_tool_result();
    let is_compact_summary = e.is_compact_summary == Some(true);
    let mut is_meta = e.is_meta == Some(true);
    let mut is_human = false;
    if entry_type == EntryKind::User && !is_tool_result && !is_compact_summary {
        let text = prompt::user_text(e);
        let origin = prompt::classify(e, &text);
        // An empty command output has nothing to show; treat it like meta.
        is_meta |= origin == PromptOrigin::Meta
            || (origin == PromptOrigin::CommandOutput && prompt::is_empty_output(&text));
        // Claude Code marks it meta, but it is shown (and anchors replies) like a prompt; a message
        // from another agent that arrived while the Session was idle is meta too, and shown.
        is_meta &= !matches!(
            origin,
            PromptOrigin::Coordinator | PromptOrigin::Peer { .. }
        );
        is_human = prompt::is_human(e, &origin);
    }
    let mut tool_uses = Vec::new();
    let mut tool_results = Vec::new();
    for b in e.blocks() {
        match b.block_type() {
            "tool_use" => {
                if let Some(id) = &b.id {
                    tool_uses.push((id.clone(), b.name.clone().unwrap_or_default()));
                }
            }
            "tool_result" => {
                if let Some(id) = &b.tool_use_id {
                    tool_results.push(id.clone());
                }
            }
            _ => {}
        }
    }
    let is_assistant = entry_type == EntryKind::Assistant;
    SkeletonNode {
        uuid: uuid.to_owned(),
        parent: None,
        subtype: e.subtype.clone(),
        timestamp_ms: e.timestamp_ms(),
        message_id: if is_assistant {
            msg.and_then(|m| m.id.clone())
        } else {
            None
        },
        order: (rank, offset),
        is_meta,
        is_compact_summary,
        is_tool_result,
        forked: e.forked_from.is_some(),
        file: file as u32,
        record: record as u32,
        is_human,
        is_head: false,
        model: if is_assistant {
            msg.and_then(|m| m.model.clone())
        } else {
            None
        },
        usage: if is_assistant {
            msg.and_then(|m| m.usage.as_ref()).map(|u| TokenTotals {
                input: u.input_tokens.unwrap_or(0.0),
                output: u.output_tokens.unwrap_or(0.0),
                cache_read: u.cache_read_input_tokens.unwrap_or(0.0),
                cache_creation: u.cache_creation_input_tokens.unwrap_or(0.0),
            })
        } else {
            None
        },
        is_api_error: e.is_api_error_message == Some(true),
        is_virtual: code_mode::is_made_by_code_entry(e),
        tool_uses,
        tool_results,
        entry_type,
    }
}

/// Effective parent: `parentUuid` if in the map; else `logicalParentUuid` if in the map
/// and earlier in merged order; else, for a compact boundary or any entry with a dangling
/// `logicalParentUuid`, the nearest preceding uuid entry of the same file; else a root.
/// A final pass breaks any remaining parent cycle so every walk terminates.
fn resolve_parents(s: &mut SessionSkeleton, refs: &[ParentRefs]) {
    for (i, r) in refs.iter().enumerate() {
        let by_parent = r
            .parent_uuid
            .as_deref()
            .and_then(|u| s.by_uuid.get(u).copied())
            .filter(|&p| p != i);
        if by_parent.is_none()
            && let Some(pu) = r.parent_uuid.as_deref()
        {
            s.unresolved_parent_uuids.insert(pu.to_owned());
        }
        let parent = by_parent.or_else(|| {
            let logical = r
                .logical_parent_uuid
                .as_deref()
                .and_then(|u| s.by_uuid.get(u).copied())
                .filter(|&p| p < i);
            if logical.is_some() {
                logical
            } else if r.logical_parent_uuid.is_some() || s.nodes[i].is_compact_boundary() {
                r.prev_in_file
            } else {
                None
            }
        });
        s.nodes[i].parent = parent;
    }
    break_cycles(s);
}

/// Linear cycle breaker: walks each unvisited chain; a parent already on the current chain
/// closes a cycle, so the edge into it is cut (that node becomes a root).
fn break_cycles(s: &mut SessionSkeleton) {
    const NEW: u8 = 0;
    const ON_STACK: u8 = 1;
    const DONE: u8 = 2;
    let n = s.nodes.len();
    let mut state = vec![NEW; n];
    let mut chain = Vec::new();
    for start in 0..n {
        if state[start] != NEW {
            continue;
        }
        let mut cur = start;
        loop {
            state[cur] = ON_STACK;
            chain.push(cur);
            match s.nodes[cur].parent {
                Some(p) if state[p] == NEW => cur = p,
                Some(p) if state[p] == ON_STACK => {
                    s.nodes[cur].parent = None;
                    break;
                }
                _ => break,
            }
        }
        for &c in &chain {
            state[c] = DONE;
        }
        chain.clear();
    }
}

/// Fragments by `message.id`, tool_use / tool_result maps and head flags.
fn index_messages(s: &mut SessionSkeleton) {
    for (i, n) in s.nodes.iter().enumerate() {
        if let Some(m) = &n.message_id {
            s.fragments.entry(m.clone()).or_default().push(i);
        }
        for (id, _) in &n.tool_uses {
            s.tool_use_at.entry(id.clone()).or_insert(i);
        }
        for id in &n.tool_results {
            s.results_for.entry(id.clone()).or_default().push(i);
        }
    }
    for i in 0..s.nodes.len() {
        let n = &s.nodes[i];
        // A call Claude's code made (Code Mode) is recorded as a message of its own: not a reply.
        let head = n.is_human
            || (n.is_assistant()
                && !code_mode::is_made_by_code(n)
                && match &n.message_id {
                    Some(m) => s.fragments[m][0] == i,
                    None => true,
                });
        s.nodes[i].is_head = head;
    }
}

/// Main Line leaf: the leaf of the last `last-prompt` (of the largest file that has a valid one)
/// whose leaf is in the map; else the newest node by timestamp (ties: later merged order).
///
/// Claude Code writes `last-prompt` with its other metadata, mid-turn too, so it can be stale. That
/// matters when the file went on beside it rather than below it: with parallel tool calls each
/// result hangs under its own tool_use, and the leaf may be the end of the result written first
/// while the conversation goes on below the other. When a user / assistant entry of the main thread
/// written after that `last-prompt` is not below its leaf, the leaf is the last such entry written
/// (as `claude --resume` and ccrpc take it).
fn choose_leaf(s: &SessionSkeleton) -> Option<usize> {
    for f in &s.file_facts {
        let Some((leaf, at)) = f
            .last_leaves
            .iter()
            .rev()
            .find_map(|(l, at)| s.by_uuid.get(l).map(|&i| (i, *at)))
        else {
            continue;
        };
        let (start, end) = f.node_range;
        let slice = &s.nodes[start..end];
        let first_after = slice.partition_point(|n| (n.record as usize) <= at);
        let mut any_not_below = false;
        let mut max_candidate: Option<(u32, usize)> = None;
        let mut below_cache: HashMap<usize, bool> = HashMap::new();
        below_cache.insert(leaf, true);
        for i in start + first_after..end {
            let n = &s.nodes[i];
            if s.sidechain[i] || !matches!(n.entry_type, EntryKind::User | EntryKind::Assistant) {
                continue;
            }
            if max_candidate.is_none_or(|(r, _)| n.record >= r) {
                max_candidate = Some((n.record, i));
            }
            if !any_not_below && !is_descendant_of(s, i, leaf, &mut below_cache) {
                any_not_below = true;
            }
        }
        if any_not_below {
            return max_candidate.map(|(_, i)| i);
        }
        return Some(leaf);
    }
    s.best_timestamp.map(|(_, i)| i)
}

fn is_descendant_of(
    s: &SessionSkeleton,
    start: usize,
    target: usize,
    cache: &mut HashMap<usize, bool>,
) -> bool {
    if let Some(&res) = cache.get(&start) {
        return res;
    }
    let mut trail = Vec::new();
    let mut cur = start;
    let res = loop {
        if cur == target {
            break true;
        }
        if let Some(&cached) = cache.get(&cur) {
            break cached;
        }
        trail.push(cur);
        match s.nodes[cur].parent {
            Some(p) => cur = p,
            None => break false,
        }
    };
    for v in trail {
        cache.insert(v, res);
    }
    res
}

/// Fragment-merged token usage: max of each field per `message.id`.
pub fn tokens_by_message(s: &SessionSkeleton) -> HashMap<&str, TokenTotals> {
    let mut out: HashMap<&str, TokenTotals> = HashMap::new();
    for n in &s.nodes {
        let (Some(m), Some(u)) = (n.message_id.as_deref(), n.usage.as_ref()) else {
            continue;
        };
        out.entry(m).or_default().max_with(u);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_title_prefers_the_custom_one() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.jsonl");
        let lines = [
            serde_json::json!({"type": "ai-title", "aiTitle": "first guess"}),
            serde_json::json!({"type": "user", "uuid": "u", "message": {"role": "user", "content": "mentions -title\" in text"}}),
            serde_json::json!({"type": "ai-title", "aiTitle": "better guess"}),
        ];
        let body: String = lines.iter().map(|l| l.to_string() + "\n").collect();
        std::fs::write(&p, &body).unwrap();
        assert_eq!(read_title(&p).as_deref(), Some("better guess"));
        std::fs::write(
            &p,
            body + &serde_json::json!({"type": "custom-title", "customTitle": "Mine"}).to_string(),
        )
        .unwrap();
        assert_eq!(read_title(&p).as_deref(), Some("Mine"));
    }

    #[test]
    fn title_tail_reads_only_what_was_appended() {
        use std::io::Write;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.jsonl");
        let line = |v: serde_json::Value| v.to_string() + "\n";
        std::fs::write(
            &p,
            line(serde_json::json!({"type": "ai-title", "aiTitle": "first"})),
        )
        .unwrap();
        let mut tail = TitleTail::default();
        assert_eq!(tail.read(&p).as_deref(), Some("first"));
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        // Half a line: read now, and again once it is complete.
        let custom = line(serde_json::json!({"type": "custom-title", "customTitle": "Mine"}));
        f.write_all(&custom.as_bytes()[..10]).unwrap();
        assert_eq!(tail.read(&p).as_deref(), Some("first"));
        f.write_all(&custom.as_bytes()[10..]).unwrap();
        assert_eq!(tail.read(&p).as_deref(), Some("Mine"));
        // A shorter file is read from the start.
        std::fs::write(
            &p,
            line(serde_json::json!({"type": "ai-title", "aiTitle": "new"})),
        )
        .unwrap();
        assert_eq!(tail.read(&p).as_deref(), Some("new"));
    }
}
