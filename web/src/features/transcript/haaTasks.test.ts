import { describe, expect, it } from "vitest";
import type { HaaTask, SubagentRun } from "@/ipc/bindings";
import type { HaaWorker } from "@/ipc/protocol/haa";
import { asstNode, call, text, userNode } from "@/mocks/data/builders";
import { foldTurns } from "./fold";
import { buildRows, rowIndexOf, type Row } from "./grouping";
import {
  anchorNodeId,
  haaCards,
  insertHaaTasks,
  launchTarget,
  mergeHaaCards,
  parseDispatch,
  sameCardLive,
  sameHaaCards,
  scanHaaTasks,
} from "./haaTasks";
import { input, kinds } from "./testHelpers";

const MIN = 60_000;

const task = (endedMs: number, overrides: Partial<HaaTask> = {}): HaaTask => ({
  worker: "agy-w",
  sessionId: "s-w",
  title: `task-${endedMs}`,
  task: "do work",
  status: "done",
  model: "gemini-4-neon-high",
  backend: "agy",
  endedMs,
  durationMs: 60_000,
  ...overrides,
});

const bash = (id: string, command: string, output: string | null = "", isError = false) =>
  call(id, "Bash", { command }, output === null ? null : { text: output, isError });

describe("parseDispatch", () => {
  it("reads spawn's options and prompt", () => {
    expect(
      parseDispatch(
        `haa spawn --name slash-sol --agent oracle --model sol --max-summary 7000 --worktree --title "评审 P1–P4" '看 diff，写评审'`,
        "slash-sol",
      ),
    ).toEqual({ worker: "slash-sol", title: "评审 P1–P4", prompt: "看 diff，写评审" });
  });

  it("takes send's target, joins continued lines and leaves a prompt read from a file out", () => {
    expect(parseDispatch(`haa send perf-neon --title \\\n"复核第 2 轮" @/tmp/task.md`, "")).toEqual({
      worker: "perf-neon",
      title: "复核第 2 轮",
      prompt: null,
    });
  });

  it("finds the command after a separator, and a spawn without --name by the name it printed", () => {
    expect(parseDispatch(`cd /repo && haa spawn "列出 src"`, "w1\n")).toMatchObject({
      worker: "w1",
      prompt: "列出 src",
    });
    expect(parseDispatch(`haa spawn "列出 src"`, "error: no such agent")?.worker).toBeNull();
  });

  it("is not a dispatch: other haa commands, help, haa in an argument, several in one command", () => {
    expect(parseDispatch("haa result slash-sol", "")).toBeNull();
    expect(parseDispatch("haa spawn --help", "")).toBeNull();
    expect(parseDispatch(`rg -n "haa spawn" src`, "")).toBeNull();
    expect(parseDispatch(`echo "demo; haa spawn --name rev hello"`, "")).toBeNull();
    expect(parseDispatch("haa spawn --name a x & haa spawn --name b y & wait", "")).toBeNull();
  });
});

