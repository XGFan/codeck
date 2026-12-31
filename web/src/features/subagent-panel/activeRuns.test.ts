import { describe, expect, it } from "vitest";
import type { SubagentRun, Transcript } from "@/ipc/bindings";
import type { Task } from "@/ipc/protocol/ccrpc";
import { asstNode, call, userNode } from "@/mocks/data/builders";
import { activeRuns, liveRunState } from "./activeRuns";

const run = (agentId: string, o: Partial<SubagentRun> = {}): SubagentRun => ({
  agentId,
  agentType: "Explore",
  description: agentId,
  name: null,
  parentAgentId: null,
  spawnDepth: 1,
  toolUseId: `t-${agentId}`,
  workflowRunId: null,
  isAsync: false,
  status: null,
  model: "claude-haiku-5-5",
  messageCount: 1,
  toolCallCount: 0,
  tokens: { input: 0, output: 0, cacheRead: 0, cacheCreation: 0 },
  startedMs: 1_000,
  endedMs: null,
  promptPreview: null,
  finalText: null,
  teammate: false,
  color: null,
  ...o,
});

const agent = (id: string, result: string | null) =>
  call(`t-${id}`, "Agent", { description: id }, result === null ? null : { text: result }, { subagentId: id });

const transcript = (subagents: SubagentRun[], ids: Array<[string, string | null]>): Transcript => ({
  sessionId: "s",
  scope: { kind: "main" },
  revision: 1,
  nodes: [
    userNode("u1", 0, "go"),
    asstNode(
      "a1",
      1_000,
      ids.map(([id, r]) => agent(id, r)),
    ),
  ],
  branchPoints: [],
  hiddenCount: 0,
  inherited: null,
  subagents,
  workflows: [],
  orphanSubagentIds: [],
});

const task = (id: string, o: Partial<Task> = {}): Task => ({
  id,
  kind: "agent",
  tool_use_id: null,
  description: null,
  command: null,
  status: "running",
  idle: false,
  ...o,
});

describe("activeRuns", () => {
  it("lists the Main Line's working Runs from the transcript: a foreground one only with its call here and no result", () => {
    const t = transcript(
      [
        run("fg-running", { startedMs: 1 }),
        run("fg-done"),
        run("fg-elsewhere"),
        run("bg", { isAsync: true, status: "async_launched", startedMs: 2 }),
        run("nested", { isAsync: true, parentAgentId: "bg" }),
        run("wf", { isAsync: true, workflowRunId: "wf1" }),
      ],
      [
        ["fg-running", null],
        ["fg-done", "done"],
      ],
    );
    expect(activeRuns(t, true).map((a) => a.run.agentId)).toEqual(["bg", "fg-running"]);
    expect(activeRuns(t, false)).toEqual([]);
  });

  it("follows ccrpc's list when Connected: its state, idle Teammates after the working, nested ones too", () => {
    const t = transcript(
      [
        run("bg-done-here", { isAsync: true, status: "completed", startedMs: 3 }),
        run("bg-stopped", { isAsync: true, status: "async_launched" }),
        run("mate", { teammate: true, description: "补文档", status: "running", startedMs: 5 }),
        run("nested", { isAsync: true, parentAgentId: "bg-done-here", startedMs: 4 }),
      ],
      [],
    );
    const tasks = [
      task("bg-done-here"),
      task("bg-stopped", { status: "killed" }),
      task("t-mate", { description: "补文档", idle: true }),
      task("nested"),
    ];
    const got = activeRuns(t, true, tasks);
    expect(got.map((a) => [a.run.agentId, a.state, a.task?.id])).toEqual([
      ["nested", "running", "nested"],
      ["bg-done-here", "running", "bg-done-here"],
      ["mate", "idle", "t-mate"],
    ]);
  });

  it("gives each task to one Run: a Teammate's by its description, the running one to the latest; one ccrpc does not list has ended", () => {
    const t = transcript(
      [
        run("old", { teammate: true, description: "补文档", status: "exited", startedMs: 1 }),
        run("new", { teammate: true, description: "补文档", status: "running", startedMs: 9 }),
        run("bg-gone", { isAsync: true, status: "async_launched" }),
        run("fg", { startedMs: 3 }),
      ],
      [["fg", null]],
    );
    const tasks = [
      task("t-old", { description: "补文档", status: "completed" }),
      task("t-new", { description: "补文档" }),
    ];
    expect(activeRuns(t, true, tasks).map((a) => [a.run.agentId, a.task?.id ?? null])).toEqual([
      ["new", "t-new"],
      ["fg", null],
    ]);
  });

  it("tells Teammates with the same description apart by agent_id once the lead's turn gave their tasks new ids", () => {
    const mate = (id: string, startedMs: number) =>
      run(id, { teammate: true, description: "审查", status: "running", startedMs });
    const t = transcript([mate("a", 1), mate("b", 2), mate("c", 3)], []);
    const tasks = [
      task("t-a", { description: "审查", agent_id: "a", idle: true }),
      task("t-b", { description: "审查", agent_id: "b" }),
      task("t-c", { description: "审查", agent_id: "c", idle: true }),
    ];
    expect(activeRuns(t, true, tasks).map((a) => [a.run.agentId, a.state, a.task?.id])).toEqual([
      ["b", "running", "t-b"],
      ["c", "idle", "t-c"],
      ["a", "idle", "t-a"],
    ]);
  });
});

describe("liveRunState", () => {
  it("has a Teammate idle as soon as ccrpc says so, before the transcript does", () => {
    const mate = run("mate", { teammate: true, description: "补文档", status: "running" });
    const bg = run("bg", { isAsync: true, status: "async_launched" });
    const runs = [mate, bg];
    const idle = [task("t-mate", { description: "补文档", idle: true }), task("bg")];
    expect(liveRunState("running", mate, runs, idle)).toBe("idle");
    expect(liveRunState("running", bg, runs, idle)).toBe("running");
    expect(liveRunState("exited", mate, runs, idle)).toBe("exited");
    // Not connected, or working again.
    expect(liveRunState("running", mate, runs, [])).toBe("running");
    expect(liveRunState("running", mate, runs, [task("t-mate", { description: "补文档" })])).toBe("running");
  });
});
