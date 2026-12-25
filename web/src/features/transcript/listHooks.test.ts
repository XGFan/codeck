import React from "react";
import { beforeEach, describe, expect, it } from "vitest";
import type { HaaTask, Transcript } from "@/ipc/bindings";
import type { HaaWorker } from "@/ipc/protocol/haa";
import { useOwnWorkers } from "@/features/haa";
import { useHaa } from "@/features/haa/store";
import { asstNode, call, text, userNode } from "@/mocks/data/builders";
import { MAIN_SCOPE } from "@/state/ui";
import { useRows } from "./listHooks";

type Dispatcher = Record<string, (...args: never[]) => unknown>;
const internals = (
  React as unknown as { __CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE: { H: Dispatcher | null } }
).__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE;

const MIN = 60_000;

const transcriptOf = (nodes: Transcript["nodes"]): Transcript => ({
  sessionId: "s-open",
  scope: MAIN_SCOPE,
  revision: 1,
  nodes,
  branchPoints: [],
  hiddenCount: 0,
  inherited: null,
  subagents: [],
  workflows: [],
  orphanSubagentIds: [],
});

const worker = (owner: string, name: string, overrides: Partial<HaaWorker> = {}): HaaWorker => ({
  id: `${owner}:${name}`,
  owner,
  name,
  state: "running",
  tokens: 100,
  startedAt: 1 * MIN + 1_000,
  model: "codex/gpt-6.2-sol",
  sessionId: "thread-1",
  ...overrides,
});

function sameDeps(a: readonly unknown[] | undefined, b: readonly unknown[] | undefined): boolean {
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (!Object.is(a[i], b[i])) return false;
  return true;
}

function mount<T>(fn: () => T) {
  const slots: unknown[] = [];
  const unsubs: Array<() => void> = [];
  let index = 0;
  const dispatcher: Dispatcher = {
    useRef<V>(initial: V) {
      const i = index++;
      if (!(i in slots)) slots[i] = { current: initial };
      return slots[i];
    },
    useState<V>(initial: V | (() => V)) {
      const i = index++;
      if (!(i in slots)) {
        const val = typeof initial === "function" ? (initial as () => V)() : initial;
        slots[i] = { value: val };
      }
      const slot = slots[i] as { value: V };
      const set = (next: V | ((prev: V) => V)) => {
        slot.value = typeof next === "function" ? (next as (prev: V) => V)(slot.value) : next;
      };
      return [slot.value, set];
    },
    useMemo<V>(factory: () => V, deps: readonly unknown[]) {
      const i = index++;
      const prev = slots[i] as { value: V; deps: readonly unknown[] } | undefined;
      if (prev && sameDeps(prev.deps, deps)) return prev.value;
      const value = factory();
      slots[i] = { value, deps };
      return value;
    },
    useCallback<F>(cb: F) {
      return cb;
    },
    useDebugValue() {},
    useSyncExternalStore<V>(subscribe: (cb: () => void) => () => void, getSnapshot: () => V) {
      const i = index++;
      if (!(i in slots)) {
        const slot = { snapshot: getSnapshot() };
        slots[i] = slot;
        unsubs.push(
          subscribe(() => {
            slot.snapshot = getSnapshot();
          }),
        );
      }
      const slot = slots[i] as { snapshot: V };
      slot.snapshot = getSnapshot();
      return slot.snapshot;
    },
  };
  return {
    render: () => {
      const prev = internals.H;
      internals.H = dispatcher;
      index = 0;
      try {
        return fn();
      } finally {
        internals.H = prev;
      }
    },
    cleanup: () => unsubs.splice(0).forEach((u) => u()),
  };
}

describe("useRows memoization stability", () => {
  beforeEach(() => {
    useHaa.setState({ workers: [] });
  });

  it("preserves grouping.rows and grouping.toolNode on unrelated global haa watch ticks", () => {
    const tr = transcriptOf([
      userNode("u1", 0, "hello"),
      asstNode("a1", 1_000, [call("t1", "Bash", { command: "git status" }, { text: "ok" }), text("done")]),
    ]);
    const tasks: readonly HaaTask[] = [];
    const h = mount(() => {
      const live = useOwnWorkers(tr.sessionId);
      return useRows(tr, null, false, tasks, live);
    });

    const r1 = h.render();
    useHaa.setState({ workers: [worker("s-other", "w1", { tokens: 100 })] });
    const r2 = h.render();
    useHaa.setState({ workers: [worker("s-other", "w1", { tokens: 500, state: "asking" })] });
    const r3 = h.render();

    expect(r2.grouping.rows).toBe(r1.grouping.rows);
    expect(r2.grouping.toolNode).toBe(r1.grouping.toolNode);
    expect(r3.grouping.rows).toBe(r1.grouping.rows);
    expect(r3.grouping.toolNode).toBe(r1.grouping.toolNode);
    h.cleanup();
  });

  it("preserves grouping.rows and grouping.toolNode on owned worker updates when session has zero dispatches", () => {
    const tr = transcriptOf([userNode("u1", 0, "hello"), asstNode("a1", 1_000, [text("no haa calls")])]);
    const tasks: readonly HaaTask[] = [];
    const h = mount(() => {
      const live = useOwnWorkers(tr.sessionId);
      return useRows(tr, null, false, tasks, live);
    });

    const r1 = h.render();
    useHaa.setState({ workers: [worker("s-open", "rev", { state: "running", tokens: 200 })] });
    const r2 = h.render();

    expect(r2.grouping.rows).toBe(r1.grouping.rows);
    expect(r2.grouping.toolNode).toBe(r1.grouping.toolNode);
    h.cleanup();
  });

  it("preserves grouping references on non-card worker field updates and updates on card-visible state changes", () => {
    const tr = transcriptOf([
      userNode("u1", 0, "dispatch"),
      asstNode("a1", 1 * MIN, [
        call("t-spawn", "Bash", { command: 'haa spawn --name rev --title "review" "check diff"' }, { text: "rev" }),
      ]),
    ]);
    const tasks: readonly HaaTask[] = [];
    useHaa.setState({
      workers: [worker("s-open", "rev", { state: "running", tokens: 100, cost: 0.01, ctx: 12, activity: "reading" })],
    });

    const h = mount(() => {
      const live = useOwnWorkers(tr.sessionId);
      return useRows(tr, null, false, tasks, live);
    });

    const r1 = h.render();
    const card1 = r1.grouping.rows.find((r) => r.kind === "haaTask");
    expect(card1?.kind === "haaTask" && card1.card.status).toBe("running");

    // Only non-card fields change (tokens, cost, ctx, activity) -> rows & toolNode stay identical.
    useHaa.setState({
      workers: [worker("s-open", "rev", { state: "running", tokens: 4200, cost: 0.15, ctx: 48, activity: "testing" })],
    });
    const r2 = h.render();
    expect(r2.grouping.rows).toBe(r1.grouping.rows);
    expect(r2.grouping.toolNode).toBe(r1.grouping.toolNode);

    // Card-visible field changes (state: running -> asking) -> rows update with new card status.
    useHaa.setState({
      workers: [worker("s-open", "rev", { state: "asking", tokens: 4300, cost: 0.16, ctx: 49, activity: "waiting" })],
    });
    const r3 = h.render();
    expect(r3.grouping.rows).not.toBe(r1.grouping.rows);
    const card3 = r3.grouping.rows.find((r) => r.kind === "haaTask");
    expect(card3?.kind === "haaTask" && card3.card.status).toBe("asking");
    h.cleanup();
  });
});
