// Rewind and Fork on the iPhone app's Transcript page (transcript.html in a WKWebView). The page holds no Connect: the
// app tells it what the buttons under a prompt show (`window.codeckPage.setConnect`), and a button hands its prompt
// to the app, which asks and acts natively.
import { create } from "zustand";
import { useUi } from "@/state/ui";
import type { Task } from "@/ipc/protocol/ccrpc";
import type { CodeCall, PendingText } from "./conn";
import type { SentPrompt } from "./sentPrompt";

/** The app's Connect of the Session on the page, as much as the buttons need. */
export interface NativeConnect {
  /** A Connect that takes commands drives the Session: its Main Line prompts offer 「回退」. */
  connected: boolean;
  /** Idle, so a rewind can start. */
  idle: boolean;
  /** The prompt whose confirm page a `rewind` is opening. */
  rewinding: string | null;
  /** The prompt the conversation was rewound to. */
  rewound: { uuid: string; withCode: boolean } | null;
  /** A Fork can start (the Session's directory is known and there, ccrpc works). */
  canFork: boolean;
  /** A Fork of this Session is on its way. */
  forking: boolean;
  /** Code Mode: the calls the running code made that the transcript does not have yet (the Host folds them). */
  codeCalls: CodeCall[];
  /** The main line's text the terminal showed before the transcript had it (the Host folds it). */
  pendingTexts: PendingText[];
  /** ccrpc's background tasks, which tell the Subagents at work; null when not connected. */
  tasks: Task[] | null;
  /** Working: the progress line at the transcript's end, as on the desktop. */
  busy: boolean;
  /** What it is doing (Claude Code's spinner line), while busy. */
  progress: string | null;
  /** Connected and not in the index yet: its transcript appears with the first prompt. */
  unindexed: boolean;
  /** 「显示系统消息」. */
  showHidden: boolean;
  /** A prompt just sent, until the page says the transcript has it (`promptShown`). */
  pending: SentPrompt | null;
}

// No `window` where the unit tests load this module.
const app = () => (typeof window === "undefined" ? undefined : window.webkit?.messageHandlers?.codeck);

const NONE: NativeConnect = {
  connected: false,
  idle: false,
  rewinding: null,
  rewound: null,
  canFork: false,
  forking: false,
  codeCalls: [],
  pendingTexts: [],
  tasks: null,
  busy: false,
  progress: null,
  unindexed: false,
  showHidden: false,
  pending: null,
};

/** `c` is null outside the app. */
export const useNativeConnect = create<{ c: NativeConnect | null }>(() => ({ c: app() ? NONE : null }));

/** Before the page tells the app it is ready. */
export function installNativeConnect() {
  if (!app()) return;
  const page = (window.codeckPage ??= {} as NonNullable<Window["codeckPage"]>);
  page.setConnect = (value) => {
    const c = { ...NONE, ...(value as Partial<NativeConnect>) };
    useNativeConnect.setState({ c });
    if (useUi.getState().showHidden !== c.showHidden) useUi.getState().setShowHidden(c.showHidden);
  };
}

/** 「回退」 or 「Fork」 was tapped under the prompt `nodeId`, or the prompt just sent shows in the transcript. */
export const askApp = (type: "rewind" | "fork" | "promptShown", nodeId: string) => app()?.postMessage({ type, nodeId });

/** Opens a Subagent Run (the last of `stack`, inside the ones that launched it) as a page of the app's. */
export const openAgentInApp = (stack: string[], title: string) =>
  app()?.postMessage({ type: "openAgent", stack, title });

/** The haa Workers and Subagents of `sessionId` (`nativeAgents.ts`), all of them each time. */
export const askAppAgents = (sessionId: string, agents: unknown[]) =>
  app()?.postMessage({ type: "agents", sessionId, agents });

/** A button under a prompt on the phone: always shown (nothing hovers), tall enough for a finger. */
export const NATIVE_ACTION =
  "flex h-[30px] items-center gap-1 rounded-md px-2 text-[13px] text-secondary active:bg-selection disabled:opacity-40";
