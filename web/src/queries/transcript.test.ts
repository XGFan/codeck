import { expect, it } from "vitest";
import { asstNode, text, userNode } from "@/mocks/data/builders";
import type { Transcript, TranscriptChanges } from "@/ipc/bindings";
import { applyChanges } from "./transcript";

const [u1, a1, u2, a2] = [
  userNode("u1", 1, "a"),
  asstNode("a1", 2, [text("b")]),
  userNode("u2", 3, "c"),
  asstNode("a2", 4, [text("d")]),
];
const have: Transcript = {
  sessionId: "s",
  scope: { kind: "main" },
  revision: 1,
  nodes: [u1, a1, u2],
  branchPoints: [],
  hiddenCount: 0,
  inherited: null,
  subagents: [],
  workflows: [],
  orphanSubagentIds: ["x"],
};
const none: TranscriptChanges = {
  revision: 2,
  keep: 3,
  changed: [],
  added: [],
  hiddenCount: 4,
  inherited: null,
  branchPoints: null,
  subagents: null,
  workflows: null,
  orphanSubagentIds: null,
};

it("drops what follows the kept nodes, replaces changed ones and adds the new; the rest are the same objects", () => {
  const late = asstNode("a1", 2, [text("b, later")]);
  const t = applyChanges(have, { ...none, keep: 2, changed: [[1, late]], added: [a2] });
  expect(t.nodes).toEqual([u1, late, a2]);
  expect(t.nodes[0]).toBe(u1);
  expect(t).toMatchObject({ revision: 2, hiddenCount: 4, orphanSubagentIds: ["x"] });
});

it("keeps the list itself when no node changed", () => {
  expect(applyChanges(have, none).nodes).toBe(have.nodes);
});
