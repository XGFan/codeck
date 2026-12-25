import { describe, expect, it } from "vitest";
import type { ProjectSummary, SessionSummary } from "@/ipc/bindings";
import {
  buildSidebar,
  fitRows,
  liveRoom,
  flatten,
  groupKey,
  moveEntry,
  recentRoom,
  restKey,
  reveal,
  subKey,
  suggested,
  withWorkers,
  workerKey,
} from "./groups";

const NOW = Date.UTC(2026, 10, 6, 12);
const MIN = 60_000;
const DAY = 24 * 60 * MIN;

const project = (path: string, lastActiveMs = NOW): ProjectSummary => ({
  id: path,
  path,
  displayName: path.split("/").pop()!,
  missing: false,
  sessionCount: 1,
  lastActiveMs,
});

const session = (
  id: string,
  projectId: string,
  lastPromptMs: number,
  extra: Partial<SessionSummary> = {},
): SessionSummary => ({
  id,
  projectId,
  title: id,
  titleSource: "ai",
  createdMs: lastPromptMs,
  lastActiveMs: lastPromptMs,
  lastPromptMs,
  messageCount: 1,
  toolCallCount: 0,
  subagentCount: 0,
  tokens: { input: 0, output: 0, cacheRead: 0, cacheCreation: 0 },
  cost: 0,
  unpricedMessages: 0,
  gitBranch: null,
  live: null,
  forkOrigin: null,
  primaryModel: null,
  editedProjectIds: [],
  haaWorkers: [],
  ...extra,
});

const live = (status: "busy" | "waiting" | "idle") => ({ status, rawStatus: status, waitingFor: null, pid: 1 });

const W = "/w";
const projects = [project("/a"), project("/b"), project(W), project(`${W}/x`), project(`${W}/y`), project(`${W}/old`)];
const ids = (rows: { id: string }[]) => rows.map((r) => r.id);

describe("buildSidebar", () => {
  it("keeps the groups in the user's order and their Sessions by the latest user input, not the latest reply", () => {
    const sb = buildSidebar(
      [
        // Replied to just now, prompted long ago: stays behind.
        session("a-old", "/a", NOW - 3 * DAY, { lastActiveMs: NOW }),
        session("a-new", "/a", NOW - DAY),
        session("b1", "/b", NOW - MIN),
        session("w-root", W, NOW - 5 * DAY),
      ],
      [],
      projects,
      [{ path: "/a" }, { path: "/b" }],
      NOW,
    );
    // /b has the newest Session but stays second.
    expect(sb.groups.map((g) => g.path)).toEqual(["/a", "/b"]);
    expect(ids(sb.groups[0]!.sessions)).toEqual(["a-new", "a-old"]);
    // 「Recent」 has every Session, in a group or not.
    expect(ids(sb.recent)).toEqual(["b1", "a-new", "a-old", "w-root"]);
  });

  it("nesting gathers the Projects under a directory as sub-groups; a deeper added Project keeps its own", () => {
    const sessions = [
      session("root", W, NOW - DAY),
      session("x1", `${W}/x`, NOW - 2 * DAY),
      session("y1", `${W}/y`, NOW - MIN),
      session("old1", `${W}/old`, NOW - 90 * DAY),
    ];
    const nested = buildSidebar(sessions, [], projects, [{ path: W, nest: true }, { path: `${W}/x` }], NOW);
    const w = nested.groups.find((g) => g.path === W)!;
    expect(ids(w.sessions)).toEqual(["root"]);
    expect(w.subs.map((s) => [s.projectId, s.active])).toEqual([
      [`${W}/y`, true],
      [`${W}/old`, false],
    ]);
    expect(w.childProjects).toBe(3);
    expect(ids(nested.groups.find((g) => g.path === `${W}/x`)!.sessions)).toEqual(["x1"]);

    const flat = buildSidebar(sessions, [], projects, [{ path: W }], NOW);
    expect(ids(flat.groups[0]!.sessions)).toEqual(["root"]);
  });

  it("lists Live and pending Sessions under 「Live」, not under 「Recent」; a pending one joins the group its cwd is in", () => {
    const sb = buildSidebar(
      [session("a1", "/a", NOW - DAY, { live: live("waiting") }), session("a2", "/a", NOW - 2 * DAY)],
      [{ id: "p1", cwd: "/a/sub", status: "idle" }],
      projects,
      [{ path: "/a" }],
      NOW,
    );
    expect(ids(sb.live)).toEqual(["p1", "a1"]);
    expect(ids(sb.recent)).toEqual(["a2"]);
    expect(ids(sb.groups[0]!.sessions)).toEqual(["p1", "a1", "a2"]);
    expect(sb.groups[0]!.live).toBe("waiting");
  });
});

