//! What changed in a Transcript since the one a client has (ADR-0022).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use transcript::assemble::IncrementalTranscript;
use transcript::model::{
    AssistantBlock, BranchOption, BranchPoint, CodeOutcome, CodeRun, ImageRef, InheritedRange,
    Node, NodeBody, PeerSource, PersistedRef, PromptOrigin, RelayedMessage, SubagentRun,
    TeammateEvent, TokenTotals, ToolCall, ToolResult, Transcript, TranscriptChanges, WorkflowAgent,
    WorkflowPhase, WorkflowRun,
};

/// A Transcript as hashes: enough to tell what changed, for a fraction of its size.
pub(super) struct Fingerprint {
    snapshot: Arc<()>,
    hidden_count: u32,
    inherited: Option<InheritedRange>,
    /// Of the id and of the whole node.
    nodes: Vec<(u64, u64)>,
    branch_points: u64,
    subagents: u64,
    workflows: u64,
    orphan_subagent_ids: u64,
}

impl Fingerprint {
    pub(super) fn of(t: &Transcript, snapshot: &Arc<()>) -> Self {
        Fingerprint {
            snapshot: Arc::clone(snapshot),
            hidden_count: t.hidden_count,
            inherited: t.inherited.clone(),
            nodes: (t.nodes.iter())
                .map(|n| (hash_struct(&n.id), hash_struct(n)))
                .collect(),
            branch_points: hash_struct(&t.branch_points),
            subagents: hash_struct(&t.subagents),
            workflows: hash_struct(&t.workflows),
            orphan_subagent_ids: hash_struct(&t.orphan_subagent_ids),
        }
    }

    /// Builds a new [`Fingerprint`] and [`TranscriptChanges`] directly from an incremental render,
    /// reusing unchanged prefix node hashes from `base` and hashing only `inc.changed` and
    /// `inc.added`. Returns `(new_fingerprint, changes, hashed_node_count)`.
    pub(super) fn of_incremental(
        base: &Fingerprint,
        inc: IncrementalTranscript,
        snapshot: &Arc<()>,
    ) -> (Self, TranscriptChanges, usize) {
        let mut nodes = base.nodes.clone();
        debug_assert_eq!(nodes.len(), inc.keep_nodes);
        let mut hashed_count = 0usize;
        let mut changed = Vec::new();
        for (idx, node) in inc.changed {
            let id_h = hash_struct(&node.id);
            let node_h = hash_struct(&node);
            hashed_count += 1;
            let prev = nodes[idx];
            nodes[idx] = (id_h, node_h);
            if prev.1 != node_h {
                changed.push((idx as u32, node));
            }
        }
        nodes.reserve(inc.added.len());
        for node in &inc.added {
            nodes.push((hash_struct(&node.id), hash_struct(node)));
            hashed_count += 1;
        }
        let (branch_points_hash, branch_points_out) = match inc.branch_points {
            None => (base.branch_points, None),
            Some(bps) => {
                let h = hash_struct(&bps);
                (h, (h != base.branch_points).then_some(bps))
            }
        };
        let now = Fingerprint {
            snapshot: Arc::clone(snapshot),
            hidden_count: inc.hidden_count,
            inherited: inc.inherited.clone(),
            nodes,
            branch_points: branch_points_hash,
            subagents: base.subagents,
            workflows: base.workflows,
            orphan_subagent_ids: base.orphan_subagent_ids,
        };
        let revision = now.revision();
        let changes = TranscriptChanges {
            revision,
            keep: inc.keep_nodes as u32,
            changed,
            added: inc.added,
            hidden_count: inc.hidden_count,
            inherited: inc.inherited,
            branch_points: branch_points_out,
            subagents: None,
            workflows: None,
            orphan_subagent_ids: None,
        };
        (now, changes, hashed_count)
    }

    pub(super) fn snapshot(&self) -> &Arc<()> {
        &self.snapshot
    }

