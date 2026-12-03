import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { installNativeConnect, openAgentInApp, useNativeConnect } from "@/features/connect";
import { crumbLabel, SubagentPanel } from "@/features/subagent-panel";
import { TranscriptView } from "@/features/transcript";
import { api } from "@/ipc";
import type { RemoteApi } from "@/ipc/remote";
import { useCurrentTranscript } from "@/queries";
import { useUi } from "@/state/ui";

/**
 * The iPhone app's read-only Transcript (WKWebView): only the conversation; Connect and the composer are native.
 * With `agent` in its address (one for each level of nesting) it shows that Subagent Run instead.
 */
export default function TranscriptPage() {
  const qc = useQueryClient();
  const [params] = useState(() => new URLSearchParams(window.location.search));
  const inApp = useNativeConnect((s) => s.c != null);
  const inPanel = useUi((s) => s.panelStack.length > 0);
  // Every run is listed with the main conversation, nested ones too.
  const { data } = useCurrentTranscript();
  const runs = useRef(data?.subagents);
  runs.current = data?.subagents;

  // The event socket does not replay: whatever is shown is refetched after every (re)connect.
  useEffect(() => (api as Partial<RemoteApi>).onResync?.(() => void qc.invalidateQueries()), [qc]);

  useEffect(() => {
    const agents = params.getAll("agent");
    useUi.getState().selectSession(params.get("sessionId"));
    useUi.getState().setPanelStack(agents);
    installNativeConnect();
    // Signal ready only after subscriptions (including onResync) and setConnect are installed.
    window.webkit?.messageHandlers?.codeck?.postMessage({ type: "ready" });
    if (!useNativeConnect.getState().c) return;
    // In the app each Subagent Run is a page of its own: this one stays on what it shows.
    return useUi.subscribe((s) => {
      const stack = s.panelStack;
      if (stack === agents) return;
      s.setPanelStack(agents);
      const id = stack.at(-1);
      if (id && id !== agents.at(-1)) {
        const run = runs.current?.find((r) => r.agentId === id);
        openAgentInApp(stack, crumbLabel(run, id));
      }
    });
  }, [params]);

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
