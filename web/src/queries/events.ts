import type { IndexStatus, LiveState, SessionDetail, SessionSummary } from "@/ipc/bindings";
import type { Api } from "@/ipc/api";
import { hashKey, type QueryClient, type QueryFilters, useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { api } from "@/ipc";
import { useUi } from "@/state/ui";
import { ALL_SESSIONS, queryKeys } from "./hooks";
import { patchSessionDetailLive, patchSessionList, patchSessionListLive } from "./sessionList";

const FOLLOW_THROTTLE_MS = 200;
const LIST_THROTTLE_MS = 1000;
const STATS_THROTTLE_MS = 10_000;
/** More changed Sessions than this at once (a rescan, a rebuild): the list is read again in full. */
const PATCH_MAX = 50;

/** Leading + trailing throttle: runs `fn` at once, then at most once per `ms`. */
function createThrottle(fn: () => void, ms: number) {
  let last = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const fire = () => {
    timer = null;
    last = Date.now();
    fn();
  };
  return {
    run() {
      if (timer) return;
      const wait = last + ms - Date.now();
      if (wait <= 0) fire();
      else timer = setTimeout(fire, wait);
    },
    dispose() {
      if (timer) clearTimeout(timer);
      timer = null;
    },
  };
}

/**
 * Reads the matching queries again. One under way is not started over (a first read never is, and on a slow link a
 * restarted one would never finish while Claude writes); it may predate the change, so it is read again once it is in.
 */
function readAgain(qc: QueryClient, filters: QueryFilters) {
  const busy = qc.isFetching(filters) > 0;
  const read = qc.invalidateQueries(filters, { cancelRefetch: false });
  if (busy) void read.then(() => qc.invalidateQueries(filters, { cancelRefetch: false }));
}

/** Trailing-edge throttle per session so live appends refetch the transcript at most once per `FOLLOW_THROTTLE_MS`. */
export function createFollower(qc: QueryClient) {
  const last = new Map<string, number>();
  const timers = new Map<string, ReturnType<typeof setTimeout>>();
  const refetch = (id: string) => {
    last.set(id, Date.now());
    readAgain(qc, { queryKey: ["transcript", id] });
    readAgain(qc, { queryKey: ["find", id] });
  };
  return {
    follow(id: string) {
      if (timers.has(id)) return;
      const wait = Math.max(0, (last.get(id) ?? 0) + FOLLOW_THROTTLE_MS - Date.now());
      timers.set(
        id,
        setTimeout(() => {
          timers.delete(id);
          refetch(id);
        }, wait),
      );
    },
    dispose() {
      timers.forEach(clearTimeout);
      timers.clear();
    },
  };
}

/**
 * Patches the unfiltered list with the Sessions that changed, one patch after another:
 * - a list being read is read again instead (that read may predate the changes);
 * - a patch whose list was read again while it waited is dropped (that read came after the changes);
 * - a failed patch reads the list again.
 */
export function createListPatcher(qc: QueryClient, fetch: (ids: string[]) => Promise<SessionSummary[]>) {
  const key = queryKeys.sessions(ALL_SESSIONS);
  let chain: Promise<void> = Promise.resolve();
  let pending = 0;
  const enqueue = (fn: () => Promise<void> | void): Promise<void> => {
    pending++;
    chain = chain.then(fn).finally(() => {
      pending--;
    });
    return chain;
  };
  const run = async (changed: string[], removed: string[]) => {
    if (qc.isFetching({ queryKey: key, exact: true }) > 0) {
      readAgain(qc, { queryKey: key, exact: true });
      return;
    }
    const before = qc.getQueryState<SessionSummary[]>(key);
    if (before?.data === undefined) return;
    try {
      const got = changed.length > 0 ? await fetch(changed) : [];
      if (qc.getQueryState(key)?.dataUpdateCount !== before.dataUpdateCount) return;
      qc.setQueryData<SessionSummary[]>(key, (old) => old && patchSessionList(old, changed, got, removed));
    } catch {
      void qc.invalidateQueries({ queryKey: key, exact: true });
    }
  };
  const runLive = (liveById: ReadonlyMap<string, LiveState>) => {
    if (qc.isFetching({ queryKey: key, exact: true }) > 0) {
      readAgain(qc, { queryKey: key, exact: true });
      return;
    }
    const old = qc.getQueryData<SessionSummary[]>(key);
    if (old === undefined) return;
    const next = patchSessionListLive(old, liveById);
    if (next !== old) qc.setQueryData<SessionSummary[]>(key, next);
  };
  return {
    patch(changed: string[], removed: string[]): Promise<void> {
      return enqueue(() => run(changed, removed));
    },
    patchLive(liveById: ReadonlyMap<string, LiveState>): Promise<void> {
      if (pending === 0) {
        runLive(liveById);
        return chain;
      }
      return enqueue(() => runLive(liveById));
    },
  };
}

/** Refresh only active searches after committed coverage, not at each scan progress event. */
export function createSearchRefresh(qc: QueryClient) {
  const queryKey = ["search"];
  const refresh = createThrottle(() => {
    const pending = new Set(
      qc
        .getQueryCache()
        .findAll({ queryKey, type: "active", fetchStatus: "fetching" })
        .map((q) => q.queryHash),
    );
    const read = qc.invalidateQueries({ queryKey }, { cancelRefetch: false });
    // An already-running read may have opened its snapshot before the commit.
    if (pending.size > 0) {
      void read.then(() =>
        qc.invalidateQueries({ queryKey, predicate: (q) => pending.has(q.queryHash) }, { cancelRefetch: false }),
      );
    }
  }, 500);
  return {
    status(status: IndexStatus) {
      const prev = qc.getQueryData<IndexStatus>(queryKeys.indexStatus);
      qc.setQueryData(queryKeys.indexStatus, status);
      if (
        (status.textReady && !prev?.textReady) ||
        (status.phase === "indexingText" && prev?.phase === "indexingText" && status.bytesDone > prev.bytesDone)
      ) {
        refresh.run();
      }
    },
    dispose: refresh.dispose,
  };
}

export type BackendEventsApi = Pick<
  Api,
  | "getSessionSummaries"
  | "onSessionsChanged"
  | "onWorkerFilesChanged"
  | "onLiveChanged"
  | "onPricesChanged"
  | "onIndexStatus"
>;

/** Subscribes `qc` to backend events; returns a cleanup function. */
export function subscribeBackendEvents(qc: QueryClient, backend: BackendEventsApi = api): () => void {
  const follower = createFollower(qc);
  const searchRefresh = createSearchRefresh(qc);
  // Stats aggregate every Session; live appends would recompute them about once per second otherwise. The Session
  // counts and last activity of the Projects move with every append too: they are read at the same pace.
  const stats = createThrottle(() => {
    void qc.invalidateQueries({ queryKey: ["stats"] });
    readAgain(qc, { queryKey: queryKeys.projects });
  }, STATS_THROTTLE_MS);
  // While Claude writes, changes arrive a few times a second. The unfiltered list (about 1 MB at a few thousand
  // Sessions) gets only the Sessions that changed; a filtered one, the Projects and a Session's details (Cost,
  // tokens) are read again, at the list's pace.
  let pending = { changed: new Set<string>(), removed: new Set<string>(), full: false };
  const patcher = createListPatcher(qc, (ids) => backend.getSessionSummaries(ids));
  const allHash = hashKey(queryKeys.sessions(ALL_SESSIONS));
  const details = new Set<string>();
  const lists = createThrottle(() => {
    const { changed, removed, full } = pending;
    pending = { changed: new Set(), removed: new Set(), full: false };
    for (const id of details) readAgain(qc, { queryKey: queryKeys.session(id) });
    details.clear();
    if (full || changed.size + removed.size > PATCH_MAX) {
      readAgain(qc, { queryKey: queryKeys.sessions() });
      readAgain(qc, { queryKey: queryKeys.projects });
      return;
    }
    readAgain(qc, { queryKey: queryKeys.sessions(), predicate: (q) => q.queryHash !== allHash });
    void patcher.patch([...changed], [...removed]);
  }, LIST_THROTTLE_MS);
  const unlisten: Array<() => void> = [];
  let disposed = false;
  const keep = (p: Promise<() => void>) => void p.then((fn) => (disposed ? fn() : unlisten.push(fn)));

  keep(
    backend.onSessionsChanged((p) => {
      for (const id of p.changed) {
        details.add(id);
        pending.changed.add(id);
        follower.follow(id);
      }
      for (const id of p.removed) {
        pending.changed.delete(id);
        pending.removed.add(id);
      }
      // A Project added, emptied or changed (its folder came or went): the whole list and the Projects are read.
      if (p.projectsChanged) pending.full = true;
      lists.run();
      stats.run();
      for (const id of p.removed) {
        details.delete(id);
        qc.removeQueries({ queryKey: queryKeys.session(id) });
        qc.removeQueries({ queryKey: ["transcript", id] });
      }
      const open = useUi.getState().sessionId;
      if (open && p.removed.includes(open)) useUi.getState().selectSession(null);
    }),
  );
  // A Worker conversation is not in the index: its file changing is the only sign (agy rewrites a step once it
  // finishes, so an expanded tool's detail is read again too).
  keep(
    backend.onWorkerFilesChanged((ids) => {
      for (const id of ids) {
        follower.follow(id);
        void qc.invalidateQueries({ queryKey: ["toolDetail", id] });
      }
    }),
  );
  // LiveChanged already carries the full Live snapshot: patch cached Session lists and details in place instead
  // of refetching lists/details/Projects. Queries currently fetching are read again once their in-flight read lands.
  keep(
    backend.onLiveChanged((payload) => {
      const liveById = new Map<string, LiveState>();
      for (const entry of payload.live) liveById.set(entry.sessionId, entry.state);

      void patcher.patchLive(liveById);

      for (const query of qc.getQueryCache().findAll({ queryKey: queryKeys.sessions() })) {
        if (query.queryHash === allHash) continue;
        if (query.state.fetchStatus === "fetching") {
          readAgain(qc, { queryKey: query.queryKey, exact: true });
          continue;
        }
        const old = query.state.data as SessionSummary[] | undefined;
        if (old === undefined) continue;
        const next = patchSessionListLive(old, liveById);
        if (next !== old) qc.setQueryData<SessionSummary[]>(query.queryKey, next);
      }

      for (const query of qc.getQueryCache().findAll({ queryKey: ["session"] })) {
        if (query.state.fetchStatus === "fetching") {
          readAgain(qc, { queryKey: query.queryKey, exact: true });
          continue;
        }
        const old = query.state.data as SessionDetail | undefined;
        if (old === undefined) continue;
        const next = patchSessionDetailLive(old, liveById);
        if (next !== old) qc.setQueryData<SessionDetail>(query.queryKey, next);
      }
    }),
  );
  keep(
    backend.onPricesChanged(() => {
      readAgain(qc, { queryKey: queryKeys.sessions() });
      readAgain(qc, { queryKey: ["session"] });
      readAgain(qc, { queryKey: ["stats"] });
    }),
  );
  keep(backend.onIndexStatus(searchRefresh.status));

  return () => {
    disposed = true;
    follower.dispose();
    searchRefresh.dispose();
    stats.dispose();
    lists.dispose();
    unlisten.forEach((fn) => fn());
  };
}

/** Subscribes to the backend events once; mount near the root. */
export function useBackendEvents() {
  const qc = useQueryClient();
  useEffect(() => subscribeBackendEvents(qc), [qc]);
}
