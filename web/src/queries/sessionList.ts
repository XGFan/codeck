import type { LiveState, SessionDetail, SessionSummary } from "@/ipc/bindings";

/**
 * The unfiltered list (newest first) with the Sessions `asked` read again as `got`: one asked but not got is
 * no longer listed (superseded, empty or gone), and so is one `removed`. Ordered as the Host orders it: by last
 * activity, then by id, both descending.
 */
export function patchSessionList(
  list: SessionSummary[],
  asked: string[],
  got: SessionSummary[],
  removed: string[],
): SessionSummary[] {
  const out = new Set([...asked, ...removed]);
  return list
    .filter((s) => !out.has(s.id))
    .concat(got)
    .sort((a, b) => b.lastActiveMs - a.lastActiveMs || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0));
}

function sameLiveState(a: LiveState | null, b: LiveState | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.status === b.status && a.rawStatus === b.rawStatus && a.waitingFor === b.waitingFor && a.pid === b.pid;
}

/**
 * Updates `live` across a cached Session list from a `LiveChanged` snapshot, preserving references for unchanged
 * items and returning `list` itself when nothing changed. Never inserts rows for Sessions absent from `list`.
 */
export function patchSessionListLive(
  list: SessionSummary[],
  liveById: ReadonlyMap<string, LiveState>,
): SessionSummary[] {
  let changed = false;
  const next = list.map((s) => {
    const live = liveById.get(s.id) ?? null;
    if (sameLiveState(s.live, live)) return s;
    changed = true;
    return { ...s, live };
  });
  return changed ? next : list;
}

/** Updates `summary.live` on a cached SessionDetail from a `LiveChanged` snapshot, preserving reference if unchanged. */
export function patchSessionDetailLive(detail: SessionDetail, liveById: ReadonlyMap<string, LiveState>): SessionDetail {
  const live = liveById.get(detail.summary.id) ?? null;
  if (sameLiveState(detail.summary.live, live)) return detail;
  return { ...detail, summary: { ...detail.summary, live } };
}
