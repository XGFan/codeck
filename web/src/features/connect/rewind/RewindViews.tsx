// Rewind's parts outside the input area's cards: 「回退」 on the transcript's prompts, the marker over the rewound
// part, and the 「选回退点」 notice.
import { RotateCcw } from "lucide-react";
import { useEffect, useMemo, useRef } from "react";
import type { Transcript } from "@/ipc/bindings";
import { cn } from "@/lib/cn";
import { isComposingKey, popupOpen } from "@/lib/hotkeys";
import { scrollToNode } from "@/features/transcript/nodes/scroll";
import type { Row } from "@/features/transcript/grouping";
import { MAIN_SCOPE, selectOverlayOpen, useUi } from "@/state/ui";
import { withCodeCalls } from "../state/codeCalls";
import type { CodeCall, ConnState, PendingText } from "../state/conn";
import { withPendingTexts } from "../state/pendingTexts";
import { withSentPrompt } from "../state/sentPrompt";
import { askApp, NATIVE_ACTION, type NativeConnect, useNativeConnect } from "../state/native";
import { NoticeCard } from "../Notice";
import { mainLinePrompts, rewindable, rewoundLabel } from "./rewind";
import { hideNodes } from "../state/withdrawn";
import { connFor, isLive, useConnect } from "../state/store";

export interface RewindView {
  /** Prompts offering 「回退」. */
  rewindable: ReadonlySet<string>;
  /** Prompts offering 「Fork」: the Main Line's but the first, Connected or not. */
  forkable: ReadonlySet<string>;
  /** The rewound prompt's row: from it on the transcript is dimmed, under the divider `label`. */
  dimFrom: number | null;
  label: string;
}

/** The connection of the Session `sessionId` while it can be driven. */
const liveConn = (s: Parameters<typeof connFor>[0], sessionId: string | null) => {
  const c = connFor(s, sessionId);
  return c && isLive(c) && c.ready ? c : null;
};

const EMPTY_PROMPTS: ReadonlySet<string> = new Set();

function reuseSet(prev: ReadonlySet<string>, next: readonly string[]): ReadonlySet<string> {
  if (prev.size === next.length) {
    let same = true;
    for (const id of next) {
      if (!prev.has(id)) {
        same = false;
        break;
      }
    }
    if (same) return prev;
  }
  return next.length === 0 ? EMPTY_PROMPTS : new Set(next);
}

/**
 * Rewind and Fork in the main transcript (`transcript` null elsewhere): the Main Line prompts offering 「Fork」, and while
 * Connected those offering 「回退」 and the rewound part. Entering 「选回退点」 scrolls to the last prompt; the marker goes once its prompt is no
 * longer on the indexed Main Line (the next prompt forked).
 */