    pub(super) fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// As an exact f64 (53 bits).
    pub(super) fn revision(&self) -> f64 {
        let mut h = DefaultHasher::new();
        for (_, node) in &self.nodes {
            h.write_u64(*node);
        }
        for field in [
            self.branch_points,
            self.subagents,
            self.workflows,
            self.orphan_subagent_ids,
        ] {
            h.write_u64(field);
        }
        (h.finish() & ((1 << 53) - 1)) as f64
    }

    /// Avoid rendering and hashing the full view for the same request and unchanged assembly.
    pub(super) fn unchanged(&self, since: f64, snapshot: &Arc<()>) -> Option<TranscriptChanges> {
        Arc::ptr_eq(&self.snapshot, snapshot).then(|| TranscriptChanges {
            revision: since,
            keep: self.nodes.len() as u32,
            changed: Vec::new(),
            added: Vec::new(),
            hidden_count: self.hidden_count,
            inherited: self.inherited.clone(),
            branch_points: None,
            subagents: None,
            workflows: None,
            orphan_subagent_ids: None,
        })
    }

    /// From the Transcript `base` is of to `t`, which `self` is of.
    pub(super) fn changes_since(&self, base: &Fingerprint, t: Transcript) -> TranscriptChanges {
        let mut nodes = t.nodes;
        let keep = (self.nodes.iter())
            .zip(&base.nodes)
            .take_while(|(now, then)| now.0 == then.0)
            .count();
        let added = nodes.split_off(keep);
        let changed = (nodes.into_iter().enumerate())
            .filter(|(i, _)| self.nodes[*i].1 != base.nodes[*i].1)
            .map(|(i, n)| (i as u32, n))
            .collect();
        TranscriptChanges {
            revision: t.revision,
            keep: keep as u32,
            changed,
            added,
            hidden_count: t.hidden_count,
            inherited: t.inherited,
            branch_points: (self.branch_points != base.branch_points).then_some(t.branch_points),
            subagents: (self.subagents != base.subagents).then_some(t.subagents),
            workflows: (self.workflows != base.workflows).then_some(t.workflows),
            orphan_subagent_ids: (self.orphan_subagent_ids != base.orphan_subagent_ids)
                .then_some(t.orphan_subagent_ids),
        }
    }
}

/// Direct structural hashing without JSON serialization.
/// Every struct and enum is destructured exhaustively so adding a field fails to compile until it
/// is included in the hash.
trait StructuralHash {
    fn structural_hash<H: Hasher>(&self, h: &mut H);
}

#[inline]
fn hash_struct<T: StructuralHash + ?Sized>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.structural_hash(&mut h);
    h.finish()
}

#[inline]
fn hash_f64<H: Hasher>(v: f64, h: &mut H) {
    let bits = if v == 0.0 {
        0.0f64.to_bits()
    } else if v.is_nan() {
        f64::NAN.to_bits()
    } else {
        v.to_bits()
    };
    bits.hash(h);
}

impl StructuralHash for f64 {
    #[inline]
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        hash_f64(*self, h);
    }
}

impl StructuralHash for bool {
    #[inline]
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        self.hash(h);
    }
}

impl StructuralHash for u32 {
    #[inline]
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        self.hash(h);
    }
}

impl StructuralHash for str {
    #[inline]
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        self.hash(h);
    }
}

impl StructuralHash for String {
    #[inline]
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        self.as_str().hash(h);
    }
}

impl<T: StructuralHash> StructuralHash for Option<T> {
    #[inline]
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        match self {
            None => 0u8.hash(h),
            Some(v) => {
                1u8.hash(h);
                v.structural_hash(h);
            }
        }
    }
}

impl<T: StructuralHash> StructuralHash for Vec<T> {
    #[inline]
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        self.len().hash(h);
        for item in self {
            item.structural_hash(h);
        }
    }
}

impl StructuralHash for TokenTotals {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let TokenTotals {
            input,
            output,
            cache_read,
            cache_creation,
        } = self;
        input.structural_hash(h);
        output.structural_hash(h);
        cache_read.structural_hash(h);
        cache_creation.structural_hash(h);
    }
}

