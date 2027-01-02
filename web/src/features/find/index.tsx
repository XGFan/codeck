import { ChevronDown, ChevronUp, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { TranscriptScope } from "@/ipc/bindings";
import { isComposingKey, useHotkey } from "@/lib/hotkeys";
import { MAIN_SCOPE, parseWorkerPanelId, useUi } from "@/state/ui";
import { errorText } from "@/lib/errors";
import { useSessionFind } from "./useSessionFind";

/** Scope of the pane the user last interacted with: the Subagent panel's innermost run, else the main transcript. */
function scopeFromTarget(target: Element | null): TranscriptScope {
  const id = target?.closest("[data-scope]")?.getAttribute("data-scope");
  return id && id !== "main" ? { kind: "subagent", agentId: id } : MAIN_SCOPE;
}

/** ⌘F page-find bar (top of the conversation): `find_in_session`, stepping, auto-expansion via `scrollToNode`. */
export function FindBar() {
  const open = useUi((s) => s.findOpen);
  const sessionId = useUi((s) => s.sessionId);
  const query = useUi((s) => s.findQuery);
  // A haa Worker panel is not a Subagent scope; ⌘F keeps searching the main conversation while it is open.
  const subagentPanelOpen = useUi((s) => {
    const top = s.panelStack[s.panelStack.length - 1];
    return top != null && parseWorkerPanelId(top) == null;
  });
  // IME composition (e.g. pinyin) puts unconfirmed text in the input; find only confirmed text.
  const [composing, setComposing] = useState(false);
  const [settledQuery, setSettledQuery] = useState(query);
  useEffect(() => {
    if (!composing) setSettledQuery(query);
  }, [query, composing]);
  const [scope, setScope] = useState<TranscriptScope>(MAIN_SCOPE);
  const inputRef = useRef<HTMLInputElement>(null);
  const lastScope = useRef<TranscriptScope>(MAIN_SCOPE);

  useEffect(() => {
    const onDown = (e: PointerEvent) => {
      if (e.target instanceof Element && e.target.closest("[data-scope]"))
        lastScope.current = scopeFromTarget(e.target);
    };
    window.addEventListener("pointerdown", onDown, true);
    return () => window.removeEventListener("pointerdown", onDown, true);
  }, []);

  const canFind = sessionId != null;
  useHotkey(
    "Meta+f",
    () => {
      if (!canFind) return;
      const st = useUi.getState();
      const top = st.panelStack[st.panelStack.length - 1];
      const hasSubagentPanel = top != null && parseWorkerPanelId(top) == null;
      if (!st.findOpen) setScope(hasSubagentPanel ? lastScope.current : MAIN_SCOPE);
      st.setFindOpen(true);
      requestAnimationFrame(() => {
        inputRef.current?.focus();
        inputRef.current?.select();
      });
    },
    { enableInInputs: true },
  );

  const show = open && canFind;
  const activeScope = subagentPanelOpen ? scope : MAIN_SCOPE;

  const { matches: found, at, step, error } = useSessionFind(show, settledQuery, activeScope);
  const matches = found ?? [];
  useEffect(() => {
    if (!show) setComposing(false);
  }, [show]);

  if (!show) return null;
  const failure = error ? `查找失败：${errorText(error)}` : "";
  return (
    <div
      data-testid="find"
      role="search"
      className="flex shrink-0 items-center gap-2 border-b border-border bg-list py-1.5 pr-5 pl-6"
    >
      <input
        ref={inputRef}
        data-testid="find-input"
        autoFocus
        value={query}
        placeholder={activeScope.kind === "main" ? "在对话中查找" : "在 Subagent 中查找"}
        aria-label="页内查找"
        onChange={(e) => useUi.getState().setFindQuery(e.target.value)}
        onCompositionStart={() => setComposing(true)}
        onCompositionEnd={() => setComposing(false)}
        onKeyDown={(e) => {
          if (isComposingKey(e.nativeEvent)) return;
          if (e.key === "Enter") {
            e.preventDefault();
            step(e.shiftKey ? -1 : 1);
          } else if (e.key === "ArrowDown") {
            e.preventDefault();
            step(1);
          } else if (e.key === "ArrowUp") {
            e.preventDefault();
            step(-1);
          } else if (e.key === "Escape") {
            e.preventDefault();
            useUi.getState().setFindOpen(false);
          }
        }}
        className="h-7 min-w-0 max-w-80 flex-1 rounded-md border border-control-border bg-ground px-2.5 text-[13px] outline-none focus:border-accent"
      />
      <span data-testid="find-count" className="min-w-12 text-[12px] text-secondary tabular-nums">
        {!found || error ? "" : matches.length === 0 ? "无结果" : `${at + 1} / ${matches.length}`}
      </span>
      {failure && (
        <span role="alert" data-testid="find-error" className="min-w-0 truncate text-[12px] text-error">
          {failure}
        </span>
      )}
      <button type="button" aria-label="上一个" disabled={!matches.length} onClick={() => step(-1)} className={iconBtn}>
        <ChevronUp size={14} strokeWidth={1.8} aria-hidden />
      </button>
      <button type="button" aria-label="下一个" disabled={!matches.length} onClick={() => step(1)} className={iconBtn}>
        <ChevronDown size={14} strokeWidth={1.8} aria-hidden />
      </button>
      <button
        type="button"
        aria-label="关闭查找"
        onClick={() => useUi.getState().setFindOpen(false)}
        className={iconBtn}
      >
        <X size={14} strokeWidth={1.8} aria-hidden />
      </button>
    </div>
  );
}

const iconBtn =
  "flex size-6 items-center justify-center rounded text-secondary hover:bg-selection hover:text-text disabled:opacity-40 disabled:hover:bg-transparent";
