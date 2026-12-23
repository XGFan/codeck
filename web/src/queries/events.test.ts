import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { expect, it, vi } from "vitest";
import type {
  IndexStatus,
  LiveChanged,
  LiveState,
  ProjectSummary,
  SessionDetail,
  SessionQuery,
  SessionSummary,
  SessionsChanged,
} from "@/ipc/bindings";
import {
  type BackendEventsApi,
  createFollower,
  createListPatcher,
  createSearchRefresh,
  subscribeBackendEvents,
} from "./events";
import { ALL_SESSIONS, queryKeys } from "./hooks";

it("a change reported while the first read is under way is read too, once that read is in", async () => {
  vi.useFakeTimers();
  const qc = new QueryClient();
  const reads: ((value: string) => void)[] = [];
  const observer = new QueryObserver(qc, {
    queryKey: ["transcript", "s"],
    queryFn: () => new Promise<string>((done) => reads.push(done)),
  });
  const stop = observer.subscribe(() => {});
  const follower = createFollower(qc);
  follower.follow("s");
  await vi.advanceTimersByTimeAsync(10);
  expect(reads).toHaveLength(1);
  reads[0]!("before the change");
  await vi.advanceTimersByTimeAsync(10);
  expect(reads).toHaveLength(2);
  reads[1]!("after it");
  await vi.advanceTimersByTimeAsync(10);
  expect(observer.getCurrentResult().data).toBe("after it");
  expect(reads).toHaveLength(2);
  stop();
  follower.dispose();
  vi.useRealTimers();
});

it("a change during a later read keeps that read and reads again after it", async () => {
  vi.useFakeTimers();
  try {
    const qc = new QueryClient();
    const reads: { done: (value: string) => void; signal: AbortSignal }[] = [];
    const observer = new QueryObserver(qc, {
      queryKey: ["transcript", "s"],
      queryFn: ({ signal }) => new Promise<string>((done) => reads.push({ done, signal })),
    });
    const stop = observer.subscribe(() => {});
    // Find in the Transcript is read again at the same pace, and is no quicker.
    const finds: { done: (value: string) => void; signal: AbortSignal }[] = [];
    const find = new QueryObserver(qc, {
      queryKey: ["find", "s"],
      queryFn: ({ signal }) => new Promise<string>((done) => finds.push({ done, signal })),
    });
    const stopFind = find.subscribe(() => {});
    const follower = createFollower(qc);
    reads[0]!.done("first");
    finds[0]!.done("first");
    await vi.advanceTimersByTimeAsync(10);
    follower.follow("s");
    await vi.advanceTimersByTimeAsync(10);
    expect(reads).toHaveLength(2);
    // On a slow link the read outlasts the throttle: the next change must not start it over.
    await vi.advanceTimersByTimeAsync(300);
    follower.follow("s");
    await vi.advanceTimersByTimeAsync(10);
    expect(reads).toHaveLength(2);
    expect(reads[1]!.signal.aborted).toBe(false);
    expect(finds).toHaveLength(2);
    expect(finds[1]!.signal.aborted).toBe(false);
    reads[1]!.done("second");
    finds[1]!.done("second");
    await vi.advanceTimersByTimeAsync(10);
    expect(reads).toHaveLength(3);
    expect(finds).toHaveLength(3);
    reads[2]!.done("third");
    await vi.advanceTimersByTimeAsync(10);
    expect(observer.getCurrentResult().data).toBe("third");
    stop();
    stopFind();
    follower.dispose();
  } finally {
    vi.useRealTimers();
  }
});