impl StructuralHash for ImageRef {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let ImageRef {
            node_id,
            ordinal,
            media_type,
            bytes,
            tool_use_id,
        } = self;
        node_id.structural_hash(h);
        ordinal.structural_hash(h);
        media_type.structural_hash(h);
        bytes.structural_hash(h);
        tool_use_id.structural_hash(h);
    }
}

impl StructuralHash for PeerSource {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let tag: u8 = match self {
            PeerSource::Session => 0,
            PeerSource::Agent => 1,
            PeerSource::Plugin => 2,
        };
        tag.hash(h);
    }
}

impl StructuralHash for PromptOrigin {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        match self {
            PromptOrigin::Human => 0u8.hash(h),
            PromptOrigin::Command { name, args, system } => {
                1u8.hash(h);
                name.structural_hash(h);
                args.structural_hash(h);
                system.structural_hash(h);
            }
            PromptOrigin::CommandOutput => 2u8.hash(h),
            PromptOrigin::TaskNotification {
                task_id,
                tool_use_id,
                status,
                summary,
            } => {
                3u8.hash(h);
                task_id.structural_hash(h);
                tool_use_id.structural_hash(h);
                status.structural_hash(h);
                summary.structural_hash(h);
            }
            PromptOrigin::Teammate {
                teammate_id,
                color,
                summary,
            } => {
                4u8.hash(h);
                teammate_id.structural_hash(h);
                color.structural_hash(h);
                summary.structural_hash(h);
            }
            PromptOrigin::Coordinator => 5u8.hash(h),
            PromptOrigin::Peer { source, from } => {
                6u8.hash(h);
                source.structural_hash(h);
                from.structural_hash(h);
            }
            PromptOrigin::Meta => 7u8.hash(h),
        }
    }
}

impl StructuralHash for TeammateEvent {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        match self {
            TeammateEvent::Done {
                who,
                result,
                failed,
            } => {
                0u8.hash(h);
                who.structural_hash(h);
                result.structural_hash(h);
                failed.structural_hash(h);
            }
            TeammateEvent::Idle { who } => {
                1u8.hash(h);
                who.structural_hash(h);
            }
            TeammateEvent::Failed { who, reason } => {
                2u8.hash(h);
                who.structural_hash(h);
                reason.structural_hash(h);
            }
            TeammateEvent::Exited { who, system } => {
                3u8.hash(h);
                who.structural_hash(h);
                system.structural_hash(h);
            }
            TeammateEvent::Task {
                who,
                task_id,
                subject,
            } => {
                4u8.hash(h);
                who.structural_hash(h);
                task_id.structural_hash(h);
                subject.structural_hash(h);
            }
        }
    }
}

impl StructuralHash for RelayedMessage {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let RelayedMessage {
            from,
            address,
            color,
            summary,
            body,
            preview,
            event,
        } = self;
        from.structural_hash(h);
        address.structural_hash(h);
        color.structural_hash(h);
        summary.structural_hash(h);
        body.structural_hash(h);
        preview.structural_hash(h);
        event.structural_hash(h);
    }
}

impl StructuralHash for PersistedRef {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let PersistedRef {
            file_name,
            size_bytes,
        } = self;
        file_name.structural_hash(h);
        size_bytes.structural_hash(h);
    }
}

impl StructuralHash for ToolResult {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let ToolResult {
            is_error,
            timestamp_ms,
            text,
            images,
            total_bytes,
            truncated,
            persisted,
            extra_json,
        } = self;
        is_error.structural_hash(h);
        timestamp_ms.structural_hash(h);
        text.structural_hash(h);
        images.structural_hash(h);
        total_bytes.structural_hash(h);
        truncated.structural_hash(h);
        persisted.structural_hash(h);
        extra_json.structural_hash(h);
    }
}

impl StructuralHash for CodeOutcome {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let CodeOutcome {
            is_error,
            text,
            log,
            truncated,
            duration_ms,
        } = self;
        is_error.structural_hash(h);
        text.structural_hash(h);
        log.structural_hash(h);
        truncated.structural_hash(h);
        duration_ms.structural_hash(h);
    }
}

