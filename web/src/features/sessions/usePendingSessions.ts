import { useMemo, useRef } from "react";
import { useConnect } from "@/features/connect";
import type { ProjectSummary, SessionSummary } from "@/ipc/bindings";
import { forkingSessions, NO_PENDING, pendingSessions, stablePending, type PendingSession } from "./pending";

/**
 * Pending (unindexed) `ccrpc ls` Sessions with a reference stabilized by structural equality.
 * Keeps the `known` Session ID set memoized separately from `ls` so unrelated `ccrpc ls` status/title ticks
 * neither rebuild the `Set` nor invalidate downstream sidebar memos.
 */
export function usePendingSessions(
  sessions: SessionSummary[] | undefined,
  projectIds: string[],
  drill: boolean,
  projects: ProjectSummary[],
  enabled = true,
): PendingSession[] {
  const ls = useConnect((s) => s.ls);
  const forking = useConnect((s) => s.forking);
  const known = useMemo<ReadonlySet<string> | null>(() => {
    if (!enabled || !sessions) return null;
    // A Fork under way has no placeholder row: it shows once done (and indexed).
    const set = new Set<string>();
    for (const s of sessions) set.add(s.id);
    for (const id of forkingSessions(forking)) set.add(id);
    return set;
  }, [enabled, sessions, forking]);
  const prevRef = useRef<PendingSession[]>(NO_PENDING);
  return useMemo(() => {
    const next = enabled ? pendingSessions(ls, known, { projectIds, drill }, projects) : NO_PENDING;
    const stable = stablePending(prevRef.current, next);
    prevRef.current = stable;
    return stable;
  }, [enabled, ls, known, projectIds, drill, projects]);
}