it("refreshes an open search after a commit even when the initial read is pending", async () => {
  vi.useFakeTimers();
  try {
    const qc = new QueryClient();
    const reads: ((value: string) => void)[] = [];
    const observer = new QueryObserver(qc, {
      queryKey: ["search", { query: "测试" }],
      queryFn: () => new Promise<string>((done) => reads.push(done)),
    });
    const stop = observer.subscribe(() => {});
    const refresh = createSearchRefresh(qc);
    const status: IndexStatus = {
      phase: "indexingText",
      filesTotal: 12,
      filesDone: 0,
      bytesTotal: 100,
      bytesDone: 0,
      sessionsTotal: 12,
      textReady: false,
      error: null,
    };
    refresh.status({ ...status, phase: "scanning", bytesDone: 50 });
    refresh.status(status);
    expect(reads).toHaveLength(1);
    refresh.status({ ...status, bytesDone: 60, filesDone: 8 });
    reads[0]!("empty");
    await vi.advanceTimersByTimeAsync(10);
    expect(reads).toHaveLength(2);
    reads[1]!("recent");
    await vi.advanceTimersByTimeAsync(10);
    expect(observer.getCurrentResult().data).toBe("recent");

    refresh.status({ ...status, phase: "idle", bytesDone: 100, filesDone: 12, textReady: true });
    await vi.advanceTimersByTimeAsync(500);
    expect(reads).toHaveLength(3);
    reads[2]!("complete");
    await vi.advanceTimersByTimeAsync(10);
    expect(observer.getCurrentResult().data).toBe("complete");
    stop();
    refresh.dispose();
    qc.clear();
  } finally {
    vi.useRealTimers();
  }
});

const summary = (id: string, lastActiveMs: number) => ({ id, lastActiveMs }) as SessionSummary;
const ids = (list: SessionSummary[] | undefined) => list?.map((s) => s.id);

it("a patch is dropped when the list was read again while it waited, and patches apply in order", async () => {
  vi.useFakeTimers();
  try {
    const qc = new QueryClient();
    const key = queryKeys.sessions(ALL_SESSIONS);
    qc.setQueryData(key, [summary("a", 2), summary("b", 1)]);
    const asked: ((got: SessionSummary[]) => void)[] = [];
    const patcher = createListPatcher(qc, () => new Promise((done) => asked.push(done)));

    const first = patcher.patch(["b"], []);
    await vi.advanceTimersByTimeAsync(5);
    // The whole list is read again meanwhile: it already has b's change (and more).
    qc.setQueryData(key, [summary("b", 5), summary("c", 4), summary("a", 2)]);
    asked[0]!([summary("b", 3)]);
    await first;
    expect(ids(qc.getQueryData(key))).toEqual(["b", "c", "a"]);

    // Two patches: the second waits for the first, then both are in.
    const p1 = patcher.patch(["a"], []);
    const p2 = patcher.patch(["c"], ["b"]);
    await vi.advanceTimersByTimeAsync(5);
    expect(asked).toHaveLength(2);
    asked[1]!([summary("a", 9)]);
    await p1;
    await vi.advanceTimersByTimeAsync(5);
    expect(asked).toHaveLength(3);
    asked[2]!([]);
    await p2;
    expect(ids(qc.getQueryData(key))).toEqual(["a"]);
  } finally {
    vi.useRealTimers();
  }
});

it("a list still being read is read again rather than patched", async () => {
  const qc = new QueryClient();
  const reads: ((list: SessionSummary[]) => void)[] = [];
  const observer = new QueryObserver(qc, {
    queryKey: queryKeys.sessions(ALL_SESSIONS),
    queryFn: () => new Promise<SessionSummary[]>((done) => reads.push(done)),
  });
  const stop = observer.subscribe(() => {});
  let fetched = 0;
  const patcher = createListPatcher(qc, async () => {
    fetched++;
    return [];
  });
  await patcher.patch(["a"], []);
  expect(fetched).toBe(0);
  // The first read started before the change and comes back without it: another read follows.
  reads[0]!([]);
  await new Promise((r) => setTimeout(r, 10));
  expect(reads).toHaveLength(2);
  reads[1]!([summary("a", 1)]);
  await new Promise((r) => setTimeout(r, 10));
  expect(ids(observer.getCurrentResult().data)).toEqual(["a"]);
  stop();
});

const liveState = (status: LiveState["status"], overrides: Partial<LiveState> = {}): LiveState => ({
  status,
  rawStatus: null,
  waitingFor: null,
  pid: null,
  ...overrides,
});

const summaryWithLive = (id: string, lastActiveMs: number, live: LiveState | null = null) =>
  ({ id, lastActiveMs, live }) as SessionSummary;

const detailWithLive = (id: string, live: LiveState | null = null) =>
  ({ summary: summaryWithLive(id, 1, live) }) as SessionDetail;

