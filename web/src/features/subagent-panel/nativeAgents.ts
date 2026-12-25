// The haa Workers and working Subagents of the Session on the iPhone app's Transcript page: the page has what tells them
// (the transcript, haa's list), the app draws the list above its input card.
import { useEffect, useMemo, useRef } from "react";
import { askAppAgents, useNativeConnect } from "@/features/connect";
import { useOwnWorkers } from "@/features/haa";
import { sortWorkers } from "@/features/haa/view";
import { useSessionLive } from "@/features/transcript/nodes/Agents";
import { useCurrentTranscript } from "@/queries";
import { activeRuns } from "./activeRuns";
import { runRow, workerRow } from "./agentRows";

/** Tells the app the list of `sessionId` whenever it changes (null: a page that shows no Session's main conversation). */
export function useNativeAgents(sessionId: string | null) {
  const inApp = useNativeConnect((s) => s.c != null);
  const tasks = useNativeConnect((s) => s.c?.tasks ?? null);
  const { data } = useCurrentTranscript();
  const live = useSessionLive(sessionId);
  const workers = useOwnWorkers(sessionId);
  const agents = useMemo(() => {
    const shown = data && data.sessionId === sessionId && data.scope.kind === "main" ? data : null;
    const runs = shown ? activeRuns(shown, live, tasks ?? undefined) : [];
    return JSON.stringify([
      ...runs.map((r) => runRow(r, shown!.subagents)),
      ...sortWorkers(workers, Date.now()).map(workerRow),
    ]);
  }, [data, sessionId, live, tasks, workers]);
  // The Session told about: the app starts each with an empty list, which need not be said.
  const told = useRef<string | null>(null);
  useEffect(() => {
    if (!inApp || !sessionId || (agents === "[]" && told.current !== sessionId)) return;
    told.current = sessionId;
    askAppAgents(sessionId, JSON.parse(agents));
  }, [inApp, sessionId, agents]);
}
