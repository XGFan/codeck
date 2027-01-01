import { useQueryClient } from "@tanstack/react-query";
import { useVirtualizer } from "@tanstack/react-virtual";
import { Bot, ChevronDown, ChevronRight, Ellipsis, GripVertical, Plus, SquarePen, X } from "lucide-react";
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from "@/components/ui/context-menu";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { LiveDot, type LiveDotState } from "@/components/LiveDot";
import { isKeeping, useAttentionStore, useDone } from "@/features/attention";
import { connFor, isLive, useConnect } from "@/features/connect";
import { api } from "@/ipc";
import type { HaaWorkerRef, ProjectSummary, SidebarProject } from "@/ipc/bindings";
import { cn } from "@/lib/cn";
import { formatCount, formatRelative } from "@/lib/format";
import { queryKeys, useAllSessions, useIndexStatus, useProjects, useSidebarProjects } from "@/queries";
import { useUi } from "@/state/ui";
import { AddProjectDialog } from "./AddProjectDialog";
import {
  buildSidebar,
  fitRows,
  flatten,
  FIRST_ROWS,
  isOpen,
  LIVE_CHROME,
  liveRoom,
  MORE_ROWS,
  moveEntry,
  RECENT_CHROME,
  RECENT_KEY,
  recentRoom,
  reveal,
  ROW_PX,
  withWorkers,
  workerKey,
  type Group,
  type Item,
  type ListItem,
  type WorkerList,
  type Sidebar,
  type SideSession,
} from "./groups";
import { NewSessionDialog } from "./NewSessionDialog";
import { RenameDialog } from "./RenameDialog";
import { forkingSessions, pendingSessions } from "./pending";
import { openWorkerLaunch } from "./workerLaunch";

const NO_PROJECTS: ProjectSummary[] = [];
const NO_SESSIONS: SideSession[] = [];

/** The sidebar's lists from every Session, the `ccrpc ls` placeholders and the added Projects. */
export function useSidebar(): {
  sidebar: Sidebar | null;
  projects: ProjectSummary[];
  entries: SidebarProject[] | null | undefined;
  save: (entries: SidebarProject[]) => void;
} {
  const { data: sessions } = useAllSessions();
  const { data: projects } = useProjects();
  const { data: saved } = useSidebarProjects();
  // One group per path even in a hand-edited settings file: groups and entries are matched by position.
  const entries = useMemo(
    () => (saved ? saved.filter((e, i) => saved.findIndex((o) => o.path === e.path) === i) : saved),
    [saved],
  );
  const ls = useConnect((s) => s.ls);
  const forking = useConnect((s) => s.forking);
  const qc = useQueryClient();
  const sidebar = useMemo(() => {
    // Without the Projects no Session would find its group for a moment.
    if (!sessions || !projects || entries === undefined) return null;
    // A Fork under way has no placeholder row: it shows once done (and indexed).
    const known = new Set([...sessions.map((s) => s.id), ...forkingSessions(forking)]);
    const pending = pendingSessions(ls, known, { projectIds: [], drill: false }, projects);
    return buildSidebar(sessions, pending, projects, entries ?? [], Date.now());
  }, [sessions, projects, entries, ls, forking]);
  const saves = useRef(0);
  const save = (next: SidebarProject[]) => {
    qc.setQueryData(queryKeys.sidebarProjects, next);
    // Only the latest save's reply counts; a failed one shows what is saved again.
    const n = ++saves.current;
    api.setSidebarProjects(next).then(
      (saved) => n === saves.current && qc.setQueryData(queryKeys.sidebarProjects, saved),
      () => void qc.invalidateQueries({ queryKey: queryKeys.sidebarProjects }),
    );
  };
  return { sidebar, projects: projects ?? NO_PROJECTS, entries, save };
}

export type SidebarData = ReturnType<typeof useSidebar>;

/** 「新建 Session」 and 「添加 Project」; the latter opens by itself until the first Projects are added. */
export function SidebarDialogs({ data }: { data: SidebarData }) {
  const { sidebar, projects, entries, save } = data;
  const setAddProjectOpen = useUi((s) => s.setAddProjectOpen);
  const phase = useIndexStatus().data?.phase;
  const scanning = phase === undefined || phase === "scanning";
  const asked = useRef(false);
  useEffect(() => {
    // After the first scan: its suggestions need every Project (a parent folder's children included).
    if (entries === null && projects.length > 0 && !scanning && !asked.current) {
      asked.current = true;
      setAddProjectOpen(true);
    }
  }, [entries, projects, scanning, setAddProjectOpen]);
  return (
    <>
      <NewSessionDialog sidebar={sidebar} projects={projects} />
      <RenameDialog />
      {entries !== undefined && <AddProjectDialog projects={projects} entries={entries} onSave={save} />}
    </>
  );
}

/**
 * Selecting a Session from the sidebar (`pick`) or from elsewhere (⌘K, a link, 「+」): only the latter is brought
 * into view in the Project list (`pending` holds it until its row exists — a new Session shows up only once
 * `ccrpc ls` or the index has it).
 */
function useSelection(onPickSession?: () => void) {
  const sessionId = useUi((s) => s.sessionId);
  const selectSession = useUi((s) => s.selectSession);
  const pending = useRef<string | null>(null);
  const pickedHere = useRef<string | null>(null);
  // Noted while rendering, not in an effect: the Project list's effects (a child's) run before this one's would.
  const last = useRef<string | null>(null);
  if (sessionId !== last.current) {
    last.current = sessionId;
    pending.current = sessionId && pickedHere.current !== sessionId ? sessionId : null;
    pickedHere.current = null;
  }
  const pick = (id: string) => {
    pickedHere.current = id;
    selectSession(id);
    onPickSession?.();
  };
  return { sessionId, pick, pending };
}