function createMockBackend(getSessionSummaries?: (ids: string[]) => Promise<SessionSummary[]>) {
  let onLive: ((payload: LiveChanged) => void) | null = null;
  let onSessions: ((payload: SessionsChanged) => void) | null = null;
  const backend: BackendEventsApi = {
    getSessionSummaries: getSessionSummaries ?? (async () => []),
    onSessionsChanged: async (cb) => {
      onSessions = cb;
      return () => {
        onSessions = null;
      };
    },
    onWorkerFilesChanged: async () => () => {},
    onLiveChanged: async (cb) => {
      onLive = cb;
      return () => {
        onLive = null;
      };
    },
    onPricesChanged: async () => () => {},
    onIndexStatus: async () => () => {},
  };
  return {
    backend,
    emitLive(payload: LiveChanged) {
      if (!onLive) throw new Error("onLiveChanged listener not registered");
      onLive(payload);
    },
    emitSessions(payload: SessionsChanged) {
      if (!onSessions) throw new Error("onSessionsChanged listener not registered");
      onSessions(payload);
    },
  };
}

it("LiveChanged patches idle session caches in place with zero RPC refetches and preserves unaffected references", async () => {
  vi.useFakeTimers();
  try {
    const qc = new QueryClient();
    const { backend, emitLive } = createMockBackend();
    const unsubscribe = subscribeBackendEvents(qc, backend);
    await vi.advanceTimersByTimeAsync(0);

    const filteredQuery: SessionQuery = {
      projectIds: ["p1"],
      sort: "lastActive",
      descending: true,
      timeRange: null,
      drill: null,
    };
    const unaffectedFilteredQuery: SessionQuery = {
      projectIds: ["p2"],
      sort: "lastActive",
      descending: true,
      timeRange: null,
      drill: null,
    };

    const rpcs = { listSessions: 0, listProjects: 0, getSession: 0 };

    const allList = [summaryWithLive("s1", 3), summaryWithLive("s2", 2)];
    const filteredList = [summaryWithLive("s1", 3)];
    const unaffectedList = [summaryWithLive("s2", 2)];
    const detail1 = detailWithLive("s1");
    const detail2 = detailWithLive("s2");
    const projects = [{ id: "p1" }] as ProjectSummary[];

    const observers = [
      new QueryObserver(qc, {
        queryKey: queryKeys.sessions(ALL_SESSIONS),
        queryFn: async () => {
          rpcs.listSessions++;
          return allList;
        },
      }),
      new QueryObserver(qc, {
        queryKey: queryKeys.sessions(filteredQuery),
        queryFn: async () => {
          rpcs.listSessions++;
          return filteredList;
        },
      }),
      new QueryObserver(qc, {
        queryKey: queryKeys.sessions(unaffectedFilteredQuery),
        queryFn: async () => {
          rpcs.listSessions++;
          return unaffectedList;
        },
      }),
      new QueryObserver(qc, {
        queryKey: queryKeys.session("s1"),
        queryFn: async () => {
          rpcs.getSession++;
          return detail1;
        },
      }),
      new QueryObserver(qc, {
        queryKey: queryKeys.session("s2"),
        queryFn: async () => {
          rpcs.getSession++;
          return detail2;
        },
      }),
      new QueryObserver(qc, {
        queryKey: queryKeys.projects,
        queryFn: async () => {
          rpcs.listProjects++;
          return projects;
        },
      }),
    ];
    const stops = observers.map((o) => o.subscribe(() => {}));
    await vi.advanceTimersByTimeAsync(10);

    // Baseline: initial load populated all 6 active queries.
    // Prior to in-place patching, a single LiveChanged event invalidated every session list (3 listSessions),
    // the project list (1 listProjects), and every open session detail (2 getSession) = 6 RPC calls per flip.
    const baselineRpcPerLiveChanged = 3 + 1 + 2;
    expect(rpcs).toEqual({ listSessions: 3, listProjects: 1, getSession: 2 });

    const beforeAll = qc.getQueryData<SessionSummary[]>(queryKeys.sessions(ALL_SESSIONS));
    const beforeUnaffectedList = qc.getQueryData<SessionSummary[]>(queryKeys.sessions(unaffectedFilteredQuery));
    const beforeDetail2 = qc.getQueryData<SessionDetail>(queryKeys.session("s2"));
    const beforeProjects = qc.getQueryData<ProjectSummary[]>(queryKeys.projects);

    const busy = liveState("busy", { rawStatus: "running", pid: 101 });
    emitLive({
      live: [
        { sessionId: "s1", state: busy },
        { sessionId: "unindexed-live", state: liveState("idle", { pid: 202 }) },
      ],
    });
    // Advance well past LIST_THROTTLE_MS to catch any delayed full invalidation.
    await vi.advanceTimersByTimeAsync(2000);

    // Post-fix RPC counts per LiveChanged event must be zero (down from baselineRpcPerLiveChanged = 6).
    const postFixRpcs = {
      listSessions: rpcs.listSessions - 3,
      listProjects: rpcs.listProjects - 1,
      getSession: rpcs.getSession - 2,
    };
    const totalPostFixRpcs = postFixRpcs.listSessions + postFixRpcs.listProjects + postFixRpcs.getSession;
    expect(totalPostFixRpcs).toBeLessThan(baselineRpcPerLiveChanged);
    expect(postFixRpcs).toEqual({ listSessions: 0, listProjects: 0, getSession: 0 });

    // Affected caches updated in place, without inserting synthetic rows for unindexed sessions.
    const afterAll = qc.getQueryData<SessionSummary[]>(queryKeys.sessions(ALL_SESSIONS));
    expect(ids(afterAll)).toEqual(["s1", "s2"]);
    expect(afterAll?.[0]?.live).toEqual(busy);
    expect(afterAll?.[1]).toBe(beforeAll?.[1]);

    const afterFiltered = qc.getQueryData<SessionSummary[]>(queryKeys.sessions(filteredQuery));
    expect(afterFiltered?.[0]?.live).toEqual(busy);

    const afterDetail1 = qc.getQueryData<SessionDetail>(queryKeys.session("s1"));
    expect(afterDetail1?.summary.live).toEqual(busy);

    // Unaffected filtered list, unaffected session detail, and projects keep their exact cached references.
    expect(qc.getQueryData(queryKeys.sessions(unaffectedFilteredQuery))).toBe(beforeUnaffectedList);
    expect(qc.getQueryData(queryKeys.session("s2"))).toBe(beforeDetail2);
    expect(qc.getQueryData(queryKeys.projects)).toBe(beforeProjects);

    // Clearing live state removes live badge without RPCs.
    emitLive({ live: [] });
    await vi.advanceTimersByTimeAsync(2000);
    expect(qc.getQueryData<SessionSummary[]>(queryKeys.sessions(ALL_SESSIONS))?.[0]?.live).toBeNull();
    expect(qc.getQueryData<SessionDetail>(queryKeys.session("s1"))?.summary.live).toBeNull();
    expect(rpcs).toEqual({ listSessions: 3, listProjects: 1, getSession: 2 });

    stops.forEach((s) => s());
    unsubscribe();
  } finally {
    vi.useRealTimers();
  }
});