export function useRewindView(transcript: Transcript | null, rows: Row[]): RewindView | null {
  const sessionId = transcript?.sessionId ?? null;
  const conn = useConnect((s) => liveConn(s, sessionId)?.conn ?? null);
  const own = useConnect((s) => liveConn(s, sessionId)?.rewound ?? null);
  // On the phone the app holds the Connect.
  const native = useNativeConnect((s) => s.c);
  const rewound = native ? native.rewound : own;
  const connected = native ? native.connected : !!conn;
  const canFork = native?.canFork ?? true;
  const picking = useConnect((s) => !!liveConn(s, sessionId)?.picking);
  const clearRewound = useConnect((s) => s.clearRewound);
  const main = useMemo(
    () => (transcript ? mainLinePrompts(transcript.nodes, transcript.branchPoints) : null),
    [transcript],
  );
  const prevRewindable = useRef<ReadonlySet<string>>(EMPTY_PROMPTS);
  const prevForkable = useRef<ReadonlySet<string>>(EMPTY_PROMPTS);
  const view = useMemo<RewindView | null>(() => {
    if (!main) return null;
    const ids = connected ? rewindable(main.ids, rewound?.uuid ?? null) : [];
    const forkIds = canFork ? main.ids.slice(1) : [];
    // Shown only on the Main Line itself: on another Branch, what follows the prompt is not what was rewound.
    const at =
      rewound && main.wholeMain ? rows.findIndex((r) => r.kind === "prompt" && r.node.id === rewound.uuid) : -1;
    const nextRewindable = reuseSet(prevRewindable.current, ids);
    const nextForkable = reuseSet(prevForkable.current, forkIds);
    prevRewindable.current = nextRewindable;
    prevForkable.current = nextForkable;
    return {
      rewindable: nextRewindable,
      forkable: nextForkable,
      dimFrom: at >= 0 ? at : null,
      label: rewound ? rewoundLabel(rewound.withCode) : "",
    };
  }, [main, connected, canFork, rewound, rows]);
  const gone = !!main?.wholeMain && !!rewound && !main.ids.includes(rewound.uuid);
  useEffect(() => {
    if (gone && conn) clearRewound(conn);
  }, [gone, conn, clearRewound]);
  const last = view ? [...view.rewindable].pop() : undefined;
  useEffect(() => {
    if (picking && last) scrollToNode({ scope: MAIN_SCOPE, nodeId: last });
    // Only on entering: the list growing meanwhile does not scroll again.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [picking]);
  return view;
}

const NO_IDS: string[] = [];
const NO_CALLS: CodeCall[] = [];
const NO_TEXTS: PendingText[] = [];

/**
 * The main transcript as shown: the prompts taken back (Esc before any reply, by the uuid ccrpc reported) hidden.
 * And (Code Mode) with the calls the running code made that the transcript does not have yet (`state/codeCalls.ts`),
 * and at its end, on the phone, the prompt just sent (`state/sentPrompt.ts`), then the text the terminal showed that it
 * does not have yet (`state/pendingTexts.ts`).
 */
export function useShownTranscript(transcript: Transcript, main: boolean): Transcript {
  const sessionId = main ? transcript.sessionId : null;
  const ids = useConnect((s) => (sessionId ? s.withdrawn[sessionId] : undefined) ?? NO_IDS);
  const native = useNativeConnect((s) => s.c);
  const own = useConnect((s) => connFor(s, sessionId)?.codeCalls ?? NO_CALLS);
  const ownTexts = useConnect((s) => connFor(s, sessionId)?.pendingTexts ?? NO_TEXTS);
  // On the phone's page the app has the Connect: it says what the running code called and what the terminal showed.
  const calls = native ? native.codeCalls : own;
  // Main-line text: not for a Subagent Run's panel.
  const texts = !main ? NO_TEXTS : native ? native.pendingTexts : ownTexts;
  const withCalls = useMemo(
    () => withCodeCalls(hideNodes(transcript.nodes, ids), calls),
    [transcript.nodes, ids, calls],
  );
  // Not the object: each thing the app says brings a new one.
  const { uuid, text = "", at = 0 } = (main && native?.pending) || {};
  const withSent = useMemo(() => withSentPrompt(withCalls, { uuid, text, at }), [withCalls, uuid, text, at]);
  // Texts come every few lines shown: only they are added again.
  return useMemo(() => {
    const nodes = withPendingTexts(withSent, texts);
    return nodes === transcript.nodes ? transcript : { ...transcript, nodes };
  }, [transcript, withSent, texts]);
}

/** 「回退」 under a Main Line prompt: on hover, always while picking; only while the Session is idle. */
export function RewindButton({ nodeId }: { nodeId: string }) {
  const native = useNativeConnect((s) => s.c);
  return native ? <NativeRewindButton c={native} nodeId={nodeId} /> : <OwnRewindButton nodeId={nodeId} />;
}

/** On the phone: the app sends the `rewind` and shows its confirm card. */
function NativeRewindButton({ c, nodeId }: { c: NativeConnect; nodeId: string }) {
  const running = c.rewinding === nodeId;
  return (
    <button
      type="button"
      data-testid="rewind-button"
      data-native
      disabled={!c.idle || c.rewinding != null}
      onClick={(e) => {
        e.stopPropagation();
        askApp("rewind", nodeId);
      }}
      className={cn(NATIVE_ACTION, running && "text-accent disabled:opacity-100")}
    >
      <RotateCcw size={13} strokeWidth={1.8} aria-hidden />
      {running ? "回退中…" : "回退"}
    </button>
  );
}

function OwnRewindButton({ nodeId }: { nodeId: string }) {
  const sessionId = useUi((s) => s.sessionId);
  const c = useConnect((s) => liveConn(s, sessionId));
  const rewind = useConnect((s) => s.rewind);
  if (!c) return null;
  const running = c.rewinding?.uuid === nodeId;
  const idle = c.state === "idle" && c.rewinding == null;
  return (
    <button
      type="button"
      data-testid="rewind-button"
      data-picking={c.picking || undefined}
      disabled={!idle}
      title={idle ? "回退到这条提示词之前" : "空闲时才能回退"}
      onClick={(e) => {
        e.stopPropagation();
        void rewind(c.conn, nodeId);
      }}
      className={cn(
        "flex h-5 items-center gap-1 rounded px-1.5 text-[11px] transition-opacity disabled:cursor-default",
        c.picking || running
          ? "bg-accent-soft text-accent"
          : "text-secondary opacity-0 group-focus-within/copy:opacity-100 group-hover/copy:opacity-100 hover:bg-selection hover:text-text focus-visible:opacity-100 disabled:hover:bg-transparent disabled:hover:text-secondary",
      )}
    >
      <RotateCcw size={11} strokeWidth={2} aria-hidden />
      {running ? "回退中…" : "回退"}
    </button>
  );
}

/** The line above the rewound prompt. */
export function RewoundDivider({ label }: { label: string }) {
  return (
    <div data-testid="rewound-divider" className="mb-3 flex items-center gap-2 text-[13px] text-accent select-none">
      <RotateCcw size={13} strokeWidth={1.8} className="shrink-0" aria-hidden />
      <span className="min-w-0">{label}</span>
      <span className="h-px flex-1 bg-accent-border" />
    </div>
  );
}

/**
 * 「选回退点」: above the input box; 「取消」 leaves it, and so does Esc unless it closes something else first (a menu,
 * search, ⌘F, the Subagent panel; the slash command list).
 */
export function RewindPickNotice({ c }: { c: ConnState }) {
  const setPicking = useConnect((s) => s.setPicking);
  const conn = c.conn;
  const leave = () => setPicking(conn, false);
  useEffect(() => {
    const on = (e: KeyboardEvent) => {
      // Taken already: a handler before this one closed what it was for.
      if (e.key !== "Escape" || e.defaultPrevented || isComposingKey(e)) return;
      const el = e.target as HTMLElement | null;
      if (el?.closest?.("[data-agent-table]")) return;
      const ui = useUi.getState();
      if (popupOpen() || selectOverlayOpen(ui) || ui.findOpen || ui.panelStack.length > 0) return;
      e.preventDefault();
      setPicking(conn, false);
    };
    window.addEventListener("keydown", on);
    return () => window.removeEventListener("keydown", on);
  }, [conn, setPicking]);
  return (
    <NoticeCard
      testId="rewind-pick"
      icon={<RotateCcw size={18} strokeWidth={1.6} />}
      title="选一条提示词，回退到它之前"
      desc="点提示词下方的「回退」 · Esc 取消"
      action={{ label: "取消", onClick: leave, testId: "rewind-pick-cancel" }}
    />
  );
}