export type Selection = ReturnType<typeof useSelection>;

/** The column's height, followed as the window resizes. */
function useHeight(ref: React.RefObject<HTMLElement | null>): number {
  const [h, setH] = useState(0);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    setH(el.clientHeight);
    const ro = new ResizeObserver(() => setH(el.clientHeight));
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref]);
  return h;
}

/**
 * The sidebar: 「新建 Session」, then 「Live」 pinned at the top, the Project list (or `middle`, a filtered list)
 * scrolling in between, 「Recent」 pinned at the bottom.
 */
export function SidebarColumn({
  data,
  middle,
  narrow = false,
  onPickSession,
  onCloseDrawer,
}: {
  data: SidebarData;
  middle?: (sel: Selection) => ReactNode;
  narrow?: boolean;
  onPickSession?: () => void;
  onCloseDrawer?: () => void;
}) {
  const { sidebar, projects } = data;
  const setNewSessionOpen = useUi((s) => s.setNewSessionOpen);
  const expanded = useUi((s) => s.sidebarExpanded);
  const setExpanded = useUi((s) => s.setSidebarExpanded);
  const sel = useSelection(onPickSession);
  const names = useMemo(() => new Map(projects.map((p) => [p.id, p.displayName])), [projects]);
  const bodyRef = useRef<HTMLDivElement>(null);
  const height = useHeight(bodyRef);
  const live = sidebar?.live ?? NO_SESSIONS;
  const recent = sidebar?.recent ?? NO_SESSIONS;
  const recentOpen = isOpen(expanded, RECENT_KEY);
  const recentRows = useUi((s) => s.recentRows);
  const setRecentRows = useUi((s) => s.setRecentRows);
  const liveRows = useUi((s) => s.liveRows);
  const setLiveRows = useUi((s) => s.setLiveRows);
  const liveItems = useMemo(() => withWorkers(live, expanded, "live"), [live, expanded]);
  const recentItems = useMemo(() => withWorkers(recent, expanded, "recent"), [recent, expanded]);
  const workers: WorkersToggle = {
    isOpen: (list, id) => isOpen(expanded, workerKey(list, id)),
    toggle: (list, id) => setExpanded({ [workerKey(list, id)]: !isOpen(expanded, workerKey(list, id)) }),
  };
  const rows = fitRows(height, liveItems.length, recentItems.length, recentOpen, recentRows, liveRows);
  const liveMax = Math.min(liveItems.length, liveRoom(height, recentItems.length, recentOpen));

  // Rows are buttons, not text to copy: no selection highlight when dragging or double-clicking over them.
  return (
    <div data-testid="sidebar" className="flex min-h-0 flex-1 flex-col select-none">
      {narrow ? (
        <div className="flex h-10 shrink-0 items-center justify-between px-3">
          <span className="text-[12px] font-medium text-secondary">Session 列表</span>
          {onCloseDrawer && (
            <button
              type="button"
              data-testid="sessions-drawer-close"
              aria-label="关闭侧边栏"
              onClick={onCloseDrawer}
              className="flex size-7 items-center justify-center rounded-md text-secondary hover:bg-text/8 focus-ring"
            >
              <X size={15} strokeWidth={1.8} aria-hidden />
            </button>
          )}
        </div>
      ) : (
        /* The toolbar (list toggle, search) floats in this strip, right after the traffic lights. */
        <div data-tauri-drag-region="deep" className="h-10 shrink-0" />
      )}
      <div className="shrink-0 px-[6px] pb-[2px]">
        <button
          type="button"
          data-testid="new-session"
          onClick={() => setNewSessionOpen(true)}
          className={cn(ROW, "h-[30px] gap-[8px] pl-[10px]")}
        >
          <SquarePen size={15} strokeWidth={1.6} className="shrink-0 text-secondary" aria-hidden />
          <span className="flex-1">新建 Session</span>
          <span className="text-[11px] text-tertiary">⌘N</span>
        </button>
      </div>
      <div ref={bodyRef} className="flex min-h-0 flex-1 flex-col">
        {live.length > 0 && (
          <LivePanel
            items={liveItems}
            rows={rows.live}
            room={liveMax}
            // As tall as it can be now: a larger number set before stays, for when more Sessions are Live.
            onResize={(n) => setLiveRows(n >= liveMax ? Math.max(liveRows, n) : n)}
            names={names}
            sel={sel}
            workers={workers}
          />
        )}
        <div className="flex min-h-0 flex-1 flex-col">
          {middle ? middle(sel) : <ProjectList data={data} sel={sel} />}
        </div>
        {recent.length > 0 && (
          <RecentPanel
            sessions={recent}
            items={recentItems}
            workers={workers}
            rows={rows.recent}
            room={recentRoom(height, live.length ? rows.live : 0)}
            onResize={setRecentRows}
            open={recentOpen}
            onToggle={() => setExpanded({ [RECENT_KEY]: !recentOpen })}
            names={names}
            sel={sel}
          />
        )}
      </div>
    </div>
  );
}