it("LiveChanged arriving while createListPatcher awaits getSessionSummaries applies both updates in order", async () => {
  vi.useFakeTimers();
  try {
    const qc = new QueryClient();
    const key = queryKeys.sessions(ALL_SESSIONS);
    qc.setQueryData(key, [summaryWithLive("a", 2), summaryWithLive("b", 1)]);

    const summaryFetches: ((got: SessionSummary[]) => void)[] = [];
    const { backend, emitLive, emitSessions } = createMockBackend(
      () => new Promise<SessionSummary[]>((done) => summaryFetches.push(done)),
    );
    const unsubscribe = subscribeBackendEvents(qc, backend);
    await vi.advanceTimersByTimeAsync(0);

    // Trigger an incremental SessionsChanged patch for "b".
    emitSessions({ changed: ["b"], removed: [], projectsChanged: false });
    await vi.advanceTimersByTimeAsync(5);
    expect(summaryFetches).toHaveLength(1);

    // While getSessionSummaries(["b"]) is in flight, LiveChanged arrives updating "a" and "b".
    const waiting = liveState("waiting", { waitingFor: "permission prompt", pid: 55 });
    const busy = liveState("busy", { pid: 56 });
    emitLive({
      live: [
        { sessionId: "a", state: waiting },
        { sessionId: "b", state: busy },
      ],
    });

    // Resolve getSessionSummaries with newer lastActiveMs for "b" (but stale live: null).
    summaryFetches[0]!([summaryWithLive("b", 10, null)]);
    await vi.advanceTimersByTimeAsync(10);

    const list = qc.getQueryData<SessionSummary[]>(key);
    // Both updates applied: "b" moved to top from SessionsChanged, and both "b" and "a" have fresh live state.
    expect(ids(list)).toEqual(["b", "a"]);
    expect(list?.[0]?.lastActiveMs).toBe(10);
    expect(list?.[0]?.live).toEqual(busy);
    expect(list?.[1]?.live).toEqual(waiting);

    unsubscribe();
  } finally {
    vi.useRealTimers();
  }
});