impl StructuralHash for CodeRun {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let CodeRun {
            call_count,
            outcome,
        } = self;
        call_count.structural_hash(h);
        outcome.structural_hash(h);
    }
}

impl StructuralHash for ToolCall {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let ToolCall {
            tool_use_id,
            name,
            input_json,
            input_truncated,
            result,
            subagent_id,
            workflow_run_id,
            notification_node_id,
            code,
            via_code,
        } = self;
        tool_use_id.structural_hash(h);
        name.structural_hash(h);
        input_json.structural_hash(h);
        input_truncated.structural_hash(h);
        result.structural_hash(h);
        subagent_id.structural_hash(h);
        workflow_run_id.structural_hash(h);
        notification_node_id.structural_hash(h);
        code.structural_hash(h);
        via_code.structural_hash(h);
    }
}

impl StructuralHash for AssistantBlock {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        match self {
            AssistantBlock::Text { text } => {
                0u8.hash(h);
                text.structural_hash(h);
            }
            AssistantBlock::Thinking { text } => {
                1u8.hash(h);
                text.structural_hash(h);
            }
            AssistantBlock::ToolCall(call) => {
                2u8.hash(h);
                call.structural_hash(h);
            }
            AssistantBlock::Unknown {
                block_type,
                raw_json,
            } => {
                3u8.hash(h);
                block_type.structural_hash(h);
                raw_json.structural_hash(h);
            }
        }
    }
}

impl StructuralHash for NodeBody {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        match self {
            NodeBody::UserPrompt {
                text,
                images,
                origin,
                relayed,
            } => {
                0u8.hash(h);
                text.structural_hash(h);
                images.structural_hash(h);
                origin.structural_hash(h);
                relayed.structural_hash(h);
            }
            NodeBody::Assistant {
                message_id,
                model,
                blocks,
                usage,
                is_api_error,
            } => {
                1u8.hash(h);
                message_id.structural_hash(h);
                model.structural_hash(h);
                blocks.structural_hash(h);
                usage.structural_hash(h);
                is_api_error.structural_hash(h);
            }
            NodeBody::CompactBoundary {
                trigger,
                pre_tokens,
            } => {
                2u8.hash(h);
                trigger.structural_hash(h);
                pre_tokens.structural_hash(h);
            }
            NodeBody::CompactSummary { text } => {
                3u8.hash(h);
                text.structural_hash(h);
            }
            NodeBody::System {
                subtype,
                level,
                text,
            } => {
                4u8.hash(h);
                subtype.structural_hash(h);
                level.structural_hash(h);
                text.structural_hash(h);
            }
            NodeBody::ToolResult { text } => {
                5u8.hash(h);
                text.structural_hash(h);
            }
            NodeBody::Attachment {
                attachment_type,
                text,
            } => {
                6u8.hash(h);
                attachment_type.structural_hash(h);
                text.structural_hash(h);
            }
            NodeBody::Unknown {
                entry_type,
                raw_json,
            } => {
                7u8.hash(h);
                entry_type.structural_hash(h);
                raw_json.structural_hash(h);
            }
        }
    }
}

impl StructuralHash for Node {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let Node {
            id,
            timestamp_ms,
            hidden,
            inherited,
            body,
        } = self;
        id.structural_hash(h);
        timestamp_ms.structural_hash(h);
        hidden.structural_hash(h);
        inherited.structural_hash(h);
        body.structural_hash(h);
    }
}

impl StructuralHash for BranchOption {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let BranchOption {
            head_id,
            preview,
            timestamp_ms,
            reply_count,
            is_main_line,
        } = self;
        head_id.structural_hash(h);
        preview.structural_hash(h);
        timestamp_ms.structural_hash(h);
        reply_count.structural_hash(h);
        is_main_line.structural_hash(h);
    }
}

