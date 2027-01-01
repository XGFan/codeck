import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef } from "react";
import { installNativeConnect, openAgentInApp, useNativeConnect } from "@/features/connect";
import { NativeFind } from "@/features/find/NativeFind";
import { HaaRoot } from "@/features/haa";
import { goTo } from "@/features/outline";
import { SubagentPanel } from "@/features/subagent-panel";
import { crumbLabel, workerLabel } from "@/features/subagent-panel/labels";
import { useNativeAgents } from "@/features/subagent-panel/nativeAgents";
import { TranscriptView } from "@/features/transcript";
import { useReading } from "@/features/transcript/reading";
import { api } from "@/ipc";
import type { RemoteApi } from "@/ipc/remote";
import { useSession, useTranscript } from "@/queries";
import { MAIN_SCOPE, parseWorkerPanelId, useUi } from "@/state/ui";

const tellApp = (message: unknown) => window.webkit?.messageHandlers?.codeck?.postMessage(message);

/**
 * The iPhone app's read-only Transcript (WKWebView): only the conversation; Connect and the composer are native.
 * The Session is in its address, or comes later from the app, which keeps a page loaded for the next one
 * (`codeckPage.open`). With `agent`s (one for each level of nesting) it shows that Subagent Run instead, or the haa
 * Worker's conversation (a `panelStack` entry either way).
 */
export default function TranscriptPage() {
  const qc = useQueryClient();
  const inApp = useNativeConnect((s) => s.c != null);
  const sessionId = useUi((s) => s.sessionId);
  const inPanel = useUi((s) => s.panelStack.length > 0);
  const worker = useUi((s) => parseWorkerPanelId(s.panelStack.at(-1)));
  const branchChoices = useUi((s) => s.branchChoices);
  const includeHidden = useUi((s) => s.showHidden);
  // A Worker's conversation does without the main one.
  const shownId = worker ?? sessionId;
  const { data, error } = useTranscript(
    shownId ? { sessionId: shownId, scope: MAIN_SCOPE, branchChoices, includeHidden } : null,
  );
  const { data: detail } = useSession(sessionId);
  useNativeAgents(inPanel ? null : sessionId);
  const titleOf = useRef((id: string) => id);
  titleOf.current = (id) => {
    const opened = parseWorkerPanelId(id);
    if (opened) return workerLabel(detail?.haaTasks.find((t) => t.sessionId === opened)?.worker);
    // Every run is listed with the main conversation, nested ones too.
    return crumbLabel(
      data?.subagents.find((r) => r.agentId === id),
      id,
    );
  };
  const agents = useRef<string[]>([]);

  // The event socket does not replay: whatever is shown is refetched after every (re)connect.
  useEffect(() => (api as Partial<RemoteApi>).onResync?.(() => void qc.invalidateQueries()), [qc]);

  useEffect(() => {
    const open = (id: string | null, stack: string[]) => {
      agents.current = stack;
      useUi.getState().selectSession(id);
      useUi.getState().setPanelStack(stack);
    };
    const params = new URLSearchParams(window.location.search);
    open(params.get("sessionId"), params.getAll("agent"));
    installNativeConnect();
    if (window.codeckPage) {
      window.codeckPage.open = open;
      window.codeckPage.turns = () => {
        const { turns, current } = useReading.getState();
        return { turns, current };
      };
      window.codeckPage.goToTurn = (nodeId) => {
        const turn = useReading.getState().turns.find((t) => t.nodeId === nodeId);
        if (turn) goTo(turn);
      };
    }
    // Signal ready only after subscriptions (including onResync) and setConnect are installed.
    tellApp({ type: "ready" });
    if (!useNativeConnect.getState().c) return;
    // In the app each Subagent Run is a page of its own: this one stays on what it shows.
    return useUi.subscribe((s) => {
      const stack = s.panelStack;
      const shown = agents.current;
      if (stack === shown) return;
      s.setPanelStack(shown);
      const id = stack.at(-1);
      if (id && id !== shown.at(-1)) openAgentInApp(stack, titleOf.current(id));
    });
  }, []);

  // The app shows the page once there is something to see: drawn, its rows measured.
  const settled = sessionId != null && (data?.sessionId === shownId || error != null);
  useEffect(() => {
    if (!settled) return;
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => tellApp({ type: "content", sessionId }));
    });
    return () => cancelAnimationFrame(frame);
  }, [settled, sessionId]);

  return (
    <div
      data-testid="transcript-page"
      data-app={inApp || undefined}
      className="transcript-page flex h-full min-h-0 flex-col bg-ground"
    >
      <NativeFind />
      <HaaRoot wanted={detail?.summary.live != null} />
      {inPanel ? <SubagentPanel inline /> : <TranscriptView />}
    </div>
  );
}
