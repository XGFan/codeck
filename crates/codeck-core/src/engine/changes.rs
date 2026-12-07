//! What changed in a Transcript since the one a client has (ADR-0022).

use std::hash::{DefaultHasher, Hasher};
use std::sync::Arc;

use serde::Serialize;

use crate::model::{InheritedRange, Transcript, TranscriptChanges};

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
        let mut buf = Vec::new();
        Fingerprint {
            snapshot: Arc::clone(snapshot),
            hidden_count: t.hidden_count,
            inherited: t.inherited.clone(),
            nodes: (t.nodes.iter())
                .map(|n| (hash(&n.id, &mut buf), hash(n, &mut buf)))
                .collect(),
            branch_points: hash(&t.branch_points, &mut buf),
            subagents: hash(&t.subagents, &mut buf),
            workflows: hash(&t.workflows, &mut buf),
            orphan_subagent_ids: hash(&t.orphan_subagent_ids, &mut buf),
        }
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

fn hash(v: &impl Serialize, buf: &mut Vec<u8>) -> u64 {
    buf.clear();
    serde_json::to_writer(&mut *buf, v).expect("the model serializes");
    let mut h = DefaultHasher::new();
    h.write(buf);
    h.finish()
}
