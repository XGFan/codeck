import { describe, expect, it } from "vitest";
import { asstNode, call, text, userNode } from "@/mocks/data/builders";
import { codeModeNodes } from "@/mocks/data/codeMode";
import { foldTurns } from "./fold";
import { buildRows, locate, rowIndexOf } from "./grouping";
import { input } from "./testHelpers";

const ok = { text: "ok" };

const nodes = [
  userNode("u1", 1_000, "go"),
  asstNode("a1", 2_000, [
    text("先看看"),
    call("t1", "Read", { file_path: "/r/a.rs" }, ok),
    call("t2", "Bash", { command: "cargo test" }, ok),
  ]),
  asstNode("a2", 111_000, [text("改好了。")]),
  userNode("u2", 120_000, "谢谢"),
  asstNode("a3", 121_000, [text("不客气")]),
  userNode("u3", 130_000, "再跑一次"),
  asstNode("a4", 131_000, [text("在跑"), call("t3", "Bash", { command: "cargo test" }, null)]),
];

describe("进行中的一轮", () => {
  const running = [
    userNode("u1", 1_000, "go"),
    asstNode("a1", 2_000, [
      text("先看看"),
      call("t1", "Read", { file_path: "/r/a.rs" }, ok),
      call("t2", "Bash", { command: "cargo test" }, null),
    ]),
  ];
  const built = buildRows(input(running));

  it("keeps its runs of calls as groups, marked live; a jump to a call lands on its group", () => {
    const g = foldTurns(built, {});
    expect(g.rows.map((r) => r.kind)).toEqual(["prompt", "fold", "text", "group"]);
    expect(g.rows[3]).toMatchObject({ kind: "group", live: true, callCount: 2 });
    expect(rowIndexOf(g, "a1", "t2")).toBe(3);
  });

  it("stays open through what Claude says between its calls, until the turn is over", () => {
    const said = [...running, asstNode("a2", 9_000, [text("接着看看")])];
    const going = buildRows(input(said, { running: true }));
    expect(going.liveFold).toBe("fold:u1");
    expect(foldTurns(going, {}).rows.map((r) => r.kind)).toEqual(["prompt", "fold", "text", "group", "text"]);
    expect(foldTurns(buildRows(input(said)), {}).rows.map((r) => r.kind)).toEqual(["prompt", "fold", "text"]);
  });

  it("once it has an answer, an opened process lists the calls one by one again", () => {
    const done = buildRows(input([...running, asstNode("a2", 9_000, [text("好了")])]));
    const g = foldTurns(done, { "fold:u1": true });
    expect(g.rows.map((r) => r.kind)).toEqual(["prompt", "fold", "text", "tool", "tool", "text"]);
  });
});

describe("按轮折叠", () => {
  const built = buildRows(input(nodes));

  it("a turn's process folds into one line with its time and counts; the answer and turns without work stay out", () => {
    const g = foldTurns(built, {});
    expect(g.rows.map((r) => r.kind)).toEqual([
      "prompt",
      "fold",
      "text",
      "prompt",
      "text",
      "prompt",
      "fold",
      "text",
      "tool",
    ]);
    expect(g.rows[1]).toMatchObject({ key: "fold:u1", open: false, ms: 110_000, texts: 1, calls: 2 });
    // Rows it hides point at it, so a jump lands on it.
    expect(rowIndexOf(g, "a1", "t1")).toBe(1);
    expect(rowIndexOf(g, "a2")).toBe(2);
  });

  it("counts the tools called by REPL runs in a folded turn", () => {
    const g = foldTurns(buildRows(input(codeModeNodes(1_000))), {});
    expect(g.rows.find((r) => r.kind === "fold")).toMatchObject({ key: "fold:cm-u0", open: false, calls: 7 });
  });

  it("the last turn without an answer (still running) starts open; a click decides after that", () => {
    const g = foldTurns(built, {});
    expect(g.rows[6]).toMatchObject({ key: "fold:u3", open: true });
    expect(
      foldTurns(built, { "fold:u3": false })
        .rows.map((r) => r.kind)
        .slice(5),
    ).toEqual(["prompt", "fold"]);
    expect(
      foldTurns(built, { "fold:u1": true })
        .rows.map((r) => r.kind)
        .slice(0, 6),
    ).toEqual(["prompt", "fold", "text", "tool", "tool", "text"]);
  });

  it("opened, a run of calls is not grouped: each call has its own row, and a jump to it lands there", () => {
    expect(built.rows.some((r) => r.kind === "group")).toBe(true);
    const g = foldTurns(built, { "fold:u1": true });
    expect(g.rows.some((r) => r.kind === "group")).toBe(false);
    expect(g.rows[rowIndexOf(g, "a1", "t1")!]).toMatchObject({ kind: "tool", call: { toolUseId: "t1" } });
    expect(g.rows[rowIndexOf(g, "a1", "t2")!]).toMatchObject({ kind: "tool", call: { toolUseId: "t2" } });
  });

  it("a jump into a folded process opens its fold", () => {
    expect(locate(foldTurns(built, {}), "a1", "t1")?.expand).toContain("fold:u1");
  });
});

describe("后台任务的通知", () => {
  const notice = (id: string, ts: number) => {
    const n = userNode(id, ts, "<task-notification>");
    const origin = {
      kind: "taskNotification",
      taskId: "b1",
      toolUseId: "t1",
      status: "completed",
      summary: "完成",
    } as const;
    return { ...n, body: { ...n.body, origin } } as typeof n;
  };
  const shown = (g: ReturnType<typeof buildRows>) =>
    foldTurns(g, {}).rows.map((r) =>
      r.kind === "fold" ? [r.key, r.ms] : r.kind === "text" ? [r.text, r.answer?.text ?? r.layer] : r.kind,
    );

  it("答完之后才到：另起一轮，之前的回答照常显示，用时和复制各算各的", () => {
    const g = buildRows(
      input([
        userNode("u1", 1_000, "go"),
        asstNode("a1", 2_000, [call("t1", "Bash", { command: "make" }, ok)]),
        asstNode("a2", 3_000, [text("在后台编译")]),
        notice("n1", 60_000),
        notice("n2", 60_500),
        asstNode("a3", 61_000, [call("t2", "Read", { file_path: "/r/log" }, ok)]),
        asstNode("a4", 63_000, [text("编译好了")]),
        notice("n3", 90_000),
        asstNode("a5", 91_000, [text("测试也过了")]),
      ]),
    );
    expect(shown(g)).toEqual([
      "prompt",
      ["fold:u1", 2_000],
      ["在后台编译", "在后台编译"],
      "notification",
      ["fold:n1", 3_000],
      ["编译好了", "编译好了"],
      "notification",
      ["测试也过了", "测试也过了"],
    ]);
    expect(g.rows.filter((r) => r.kind === "notification").map((r) => !!r.starts)).toEqual([true, false, true]);
  });

  it("干活途中到的：还是同一轮", () => {
    const g = buildRows(
      input([
        userNode("u1", 1_000, "go"),
        asstNode("a1", 2_000, [text("先编译"), call("t1", "Bash", { command: "make" }, ok)]),
        notice("n1", 3_000),
        asstNode("a2", 4_000, [text("好了")]),
      ]),
    );
    expect(shown(g)).toEqual(["prompt", ["fold:u1", 3_000], ["好了", "好了"]]);
  });
});
