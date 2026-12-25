import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProjectSummary, SessionSummary, SidebarProject } from "@/ipc/bindings";
import type { LsEntry } from "@/ipc/protocol/ccrpc";

const queryData = vi.hoisted(() => ({
  sessions: [] as SessionSummary[],
  projects: [] as ProjectSummary[],
  sidebarProjects: [] as SidebarProject[],
}));

vi.mock("@tanstack/react-query", () => ({
  useQueryClient: () => ({
    setQueryData: vi.fn(),
    invalidateQueries: vi.fn(),
  }),
}));

vi.mock("@/queries", () => ({
  queryKeys: { sidebarProjects: ["sidebar-projects"] },
  useAllSessions: (enabled = true) => ({ data: enabled ? queryData.sessions : undefined }),
  useProjects: () => ({ data: queryData.projects }),
  useSidebarProjects: () => ({ data: queryData.sidebarProjects }),
  useSessionList: () => ({ data: queryData.sessions }),
  useIndexStatus: () => ({ data: undefined }),
}));

import { useConnect } from "@/features/connect";
import { useUi } from "@/state/ui";
import * as groups from "./groups";
import { useFilteredRows } from "./index";
import { useSidebar } from "./Sidebar";

const NOW = Date.UTC(2026, 10, 6, 12);

const project = (id: string, path: string): ProjectSummary => ({
  id,
  path,
  displayName: id,
  missing: false,
  sessionCount: 1,
  lastActiveMs: NOW,
});

const session = (id: string, projectId: string, lastPromptMs = NOW): SessionSummary => ({
  id,
  projectId,
  title: id,
  titleSource: "ai",
  createdMs: lastPromptMs,
  lastActiveMs: lastPromptMs,
  lastPromptMs,
  messageCount: 1,
  toolCallCount: 0,
  subagentCount: 0,
  tokens: { input: 0, output: 0, cacheRead: 0, cacheCreation: 0 },
  cost: 0,
  unpricedMessages: 0,
  gitBranch: null,
  live: { status: "idle", rawStatus: "idle", waitingFor: null, pid: 1 },
  forkOrigin: null,
  primaryModel: null,
  editedProjectIds: [],
  haaWorkers: [],
});

const lsEntry = (
  session_id: string,
  cwd: string | null,
  status: string | null = "idle",
  title: string | null = null,
): LsEntry => ({
  holder_id: `h-${session_id}`,
  session_id,
  status,
  cwd,
  plugin: true,
  claude_pid: 123,
  version: "1.0.0",
  title,
});

/** Minimal DOM container for mounting hook-only components returning `null` in Node Vitest. */
function createMinimalContainer(): Element {
  const doc: Record<string, unknown> = {
    nodeType: 9,
    activeElement: null,
    body: null,
    documentElement: { style: {} },
    addEventListener: () => {},
    removeEventListener: () => {},
    createElement: (tag: string) => ({
      nodeType: 1,
      tagName: tag.toUpperCase(),
      ownerDocument: doc,
      childNodes: [],
      appendChild: () => {},
      removeChild: () => {},
      insertBefore: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
      style: {},
    }),
  };
  doc.defaultView = { document: doc, HTMLIFrameElement: class {} };
  return {
    nodeType: 1,
    tagName: "DIV",
    ownerDocument: doc,
    childNodes: [],
    appendChild: () => {},
    removeChild: () => {},
    insertBefore: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    style: {},
  } as unknown as Element;
}

function mountHook<T>(useHook: () => T) {
  let current!: T;
  function Harness() {
    current = useHook();
    return null;
  }
  const container = createMinimalContainer();
  const root = createRoot(container);
  act(() => {
    root.render(createElement(Harness));
  });
  return {
    get current() {
      return current;
    },
    rerender() {
      act(() => {
        root.render(createElement(Harness));
      });
    },
    unmount() {
      act(() => {
        root.unmount();
      });
    },
  };
}

const g = globalThis as Record<string, unknown>;
let savedActEnv: unknown;
let savedWindow: unknown;
let savedDocument: unknown;

beforeEach(() => {
  savedActEnv = g.IS_REACT_ACT_ENVIRONMENT;
  savedWindow = g.window;
  savedDocument = g.document;
  g.IS_REACT_ACT_ENVIRONMENT = true;
  if (!g.window) g.window = globalThis;
  if (!g.document) g.document = createMinimalContainer().ownerDocument;

  queryData.projects = [project("p1", "/w/p1"), project("p2", "/w/p2")];
  queryData.sessions = [session("s1", "p1", NOW - 1000), session("s2", "p2", NOW - 2000)];
  queryData.sidebarProjects = [{ path: "/w/p1" }, { path: "/w/p2" }];
  useConnect.setState({ ls: [lsEntry("s1", "/w/p1", "idle", "initial")], forking: {} });
  useUi.setState({ projectIds: [], statsDrill: null });
});

afterEach(() => {
  vi.restoreAllMocks();
  g.IS_REACT_ACT_ENVIRONMENT = savedActEnv;
  g.window = savedWindow;
  g.document = savedDocument;
});