impl StructuralHash for BranchPoint {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let BranchPoint {
            anchor_key,
            selected_head_id,
            options,
        } = self;
        anchor_key.structural_hash(h);
        selected_head_id.structural_hash(h);
        options.structural_hash(h);
    }
}

impl StructuralHash for SubagentRun {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let SubagentRun {
            agent_id,
            agent_type,
            description,
            name,
            parent_agent_id,
            spawn_depth,
            tool_use_id,
            workflow_run_id,
            is_async,
            status,
            model,
            message_count,
            tool_call_count,
            tokens,
            started_ms,
            ended_ms,
            prompt_preview,
            final_text,
            teammate,
            color,
        } = self;
        agent_id.structural_hash(h);
        agent_type.structural_hash(h);
        description.structural_hash(h);
        name.structural_hash(h);
        parent_agent_id.structural_hash(h);
        spawn_depth.structural_hash(h);
        tool_use_id.structural_hash(h);
        workflow_run_id.structural_hash(h);
        is_async.structural_hash(h);
        status.structural_hash(h);
        model.structural_hash(h);
        message_count.structural_hash(h);
        tool_call_count.structural_hash(h);
        tokens.structural_hash(h);
        started_ms.structural_hash(h);
        ended_ms.structural_hash(h);
        prompt_preview.structural_hash(h);
        final_text.structural_hash(h);
        teammate.structural_hash(h);
        color.structural_hash(h);
    }
}

impl StructuralHash for WorkflowPhase {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let WorkflowPhase {
            index,
            title,
            detail,
        } = self;
        index.structural_hash(h);
        title.structural_hash(h);
        detail.structural_hash(h);
    }
}

impl StructuralHash for WorkflowAgent {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let WorkflowAgent {
            agent_id,
            label,
            phase_index,
            state,
            model,
            tokens,
            tool_calls,
            duration_ms,
            result_preview,
        } = self;
        agent_id.structural_hash(h);
        label.structural_hash(h);
        phase_index.structural_hash(h);
        state.structural_hash(h);
        model.structural_hash(h);
        tokens.structural_hash(h);
        tool_calls.structural_hash(h);
        duration_ms.structural_hash(h);
        result_preview.structural_hash(h);
    }
}

impl StructuralHash for WorkflowRun {
    fn structural_hash<H: Hasher>(&self, h: &mut H) {
        let WorkflowRun {
            run_id,
            name,
            summary,
            status,
            tool_use_id,
            phases,
            agents,
            duration_ms,
            total_tokens,
        } = self;
        run_id.structural_hash(h);
        name.structural_hash(h);
        summary.structural_hash(h);
        status.structural_hash(h);
        tool_use_id.structural_hash(h);
        phases.structural_hash(h);
        agents.structural_hash(h);
        duration_ms.structural_hash(h);
        total_tokens.structural_hash(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f64_canonicalizes_negative_zero_and_nan() {
        assert_eq!(hash_struct(&-0.0f64), hash_struct(&0.0f64));
        assert_eq!(
            hash_struct(&f64::from_bits(0x7ff8_0000_0000_0001)),
            hash_struct(&f64::NAN)
        );
        assert_ne!(hash_struct(&1.0f64), hash_struct(&-1.0f64));
    }

    #[test]
    fn node_hash_is_sensitive_to_fields() {
        let base = Node {
            id: "n1".into(),
            timestamp_ms: Some(0.0),
            hidden: false,
            inherited: false,
            body: NodeBody::CompactSummary { text: "hi".into() },
        };
        let mut neg_zero = base.clone();
        neg_zero.timestamp_ms = Some(-0.0);
        assert_eq!(hash_struct(&base), hash_struct(&neg_zero));

        let mut diff_text = base.clone();
        diff_text.body = NodeBody::CompactSummary { text: "bye".into() };
        assert_ne!(hash_struct(&base), hash_struct(&diff_text));

        let mut diff_hidden = base.clone();
        diff_hidden.hidden = true;
        assert_ne!(hash_struct(&base), hash_struct(&diff_hidden));
    }
}
