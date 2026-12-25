import type { LsEntry } from "@/ipc/protocol/ccrpc";
import type { ProjectSummary } from "@/ipc/bindings";

/** A Session in `ccrpc ls` that is not in the index yet (no transcript before its first prompt): a placeholder row. */
export interface PendingSession {
  id: string;
  cwd: string | null;
  status: "busy" | "waiting" | "idle";
}

/** The Sessions of Forks under way (`useConnect`'s `forking`): no placeholder rows for them. */
export const forkingSessions = (forking: Record<string, { sessionId: string | null }>) =>
  Object.values(forking).flatMap((f) => (f.sessionId ? [f.sessionId] : []));

/** The Project a cwd is in: the deepest Project whose path is the cwd or one of its parents. */
export function projectOfCwd(cwd: string | null, projects: ProjectSummary[]): string | null {
  if (!cwd) return null;
  let best: ProjectSummary | null = null;
  for (const p of projects) {
    const inside = cwd === p.path || cwd.startsWith(p.path.endsWith("/") ? p.path : `${p.path}/`);
    if (inside && (!best || p.path.length > best.path.length)) best = p;
  }
  return best?.id ?? null;
}

/** Shared empty list so callers see a stable reference when there are no pending Sessions. */
export const NO_PENDING: PendingSession[] = [];

/**
 * Keeps `prev` when `next` has the same pending Sessions in the same order (`id`, `cwd`, `status`),
 * or returns `NO_PENDING` when `next` is empty.
 */
export function stablePending(prev: PendingSession[], next: PendingSession[]): PendingSession[] {
  if (next.length === 0) return NO_PENDING;
  if (prev.length === next.length) {
    let same = true;
    for (let i = 0; i < next.length; i++) {
      const a = prev[i]!;
      const b = next[i]!;
      if (a.id !== b.id || a.cwd !== b.cwd || a.status !== b.status) {
        same = false;
        break;
      }
    }
    if (same) return prev;
  }
  return next;
}

/**
 * The placeholder rows: `ccrpc ls` entries whose Session is not in `indexed` (every indexed Session id; null while
 * unknown, then none). Under a Project filter only those whose cwd is in a filtered Project; none under a stats drill.
 */
export function pendingSessions(
  ls: LsEntry[],
  indexed: ReadonlySet<string> | null,
  filter: { projectIds: string[]; drill: boolean },
  projects: ProjectSummary[],
): PendingSession[] {
  if (!indexed || filter.drill) return NO_PENDING;
  let out: PendingSession[] | null = null;
  let seen: Set<string> | null = null;
  for (const e of ls) {
    const id = e.session_id;
    if (!id || indexed.has(id) || seen?.has(id)) continue;
    if (filter.projectIds.length > 0) {
      const p = projectOfCwd(e.cwd, projects);
      if (!p || !filter.projectIds.includes(p)) continue;
    }
    (seen ??= new Set()).add(id);
    (out ??= []).push({
      id,
      cwd: e.cwd,
      status: e.status === "busy" ? "busy" : e.status === "waiting" ? "waiting" : "idle",
    });
  }
  return out ?? NO_PENDING;
}
