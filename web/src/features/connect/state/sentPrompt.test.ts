import { describe, expect, it } from "vitest";
import type { Node } from "@/ipc/bindings";
import { SENT_PROMPT_NODE, withSentPrompt } from "./sentPrompt";

const prompt = (id: string): Node => ({
  id,
  timestampMs: 1,
  hidden: false,
  inherited: false,
  body: { kind: "userPrompt", text: id, images: [], origin: { kind: "human" }, relayed: [] },
});

describe("withSentPrompt", () => {
  const nodes = [prompt("u1")];
  it("adds the prompt until its own entry is there", () => {
    const sent = { uuid: "u2", text: "hi", at: 5 };
    const shown = withSentPrompt(nodes, sent);
    expect(shown.map((n) => n.id)).toEqual(["u1", SENT_PROMPT_NODE]);
    expect(shown[1]).toMatchObject({ timestampMs: 5, body: { text: "hi" } });
    const written = [...nodes, prompt("u2")];
    expect(withSentPrompt(written, sent)).toBe(written);
  });
  it("leaves the nodes as they are when nothing was sent", () => {
    expect(withSentPrompt(nodes, null)).toBe(nodes);
    expect(withSentPrompt(nodes, { text: "", at: 0 })).toBe(nodes);
  });
});