describe("flatten", () => {
  const sessions = [
    ...Array.from({ length: 7 }, (_, i) => session(`a${i}`, "/a", NOW - i * MIN)),
    session("y1", `${W}/y`, NOW - DAY),
    session("old1", `${W}/old`, NOW - 90 * DAY),
    session("b1", "/b", NOW - 2 * DAY),
  ];
  const sb = buildSidebar(sessions, [], projects, [{ path: "/a" }, { path: W, nest: true }], NOW);

  it("shows 5 rows then 「显示更多」; sub-groups start closed, inactive sub-Projects folded", () => {
    const items = flatten(sb, {}, {});
    expect(items.map((i) => i.kind)).toEqual(["group", ...Array(5).fill("row"), "more", "group", "sub", "subsRest"]);
    expect(items.find((i) => i.kind === "more")).toMatchObject({ rest: 2 });
    expect(items.find((i) => i.kind === "subsRest")).toMatchObject({ count: 1 });
  });

  it("follows the open state and 「显示更多」", () => {
    const items = flatten(sb, { [groupKey("/a")]: false, [subKey(W, `${W}/y`)]: true, [restKey(W)]: true }, {});
    expect(items.filter((i) => i.kind === "row").map((r) => [r.s.id, r.depth])).toEqual([["y1", 2]]);
    expect(items.filter((i) => i.kind === "sub").map((s) => s.sub.projectId)).toEqual([`${W}/y`, `${W}/old`]);
    expect(flatten(sb, {}, { [groupKey("/a")]: 25 }).filter((i) => i.kind === "row")).toHaveLength(7);
  });

  it("lists a Session's haa Workers under it once opened", () => {
    const worker = (name: string, startedMs: number) => ({
      name,
      sessionId: `conv-${name}`,
      title: `task of ${name}`,
      backend: "codex",
      startedMs,
      tasks: 1,
    });
    const owner = session("owner", "/b", NOW, { haaWorkers: [worker("w2", NOW - MIN), worker("w1", NOW - 2 * MIN)] });
    const sb2 = buildSidebar([owner], [], projects, [{ path: "/b" }], NOW);
    const closed = flatten(sb2, {}, {});
    expect(closed.map((i) => i.kind)).toEqual(["group", "row"]);
    expect(closed.find((i) => i.kind === "row")?.s.workers.map((w) => w.name)).toEqual(["w2", "w1"]);
    const open = flatten(sb2, { [workerKey("project", "owner")]: true }, {});
    expect(open.map((i) => (i.kind === "worker" ? `${i.owner.id}:${i.w.name}` : i.kind))).toEqual([
      "group",
      "row",
      "owner:w2",
      "owner:w1",
    ]);
  });

  it("opens a Session's Workers in 「Live」 and 「Recent」 on their own", () => {
    const w = { name: "w1", sessionId: "c1", title: "t", backend: "pi", startedMs: NOW, tasks: 1 };
    const owner = buildSidebar(
      [session("o", "/b", NOW, { haaWorkers: [w] })],
      [],
      projects,
      [{ path: "/b" }],
      NOW,
    ).recent;
    expect(withWorkers(owner, {}, "recent").map((i) => i.kind)).toEqual(["row"]);
    expect(withWorkers(owner, { [workerKey("recent", "o")]: true }, "recent").map((i) => i.kind)).toEqual([
      "row",
      "worker",
    ]);
    // Opened in the Project list or 「Live」: still closed here.
    const elsewhere = { [workerKey("project", "o")]: true, [workerKey("live", "o")]: true };
    expect(withWorkers(owner, elsewhere, "recent").map((i) => i.kind)).toEqual(["row"]);
  });

  it("lists the group headers alone while one is dragged", () => {
    expect(flatten(sb, {}, {}, true).map((i) => i.kind)).toEqual(["group", "group"]);
  });
});