/** ↑↓ on a list (not on a button or a menu inside it, whose keys bubble here too) moves the selection in it. */
function arrowKeys(ids: string[], sel: Selection, onMoved?: (index: number) => void) {
  return (e: KeyboardEvent) => {
    if (e.target !== e.currentTarget || (e.key !== "ArrowDown" && e.key !== "ArrowUp")) return;
    e.preventDefault();
    const cur = ids.indexOf(sel.sessionId ?? "");
    const next = Math.max(0, Math.min(ids.length - 1, cur < 0 ? 0 : cur + (e.key === "ArrowDown" ? 1 : -1)));
    const id = ids[next];
    if (!id) return;
    sel.pick(id);
    onMoved?.(next);
  };
}

/** Whether a Session's haa Worker list is open in a list, and opening or closing it. */
interface WorkersToggle {
  isOpen: (list: WorkerList, id: string) => boolean;
  toggle: (list: WorkerList, id: string) => void;
}

/** 「Live」: every Live Session (with its open haa Worker list), as tall as its rows up to `rows`, then scrolling. */
function LivePanel({
  items,
  rows,
  room,
  onResize,
  names,
  sel,
  workers,
}: {
  items: ListItem[];
  rows: number;
  /** The most rows it can have: its own, or what there is room for. */
  room: number;
  /** Dragged (or ↑↓ on) its bottom edge: the rows it is to have. */
  onResize: (rows: number) => void;
  names: Map<string, string>;
  sel: Selection;
  workers: WorkersToggle;
}) {
  const listEl = useRef<HTMLDivElement>(null);
  const ids = items.flatMap((it) => (it.kind === "row" ? [it.s.id] : []));
  return (
    <section
      aria-label="Live"
      data-testid="live"
      className="relative flex shrink-0 flex-col pb-[6px]"
      style={{ height: LIVE_CHROME + rows * ROW_PX }}
    >
      <div className={SECTION}>Live</div>
      <div
        tabIndex={0}
        role="listbox"
        aria-label="Live Session"
        onKeyDown={arrowKeys(ids, sel, (i) =>
          listEl.current
            ?.querySelector<HTMLElement>(`[data-session-id="${CSS.escape(ids[i]!)}"]`)
            ?.scrollIntoView({ block: "nearest" }),
        )}
        ref={listEl}
        className={`min-h-0 flex-1 overflow-y-auto px-[6px] ${LIST_FOCUS}`}
      >
        {items.map((it) =>
          it.kind === "worker" ? (
            <WorkerRow key={it.key} owner={it.owner} w={it.w} depth={0} />
          ) : (
            <Row
              key={it.key}
              s={it.s}
              depth={0}
              tag={it.s.pending ? null : it.s.projectId ? (names.get(it.s.projectId) ?? null) : null}
              plainTag
              time={false}
              testId="live-row"
              selected={it.s.id === sel.sessionId}
              onOpen={sel.pick}
              workersOpen={workers.isOpen("live", it.s.id)}
              onToggleWorkers={() => workers.toggle("live", it.s.id)}
            />
          ),
        )}
      </div>
      {room > 1 && <RowsHandle name="Live" edge="bottom" rows={rows} room={room} onResize={onResize} />}
    </section>
  );
}

/** 「Recent」: indexed Sessions that are no longer Live. */
function RecentPanel({
  sessions,
  items,
  workers,
  rows,
  room,
  onResize,
  open,
  onToggle,
  names,
  sel,
}: {
  sessions: SideSession[];
  /** `sessions` with the open haa Worker lists. */
  items: ListItem[];
  workers: WorkersToggle;
  rows: number;
  /** The most rows there is room for. */
  room: number;
  /** Dragged (or ↑↓ on) its top edge: the rows it is to have. */
  onResize: (rows: number) => void;
  open: boolean;
  onToggle: () => void;
  names: Map<string, string>;
  sel: Selection;
}) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const virtualizer = useVirtualizer({
    count: open ? items.length : 0,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_PX,
    getItemKey: (i) => items[i]!.key,
    overscan: 8,
  });
  const ids = sessions.map((s) => s.id);
  return (
    <section
      aria-label="Recent"
      data-testid="recent"
      className="relative flex shrink-0 flex-col"
      // Collapsed: the heading, without the list's bottom padding.
      style={{ height: open ? RECENT_CHROME + rows * ROW_PX : RECENT_CHROME - 4 }}
    >
      {open && <RowsHandle name="Recent" edge="top" rows={rows} room={room} onResize={onResize} />}
      <button
        type="button"
        data-testid="recent-toggle"
        aria-expanded={open}
        onClick={onToggle}
        className={cn(
          SECTION,
          // The chevron at the right end, where the Project list has its 「+」: the headings all start at 16px.
          "h-[32px] w-full cursor-default pr-[14px] text-left focus-ring-inset",
        )}
      >
        Recent<span className="font-normal tabular-nums">{formatCount(sessions.length)}</span>
        <span className="flex-1" />
        <Chevron open={open} />
      </button>
      {open && (
        <div
          ref={scrollRef}
          tabIndex={0}
          role="listbox"
          aria-label="Recent Session"
          onKeyDown={arrowKeys(ids, sel, (n) => {
            const i = items.findIndex((it) => it.kind === "row" && it.s.id === ids[n]);
            if (i >= 0) virtualizer.scrollToIndex(i, { align: "auto" });
          })}
          className={`min-h-0 flex-1 overflow-y-auto px-[6px] pb-[4px] ${LIST_FOCUS}`}
        >
          <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
            {virtualizer.getVirtualItems().map((v) => {
              const it = items[v.index]!;
              return (
                <div
                  key={v.key}
                  className="absolute top-0 left-0 w-full"
                  style={{ transform: `translateY(${v.start}px)` }}
                >
                  {it.kind === "worker" ? (
                    <WorkerRow owner={it.owner} w={it.w} depth={0} />
                  ) : (
                    <Row
                      s={it.s}
                      depth={0}
                      tag={it.s.projectId ? (names.get(it.s.projectId) ?? null) : null}
                      plainTag
                      testId="recent-row"
                      selected={it.s.id === sel.sessionId}
                      onOpen={sel.pick}
                      workersOpen={workers.isOpen("recent", it.s.id)}
                      onToggleWorkers={() => workers.toggle("recent", it.s.id)}
                    />
                  )}
                </div>
              );
            })}
          </div>
        </div>
      )}
    </section>
  );
}

