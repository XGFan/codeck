import { describe, expect, it } from "vitest";
import { asstNode, otherNode, text, userNode } from "@/mocks/data/builders";
import { modelName, turnAt } from "./util";

describe("turnAt", () => {
  const nodes = [
    asstNode("a0", 1, [text("开头没有提示词")]),
    userNode("p1", 10, "第一问"),
    asstNode("a1", 20, [text("先看看")]),
    // A notification amid the work is a user entry too, but starts no turn: the turn goes on.
    userNode("n1", 25, "后台任务结束"),
    otherNode("s1", 26, { kind: "system", subtype: "x", level: null, text: "" }),
    asstNode("a2", 30, [text("好了")]),
    userNode("p2", 40, "第二问"),
    asstNode("a3", 50, [text("也好了")]),
  ];
  const prompts = new Set(["p1", "p2"]);

  it("从这一轮的提示词到下一条提示词", () => {
    expect(turnAt(nodes, prompts, "a2")).toEqual({ startMs: 10, messageIds: ["msg_a1", "msg_a2"] });
    expect(turnAt(nodes, prompts, "a3")).toEqual({ startMs: 40, messageIds: ["msg_a3"] });
  });
  it("前面没有提示词，或不在对话里", () => {
    expect(turnAt(nodes, prompts, "a0")).toEqual({ startMs: null, messageIds: ["msg_a0"] });
    expect(turnAt(nodes, prompts, "gone")).toEqual({ startMs: null, messageIds: [] });
  });
});

describe("modelName", () => {
  it("由 id 得出，认不出的原样", () => {
    expect(modelName("claude-opus-5-6")).toBe("Opus 5.6");
    expect(modelName("claude-sonnet-4-5-20250929")).toBe("Sonnet 4.5");
    expect(modelName("claude-fable-5-1[1m]")).toBe("Fable 5.1 (1M)");
    expect(modelName("deepseek-flash")).toBe("deepseek-flash");
  });
});