describe("haaCards", () => {
  const nodes = [
    userNode("u1", 0, "派活"),
    asstNode("a1", 1 * MIN, [bash("t-spawn", 'haa spawn --name rev --title "评审一" "评审"', "rev")]),
    asstNode("a2", 10 * MIN, [bash("t-result", "haa result rev", "status: done\nsummary: 两处要改。\n\n1. …")]),
    asstNode("a3", 20 * MIN, [bash("t-send", 'haa send rev --title "评审二" "再看"', "")]),
    asstNode("a4", 25 * MIN, [bash("t-busy", 'haa send rev --title "评审三" "又看"', "busy", true)]),
  ];
  const rec1 = task(5 * MIN, { worker: "rev", title: "评审一", durationMs: 4 * MIN - 2_000 });
  const rec2 = task(24 * MIN, { worker: "rev", title: "评审二", durationMs: 4 * MIN, status: "failed" });

  it("pairs each record with the latest dispatch to its Worker before it started; a failed command is none", () => {
    const { byCall, loose } = haaCards(nodes, [rec2, rec1]);
    expect([...byCall.keys()]).toEqual(["t-spawn", "t-send"]);
    expect(byCall.get("t-spawn")).toMatchObject({
      worker: "rev",
      title: "评审一",
      status: "done",
      durationMs: rec1.durationMs,
    });
    expect(byCall.get("t-send")).toMatchObject({ title: "评审二", status: "failed" });
    expect(loose).toEqual([]);
  });

  it("takes the result of the haa result that follows, not past the next dispatch", () => {
    const { byCall } = haaCards(nodes, [rec1, rec2]);
    expect(byCall.get("t-spawn")!.result).toBe("两处要改。");
    expect(byCall.get("t-send")!.result).toBeNull();
  });

  it("leaves out a record that pairs with no call: another title, too long before, or no duration and no title", () => {
    const other = task(6 * MIN, { worker: "rev", title: "别的", durationMs: 1 * MIN });
    const late = task(60 * MIN, { worker: "rev", title: null, durationMs: 1 * MIN });
    const noDuration = task(23 * MIN, { worker: "rev", title: null, durationMs: null });
    const { byCall, loose } = haaCards(nodes, [other, late, noDuration]);
    // By their end.
    expect(loose).toEqual([other, noDuration, late]);
    expect(byCall.get("t-spawn")!.status).toBeNull();
  });

  it("does not pair a record with a dispatch after its end", () => {
    const quick = task(20 * MIN + 2_000, { worker: "rev", title: null, durationMs: 1_000 });
    const nodes2 = [asstNode("b1", 20 * MIN + 5_000, [bash("t-late", "haa send rev 'x'", "")])];
    expect(haaCards(nodes2, [quick]).loose).toEqual([quick]);
  });

  it("pairs a record without a duration by its title alone", () => {
    const { byCall, loose } = haaCards(nodes, [task(23 * MIN, { worker: "rev", title: "评审二", durationMs: null })]);
    expect(loose).toEqual([]);
    expect(byCall.get("t-send")!.title).toBe("评审二");
  });

  it("shows a Task that runs from the live Worker, a Worker gone idle as ended, and a record over both", () => {
    const running: HaaWorker = {
      id: "w-rev",
      owner: "s",
      name: "rev",
      state: "running",
      tokens: 0,
      startedAt: 20 * MIN + 3_000,
      model: "codex/gpt-6.2-sol",
      sessionId: "thread-1",
    };
    expect(haaCards(nodes, [rec1], [running]).byCall.get("t-send")).toMatchObject({
      status: "running",
      backend: "codex",
      sessionId: "thread-1",
    });
    const idle: HaaWorker = { ...running, state: "idle", startedAt: undefined, lastActive: 23 * MIN };
    expect(haaCards(nodes, [rec1], [idle]).byCall.get("t-send")!.status).toBe("ended");
    // Taken over: working, not ended; without its start, not known.
    expect(haaCards(nodes, [rec1], [{ ...running, state: "taken" }]).byCall.get("t-send")!.status).toBe("taken");
    const taken: HaaWorker = { ...idle, state: "taken" };
    expect(haaCards(nodes, [rec1], [taken]).byCall.get("t-send")!.status).toBeNull();
    expect(haaCards(nodes, [rec1, rec2], [running]).byCall.get("t-send")!.status).toBe("failed");
  });

  it("counts a command Claude's code ran (Code Mode), not the code itself", () => {
    const code = asstNode("c1", 1 * MIN, [
      call("t-repl", "REPL", { code: "await $`haa spawn --name rev 'x'`" }, { text: "" }),
      call("t-inner", "Bash", { command: "haa spawn --name rev 'x'" }, { text: "rev" }, { viaCode: "t-repl" }),
    ]);
    expect([...haaCards([code], []).byCall.keys()]).toEqual(["t-inner"]);
  });

  it("produces deeply equal byCall and loose via split scanHaaTasks + mergeHaaCards across live and record states", () => {
    const scanned = scanHaaTasks(nodes);
    const running: HaaWorker = {
      id: "w-rev",
      owner: "s",
      name: "rev",
      state: "running",
      tokens: 100,
      startedAt: 20 * MIN + 3_000,
      model: "codex/gpt-6.2-sol",
      sessionId: "thread-1",
    };
    const asking: HaaWorker = { ...running, state: "asking" };
    const taken: HaaWorker = { ...running, state: "taken" };
    const idle: HaaWorker = { ...running, state: "idle", startedAt: undefined, lastActive: 23 * MIN };
    const looseRec = task(60 * MIN, { worker: "rev", title: null, durationMs: 1 * MIN });

    for (const [recs, live] of [
      [[rec1], [running]],
      [[rec1], [asking]],
      [[rec1], [taken]],
      [[rec1], [idle]],
      [[rec1, rec2], [running]],
      [[looseRec, rec1], [idle]],
    ] as const) {
      const merged = mergeHaaCards(scanned, recs, live);
      const direct = haaCards(nodes, recs, live);
      expect(merged).toEqual(direct);
      expect(sameHaaCards(merged, direct)).toBe(true);
    }
  });

  it("sameCardLive ignores non-card worker fields and detects card-visible changes", () => {
    const base: HaaWorker = {
      id: "w1",
      owner: "s",
      name: "rev",
      state: "running",
      tokens: 100,
      cost: 0.01,
      ctx: 10,
      activity: "reading",
      startedAt: 1_000,
      model: "codex/gpt-6.2-sol",
      sessionId: "t1",
    };
    expect(
      sameCardLive([base], [{ ...base, tokens: 9999, cost: 0.5, ctx: 80, activity: "testing", pending: "q?" }]),
    ).toBe(true);
    expect(sameCardLive([base], [{ ...base, state: "asking" }])).toBe(false);
    expect(sameCardLive([base], [{ ...base, title: "new title" }])).toBe(false);
    expect(sameCardLive([base], [{ ...base, model: "agy/gemini-4" }])).toBe(false);
    expect(sameCardLive([base], [{ ...base, sessionId: "t2" }])).toBe(false);
  });
});