/**
 * The edge 「Live」 and 「Recent」 share with the Project list between them: dragged, the panel's height in whole rows
 * (at least one, at most `room`); ↑ / ↓ when focused. Inside the panel, clear of the Project list's rows.
 */
function RowsHandle({
  name,
  edge,
  rows,
  room,
  onResize,
}: {
  name: "Live" | "Recent";
  edge: "top" | "bottom";
  rows: number;
  room: number;
  onResize: (rows: number) => void;
}) {
  /** Rows gained by moving down. */
  const down = edge === "bottom" ? 1 : -1;
  const fit = (n: number) => Math.max(1, Math.min(room, n));
  const drag = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const handle = e.currentTarget;
    handle.setPointerCapture(e.pointerId);
    const y0 = e.clientY;
    const move = (m: PointerEvent) => onResize(fit(rows + down * Math.round((m.clientY - y0) / ROW_PX)));
    const end = () => {
      handle.removeEventListener("pointermove", move);
      handle.removeEventListener("pointerup", end);
      handle.removeEventListener("pointercancel", end);
      document.body.style.cursor = "";
    };
    document.body.style.cursor = "row-resize";
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", end);
    handle.addEventListener("pointercancel", end);
  };
  const keys = (e: React.KeyboardEvent) => {
    const d = e.key === "ArrowDown" ? down : e.key === "ArrowUp" ? -down : 0;
    if (!d) return;
    e.preventDefault();
    onResize(fit(rows + d));
  };
  return (
    <div
      role="separator"
      aria-orientation="horizontal"
      aria-label={`拖动调节 ${name} 的高度`}
      aria-valuenow={rows}
      aria-valuemin={1}
      aria-valuemax={room}
      title={`拖动调节 ${name} 的高度`}
      tabIndex={0}
      data-testid={`${name.toLowerCase()}-resize`}
      onPointerDown={drag}
      onKeyDown={keys}
      className={cn(
        "group/h absolute inset-x-0 z-10 h-[6px] cursor-row-resize focus-ring-inset",
        edge === "top" ? "top-0" : "bottom-0",
      )}
    >
      <span
        className={cn(
          "absolute inset-x-0 h-px bg-transparent transition-colors group-hover/h:bg-accent group-focus-visible/h:bg-accent",
          edge === "top" ? "top-0" : "bottom-0",
        )}
      />
    </div>
  );
}

const HEIGHT: Record<Item["kind"], number> = {
  group: ROW_PX,
  row: ROW_PX,
  worker: ROW_PX,
  more: ROW_PX,
  sub: ROW_PX,
  subsRest: ROW_PX,
};

const LIVE_TITLE: Record<LiveDotState, string> = { busy: "工作中", waiting: "等待作答", idle: "空闲" };

interface Drag {
  from: number;
  /** Insertion point among the groups, 0…length. */
  to: number;
  /** The pointer, from the top of the folded list. */
  y: number;
  /** Room above the folded list, so the pressed header can stay where it was in view. */
  pad: number;
}

/**
 * The added Projects as groups, in the user's order (drag a group's header, or 「上移 / 下移」 in its menu); a
 * nesting group lists its sub-Projects as sub-groups.
 */
