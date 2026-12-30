import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, memo, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Node, SubagentRun, Transcript } from "@/ipc/bindings";
import type { Task } from "@/ipc/protocol/ccrpc";
import { asstNode, call, userNode } from "@/mocks/data/builders";
import { queryKeys } from "@/queries/hooks";
import { applyChanges } from "@/queries/transcript";
import { MAIN_SCOPE, useUi } from "@/state/ui";
import { useConnect } from "@/features/connect/state/store";
import { foldTurns } from "./fold";
import { buildRows, type Row } from "./grouping";
import { reconcileRows, useRows } from "./listHooks";
import { RowView } from "./nodes";
import * as AgentCardMod from "./nodes/AgentCard";
import { SubagentCard } from "./nodes/Agents";
import * as AssistantMod from "./nodes/Assistant";
import { PromptActionsContext, TranscriptContext, type TranscriptCtx } from "./nodes/scroll";

/** Minimal DOM shim so React 19 `createRoot` can mount real components in Vitest's Node environment. */
function installDomShim() {
  class FakeNode {
    nodeType: number;
    childNodes: FakeNode[] = [];
    parentNode: FakeNode | null = null;
    ownerDocument: FakeDocument;
    constructor(nodeType: number, doc: FakeDocument) {
      this.nodeType = nodeType;
      this.ownerDocument = doc;
    }
    get firstChild() {
      return this.childNodes[0] ?? null;
    }
    get lastChild() {
      return this.childNodes[this.childNodes.length - 1] ?? null;
    }
    get nextSibling(): FakeNode | null {
      if (!this.parentNode) return null;
      const i = this.parentNode.childNodes.indexOf(this);
      return i >= 0 ? (this.parentNode.childNodes[i + 1] ?? null) : null;
    }
    appendChild<T extends FakeNode>(child: T): T {
      if (child.parentNode) child.parentNode.removeChild(child);
      child.parentNode = this;
      this.childNodes.push(child);
      return child;
    }
    insertBefore<T extends FakeNode>(child: T, ref: FakeNode | null): T {
      if (!ref) return this.appendChild(child);
      if (child.parentNode) child.parentNode.removeChild(child);
      const i = this.childNodes.indexOf(ref);
      child.parentNode = this;
      if (i < 0) this.childNodes.push(child);
      else this.childNodes.splice(i, 0, child);
      return child;
    }
    removeChild<T extends FakeNode>(child: T): T {
      const i = this.childNodes.indexOf(child);
      if (i >= 0) this.childNodes.splice(i, 1);
      child.parentNode = null;
      return child;
    }
    contains(other: FakeNode | null): boolean {
      for (let cur = other; cur; cur = cur.parentNode) if (cur === this) return true;
      return false;
    }
  }

  class FakeText extends FakeNode {
    private _val: string;
    constructor(val: string, doc: FakeDocument) {
      super(3, doc);
      this._val = val;
    }
    get nodeValue() {
      return this._val;
    }
    set nodeValue(v: string) {
      this._val = String(v);
    }
    get textContent() {
      return this._val;
    }
    set textContent(v: string) {
      this._val = String(v);
    }
  }

  class FakeElement extends FakeNode {
    tagName: string;
    namespaceURI = "http://www.w3.org/1999/xhtml";
    attributes = new Map<string, string>();
    style: Record<string, string> = {};
    dataset: Record<string, string> = {};
    scrollTop = 0;
    scrollHeight = 1000;
    clientHeight = 600;
    constructor(tag: string, doc: FakeDocument) {
      super(1, doc);
      this.tagName = tag.toUpperCase();
    }
    get children() {
      return this.childNodes.filter((c) => c.nodeType === 1);
    }
    get textContent(): string {
      return this.childNodes.map((c) => ("textContent" in c ? (c as FakeText).textContent : "")).join("");
    }
    set textContent(v: string) {
      this.childNodes = [];
      if (v) this.appendChild(new FakeText(v, this.ownerDocument));
    }
    setAttribute(k: string, v: string) {
      this.attributes.set(k, String(v));
    }
    getAttribute(k: string) {
      return this.attributes.get(k) ?? null;
    }
    removeAttribute(k: string) {
      this.attributes.delete(k);
    }
    hasAttribute(k: string) {
      return this.attributes.has(k);
    }
    addEventListener() {}
    removeEventListener() {}
    dispatchEvent() {
      return true;
    }
    getBoundingClientRect() {
      return { top: 0, bottom: 100, left: 0, right: 600, width: 600, height: 100, x: 0, y: 0, toJSON() {} };
    }
    querySelector() {
      return null;
    }
    querySelectorAll() {
      return [];
    }
    focus() {}
    blur() {}
  }

  class FakeDocument extends FakeNode {
    body: FakeElement;
    documentElement: FakeElement;
    activeElement: FakeElement | null = null;
    defaultView: unknown;
    constructor() {
      super(9, null as unknown as FakeDocument);
      this.ownerDocument = this;
      this.documentElement = new FakeElement("html", this);
      this.body = new FakeElement("body", this);
      this.documentElement.appendChild(this.body);
    }
    createElement(tag: string) {
      return new FakeElement(tag, this);
    }
    createElementNS(_ns: string, tag: string) {
      return new FakeElement(tag, this);
    }
    createTextNode(text: string) {
      return new FakeText(text, this);
    }
    createComment(text: string) {
      return new FakeText(text, this);
    }
    addEventListener() {}
    removeEventListener() {}
    getElementById() {
      return null;
    }
  }

  const doc = new FakeDocument();
  const win = {
    document: doc,
    navigator: { userAgent: "node" },
    addEventListener() {},
    removeEventListener() {},
    setInterval,
    clearInterval,
    setTimeout,
    clearTimeout,
    requestAnimationFrame: (cb: FrameRequestCallback) => setTimeout(() => cb(Date.now()), 0),
    cancelAnimationFrame: (id: number) => clearTimeout(id),
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
    getComputedStyle: () => ({}),
    HTMLElement: FakeElement,
    HTMLIFrameElement: FakeElement,
    Element: FakeElement,
    Node: FakeNode,
    SVGElement: FakeElement,
  };
  doc.defaultView = win;

  const prev = {
    window: globalThis.window,
    document: globalThis.document,
    Node: globalThis.Node,
    Element: globalThis.Element,
    HTMLElement: globalThis.HTMLElement,
    HTMLIFrameElement: globalThis.HTMLIFrameElement,
    ResizeObserver: globalThis.ResizeObserver,
    MutationObserver: globalThis.MutationObserver,
    requestAnimationFrame: globalThis.requestAnimationFrame,
    cancelAnimationFrame: globalThis.cancelAnimationFrame,
    IS_REACT_ACT_ENVIRONMENT: (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT,
  };

  Object.assign(globalThis, {
    window: win,
    document: doc,
    Node: FakeNode,
    Element: FakeElement,
    HTMLElement: FakeElement,
    HTMLIFrameElement: FakeElement,
    ResizeObserver: class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
    MutationObserver: class {
      observe() {}
      disconnect() {}
      takeRecords() {
        return [];
      }
    },
    requestAnimationFrame: win.requestAnimationFrame,
    cancelAnimationFrame: win.cancelAnimationFrame,
    IS_REACT_ACT_ENVIRONMENT: true,
  });

  const container = doc.createElement("div");
  doc.body.appendChild(container);
  return {
    container: container as unknown as Element,
    cleanup: () => {
      Object.assign(globalThis, prev);
    },
  };
}

const makeRun = (agentId: string, o: Partial<SubagentRun> = {}): SubagentRun => ({
  agentId,
  agentType: "Explore",
  description: `desc-${agentId}`,
  name: agentId,
  parentAgentId: null,
  spawnDepth: 1,
  toolUseId: `tu-${agentId}`,
  workflowRunId: null,
  isAsync: true,
  status: "running",
  model: "claude-sonnet-4-6",
  messageCount: 2,
  toolCallCount: 1,
  tokens: { input: 10, output: 10, cacheRead: 0, cacheCreation: 0 },
  startedMs: 1_000,
  endedMs: null,
  promptPreview: null,
  finalText: null,
  teammate: false,
  color: null,
  ...o,
});

const makeTask = (id: string, o: Partial<Task> = {}): Task => ({
  id,
  kind: "agent",
  tool_use_id: null,
  description: null,
  command: null,
  status: "running",
  idle: false,
  ...o,
});

const textBlock = (text: string) => ({ kind: "text" as const, text });

function makeMultiTurnTranscript(sessionId = "s-live"): Transcript {
  const nodes: Node[] = [
    userNode("u1", 1_000, "First prompt"),
    asstNode("a1-tool", 2_000, [call("tu1", "Read", { file_path: "/a.ts" }, { text: "ok" })]),
    asstNode("a1-ans", 3_000, [textBlock("First answer")]),
    userNode("u2", 4_000, "Second prompt"),
    asstNode("a2-tool", 5_000, [call("tu2", "Read", { file_path: "/b.ts" }, { text: "ok" })]),
    asstNode("a2-ans", 6_000, [textBlock("Second answer")]),
    userNode("u3", 7_000, "Third prompt"),
    asstNode("a3-1", 8_000, [textBlock("Working on turn 3...")]),
  ];
  return {
    sessionId,
    scope: MAIN_SCOPE,
    revision: 1,
    nodes,
    branchPoints: [],
    hiddenCount: 0,
    inherited: null,
    subagents: [],
    workflows: [],
    orphanSubagentIds: [],
  };
}

describe("transcript live-append stability", () => {
  let dom: ReturnType<typeof installDomShim>;

  beforeEach(() => {
    dom = installDomShim();
    useUi.setState({ sessionId: "s-live", panelStack: [], expanded: {}, branchChoices: [], showHidden: false });
    useConnect.setState({ conns: {} });
  });

  afterEach(() => {
    vi.restoreAllMocks();
    dom.cleanup();
  });

  it("preserves exact Row identities for all completed earlier turns across applyChanges append", () => {
    const t1 = makeMultiTurnTranscript();
    const g1 = foldTurns(
      buildRows({
        nodes: t1.nodes,
        branchPoints: t1.branchPoints,
        subagents: t1.subagents,
        workflows: t1.workflows,
        inherited: t1.inherited,
        orphanSubagentIds: t1.orphanSubagentIds,
        showHidden: false,
        inheritedExpanded: false,
        running: true,
      }),
      {},
    );

    const t2 = applyChanges(t1, {
      revision: 2,
      keep: t1.nodes.length,
      changed: [],
      added: [asstNode("a3-2", 9_000, [textBlock("More live output")])],
      hiddenCount: 0,
      inherited: null,
      branchPoints: null,
      subagents: null,
      workflows: null,
      orphanSubagentIds: null,
    });
    const g2Raw = foldTurns(
      buildRows({
        nodes: t2.nodes,
        branchPoints: t2.branchPoints,
        subagents: t2.subagents,
        workflows: t2.workflows,
        inherited: t2.inherited,
        orphanSubagentIds: t2.orphanSubagentIds,
        showHidden: false,
        inheritedExpanded: false,
        running: true,
      }),
      {},
    );
    const reconciled = reconcileRows(g1.rows, g2Raw.rows);

    const earlierBefore = g1.rows.filter((r) => r.turn < 2);
    const earlierAfter = reconciled.filter((r) => r.turn < 2);
    expect(earlierBefore.length).toBeGreaterThan(0);
    expect(earlierAfter.length).toBe(earlierBefore.length);
    for (let i = 0; i < earlierBefore.length; i++) {
      expect(earlierAfter[i]).toBe(earlierBefore[i]);
    }
    // Newly appended row is present at the end.
    expect(reconciled.some((r) => r.key === "a3-2#0")).toBe(true);
  });

  it("keeps TranscriptContext identity stable across live appends and serves fresh ref-backed lookups", async () => {
    const { TranscriptList } = await import("./Transcript");
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });

    const providerValues: TranscriptCtx[] = [];
    const OrigProvider = TranscriptContext.Provider;
    const SpyProvider = (({ value, children }: { value: TranscriptCtx | null; children?: ReactNode }) => {
      if (value) providerValues.push(value);
      return <OrigProvider value={value}>{children}</OrigProvider>;
    }) as typeof TranscriptContext.Provider;
    TranscriptContext.Provider = SpyProvider;

    const root = createRoot(dom.container);
    try {
      const t1 = makeMultiTurnTranscript();
      act(() => {
        root.render(
          <QueryClientProvider client={qc}>
            <TranscriptList transcript={t1} ready scope={MAIN_SCOPE} />
          </QueryClientProvider>,
        );
      });
      expect(providerValues.length).toBeGreaterThanOrEqual(1);
      const ctx1 = providerValues[providerValues.length - 1]!;
      expect(ctx1.toolNode("tu1")).toBe("a1-tool");
      expect(ctx1.runs().size).toBe(0);
      expect(ctx1.peerName("uds:peer-1")).toBeUndefined();

      // Live append adds a new tool call, a new subagent run, and a peer message with a new peer name.
      const newRun = makeRun("ag-new", { toolUseId: "tu-new" });
      const peerMsg: Node = {
        id: "u-peer",
        timestampMs: 9_000,
        hidden: false,
        inherited: false,
        body: {
          kind: "userPrompt",
          text: "",
          origin: { kind: "peer", source: "session", from: "PeerAlpha" },
          images: [],
          relayed: [
            {
              from: "PeerAlpha",
              address: "uds:peer-1",
              color: null,
              summary: null,
              body: "hi",
              preview: "",
              event: null,
            },
          ],
        },
      };
      const newCallNode = asstNode("a3-call", 9_500, [
        call("tu-new", "Agent", { description: "new" }, null, { subagentId: "ag-new" }),
      ]);
      const t2 = applyChanges(t1, {
        revision: 2,
        keep: t1.nodes.length,
        changed: [],
        added: [peerMsg, newCallNode],
        hiddenCount: 0,
        inherited: null,
        branchPoints: null,
        subagents: [newRun],
        workflows: null,
        orphanSubagentIds: null,
      });

      act(() => {
        root.render(
          <QueryClientProvider client={qc}>
            <TranscriptList transcript={t2} ready scope={MAIN_SCOPE} />
          </QueryClientProvider>,
        );
      });

      const ctx2 = providerValues[providerValues.length - 1]!;
      // Exact same TranscriptContext object identity!
      expect(ctx2).toBe(ctx1);
      // Ref-backed lookups immediately reflect the newly appended data without stale values!
      expect(ctx2.runs().get("ag-new")).toBe(newRun);
      expect(ctx2.toolNode("tu-new")).toBe("a3-call");
      expect(ctx2.peerName("uds:peer-1")).toBe("PeerAlpha");
    } finally {
      act(() => root.unmount());
      TranscriptContext.Provider = OrigProvider;
    }
  });

  it("does not re-render mounted RowView instances for earlier turns when a new assistant node appends", () => {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
    const renderCounts = new Map<string, number>();

    const origAssistantRow = AssistantMod.AssistantRow;
    vi.spyOn(AssistantMod, "AssistantRow").mockImplementation((props) => {
      renderCounts.set(props.row.key, (renderCounts.get(props.row.key) ?? 0) + 1);
      return origAssistantRow(props);
    });

    const stableCtx: TranscriptCtx = {
      sessionId: "s-live",
      scope: MAIN_SCOPE,
      runs: () => new Map(),
      toolNode: () => undefined,
      openAgent: () => {},
      activeAgentId: null,
      openWorker: () => {},
      activeWorkerId: null,
      peerName: () => undefined,
      turnOf: () => ({ startMs: null, messageIds: [] }),
    };
    const stableActions = { rewindable: new Set<string>(), forkable: new Set<string>() };

    function Harness({ transcript }: { transcript: Transcript }) {
      const { grouping } = useRows(transcript, null, true);
      return (
        <TranscriptContext.Provider value={stableCtx}>
          <PromptActionsContext.Provider value={stableActions}>
            {grouping.rows.map((row: Row) => (
              <RowView key={row.key} row={row} />
            ))}
          </PromptActionsContext.Provider>
        </TranscriptContext.Provider>
      );
    }

    const root = createRoot(dom.container);
    try {
      const t1 = makeMultiTurnTranscript();
      act(() => {
        root.render(
          <QueryClientProvider client={qc}>
            <Harness transcript={t1} />
          </QueryClientProvider>,
        );
      });

      expect(renderCounts.get("a1-ans#0")).toBe(1);
      expect(renderCounts.get("a2-ans#0")).toBe(1);
      expect(renderCounts.get("a3-1#0")).toBe(1);

      const t2 = applyChanges(t1, {
        revision: 2,
        keep: t1.nodes.length,
        changed: [],
        added: [asstNode("a3-2", 9_000, [textBlock("Appended live text")])],
        hiddenCount: 0,
        inherited: null,
        branchPoints: null,
        subagents: null,
        workflows: null,
        orphanSubagentIds: null,
      });

      act(() => {
        root.render(
          <QueryClientProvider client={qc}>
            <Harness transcript={t2} />
          </QueryClientProvider>,
        );
      });

      // Completed earlier turns' RowView instances did NOT re-render!
      expect(renderCounts.get("a1-ans#0")).toBe(1);
      expect(renderCounts.get("a2-ans#0")).toBe(1);
      // Newly appended row rendered once.
      expect(renderCounts.get("a3-2#0")).toBe(1);
    } finally {
      act(() => root.unmount());
    }
  });

  it("does not re-render SubagentCard on unrelated transcript node appends, and updates only when its own RunState changes", () => {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
    const req = { sessionId: "s-live", scope: MAIN_SCOPE, branchChoices: [], includeHidden: false };

    const mate1 = makeRun("mate-1", { teammate: true, description: "Work 1", status: "running" });
    const mate2 = makeRun("mate-2", { teammate: true, description: "Work 2", status: "running" });
    const doneRun = makeRun("bg-done", { isAsync: true, status: "completed", endedMs: 2_000 });
    const t1: Transcript = { ...makeMultiTurnTranscript(), subagents: [mate1, mate2, doneRun] };

    qc.setQueryData(queryKeys.session("s-live"), {
      summary: { id: "s-live", live: { pid: 123 } },
      haaTasks: [],
    });
    qc.setQueryData(queryKeys.transcript(req), t1);

    useConnect.setState({
      conns: {
        c1: {
          conn: "c1",
          sessionId: "s-live",
          state: "running",
          ready: true,
          procExit: null,
          sessionExited: false,
          startFailed: null,
          tasks: [
            makeTask("t-1", { description: "Work 1", idle: false }),
            makeTask("t-2", { description: "Work 2", idle: false }),
          ],
          requests: [],
          codeCalls: [],
          pendingTexts: [],
        } as never,
      },
    });

    const cardRenders = new Map<string, number>();
    const origFrame = AgentCardMod.AgentCardFrame;
    vi.spyOn(AgentCardMod, "AgentCardFrame").mockImplementation((props) => {
      const id = String(props.attrs?.["data-agent-id"] ?? "");
      if (id) cardRenders.set(id, (cardRenders.get(id) ?? 0) + 1);
      return origFrame(props);
    });
    const MemoCard = memo(SubagentCard);

    const stableCtx: TranscriptCtx = {
      sessionId: "s-live",
      scope: MAIN_SCOPE,
      runs: () => new Map([mate1, mate2, doneRun].map((r) => [r.agentId, r])),
      toolNode: () => undefined,
      openAgent: () => {},
      activeAgentId: null,
      openWorker: () => {},
      activeWorkerId: null,
      peerName: () => undefined,
      turnOf: () => ({ startMs: null, messageIds: [] }),
    };

    const root = createRoot(dom.container);
    try {
      act(() => {
        root.render(
          <QueryClientProvider client={qc}>
            <TranscriptContext.Provider value={stableCtx}>
              <MemoCard run={mate1} />
              <MemoCard run={mate2} />
              <MemoCard run={doneRun} />
            </TranscriptContext.Provider>
          </QueryClientProvider>,
        );
      });

      expect(cardRenders.get("mate-1")).toBe(1);
      expect(cardRenders.get("mate-2")).toBe(1);
      expect(cardRenders.get("bg-done")).toBe(1);

      // Append an unrelated assistant node to the transcript in TanStack Query cache.
      const t2 = applyChanges(t1, {
        revision: 2,
        keep: t1.nodes.length,
        changed: [],
        added: [asstNode("a3-live", 9_000, [textBlock("Unrelated live text")])],
        hiddenCount: 0,
        inherited: null,
        branchPoints: null,
        subagents: null,
        workflows: null,
        orphanSubagentIds: null,
      });

      act(() => {
        qc.setQueryData(queryKeys.transcript(req), t2);
      });

      // None of the SubagentCards re-rendered on the unrelated transcript append!
      expect(cardRenders.get("mate-1")).toBe(1);
      expect(cardRenders.get("mate-2")).toBe(1);
      expect(cardRenders.get("bg-done")).toBe(1);

      // Now flip mate-1 to idle in ccrpc tasks; mate-1 updates while bg-done stays untouched.
      act(() => {
        useConnect.setState((s) => ({
          conns: {
            ...s.conns,
            c1: {
              ...s.conns.c1!,
              tasks: [
                makeTask("t-1", { description: "Work 1", idle: true }),
                makeTask("t-2", { description: "Work 2", idle: false }),
              ],
            },
          },
        }));
      });

      expect(cardRenders.get("mate-1")).toBeGreaterThanOrEqual(2);
      expect(cardRenders.get("bg-done")).toBe(1);
      expect(dom.container.textContent).toContain("空闲");
    } finally {
      act(() => root.unmount());
    }
  });
});
