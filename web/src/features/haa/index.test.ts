import React from "react";
import { beforeEach, describe, expect, it } from "vitest";
import type { HaaWorker } from "@/ipc/protocol/haa";
import { NONE, selectOwnWorkers, useOwnWorkers } from "./index";
import { useHaa } from "./store";

type Dispatcher = Record<string, (...args: never[]) => unknown>;
const internals = (
  React as unknown as { __CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE: { H: Dispatcher | null } }
).__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE;

const worker = (owner: string, name: string, overrides: Partial<HaaWorker> = {}): HaaWorker => ({
  id: `${owner}:${name}`,
  owner,
  name,
  state: "running",
  tokens: 100,
  startedAt: 1_000,
  model: "codex/gpt-6.2-sol",
  title: "task",
  ...overrides,
});

function renderHook<T>(fn: () => T) {
  const slots: unknown[] = [];
  const unsubs: Array<() => void> = [];
  let index = 0;
  let notifications = 0;
  const dispatcher: Dispatcher = {
    useRef<V>(initial: V) {
      const i = index++;
      if (!(i in slots)) slots[i] = { current: initial };
      return slots[i];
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
            const next = getSnapshot();
            if (!Object.is(slot.snapshot, next)) {
              slot.snapshot = next;
              notifications++;
            }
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
    get notifications() {
      return notifications;
    },
    cleanup: () => unsubs.splice(0).forEach((u) => u()),
  };
}

describe("selectOwnWorkers", () => {
  it("returns shared NONE when owner is null or owns zero workers", () => {
    const others = [worker("other", "w1")];
    expect(selectOwnWorkers(others, null, NONE)).toBe(NONE);
    expect(selectOwnWorkers(others, "s1", NONE)).toBe(NONE);
    expect(selectOwnWorkers([], "s1", [worker("s1", "w1")])).toBe(NONE);
  });

  it("keeps prev array reference when owned workers are unchanged across new snapshots", () => {
    const first = selectOwnWorkers([worker("s1", "w1"), worker("other", "w2")], "s1", NONE);
    expect(first).toHaveLength(1);
    const second = selectOwnWorkers(
      [worker("s1", "w1"), worker("other", "w2", { tokens: 9999, activity: "compiling" })],
      "s1",
      first,
    );
    expect(second).toBe(first);
  });

  it("returns a new array when any scalar field on an owned worker changes", () => {
    const first = selectOwnWorkers([worker("s1", "w1", { tokens: 100 })], "s1", NONE);
    const second = selectOwnWorkers([worker("s1", "w1", { tokens: 200 })], "s1", first);
    expect(second).not.toBe(first);
    expect(second[0]!.tokens).toBe(200);
  });
});

describe("useOwnWorkers", () => {
  beforeEach(() => {
    useHaa.setState({ workers: [] });
  });

  it("returns shared NONE when owner is null or has no workers, even across unrelated global updates", () => {
    const nullHook = renderHook(() => useOwnWorkers(null));
    expect(nullHook.render()).toBe(NONE);
    nullHook.cleanup();

    const emptyHook = renderHook(() => useOwnWorkers("s-open"));
    expect(emptyHook.render()).toBe(NONE);

    useHaa.setState({ workers: [worker("s-other", "w1", { tokens: 10 })] });
    expect(emptyHook.notifications).toBe(0);
    expect(emptyHook.render()).toBe(NONE);

    useHaa.setState({ workers: [worker("s-other", "w1", { tokens: 500, activity: "running tests" })] });
    expect(emptyHook.notifications).toBe(0);
    expect(emptyHook.render()).toBe(NONE);
    emptyHook.cleanup();
  });

  it("returns the identical array reference across unrelated global worker updates and updates on owned changes", () => {
    useHaa.setState({ workers: [worker("s-open", "w1", { state: "running" }), worker("s-other", "w2")] });
    const hook = renderHook(() => useOwnWorkers("s-open"));
    const r1 = hook.render();
    expect(r1).toHaveLength(1);
    expect(r1[0]!.name).toBe("w1");

    // Unrelated session's worker updates; owned worker has a fresh object with identical scalar fields.
    useHaa.setState({
      workers: [
        worker("s-open", "w1", { state: "running" }),
        worker("s-other", "w2", { tokens: 999, state: "asking" }),
      ],
    });
    expect(hook.notifications).toBe(0);
    const r2 = hook.render();
    expect(r2).toBe(r1);

    // Owned worker changes state -> triggers notification and returns new array reference.
    useHaa.setState({
      workers: [worker("s-open", "w1", { state: "asking" }), worker("s-other", "w2", { tokens: 999, state: "asking" })],
    });
    expect(hook.notifications).toBe(1);
    const r3 = hook.render();
    expect(r3).not.toBe(r1);
    expect(r3[0]!.state).toBe("asking");

    // Owned worker disappears -> back to shared NONE.
    useHaa.setState({ workers: [worker("s-other", "w2")] });
    expect(hook.render()).toBe(NONE);
    hook.cleanup();
  });
});
