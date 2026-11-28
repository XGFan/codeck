import type { QueryClient } from "@tanstack/react-query";
import { api } from "@/ipc";
import type { HaaWorkerRef, TranscriptRequest } from "@/ipc/bindings";
import { queryKeys } from "@/queries";
import { MAIN_SCOPE, useUi } from "@/state/ui";
import { launchTarget } from "@/features/transcript/haaTasks";

/** Bumped by every click: a read that finishes after a later click (or the user went elsewhere) is dropped. */
let latest = 0;

/**
 * Opens the Session that dispatched `w` where it launched it (`launchTarget` on its Main Line), scrolled to and
 * flashed like a search hit; unreadable: just the Session.
 */
export async function openWorkerLaunch(qc: QueryClient, ownerId: string, w: HaaWorkerRef): Promise<void> {
  const mine = ++latest;
  const from = useUi.getState().sessionId;
  const req: TranscriptRequest = { sessionId: ownerId, scope: MAIN_SCOPE, branchChoices: [], includeHidden: false };
  let target: ReturnType<typeof launchTarget> = null;
  try {
    const t = await qc.fetchQuery({ queryKey: queryKeys.transcript(req), queryFn: () => api.getTranscript(req) });
    target = launchTarget(t.nodes, w.startedMs);
  } catch {
    target = null;
  }
  const ui = useUi.getState();
  if (mine !== latest || ui.sessionId !== from) return;
  if (!target) {
    ui.selectSession(ownerId);
    return;
  }
  ui.jumpTo({
    sessionId: ownerId,
    scope: MAIN_SCOPE,
    branchChoices: [],
    nodeId: target.nodeId,
    toolUseId: target.toolUseId,
    agentPath: [],
    inSubagent: false,
    inAbandonedBranch: false,
    needsHidden: false,
  });
}
