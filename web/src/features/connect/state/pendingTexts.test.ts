import { describe, expect, it } from "vitest";
import type { Node } from "@/ipc/bindings";
import { asstNode, text, userNode } from "@/mocks/data/builders";
import { PENDING_TEXTS_NODE, withPendingTexts } from "./pendingTexts";

const shown = (n: Node[]) => {
  const last = n.at(-1)!;
  return last.id === PENDING_TEXTS_NODE && last.body.kind === "assistant"
    ? last.body.blocks.map((b) => (b.kind === "text" ? b.text : b.kind))
    : [];
};

describe("withPendingTexts", () => {
  const nodes = [userNode("u1", 1, "go"), asstNode("a1", 2, [text("Earlier answer.")])];

  it("puts the texts the transcript does not have at its end, as one message, in order", () => {
    const out = withPendingTexts(nodes, [
      { messageId: "m1", promptId: "p1", text: "Plan:\n1. read\n" },
      { messageId: "m2", promptId: "p1", text: "Then this." },
    ]);
    expect(out.slice(0, 2)).toEqual(nodes);
    expect(shown(out)).toEqual(["Plan:\n1. read\n", "Then this."]);
  });

  it("leaves out a text the transcript has, whole or as what was shown of it so far", () => {
    const written = [...nodes, asstNode("a2", 3, [text("Plan:\n1. read\n2. write")])];
    const out = withPendingTexts(written, [
      { messageId: "m1", promptId: "p1", text: "Plan:\n1. read\n" },
      { messageId: "m2", promptId: "p1", text: "Not written yet" },
    ]);
    expect(shown(out)).toEqual(["Not written yet"]);
    // With nothing to add, the very same nodes.
    expect(withPendingTexts(written, [{ messageId: "m1", promptId: "p1", text: "  Plan:\n1.  read  " }])).toBe(written);
    expect(withPendingTexts(nodes, [{ messageId: "m3", promptId: "p1", text: " \n" }])).toBe(nodes);
    expect(withPendingTexts(nodes, [])).toBe(nodes);
  });

  it("takes a message shown as all of its API message's text blocks, around its tool calls", () => {
    const sameMessage = (n: Node): Node =>
      n.body.kind === "assistant" ? { ...n, body: { ...n.body, messageId: "msg_api" } } : n;
    const written = [
      ...nodes,
      sameMessage(asstNode("a2", 3, [text("Before the call.")])),
      sameMessage(asstNode("a3", 4, [{ kind: "toolUse", id: "t1", name: "Glob", input: {} } as never])),
      sameMessage(asstNode("a4", 5, [text("After the call.")])),
    ];
    expect(
      withPendingTexts(written, [{ messageId: "m1", promptId: "p1", text: "Before the call.\nAfter the call.\n" }]),
    ).toBe(written);
  });

  it("looks for a text only in the latest messages", () => {
    const many = [...nodes, ...Array.from({ length: 50 }, (_, i) => asstNode(`b${i}`, 3 + i, [text(`Reply ${i}.`)]))];
    expect(shown(withPendingTexts(many, [{ messageId: "m1", promptId: "p1", text: "Earlier answer." }]))).toEqual([
      "Earlier answer.",
    ]);
    expect(withPendingTexts(many, [{ messageId: "m1", promptId: "p1", text: "Reply 0." }])).toBe(many);
  });
});