function ProjectList({ data, sel }: { data: SidebarData; sel: Selection }) {
  const { sidebar, entries, save } = data;
  const { sessionId, pick, pending } = sel;
  const expanded = useUi((s) => s.sidebarExpanded);
  const setExpanded = useUi((s) => s.setSidebarExpanded);
  const limits = useUi((s) => s.sidebarLimits);
  const setLimits = useUi((s) => s.setSidebarLimits);
  const setAddProjectOpen = useUi((s) => s.setAddProjectOpen);
  const newSession = useConnect((s) => s.newSession);
  const [drag, setDrag] = useState<Drag | null>(null);

  const dragging = drag != null;
  const items = useMemo(
    () => (sidebar ? flatten(sidebar, expanded, limits, dragging) : []),
    [sidebar, expanded, limits, dragging],
  );

  // A Session opened elsewhere gets its row: its group opened, enough rows shown.
  useEffect(() => {
    const id = pending.current;
    if (!id || !sidebar || id !== sessionId) return;
    const st = useUi.getState();
    const r = reveal(sidebar, id, st.sidebarExpanded, st.sidebarLimits);
    if (!r) return;
    if (r.open.length) setExpanded(Object.fromEntries(r.open.map((k) => [k, true])));
    if (Object.keys(r.limits).length) setLimits(r.limits);
  }, [sessionId, sidebar, setExpanded, setLimits, pending]);

  const scrollRef = useRef<HTMLDivElement>(null);
  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: (i) => HEIGHT[items[i]!.kind],
    getItemKey: (i) => items[i]!.key,
    overscan: 12,
    scrollPaddingEnd: 10,
  });
  // Then scrolled to, once (not again as the list regroups under it).
  useEffect(() => {
    const id = pending.current;
    if (!id || id !== sessionId) return;
    const i = items.findIndex((it) => it.kind === "row" && it.s.id === id);
    if (i < 0) return;
    pending.current = null;
    virtualizer.scrollToIndex(i, { align: "auto" });
  }, [items, sessionId, virtualizer, pending]);

  const rowIds = items.flatMap((it) => (it.kind === "row" ? [it.s.id] : []));
  const onKeyDown = arrowKeys(rowIds, sel, (n) => {
    const i = items.findIndex((it) => it.kind === "row" && it.s.id === rowIds[n]);
    if (i >= 0) virtualizer.scrollToIndex(i, { align: "auto" });
  });

  const list = entries ?? [];
  const setNest = (g: Group, nest: boolean) => save(list.map((e) => (e.path === g.path ? { ...e, nest } : e)));
  const remove = (g: Group) => save(list.filter((e) => e.path !== g.path));
  const move = (from: number, to: number) => save(moveEntry(list, from, to));

  // Dragging a header: past 4px of movement the list shows the headers alone; released, the group moves there.
  const dragged = useRef(false);
  /** The entries as now, for a drag that ends after they changed. */
  const listRef = useRef(list);
  listRef.current = list;
  /** Ends a drag in progress (unmounted mid-drag: the listeners go too). */
  const stopDrag = useRef<(() => void) | null>(null);
  useEffect(() => () => stopDrag.current?.(), []);
  /** Where the list was scrolled before a drag folded it, and where the folded list is to be scrolled. */
  const dragView = useRef<{ before: number; folded: number; anchored: boolean } | null>(null);
  // Folded to headers: scrolled (over `pad` of room above) so the pressed header stays under the pointer.
  useLayoutEffect(() => {
    const el = scrollRef.current;
    const v = dragView.current;
    if (!el || !v || !drag || v.anchored) return;
    el.scrollTop = v.folded;
    v.anchored = true;
  }, [drag]);

  const startDrag = (index: number, e: React.PointerEvent) => {
    const el = scrollRef.current;
    // ⌃-click is macOS's right click: it opens the context menu, not a drag.
    if (e.button !== 0 || e.ctrlKey || list.length < 2 || !el) return;
    const startY = e.clientY;
    const header = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const pressInHeader = e.clientY - header.top;
    let current: Drag | null = null;
    const onMove = (ev: PointerEvent) => {
      let pad = current?.pad ?? 0;
      let y: number;
      if (!current) {
        if (Math.abs(ev.clientY - startY) < 4) return;
        // The header's place in the folded list, against where it is in view now.
        const inView = header.top - el.getBoundingClientRect().top;
        const folded = index * ROW_PX - inView;
        pad = Math.max(0, -folded);
        dragView.current = { before: el.scrollTop, folded: Math.max(0, folded), anchored: false };
        y = index * ROW_PX + pressInHeader + (ev.clientY - startY);
      } else {
        y = ev.clientY - el.getBoundingClientRect().top + el.scrollTop - pad;
      }
      // Over a header's upper half: before it; its lower half: after it.
      const to = Math.max(0, Math.min(listRef.current.length, Math.round(y / ROW_PX)));
      current = { from: index, to, y, pad };
      dragged.current = true;
      setDrag(current);
    };
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("keydown", onKey, true);
      stopDrag.current = null;
    };
    const end = (commit: boolean) => {
      cleanup();
      if (current && commit && current.to !== current.from && current.to !== current.from + 1)
        save(moveEntry(listRef.current, current.from, current.to));
      setDrag(null);
      // Back where the list was before the drag folded it.
      const v = dragView.current;
      dragView.current = null;
      if (v) requestAnimationFrame(() => (el.scrollTop = v.before));
      if (!current) return;
      // The click that ends a drag does not toggle the group — nor the release after an Esc.
      if (commit) setTimeout(() => (dragged.current = false), 0);
      else window.addEventListener("pointerup", () => setTimeout(() => (dragged.current = false), 0), { once: true });
    };
    const onUp = () => end(true);
    const onCancel = () => end(false);
    const onKey = (ev: globalThis.KeyboardEvent) => {
      if (ev.key !== "Escape") return;
      // Only cancels the drag: not also the Subagent panel's or a dialog's Esc.
      ev.preventDefault();
      ev.stopImmediatePropagation();
      end(false);
    };
    stopDrag.current = cleanup;
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    window.addEventListener("keydown", onKey, true);
  };

  const toggle = (key: string, open: boolean) => setExpanded({ [key]: !open });

  const render = (it: Item) => {
    switch (it.kind) {
      case "group":
        return (
          <GroupHeader
            g={it.g}
            open={it.open}
            dimmed={drag?.from === it.index}
            first={it.index === 0}
            last={it.index === list.length - 1}
            onPointerDown={(e) => startDrag(it.index, e)}
            onToggle={() => !dragged.current && toggle(it.key, it.open)}
            onNew={() => void newSession(it.g.path)}
            onNest={(nest) => setNest(it.g, nest)}
            onMove={(delta) => move(it.index, delta < 0 ? it.index - 1 : it.index + 2)}
            onRemove={() => remove(it.g)}
          />
        );
      case "row": {
        const wk = workerKey("project", it.s.id);
        const workersOpen = it.s.workers.length > 0 && isOpen(expanded, wk);
        return (
          <Row
            s={it.s}
            depth={it.depth}
            tag={null}
            testId="session-row"
            selected={it.s.id === sessionId}
            onOpen={pick}
            workersOpen={workersOpen}
            onToggleWorkers={it.s.workers.length > 0 ? () => toggle(wk, workersOpen) : undefined}
          />
        );
      }
      case "worker":
        return <WorkerRow owner={it.owner} w={it.w} depth={it.depth} />;
      case "more":
        return (
          <button
            type="button"
            data-testid="show-more"
            onClick={() => setLimits({ [it.list]: (limits[it.list] ?? FIRST_ROWS) + MORE_ROWS })}
            className={cn(ROW, it.depth === 2 ? "pl-[46px]" : "pl-[34px]", "text-[12px] text-tertiary")}
          >
            显示更多（{formatCount(it.rest)}）
          </button>
        );
      case "sub":
        return (
          <ContextMenu>
            <ContextMenuTrigger asChild>
              <button
                type="button"
                data-testid="sidebar-sub"
                aria-expanded={it.open}
                onClick={() => toggle(it.key, it.open)}
                className={cn(ROW, "group/row pl-[22px]", MENU_OPEN)}
              >
                <Chevron open={it.open} />
                <span className="min-w-0 flex-1 truncate">{it.sub.name}</span>
                {!it.open && it.sub.sessions.some((s) => s.live) && <LiveDot state={liveOf(it.sub.sessions)!} />}
                <span className={cn("shrink-0 text-[11px] text-tertiary", WHEN)}>{formatRelative(it.sub.lastMs)}</span>
              </button>
            </ContextMenuTrigger>
            <ContextMenuContent>
              <ContextMenuItem onSelect={() => void newSession(it.sub.path)}>新建 Session</ContextMenuItem>
            </ContextMenuContent>
          </ContextMenu>
        );
      case "subsRest":
        return (
          <button
            type="button"
            data-testid="sidebar-subs-rest"
            aria-expanded={it.open}
            onClick={() => toggle(it.key, it.open)}
            className={cn(ROW, "pl-[22px] text-[12px] text-tertiary")}
          >
            <Chevron open={it.open} />
            <span className="flex-1">其他 {formatCount(it.count)} 个子 Project</span>
          </button>
        );
    }
  };

  const lifted = drag && sidebar?.groups[drag.from];
  return (
    <>
      {/* Pinned above the list, as 「Live」 and 「Recent」 are; its 「+」 lines up with the rows' right edge. */}
      <div data-testid="project-heading" className={cn(SECTION, "h-[32px] pr-[8px]")}>
        <span className="flex-1">Project</span>
        {drag ? (
          <span className="font-normal">拖到要放的位置</span>
        ) : (
          <button
            type="button"
            data-testid="add-project-button"
            aria-label="添加 Project"
            title="添加 Project"
            onClick={() => setAddProjectOpen(true)}
            className={ICON}
          >
            <Plus size={14} strokeWidth={1.8} aria-hidden />
          </button>
        )}
      </div>
      <div
        ref={scrollRef}
        tabIndex={0}
        role="listbox"
        aria-label="Session 列表"
        onKeyDown={onKeyDown}
        className={cn(
          "min-h-0 flex-1 overflow-y-auto px-[6px] pb-[10px] fade-foot",
          LIST_FOCUS,
          drag && "cursor-grabbing select-none",
        )}
      >
        <div
          className="relative w-full"
          // While dragging, room above (`pad`) and below, so the folded list can sit with the pressed header in place.
          style={{
            height: virtualizer.getTotalSize() + (drag ? drag.pad + (scrollRef.current?.clientHeight ?? 0) : 0),
          }}
        >
          {virtualizer.getVirtualItems().map((v) => {
            const it = items[v.index]!;
            return (
              <div
                key={v.key}
                className="absolute top-0 left-0 w-full"
                style={{ height: HEIGHT[it.kind], transform: `translateY(${v.start + (drag?.pad ?? 0)}px)` }}
              >
                {render(it)}
              </div>
            );
          })}
          {drag && (
            <div
              data-testid="drop-line"
              aria-hidden
              className="pointer-events-none absolute right-1 left-1 h-0.5 rounded-full bg-accent"
              style={{ top: Math.max(0, drag.pad + drag.to * ROW_PX - 1) }}
            />
          )}
          {lifted && (
            <div
              aria-hidden
              className="pointer-events-none absolute right-1 left-2 flex h-[30px] -rotate-1 items-center gap-1.5 rounded-md border border-border bg-ground px-2 font-semibold shadow-[0_8px_24px_rgba(0,0,0,0.16),0_1px_3px_rgba(0,0,0,0.08)]"
              style={{ top: drag.pad + drag.y - 15 }}
            >
              <GripVertical size={12} strokeWidth={2} className="text-secondary" />
              {lifted.name}
            </div>
          )}
        </div>
        {sidebar && sidebar.groups.length === 0 && (
          <div className="px-2.5 py-1 text-[12px] text-secondary">点「+」添加 Project，它的 Session 会列在这里。</div>
        )}
      </div>
    </>
  );
}

