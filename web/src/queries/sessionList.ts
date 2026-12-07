import type { SessionSummary } from "@/ipc/bindings";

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