describe("haa Task cards in the conversation", () => {
  const run = (agentId: string): SubagentRun => ({
    agentId,
    agentType: "architect",
    description: "Check acceptance criteria",
    name: null,
    parentAgentId: null,
    spawnDepth: 1,
    toolUseId: `t-${agentId}`,
    workflowRunId: null,
    isAsync: true,
    status: "completed",
    model: "claude-opus-5-5",
    messageCount: 1,
    toolCallCount: 0,
    tokens: { input: 0, output: 0, cacheRead: 0, cacheCreation: 0 },
    startedMs: null,
    endedMs: null,
    promptPreview: null,
    finalText: null,
    teammate: false,
    color: null,
  });
  const nodes = [
    userNode("u1", 0, "评审"),
    asstNode("a1", 1_000, [
      text("并行发起评审。"),
      call("t-write", "Write", { file_path: "/tmp/ctx.md", content: "" }, { text: "ok" }),
      bash("t-send", 'haa send slash-sol --title "评审 P1–P4" @/tmp/ctx.md', ""),
      call("t-ag1", "Agent", { description: "Check acceptance criteria" }, { text: "" }, { subagentId: "ag1" }),
      bash("t-log", "printf done >> log.md", ""),
    ]),
    asstNode("a2", 2_000, [text("评审已发出。")]),
  ];
  const cards = haaCards(nodes, []).byCall;
  const rows = (expanded: Record<string, boolean>) =>
    foldTurns(buildRows(input(nodes, { subagents: [run("ag1")], haaCalls: cards })), expanded).rows;

  it("stands in for its call, in one 「并行」 group with the Subagents launched along with it, folded with the process", () => {
    const open = rows({ "fold:u1": true });
    expect(kinds(open)).toEqual(["prompt", "fold", "text", "tool", "parallel", "tool", "text"]);
    const par = open[4] as Extract<Row, { kind: "parallel" }>;
    expect(par.cards.map((c) => ("run" in c ? c.run.agentId : c.card.worker))).toEqual(["slash-sol", "ag1"]);
    const closed = rows({});
    expect(kinds(closed)).toEqual(["prompt", "fold", "text"]);
    expect(closed[1]).toMatchObject({ kind: "fold", subagents: 1, haaTasks: 1, calls: 4 });
  });

  it("is a card of its own when it was launched alone, and a jump to its call lands on it", () => {
    const alone = [
      userNode("u1", 0, "派活"),
      asstNode("a1", 1_000, [bash("t-spawn", "haa spawn --name rev 'x'", "rev")]),
    ];
    const g = buildRows(input(alone, { haaCalls: haaCards(alone, []).byCall }));
    expect(kinds(g.rows)).toEqual(["prompt", "haaTask"]);
    expect(rowIndexOf(g, "a1", "t-spawn")).toBe(1);
    expect(g.cardCalls.has("t-spawn")).toBe(true);
  });
});

