import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef } from "react";
import { installNativeConnect, openAgentInApp, useNativeConnect } from "@/features/connect";
import { crumbLabel, SubagentPanel } from "@/features/subagent-panel";
import { TranscriptView } from "@/features/transcript";
import { api } from "@/ipc";
import type { RemoteApi } from "@/ipc/remote";
import { useCurrentTranscript } from "@/queries";
import { useUi } from "@/state/ui";

const tellApp = (message: unknown) => window.webkit?.messageHandlers?.codeck?.postMessage(message);

/**
 * The iPhone app's read-only Transcript (WKWebView): only the conversation; Connect and the composer are native.
 * The Session is in its address, or comes later from the app, which keeps a page loaded for the next one
 * (`codeckPage.open`). With `agent`s (one for each level of nesting) it shows that Subagent Run instead.
 */
export default function TranscriptPage() {
  const qc = useQueryClient();
  const inApp = useNativeConnect((s) => s.c != null);
  const sessionId = useUi((s) => s.sessionId);
  const inPanel = useUi((s) => s.panelStack.length > 0);
  // Every run is listed with the main conversation, nested ones too.
  const { data, error } = useCurrentTranscript();
  const runs = useRef(data?.subagents);
  runs.current = data?.subagents;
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
    if (window.codeckPage) window.codeckPage.open = open;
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
      if (id && id !== shown.at(-1)) {
        const run = runs.current?.find((r) => r.agentId === id);
        openAgentInApp(stack, crumbLabel(run, id));
      }
    });
  }, []);

  // The app shows the page once there is something to see: drawn, its rows measured.
  const settled = sessionId != null && (data?.sessionId === sessionId || error != null);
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
      {inPanel ? <SubagentPanel /> : <TranscriptView />}
    </div>
  );
}