describe("moveEntry", () => {
  it("moves to an insertion point counted before the move", () => {
    const abc = ["a", "b", "c"];
    expect(moveEntry(abc, 2, 0)).toEqual(["c", "a", "b"]);
    expect(moveEntry(abc, 0, 3)).toEqual(["b", "c", "a"]);
    expect(moveEntry(abc, 0, 2)).toEqual(["b", "a", "c"]);
    expect(moveEntry(abc, 1, 1)).toEqual(abc);
  });
});

describe("fitRows with the user's Recent rows", () => {
  it("uses the dragged row count while there is room, and still shrinks Recent first in a short column", () => {
    expect(fitRows(900, 2, 1800, true, 10)).toEqual({ live: 2, recent: 10 });
    expect(fitRows(900, 2, 3, true, 10)).toEqual({ live: 2, recent: 3 });
    // 2 Live (34 + 56) + Recent chrome 36 + the Project list's 154 leave 320 px: 11 rows.
    expect(recentRoom(600, 2)).toBe(Math.floor((600 - 90 - 36 - 154) / 28));
    expect(fitRows(600, 2, 1800, true, 30)).toEqual({ live: 2, recent: recentRoom(600, 2) });
    expect(recentRoom(100, 5)).toBe(1);
  });
});

describe("fitRows with the user's Live rows", () => {
  it("shows up to the dragged count; Live takes Recent's room down to one row, never the Project list's", () => {
    expect(fitRows(900, 9, 1800, true, 6, 8)).toEqual({ live: 8, recent: 6 });
    expect(fitRows(900, 3, 1800, true, 6, 8)).toEqual({ live: 3, recent: 6 });
    // 600 - Recent at one row (36 + 28) - Live chrome 34 - the Project list's 154 leave 348 px: 12 rows.
    expect(liveRoom(600, 1800, true)).toBe(12);
    expect(fitRows(600, 30, 1800, true, 6, 30)).toEqual({ live: 12, recent: 1 });
  });
});

describe("fitRows", () => {
  it("shows up to 5 Live and 6 Recent rows, fewer of each only when there are fewer", () => {
    expect(fitRows(900, 9, 1800, true)).toEqual({ live: 5, recent: 6 });
    expect(fitRows(900, 2, 3, true)).toEqual({ live: 2, recent: 3 });
    expect(fitRows(900, 2, 3, false)).toEqual({ live: 2, recent: 0 });
  });

  it("in a short column shrinks 「Recent」 first, then 「Live」, keeping the Project list's heading and 4 rows", () => {
    // 5 Live (34 + 140) + 6 Recent (36 + 168) + the Project list's 154 = 532.
    expect(fitRows(532, 9, 1800, true)).toEqual({ live: 5, recent: 6 });
    expect(fitRows(532 - 28 * 3, 9, 1800, true)).toEqual({ live: 5, recent: 3 });
    expect(fitRows(532 - 28 * 7, 9, 1800, true)).toEqual({ live: 3, recent: 1 });
    expect(fitRows(100, 9, 1800, true)).toEqual({ live: 1, recent: 1 });
  });
});

describe("reveal", () => {
  const sessions = [
    ...Array.from({ length: 7 }, (_, i) => session(`a${i}`, "/a", NOW - i * MIN)),
    session("old1", `${W}/old`, NOW - 90 * DAY),
  ];
  const sb = buildSidebar(sessions, [], projects, [{ path: "/a" }, { path: W, nest: true }], NOW);

  it("opens the groups on the way and shows enough rows", () => {
    expect(reveal(sb, "a6", {}, {})).toEqual({ open: [], limits: { [groupKey("/a")]: 7 } });
    expect(reveal(sb, "old1", {}, {})).toEqual({
      open: [restKey(W), subKey(W, `${W}/old`)],
      limits: {},
    });
    expect(reveal(sb, "a0", { [groupKey("/a")]: false }, {})).toEqual({ open: [groupKey("/a")], limits: {} });
  });

  it("does nothing for a row already shown or an unknown Session", () => {
    expect(reveal(sb, "a0", {}, {})).toBeNull();
    expect(reveal(sb, "nope", {}, {})).toBeNull();
  });
});

describe("suggested", () => {
  it("ticks Projects active this week that are not parents of others and still exist", () => {
    const list = [
      project("/a"),
      project("/b", NOW - 30 * DAY),
      project(W),
      project(`${W}/x`),
      { ...project("/gone"), missing: true },
    ];
    expect([...suggested(list, NOW)].sort()).toEqual(["/a", `${W}/x`]);
  });
});