describe("sidebar reference stability across unrelated ccrpc ls updates", () => {
  it("keeps useSidebar's Sidebar reference identical and skips buildSidebar when only indexed ls entries change", () => {
    const spy = vi.spyOn(groups, "buildSidebar");
    const hook = mountHook(() => useSidebar());

    const initialSidebar = hook.current.sidebar;
    expect(initialSidebar).not.toBeNull();
    expect(spy).toHaveBeenCalledTimes(1);

    // Repeated ccrpc ls ticks modifying status and title of already-indexed sessions.
    for (let i = 0; i < 5; i++) {
      act(() => {
        useConnect.setState({
          ls: [
            lsEntry("s1", "/w/p1", i % 2 === 0 ? "busy" : "waiting", `title-${i}`),
            lsEntry("s2", "/w/p2", "idle", `other-${i}`),
          ],
        });
      });
      expect(hook.current.sidebar).toBe(initialSidebar);
    }
    expect(spy).toHaveBeenCalledTimes(1);

    // Adding an unindexed session triggers a rebuild with the pending placeholder.
    act(() => {
      useConnect.setState({
        ls: [lsEntry("s1", "/w/p1", "busy", "title-5"), lsEntry("pending-1", "/w/p1", "idle", null)],
      });
    });
    const withPending = hook.current.sidebar;
    expect(withPending).not.toBe(initialSidebar);
    expect(withPending?.live.some((s) => s.id === "pending-1" && s.pending)).toBe(true);
    expect(spy).toHaveBeenCalledTimes(2);

    // Unrelated ls update while pending session's id/cwd/status are unchanged skips buildSidebar.
    act(() => {
      useConnect.setState({
        ls: [lsEntry("s1", "/w/p1", "idle", "title-6"), lsEntry("pending-1", "/w/p1", "idle", "ignored-title")],
      });
    });
    expect(hook.current.sidebar).toBe(withPending);
    expect(spy).toHaveBeenCalledTimes(2);

    // Changing the pending session's status triggers a rebuild.
    act(() => {
      useConnect.setState({
        ls: [lsEntry("s1", "/w/p1", "idle", "title-6"), lsEntry("pending-1", "/w/p1", "busy", null)],
      });
    });
    const withBusyPending = hook.current.sidebar;
    expect(withBusyPending).not.toBe(withPending);
    expect(withBusyPending?.live.find((s) => s.id === "pending-1")?.live).toBe("busy");
    expect(spy).toHaveBeenCalledTimes(3);

    // Marking the pending session as forking removes its placeholder row.
    act(() => {
      useConnect.setState({
        forking: { "f-1": { at: null, sessionId: "pending-1" } },
      });
    });
    const afterForking = hook.current.sidebar;
    expect(afterForking).not.toBe(withBusyPending);
    expect(afterForking?.live.some((s) => s.id === "pending-1")).toBe(false);
    expect(spy).toHaveBeenCalledTimes(4);

    // Clearing forking while still unindexed restores the placeholder row.
    act(() => {
      useConnect.setState({ forking: {} });
    });
    const afterUnforking = hook.current.sidebar;
    expect(afterUnforking).not.toBe(afterForking);
    expect(afterUnforking?.live.some((s) => s.id === "pending-1" && s.pending)).toBe(true);
    expect(spy).toHaveBeenCalledTimes(5);

    hook.unmount();
  });

  it("keeps FilteredList rows reference identical and skips buildSidebar when only indexed ls entries change", () => {
    useUi.setState({ projectIds: ["p1"], statsDrill: null });
    const spy = vi.spyOn(groups, "buildSidebar");
    const filteredData = [queryData.sessions[0]!];
    const projects = queryData.projects;

    const hook = mountHook(() => useFilteredRows(filteredData, projects));
    const initialRows = hook.current;
    expect(initialRows.map((r) => r.id)).toEqual(["s1"]);
    expect(spy).toHaveBeenCalledTimes(1);

    for (let i = 0; i < 5; i++) {
      act(() => {
        useConnect.setState({
          ls: [
            lsEntry("s1", "/w/p1", i % 2 === 0 ? "busy" : "idle", `tick-${i}`),
            lsEntry("s2", "/w/p2", "waiting", `other-${i}`),
          ],
        });
      });
      expect(hook.current).toBe(initialRows);
    }
    expect(spy).toHaveBeenCalledTimes(1);

    // Adding an unindexed session inside the filtered project updates rows.
    act(() => {
      useConnect.setState({
        ls: [lsEntry("s1", "/w/p1", "idle", "tick-5"), lsEntry("pending-p1", "/w/p1/sub", "waiting", null)],
      });
    });
    const withPending = hook.current;
    expect(withPending).not.toBe(initialRows);
    expect(withPending.map((r) => r.id)).toEqual(["pending-p1", "s1"]);
    expect(spy).toHaveBeenCalledTimes(2);

    hook.unmount();
  });
});