export const ROW =
  "flex h-[28px] w-full cursor-default items-center gap-[7px] rounded-lg pr-[8px] text-left text-[13px] text-text hover:bg-black/[0.04] focus-ring-inset dark:hover:bg-white/[0.05]";
/** A row's time, only under the pointer (`group/row`) or with its menu open: the lists are in time order already. */
const WHEN = "hidden group-hover/row:inline group-data-[state=open]/row:inline";
/** A row whose context menu is open stays lit, as under the pointer. */
const MENU_OPEN = "data-[state=open]:bg-black/[0.04] dark:data-[state=open]:bg-white/[0.05]";
const ICON =
  "flex size-[24px] shrink-0 items-center justify-center rounded text-secondary hover:bg-text/8 focus-ring-inset";
/** A focused list is framed only while none of its rows is selected: the selected row already shows where ↑↓ start. */
export const LIST_FOCUS = "outline-none not-has-[[aria-selected=true]]:focus-ring-inset";
export const SECTION =
  "flex h-[28px] shrink-0 items-center gap-[6px] pr-[6px] pl-[16px] text-[11px] font-medium text-tertiary";

function liveOf(sessions: SideSession[]): LiveDotState | null {
  const order: LiveDotState[] = ["waiting", "busy", "idle"];
  return order.find((l) => sessions.some((s) => s.live === l)) ?? null;
}

