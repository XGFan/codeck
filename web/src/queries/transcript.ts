import type { Transcript, TranscriptChanges } from "@/ipc/bindings";

/** `t` brought up to date; nodes that did not change are the same objects. */
export function applyChanges(t: Transcript, c: TranscriptChanges): Transcript {
  let nodes = t.nodes;
  if (c.keep < nodes.length || c.changed.length || c.added.length) {
    nodes = [...nodes.slice(0, c.keep), ...c.added];
    for (const [i, node] of c.changed) nodes[i] = node;
  }
  return {
    ...t,
    revision: c.revision,
    nodes,
    hiddenCount: c.hiddenCount,
    inherited: c.inherited,
    branchPoints: c.branchPoints ?? t.branchPoints,
    subagents: c.subagents ?? t.subagents,
    workflows: c.workflows ?? t.workflows,
    orphanSubagentIds: c.orphanSubagentIds ?? t.orphanSubagentIds,
  };
}
