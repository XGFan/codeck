import type { IndexStatus } from "@/ipc/bindings";
import { type QueryClient, useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { api } from "@/ipc";
import { useUi } from "@/state/ui";
import { queryKeys } from "./hooks";

const FOLLOW_THROTTLE_MS = 1000;
const LIST_THROTTLE_MS = 1000;
const STATS_THROTTLE_MS = 10_000;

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

/** Trailing-edge throttle per session so live appends refetch the transcript at most once per second. */
export function createFollower(qc: QueryClient) {
  const last = new Map<string, number>();
  const timers = new Map<string, ReturnType<typeof setTimeout>>();
  const refetch = (id: string) => {
    last.set(id, Date.now());
    const queryKey = ["transcript", id];
    // The first read is not started over: one under way may miss this change, so read again after it.
    const first = qc.isFetching({ queryKey, predicate: (q) => q.state.data === undefined }) > 0;
    const read = qc.invalidateQueries({ queryKey });
    if (first) void read.then(() => qc.invalidateQueries({ queryKey }));
    void qc.invalidateQueries({ queryKey: ["find", id] });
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

/** Subscribes to the backend events once; mount near the root. */
export function useBackendEvents() {
  const qc = useQueryClient();
  useEffect(() => {
    const follower = createFollower(qc);
    const searchRefresh = createSearchRefresh(qc);
    // Stats aggregate every Session; live appends would recompute them about once per second otherwise.
    const stats = createThrottle(() => void qc.invalidateQueries({ queryKey: ["stats"] }), STATS_THROTTLE_MS);
    // While Claude writes, changes arrive a few times a second; each list refetch reads the process
    // files and queries the index.
    const lists = createThrottle(() => {
      void qc.invalidateQueries({ queryKey: queryKeys.sessions() });
      void qc.invalidateQueries({ queryKey: queryKeys.projects });
    }, LIST_THROTTLE_MS);
    const unlisten: Array<() => void> = [];
    let disposed = false;
    const keep = (p: Promise<() => void>) => void p.then((fn) => (disposed ? fn() : unlisten.push(fn)));

    keep(
      api.onSessionsChanged((p) => {
        lists.run();
        stats.run();
        for (const id of p.changed) {
          void qc.invalidateQueries({ queryKey: queryKeys.session(id) });
          follower.follow(id);
        }
        for (const id of p.removed) {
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
      api.onWorkerFilesChanged((ids) => {
        for (const id of ids) {
          follower.follow(id);
          void qc.invalidateQueries({ queryKey: ["toolDetail", id] });
        }
      }),
    );
    keep(
      api.onLiveChanged(() => {
        lists.run();
        void qc.invalidateQueries({ queryKey: ["session"] });
      }),
    );
    keep(
      api.onPricesChanged(() => {
        void qc.invalidateQueries({ queryKey: queryKeys.sessions() });
        void qc.invalidateQueries({ queryKey: ["session"] });
        void qc.invalidateQueries({ queryKey: ["stats"] });
      }),
    );
    keep(api.onIndexStatus(searchRefresh.status));

    return () => {
      disposed = true;
      follower.dispose();
      searchRefresh.dispose();
      stats.dispose();
      lists.dispose();
      unlisten.forEach((fn) => fn());
    };
  }, [qc]);
}