function Chevron({ open }: { open: boolean }) {
  const Icon = open ? ChevronDown : ChevronRight;
  return <Icon size={12} strokeWidth={2} className="shrink-0 text-secondary" aria-hidden />;
}

function GroupHeader({
  g,
  open,
  dimmed,
  first,
  last,
  onPointerDown,
  onToggle,
  onNew,
  onNest,
  onMove,
  onRemove,
}: {
  g: Group;
  open: boolean;
  dimmed: boolean;
  first: boolean;
  last: boolean;
  onPointerDown: (e: React.PointerEvent) => void;
  onToggle: () => void;
  onNew: () => void;
  onNest: (nest: boolean) => void;
  onMove: (delta: -1 | 1) => void;
  onRemove: () => void;
}) {
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div
          data-testid="sidebar-group"
          data-path={g.path}
          className={cn(
            "group/g flex h-full items-center rounded-lg pr-[4px] hover:bg-black/[0.04] has-[[data-state=open]]:bg-black/[0.04] dark:hover:bg-white/[0.05]",
            MENU_OPEN,
            dimmed && "opacity-35",
          )}
        >
          <button
            type="button"
            aria-expanded={open}
            onPointerDown={onPointerDown}
            onClick={onToggle}
            title={g.path}
            className="flex h-full min-w-0 flex-1 cursor-default items-center gap-[6px] rounded-lg pr-[4px] pl-[10px] text-left font-medium focus-ring-inset"
          >
            <span className="flex w-[12px] shrink-0 justify-center">
              <span className="group-hover/g:hidden">
                <Chevron open={open} />
              </span>
              <GripVertical
                size={12}
                strokeWidth={2}
                className="hidden shrink-0 text-secondary group-hover/g:block"
                aria-hidden
              />
            </span>
            <span className="truncate">{g.name}</span>
            {!open && g.live && <LiveDot state={g.live} title="有 Live Session" />}
            <span className="flex-1" />
          </button>
          <span className="hidden items-center group-hover/g:flex group-focus-within/g:flex group-has-[[data-state=open]]/g:flex">
            <button
              type="button"
              aria-label={`在 ${g.name} 新建 Session`}
              title="新建 Session"
              onClick={onNew}
              className={ICON}
            >
              <Plus size={14} strokeWidth={1.8} aria-hidden />
            </button>
            <DropdownMenu>
              <DropdownMenuTrigger aria-label={`${g.name} 的更多操作`} className={ICON}>
                <Ellipsis size={14} strokeWidth={1.8} aria-hidden />
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                {(g.childProjects > 0 || g.nest) && (
                  <>
                    <DropdownMenuCheckboxItem checked={g.nest} onCheckedChange={(c) => onNest(c === true)}>
                      收拢子 Project（{formatCount(g.childProjects)} 个）
                    </DropdownMenuCheckboxItem>
                    <DropdownMenuSeparator />
                  </>
                )}
                <DropdownMenuItem disabled={first} onSelect={() => onMove(-1)}>
                  上移
                </DropdownMenuItem>
                <DropdownMenuItem disabled={last} onSelect={() => onMove(1)}>
                  下移
                </DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem onSelect={onRemove}>从侧栏移除</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </span>
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onSelect={onNew}>新建 Session</ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}

/**
 * One Session on one line: Live dot (blue while 「已完成」), title, 「等待作答」 or 「已完成」, a tag (its Project in 「Live」 / 「Recent」 /
 * a filtered list, a pending Session's directory); under the pointer, the time of its latest user input.
 */