describe("launchTarget", () => {
  const nodes = [
    userNode("u1", 1_000, "派两个 Worker"),
    asstNode("a1", 2_000, [text("先派第一个")]),
    asstNode("a2", 3_000, [
      call("t-ls", "Bash", { command: "ls" }, { text: "" }),
      call("t-spawn", "Bash", { command: "haa spawn --name w1 'task'" }, { text: "w1" }),
      call("t-wait", "Bash", { command: "sleep 1" }, { text: "" }),
    ]),
    asstNode("a3", 6_000, [call("t-other", "Bash", { command: "echo hi" }, { text: "hi" })]),
  ];

  it("targets the spawning call of a message that is only tool calls", () => {
    expect(launchTarget(nodes, 3_500)).toEqual({ nodeId: "a2", toolUseId: "t-spawn" });
  });

  it("falls back to the last call, or to the message itself when it has text", () => {
    expect(launchTarget(nodes, 7_000)).toEqual({ nodeId: "a3", toolUseId: "t-other" });
    expect(launchTarget(nodes, 2_500)).toEqual({ nodeId: "a1", toolUseId: null });
  });

  it("goes to the first node when the Worker started before the conversation", () => {
    expect(launchTarget(nodes, 500)).toEqual({ nodeId: "u1", toolUseId: null });
    expect(launchTarget([], 500)).toBeNull();
  });
});

describe("records no call pairs with", () => {
  const nodes = [
    userNode("u1", 1_000, "first"),
    asstNode("a1", 2_000, [text("working"), call("t1", "Bash", { command: "echo hi" }, { text: "hi" })]),
    asstNode("a2", 5_000, [text("done")]),
    userNode("h1", 6_000, "hidden meta", { hidden: true }),
    userNode("u2", 8_000, "second"),
    asstNode("a3", 9_000, [text("second answer")]),
  ];

  it("anchorNodeId picks the last non-hidden node with timestampMs <= endedMs, or null before first", () => {
    expect(anchorNodeId(nodes, 500)).toBeNull();
    expect(anchorNodeId(nodes, 1_000)).toBe("u1");
    expect(anchorNodeId(nodes, 2_500)).toBe("a1");
    // Skips hidden node h1 at 6_000.
    expect(anchorNodeId(nodes, 7_000)).toBe("a2");
    expect(anchorNodeId(nodes, 20_000)).toBe("a3");
  });

  it("go at the top level by their end time, outside closed folds, and grouping.index shifts", () => {
    const folded = foldTurns(buildRows(input(nodes)), {});
    expect(kinds(folded.rows)).toEqual(["prompt", "fold", "text", "prompt", "text"]);

    const withTasks = insertHaaTasks(folded, nodes, [
      task(500, { worker: "early" }),
      task(3_000, { worker: "mid" }),
      task(10_000, { worker: "late" }),
    ]);
    expect(kinds(withTasks.rows)).toEqual([
      "haaTask",
      "prompt",
      "fold",
      "haaTask",
      "text",
      "prompt",
      "text",
      "haaTask",
    ]);
    for (const r of withTasks.rows) {
      if (r.kind === "haaTask") {
        expect(r.fold).toBeUndefined();
        expect(r.call).toBeNull();
      }
    }
    expect(rowIndexOf(withTasks, "u1")).toBe(1);
    expect(rowIndexOf(withTasks, "a1", "t1")).toBe(2);
    expect(rowIndexOf(withTasks, "a2")).toBe(4);
    expect(rowIndexOf(withTasks, "u2")).toBe(5);
    expect(rowIndexOf(withTasks, "a3")).toBe(6);
  });

  it("go after the last row of a multi-row anchor node when the fold is open, in order", () => {
    const expanded = foldTurns(buildRows(input(nodes)), { "fold:u1": true });
    expect(kinds(expanded.rows)).toEqual(["prompt", "fold", "text", "tool", "text", "prompt", "text"]);
    const withTasks = insertHaaTasks(expanded, nodes, [task(3_000, { worker: "w1" }), task(3_500, { worker: "w2" })]);
    expect(kinds(withTasks.rows)).toEqual([
      "prompt",
      "fold",
      "text",
      "tool",
      "haaTask",
      "haaTask",
      "text",
      "prompt",
      "text",
    ]);
    expect(withTasks.rows.flatMap((r) => (r.kind === "haaTask" ? [r.card.worker] : []))).toEqual(["w1", "w2"]);
    expect(rowIndexOf(withTasks, "a2")).toBe(6);
  });

  it("leave the grouping as it is when there are none", () => {
    const folded = foldTurns(buildRows(input(nodes)), {});
    expect(insertHaaTasks(folded, nodes, [])).toBe(folded);
  });
});
