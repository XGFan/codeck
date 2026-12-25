import { useEffect, useRef } from "react";
import { useQueryClient } from "@tanstack/react-query";
import type { HaaWorker } from "@/ipc/protocol/haa";
import { queryKeys } from "@/queries";
import { useHaa } from "./store";
import { isActiveWorker } from "./view";

export { HaaBar } from "./HaaBar";
export { useHaa } from "./store";

/** haa Worker status is desktop only: not on the daemon's pages (`VITE_IPC=remote`). */
export const haaAvailable = import.meta.env.VITE_IPC !== "remote";

/** Runs the desktop haa watch while `wanted`: the open Session is Live or connected. Mount once. */
export function HaaRoot({ wanted }: { wanted: boolean }) {
  const start = useHaa((s) => s.start);
  const setWanted = useHaa((s) => s.setWanted);
  useEffect(() => start(), [start]);
  useEffect(() => setWanted(wanted), [wanted, setWanted]);
  return null;
}

export const NONE: readonly HaaWorker[] = [];

function sameWorker(a: HaaWorker, b: HaaWorker): boolean {
  return (
    a === b ||
    (a.id === b.id &&
      a.owner === b.owner &&
      a.name === b.name &&
      a.state === b.state &&
      a.agent === b.agent &&
      a.model === b.model &&
      a.cwd === b.cwd &&
      a.tasks === b.tasks &&
      a.cost === b.cost &&
      a.tokens === b.tokens &&
      a.ctx === b.ctx &&
      a.lastActive === b.lastActive &&
      a.task === b.task &&
      a.title === b.title &&
      a.activity === b.activity &&
      a.startedAt === b.startedAt &&
      a.pending === b.pending &&
      a.sessionId === b.sessionId)
  );
}

function sameWorkers(a: readonly HaaWorker[], b: readonly HaaWorker[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (!sameWorker(a[i]!, b[i]!)) return false;
  return true;
}

/** Filters `workers` to those owned by `owner`, keeping `prev` while unchanged and returning `NONE` when empty. */
export function selectOwnWorkers(
  workers: readonly HaaWorker[],
  owner: string | null,
  prev: readonly HaaWorker[],
): readonly HaaWorker[] {
  if (!owner) return NONE;
  let next: HaaWorker[] | null = null;
  for (const w of workers) {
    if (w.owner !== owner) continue;
    (next ??= []).push(w);
  }
  if (!next) return NONE;
  return sameWorkers(prev, next) ? prev : next;
}

/** The Workers `owner` dispatched, as `haa ls` reports them now (none off the desktop); the same array while unchanged. */
export function useOwnWorkers(owner: string | null): readonly HaaWorker[] {
  const prev = useRef<readonly HaaWorker[]>(NONE);
  return useHaa((s) => {
    const next = selectOwnWorkers(s.workers, owner, prev.current);
    prev.current = next;
    return next;
  });
}

// haa writes a Task's record as its Worker stops working; the list may report the stop a moment before.
const REREAD_MS = [500, 3000];

/**
 * When a Worker of `owner` stops working (a Task ended), reads the Session's details again: they carry haa's
 * records of its Tasks, which nothing else reports changed.
 */
export function useReadTaskEnds(owner: string | null) {
  const qc = useQueryClient();
  // Each Task at work, by its Worker and start: one that is gone has ended, even when its Worker started the next.
  const working = useHaa((s) =>
    owner
      ? s.workers
          .filter((w) => w.owner === owner && isActiveWorker(w))
          .map((w) => `${w.id}@${w.startedAt ?? ""}`)
          .join(",")
      : "",
  );
  const before = useRef(working);
  const timers = useRef<Array<ReturnType<typeof setTimeout>>>([]);
  useEffect(() => () => timers.current.forEach(clearTimeout), []);
  useEffect(() => {
    const was = before.current.split(",").filter(Boolean);
    before.current = working;
    const now = new Set(working.split(",").filter(Boolean));
    if (!owner || !was.some((k) => !now.has(k))) return;
    for (const ms of REREAD_MS)
      timers.current.push(setTimeout(() => void qc.invalidateQueries({ queryKey: queryKeys.session(owner) }), ms));
  }, [working, owner, qc]);
}