export function Row({
  s,
  depth,
  tag,
  plainTag = false,
  time = true,
  dotSlot = depth > 0,
  testId,
  selected,
  onOpen,
  workersOpen = false,
  onToggleWorkers,
}: {
  s: SideSession;
  /** 0: a flat list; 1, 2: in a group, in a sub-group. */
  depth: 0 | 1 | 2;
  tag: string | null;
  /** The tag as plain grey text (a list where every row has one) instead of a chip. */
  plainTag?: boolean;
  /** Shows the time of the latest user input (not in 「Live」). */
  time?: boolean;
  /** Keeps the Live dot's room on rows without one, so titles line up in a list that mixes both. */
  dotSlot?: boolean;
  testId: string;
  selected: boolean;
  onOpen: (id: string) => void;
  /** The Session's haa Worker list is open under this row. */
  workersOpen?: boolean;
  /** Opens or closes that list (from the Worker count at the row's end). */
  onToggleWorkers?: () => void;
}) {
  const chip = s.pending ? (s.cwd?.split("/").filter(Boolean).pop() ?? null) : plainTag ? null : tag;
  const done = useDone(s.id) && s.live != null;
  // The Host's cache refresh shows a `/btw` panel for a moment: no one is waiting.
  const keeping = useAttentionStore((st) => isKeeping(st.keeping, s.id));
  const live = keeping && s.live === "waiting" ? "idle" : s.live;
  // On the selected row's darker ground the quieter grey would fall under 4.5:1.
  const meta = selected ? "text-secondary" : "text-tertiary";
  const indent = depth === 2 ? "pl-[46px]" : depth === 1 ? "pl-[30px]" : "pl-[10px]";
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div
          role="option"
          aria-selected={selected}
          data-testid={testId}
          data-session-id={s.id}
          data-pending={s.pending ? "" : undefined}
          onClick={() => onOpen(s.id)}
          title={s.pending ? (s.cwd ?? undefined) : undefined}
          className={cn(
            ROW,
            "group/row",
            indent,
            selected ? "bg-selection hover:bg-selection" : ["text-text/78", MENU_OPEN],
          )}
        >
          {done ? (
            <span
              data-testid="live-dot"
              data-state="done"
              title="已完成"
              className="size-2 shrink-0 rounded-full bg-accent"
            />
          ) : live ? (
            <LiveDot state={live} title={LIVE_TITLE[live]} testId="live-dot" />
          ) : (
            dotSlot && <span className="w-2 shrink-0" aria-hidden />
          )}
          <span className="min-w-0 flex-1 truncate">{s.title}</span>
          {live === "waiting" && (
            <span
              data-testid="waiting-tag"
              className="shrink-0 rounded border border-tag-border bg-tag px-1 text-[11px] leading-[15px] font-semibold text-tag-text"
            >
              等待作答
            </span>
          )}
          {done && (
            <span
              data-testid="done-tag"
              className="shrink-0 rounded border border-accent-border bg-accent-soft px-1 text-[11px] leading-[15px] font-semibold text-accent dark:text-text"
            >
              已完成
            </span>
          )}
          {s.workers.length > 0 && onToggleWorkers && (
            <button
              type="button"
              data-testid="worker-toggle"
              aria-expanded={workersOpen}
              aria-label={workersOpen ? "收起 haa Worker" : `显示 ${s.workers.length} 个 haa Worker`}
              onClick={(e) => {
                e.stopPropagation();
                onToggleWorkers();
              }}
              className="flex shrink-0 items-center gap-[3px] rounded px-1 py-0.5 text-[11px] font-medium text-agy tabular-nums hover:bg-agy-bg focus-ring"
            >
              <Bot size={12} strokeWidth={2} aria-hidden />
              {s.workers.length}
            </button>
          )}
          {chip && (
            <span className="max-w-[110px] shrink-0 truncate rounded bg-text/8 px-[5px] text-[11px] text-secondary">
              {chip}
            </span>
          )}
          {plainTag && !s.pending && tag && (
            <span className={cn("max-w-[88px] shrink-0 truncate text-[11px]", meta)}>{tag}</span>
          )}
          {time && !s.pending && (
            <span data-testid="row-time" className={cn("shrink-0 text-[11px]", WHEN, meta)}>
              {formatRelative(s.timeMs)}
            </span>
          )}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <RenameItem s={s} />
      </ContextMenuContent>
    </ContextMenu>
  );
}

/**
 * A haa Worker listed under the Session that dispatched it: its name, its first Task, when it was launched. Opens that
 * Session where it launched the Worker.
 */
function WorkerRow({ owner, w, depth }: { owner: SideSession; w: HaaWorkerRef; depth: 0 | 1 | 2 }) {
  const qc = useQueryClient();
  return (
    <button
      type="button"
      data-testid="worker-row"
      title={[w.name, w.title].filter(Boolean).join(" · ")}
      onClick={() => void openWorkerLaunch(qc, owner.id, w)}
      className={cn(
        ROW,
        depth === 2 ? "pl-[62px]" : depth === 1 ? "pl-[46px]" : "pl-[26px]",
        "group/row text-text/78 hover:bg-text/5",
      )}
    >
      <span className="w-[72px] shrink-0 truncate font-mono text-[11px] text-agy">{w.name ?? "—"}</span>
      <span className="min-w-0 flex-1 truncate">{w.title ?? ""}</span>
      <span className={cn("shrink-0 text-[11px] text-tertiary", WHEN)}>{formatRelative(w.startedMs)}</span>
    </button>
  );
}

/** Mounted only while the menu is open. `/rename` needs the prompt: a Connected Session that is idle. */
function RenameItem({ s }: { s: SideSession }) {
  const setRenaming = useUi((u) => u.setRenaming);
  const why = useConnect((st) => {
    const c = connFor(st, s.id);
    if (!c || !isLive(c)) return "Connect 后可用";
    return c.state === "idle" ? null : "空闲时可用";
  });
  return (
    <ContextMenuItem
      disabled={why != null}
      className="data-[disabled]:text-secondary"
      onSelect={() => setRenaming({ id: s.id, title: s.pending ? "" : s.title })}
    >
      重命名
      {why && <span className="ml-3 text-[12px] text-secondary">{why}</span>}
    </ContextMenuItem>
  );
}