it("LiveChanged triggers a follow-up read only for queries that are currently fetching", async () => {
  vi.useFakeTimers();
  try {
    const qc = new QueryClient();
    const { backend, emitLive } = createMockBackend();
    const unsubscribe = subscribeBackendEvents(qc, backend);
    await vi.advanceTimersByTimeAsync(0);

    const filteredQuery: SessionQuery = {
      projectIds: ["p1"],
      sort: "lastActive",
      descending: true,
      timeRange: null,
      drill: null,
    };

    const allReads: ((list: SessionSummary[]) => void)[] = [];
    const filteredReads: ((list: SessionSummary[]) => void)[] = [];
    const detailReads: ((detail: SessionDetail) => void)[] = [];
    let idleDetailReads = 0;

    const oAll = new QueryObserver(qc, {
      queryKey: queryKeys.sessions(ALL_SESSIONS),
      queryFn: () => new Promise<SessionSummary[]>((done) => allReads.push(done)),
    });
    const oFiltered = new QueryObserver(qc, {
      queryKey: queryKeys.sessions(filteredQuery),
      queryFn: () => new Promise<SessionSummary[]>((done) => filteredReads.push(done)),
    });
    const oDetailFetching = new QueryObserver(qc, {
      queryKey: queryKeys.session("s1"),
      queryFn: () => new Promise<SessionDetail>((done) => detailReads.push(done)),
    });
    const oDetailIdle = new QueryObserver(qc, {
      queryKey: queryKeys.session("s2"),
      queryFn: async () => {
        idleDetailReads++;
        return detailWithLive("s2");
      },
    });

    const stops = [
      oAll.subscribe(() => {}),
      oFiltered.subscribe(() => {}),
      oDetailFetching.subscribe(() => {}),
      oDetailIdle.subscribe(() => {}),
    ];
    await vi.advanceTimersByTimeAsync(10);

    // Three queries are actively fetching; s2 detail is already settled and idle.
    expect(allReads).toHaveLength(1);
    expect(filteredReads).toHaveLength(1);
    expect(detailReads).toHaveLength(1);
    expect(idleDetailReads).toBe(1);

    const busy = liveState("busy", { pid: 77 });
    emitLive({
      live: [
        { sessionId: "s1", state: busy },
        { sessionId: "s2", state: busy },
      ],
    });

    // Idle detail patched in place with no extra fetch.
    expect(qc.getQueryData<SessionDetail>(queryKeys.session("s2"))?.summary.live).toEqual(busy);
    expect(idleDetailReads).toBe(1);

    // In-flight reads are not restarted mid-flight; once each finishes, a follow-up read runs.
    expect(allReads).toHaveLength(1);
    expect(filteredReads).toHaveLength(1);
    expect(detailReads).toHaveLength(1);

    allReads[0]!([summaryWithLive("s1", 1, null)]);
    filteredReads[0]!([summaryWithLive("s1", 1, null)]);
    detailReads[0]!(detailWithLive("s1", null));
    await vi.advanceTimersByTimeAsync(10);

    expect(allReads).toHaveLength(2);
    expect(filteredReads).toHaveLength(2);
    expect(detailReads).toHaveLength(2);
    expect(idleDetailReads).toBe(1);

    allReads[1]!([summaryWithLive("s1", 1, busy)]);
    filteredReads[1]!([summaryWithLive("s1", 1, busy)]);
    detailReads[1]!(detailWithLive("s1", busy));
    await vi.advanceTimersByTimeAsync(10);

    expect(oAll.getCurrentResult().data?.[0]?.live).toEqual(busy);
    expect(oFiltered.getCurrentResult().data?.[0]?.live).toEqual(busy);
    expect(oDetailFetching.getCurrentResult().data?.summary.live).toEqual(busy);

    stops.forEach((s) => s());
    unsubscribe();
  } finally {
    vi.useRealTimers();
  }
});
