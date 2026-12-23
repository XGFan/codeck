import { expect, it } from "vitest";
import type { LiveState, SessionDetail, SessionSummary } from "@/ipc/bindings";
import { patchSessionDetailLive, patchSessionList, patchSessionListLive } from "./sessionList";

/** A Host in miniature: Sessions with a last-active time, some not listed (superseded or empty). */
type Row = { id: string; lastActiveMs: number; listed: boolean };

const listOf = (rows: Map<string, Row>): SessionSummary[] =>
  [...rows.values()]
    .filter((r) => r.listed)
    .sort((a, b) => b.lastActiveMs - a.lastActiveMs || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0))
    .map((r) => ({ id: r.id, lastActiveMs: r.lastActiveMs }) as SessionSummary);

it("a list patched with the changed Sessions equals the list read again", () => {
  // xorshift32: an LCG's low bits repeat too soon, and some kinds of change never came up.
  let seed = 7;
  const rand = (n: number) => {
    seed ^= seed << 13;
    seed ^= seed >>> 17;
    seed ^= seed << 5;
    return (seed >>> 0) % n;
  };
  const kinds = [0, 0, 0, 0];
  const rows = new Map<string, Row>();
  for (let i = 0; i < 30; i++) rows.set("s" + i, { id: "s" + i, lastActiveMs: rand(20), listed: rand(5) > 0 });
  let list = listOf(rows);
  for (let step = 0; step < 500; step++) {
    const changed = new Set<string>();
    const removed = new Set<string>();
    for (let k = rand(4); k >= 0; k--) {
      const id = "s" + rand(40);
      const r = rows.get(id);
      const kind = rand(4);
      if (kind === 0 || r) kinds[kind]!++;
      switch (kind) {
        case 0: // a new or updated Session, its last activity moved (ties included)
          rows.set(id, { id, lastActiveMs: rand(25), listed: true });
          changed.add(id);
          break;
        case 1: // superseded or emptied: reported as changed, no longer listed
          if (r) {
            r.listed = !r.listed;
            changed.add(id);
          }
          break;
        case 2: // its files gone
          if (r) {
            rows.delete(id);
            changed.delete(id);
            removed.add(id);
          }
          break;
        default: // reported without any difference
          if (r) changed.add(id);
      }
    }
    const got = listOf(rows).filter((s) => changed.has(s.id));
    list = patchSessionList(list, [...changed], got, [...removed]);
    expect(list).toEqual(listOf(rows));
  }
  for (const n of kinds) expect(n).toBeGreaterThan(50);
});

const liveState = (status: LiveState["status"], overrides: Partial<LiveState> = {}): LiveState => ({
  status,
  rawStatus: null,
  waitingFor: null,
  pid: null,
  ...overrides,
});

it("patchSessionListLive updates changed items, preserves unchanged references, and ignores unknown ids", () => {
  const busy = liveState("busy", { rawStatus: "working", pid: 42 });
  const a = { id: "a", lastActiveMs: 3, live: null } as SessionSummary;
  const b = { id: "b", lastActiveMs: 2, live: busy } as SessionSummary;
  const list = [a, b];

  // Identical live snapshot (new object with equal fields): returns the exact same array reference.
  const same = new Map<string, LiveState>([["b", liveState("busy", { rawStatus: "working", pid: 42 })]]);
  expect(patchSessionListLive(list, same)).toBe(list);

  // Unknown sessionId in live snapshot: not inserted, list reference unchanged.
  const withUnknown = new Map<string, LiveState>([
    ["b", liveState("busy", { rawStatus: "working", pid: 42 })],
    ["unindexed", liveState("idle", { pid: 99 })],
  ]);
  expect(patchSessionListLive(list, withUnknown)).toBe(list);

  // Update a's live state, leave b unchanged: b keeps its object reference.
  const waiting = liveState("waiting", { rawStatus: "prompt", waitingFor: "permission prompt", pid: 7 });
  const updated = patchSessionListLive(
    list,
    new Map<string, LiveState>([
      ["a", waiting],
      ["b", liveState("busy", { rawStatus: "working", pid: 42 })],
    ]),
  );
  expect(updated).not.toBe(list);
  expect(updated[0]!.live).toEqual(waiting);
  expect(updated[1]).toBe(b);

  // Changing any single LiveState field (pid, rawStatus, waitingFor, status) produces a new item.
  const pidChanged = patchSessionListLive(
    updated,
    new Map<string, LiveState>([
      ["a", waiting],
      ["b", liveState("busy", { rawStatus: "working", pid: 43 })],
    ]),
  );
  expect(pidChanged[0]).toBe(updated[0]);
  expect(pidChanged[1]).not.toBe(updated[1]);
  expect(pidChanged[1]!.live?.pid).toBe(43);

  // Clearing all live entries resets live to null.
  const cleared = patchSessionListLive(pidChanged, new Map());
  expect(cleared.map((s) => s.live)).toEqual([null, null]);
});

it("patchSessionDetailLive updates summary.live and preserves reference when unchanged", () => {
  const busy = liveState("busy", { pid: 10 });
  const detail = { summary: { id: "s1", lastActiveMs: 1, live: busy } as SessionSummary } as SessionDetail;

  expect(patchSessionDetailLive(detail, new Map([["s1", liveState("busy", { pid: 10 })]]))).toBe(detail);

  const waiting = liveState("waiting", { waitingFor: "input needed", pid: 10 });
  const next = patchSessionDetailLive(detail, new Map([["s1", waiting]]));
  expect(next).not.toBe(detail);
  expect(next.summary.live).toEqual(waiting);

  const cleared = patchSessionDetailLive(next, new Map());
  expect(cleared.summary.live).toBeNull();
});
