import { describe, expect, it } from "vitest";
import type { SubagentRun } from "@/ipc/bindings";
import type { HaaWorker } from "@/ipc/protocol/haa";
import { runRow, workerRow } from "./agentRows";

const worker: HaaWorker = {
  id: "w1",
  owner: "s1",
  name: "alpha",
  state: "running",
  model: "codex/gpt-6.2-sol",
  tokens: 18_400,
  ctx: 37.4,
  title: "修复限流边界",
  activity: "cargo test",
  startedAt: 1000,
  lastActive: 2000,
  sessionId: "cx1",
};

const run = (agentId: string, over: Partial<SubagentRun> = {}) =>
  ({
    agentId,
    agentType: "Explore",
    description: "找限流代码",
    startedMs: 1000,
    endedMs: null,
    model: "claude-haiku-5-5",
    tokens: { input: 1000, output: 200, cacheRead: 0, cacheCreation: 0 },
    parentAgentId: null,
    ...over,
  }) as SubagentRun;

describe("the iPhone app's list of agents", () => {
  it("says what a working Worker does, and opens its conversation", () => {
    expect(workerRow(worker)).toMatchObject({
      state: "运行中",
      tone: "running",
      active: true,
      working: true,
      since: 1000,
      task: "修复限流边界",
      doing: "cargo test",
      model: "gpt-6.2-sol",
      ctx: 37,
      tokens: "18.4K",
      stack: ["haa:cx1"],
      title: "haa Worker · alpha",
    });
  });

  it("counts an idle Worker's time from its last activity, and does not open one that cannot be read", () => {
    const idle = workerRow({ ...worker, state: "idle", tasks: 2, sessionId: undefined });
    expect(idle).toMatchObject({ active: false, working: false, since: 2000, doing: null, stack: null });
    expect(idle.task).toBe("做过 2 个 Task");
  });

  it("opens a nested Run under the ones that launched it, and stops one ccrpc lists", () => {
    const runs = [run("a1"), run("a2", { parentAgentId: "a1" })];
    const task = { id: "t1", kind: "agent", status: "running", idle: false } as never;
    expect(runRow({ run: runs[1]!, state: "running", task }, runs)).toMatchObject({
      name: "Explore",
      stack: ["a1", "a2"],
      title: "Explore · 找限流代码",
      tokens: "1.2K",
      taskId: "t1",
    });
    expect(runRow({ run: runs[0]!, state: "idle", task }, runs).taskId).toBeNull();
  });
});
