import {
  createContext,
  useCallback,
  useContext,
  useMemo,
  useRef,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from "react";
import type { Selection } from "./Sidebar";

interface SessionListContextValue {
  /** Single session row ID in this list with `tabIndex={0}` (roving tabindex). */
  tabbableId: string | null;
  /** Focuses the list container after a pointer click so WebKit keeps ↑↓ arrow navigation working. */
  focusList: () => void;
}

const SessionListContext = createContext<SessionListContextValue | null>(null);

/** Returns the roving `tabIndex` and list-focus helper for a Session row inside `SidebarSessionList`. */
export function useSessionListRow(id: string) {
  const ctx = useContext(SessionListContext);
  return {
    tabIndex: ctx ? (ctx.tabbableId === id ? 0 : -1) : 0,
    focusList: ctx?.focusList,
  };
}

/**
 * Semantic navigation list (`role="list"`) shared by 「Live」, 「Recent」, 「Project」, and 「Filtered」 sidebar views.
 * Uses roving `tabIndex` (one Tab stop per list) and preserves Up/Down arrow-key navigation across Session rows
 * (both after pointer clicks in WebKit and via keyboard focus) without intercepting keys from menus or other buttons.
 */
export function SidebarSessionList({
  scrollRef,
  label,
  sessionIds,
  renderedSessionIds,
  sel,
  onNavigate,
  className,
  children,
  empty,
}: {
  /** Scroll container ref for `@tanstack/react-virtual` or drag-reordering. */
  scrollRef?: RefObject<HTMLDivElement | null>;
  /** Accessible name for `role="list"`. */
  label: string;
  /** Session IDs in visual order for Up/Down arrow-key navigation. */
  sessionIds: string[];
  /** Currently mounted session IDs (for virtualized lists) so the roving Tab stop is always in the DOM. */
  renderedSessionIds?: string[];
  /** Current selection and pick callback. */
  sel: Selection;
  /** Called after arrow-key navigation selects index `i` in `sessionIds`, to scroll it into view. */
  onNavigate?: (index: number, id: string) => void;
  className?: string;
  /** Content rendered inside `role="list"` (each item wrapped in `role="listitem"`). */
  children: ReactNode;
  /** Optional empty-state content; when truthy, rendered outside `role="list"` so only listitems live inside the list. */
  empty?: ReactNode;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);
  const setRef = useCallback(
    (node: HTMLDivElement | null) => {
      listRef.current = node;
      if (scrollRef) scrollRef.current = node;
    },
    [scrollRef],
  );

  const focusList = useCallback(() => {
    listRef.current?.focus({ preventScroll: true });
  }, []);

  const candidates = renderedSessionIds ?? sessionIds;
  const tabbableId = sel.sessionId && candidates.includes(sel.sessionId) ? sel.sessionId : (candidates[0] ?? null);
  const ctxValue = useMemo(() => ({ tabbableId, focusList }), [tabbableId, focusList]);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const target = e.target as HTMLElement | null;
    const onSessionAction = target?.closest("[data-session-action]") != null;
    if (target !== e.currentTarget && !onSessionAction) return;
    e.preventDefault();
    const focusedId = target?.closest<HTMLElement>("[data-session-id]")?.getAttribute("data-session-id");
    const cur = sessionIds.indexOf(focusedId ?? sel.sessionId ?? "");
    const next = Math.max(0, Math.min(sessionIds.length - 1, cur < 0 ? 0 : cur + (e.key === "ArrowDown" ? 1 : -1)));
    const id = sessionIds[next];
    if (!id) return;
    sel.pick(id);
    if (onNavigate) {
      onNavigate(next, id);
    } else {
      listRef.current
        ?.querySelector<HTMLElement>(`[data-session-id="${CSS.escape(id)}"]`)
        ?.scrollIntoView({ block: "nearest" });
    }
    if (onSessionAction) {
      requestAnimationFrame(() => {
        listRef.current
          ?.querySelector<HTMLButtonElement>(`[data-session-id="${CSS.escape(id)}"] [data-session-action]`)
          ?.focus();
      });
    }
  };

  return (
    <SessionListContext.Provider value={ctxValue}>
      <div
        ref={setRef}
        tabIndex={empty ? undefined : -1}
        role={empty ? undefined : "list"}
        aria-label={empty ? undefined : label}
        onKeyDown={onKeyDown}
        className={className}
      >
        {empty ?? children}
      </div>
    </SessionListContext.Provider>
  );
}
