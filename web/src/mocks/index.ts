import type {
  AppInfo,
  BranchChoice,
  FindMatch,
  FindRequest,
  FindResult,
  IndexStatus,
  JumpRequest,
  JumpTarget,
  LiveChanged,
  LiveState,
  Node,
  ProjectSummary,
  SearchGroup,
  SearchHit,
  SearchRequest,
  SearchResponse,
  SearchRole,
  SessionDetail,
  SessionQuery,
  SessionsChanged,
  SessionSummary,
  SidebarProject,
  SlashCommand,
  SnippetPart,
  Stats,
  SubagentRun,
  StatsRequest,
  ToolCall,
  ToolDetail,
  Transcript,
  TranscriptChanges,
  TranscriptRequest,
  TranscriptScope,
} from "@/ipc/bindings";
import type { Api, Unlisten } from "@/ipc/api";
import { appError, attentionOnLive, createMockCcrpc } from "./ccrpc";
import { createMockHaa } from "./haa";
import { createMockPlan } from "./plan";
import { NOW, sumTok, tok, TINY_PNG_BASE64 } from "@/mocks/data/builders";
import {
  appInfo,
  buildMockStats,
  diagnostics,
  indexStatus as indexStatusSeed,
  slashCommands,
  slashViews,
  completeMockPaths,
} from "@/mocks/data/misc";
import { parseQuery } from "@/features/search/match";
import { projectBase } from "@/mocks/data/projects";
import {
  PERSISTED_FULL,
  RICH_ID,
  richAgentNodes,
  richAlt,
  richAliases,
  richBranch,
  richSubagents,
  richWorkflows,
} from "@/mocks/data/rich";
import { richModelCosts, sessionData } from "@/mocks/data/sessions";
import { workerFiles } from "@/mocks/data/haaWorkers";

const LATENCY_MS = 30;

type EventName = "sessionsChanged" | "liveChanged" | "indexStatus" | "pricesChanged" | "openUrl" | "workerFilesChanged";

declare global {
  interface Window {
    /** E2E hooks, installed only by the mock API. */
    /** E2E spy: clipboard / Finder calls and search queries (args: [query]) made through the mock API. */
    __cvCalls?: Array<{
      method: "copyText" | "revealSessionFile" | "syncSession" | "search" | "findInSession";
      args: unknown[];
    }>;
    __cvMock?: {
      emit(eventName: string, payload: unknown): void;
      setLive(sessionId: string, state: LiveState | null): void;
      appendNode(sessionId: string, node: Node): void;
      /** Changes one of the rich Session's Subagent Runs (its state, say), as a later read of its files would. */
      patchSubagent(agentId: string, patch: Partial<SubagentRun>): void;
      /** A prompt sent after a rewind is indexed: the Main Line leaves the nodes from `atNodeId` on, ends with `node`. */
      forkMain(sessionId: string, atNodeId: string, node: Node): void;
      /** `sessionId` was moved to the background and is carried on in `by`, or is shown again (`null`); its sync is reported. */
      supersede(sessionId: string, by: string | null): void;
      /** The system opens a `codeck://` link. */
      openUrl(url: string): void;
      /** Holds `getStats` responses pending until `releaseStats()` (or `holdStats(false)`) for placeholder E2E tests. */
      holdStats(on: boolean): void;
      releaseStats(): void;
      /** `listSlashCommands` from now on gives `f` of the usual list (a claude with other commands). */
      editSlashCommands(f: (list: SlashCommand[]) => SlashCommand[]): void;
    };
  }
}

/** Local calendar day `YYYY-MM-DD`. */
function localDay(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

// ---- search documents -------------------------------------------------------------------------

interface Doc {
  sessionId: string;
  nodeId: string;
  agentId: string | null;
  toolUseId: string | null;
  role: SearchRole;
  timestampMs: number | null;
  onMainLine: boolean;
  text: string;
  hidden: boolean;
}

/** AskUserQuestion answers and notes are searchable as the user's words. */
interface AskExtra {
  questions?: unknown;
  answers?: Record<string, string>;
  annotations?: Record<string, { notes?: string }>;
}

function docsOf(sessionId: string, nodes: Node[], agentId: string | null, onMainLine: boolean): Doc[] {
  const out: Doc[] = [];
  const push = (n: Node, role: SearchRole, text: string, toolUseId: string | null = null) =>
    out.push({
      sessionId,
      nodeId: n.id,
      agentId,
      toolUseId,
      role,
      timestampMs: n.timestampMs,
      onMainLine,
      text,
      hidden: n.hidden,
    });
  for (const n of nodes) {
    const b = n.body;
    if (b.kind === "userPrompt") push(n, "user", b.text);
    else if (b.kind === "assistant") {
      for (const blk of b.blocks) {
        if (blk.kind === "text" || blk.kind === "thinking") push(n, "assistant", blk.text);
        else if (blk.kind === "toolCall") {
          push(n, "toolInput", blk.inputJson, blk.toolUseId);
          const ask = blk.result?.extraJson ? (JSON.parse(blk.result.extraJson) as AskExtra) : null;
          if (ask?.questions && ask.answers) {
            const notes = Object.values(ask.annotations ?? {}).map((a) => a.notes ?? "");
            push(n, "user", [...Object.values(ask.answers), ...notes].filter(Boolean).join("\n"), blk.toolUseId);
          }
        }
      }
    }
  }
  return out;
}

// ---- mutable state ------------------------------------------------------------------------------

const appended = new Map<string, Node[]>();
/** Main Lines forked by `forkMain`: from the node `at` on, `nodes` instead. */
const forks = new Map<string, { at: string; nodes: Node[] }>();
const revisions = new Map<string, number>();
const liveOverrides = new Map<string, LiveState | null>();
/**
 * The sidebar's Projects: every mock Project, so each Session has a row; none yet with `?firstRun` in the URL (the
 * app then opens 「添加 Project」 by itself).
 */
// Unit tests import this module under Node, where there is no `location`.
let sidebarProjects: SidebarProject[] | null = new URLSearchParams(globalThis.location?.search ?? "").has("firstRun")
  ? null
  : projectBase.map((p) => ({ path: p.path, nest: false }));

/** Superseded Session → the one carrying it on (set by `__cvMock.supersede`). */
const supersededBy = new Map<string, string>();
let currentIndexStatus: IndexStatus = { ...indexStatusSeed };

const listeners: { [K in EventName]: Set<(p: never) => void> } = {
  sessionsChanged: new Set(),
  liveChanged: new Set(),
  indexStatus: new Set(),
  pricesChanged: new Set(),
  openUrl: new Set(),
  workerFilesChanged: new Set(),
};

function dispatch(name: EventName, payload: unknown) {
  for (const cb of listeners[name]) (cb as (p: unknown) => void)(payload);
}

function normalizeEventName(name: string): EventName {
  const n = name.replace(/-event$/, "").replace(/-(\w)/g, (_, c: string) => c.toUpperCase());
  if (n === "sessionsChanged" || n === "liveChanged" || n === "indexStatus" || n === "workerFilesChanged") return n;
  throw new Error(`unknown mock event: ${name}`);
}

const findData = (sessionId: string) => {
  const d = sessionData.find((s) => s.summary.id === sessionId);
  if (!d) throw appError("notFound", "会话不存在");
  return d;
};

function mainNodes(sessionId: string): Node[] {
  const file = workerFiles.get(sessionId);
  if (file) return [...file, ...(appended.get(sessionId) ?? [])];
  const nodes = [...findData(sessionId).nodes, ...(appended.get(sessionId) ?? [])];
  const fork = forks.get(sessionId);
  const at = fork ? nodes.findIndex((n) => n.id === fork.at) : -1;
  return at >= 0 ? [...nodes.slice(0, at), ...fork!.nodes] : nodes;
}

function summaryOf(sessionId: string): SessionSummary {
  const d = findData(sessionId);
  const extra = appended.get(sessionId)?.length ?? 0;
  const live = liveOverrides.has(sessionId) ? (liveOverrides.get(sessionId) ?? null) : d.summary.live;
  return {
    ...d.summary,
    messageCount: d.summary.messageCount + extra,
    lastActiveMs: extra ? NOW : d.summary.lastActiveMs,
    live,
  };
}

function allDocs(): Doc[] {
  return sessionData.flatMap((d) => {
    const id = d.summary.id;
    const docs = docsOf(id, mainNodes(id), null, true);
    if (id === RICH_ID) {
      docs.push(...docsOf(id, richAlt, null, false));
      for (const [agentId, nodes] of Object.entries(richAgentNodes)) docs.push(...docsOf(id, nodes, agentId, true));
    }
    return docs;
  });
}

// ---- transcript ---------------------------------------------------------------------------------

function selectPath(sessionId: string, choices: BranchChoice[]): { nodes: Node[]; selectedHeadId: string | null } {
  const nodes = mainNodes(sessionId);
  if (sessionId !== RICH_ID) return { nodes, selectedHeadId: null };
  const idx = nodes.findIndex((n) => n.id === richBranch.mainHeadId);
  const pickedAlt = choices.some((c) => c.anchorKey === richBranch.anchorKey && c.headId === richBranch.altHeadId);
  if (pickedAlt) return { nodes: [...nodes.slice(0, idx), ...richAlt], selectedHeadId: richBranch.altHeadId };
  return { nodes, selectedHeadId: richBranch.mainHeadId };
}

function agentChain(agentId: string): string[] {
  const chain: string[] = [];
  let cur = richSubagents.find((a) => a.agentId === agentId);
  while (cur) {
    chain.unshift(cur.agentId);
    const parent: string | null = cur.parentAgentId;
    cur = parent ? richSubagents.find((a) => a.agentId === parent) : undefined;
  }
  return chain;
}

function buildTranscript(req: {
  sessionId: string;
  scope: TranscriptScope;
  branchChoices: BranchChoice[];
  includeHidden: boolean;
}): Transcript {
  const d = workerFiles.has(req.sessionId) ? null : findData(req.sessionId);
  const revision = (revisions.get(req.sessionId) ?? 0) + 1;
  const isRich = req.sessionId === RICH_ID;
  let nodes: Node[];
  let branchPoints: Transcript["branchPoints"] = [];
  if (req.scope.kind === "subagent") {
    const agentNodes = isRich ? richAgentNodes[req.scope.agentId] : undefined;
    if (!agentNodes) throw appError("notFound", "子代理不存在");
    nodes = agentNodes;
  } else {
    const sel = selectPath(req.sessionId, req.branchChoices);
    nodes = sel.nodes;
    if (isRich && sel.selectedHeadId) {
      branchPoints = [
        { anchorKey: richBranch.anchorKey, selectedHeadId: sel.selectedHeadId, options: richBranch.options },
      ];
    }
  }
  const hiddenCount = nodes.filter((n) => n.hidden).length;
  const visible = req.includeHidden ? nodes : nodes.filter((n) => !n.hidden);
  const inherited =
    req.scope.kind === "main" && d?.forkOf
      ? {
          originSessionId: d.forkOf.id,
          originTitle: findData(d.forkOf.id).summary.title,
          lastInheritedId: d.forkOf.lastInheritedId,
          count: d.forkOf.count,
        }
      : null;
  return {
    sessionId: req.sessionId,
    scope: req.scope,
    revision,
    nodes: visible,
    branchPoints,
    hiddenCount,
    inherited,
    subagents: isRich ? richSubagents : [],
    workflows: isRich ? richWorkflows : [],
    orphanSubagentIds: isRich ? ["ag-orphan"] : [],
  };
}

/** What `getTranscript` and `getTranscriptChanges` answered with, by request and revision. */
const served = new Map<string, Transcript>();

function serveTranscript(req: TranscriptRequest): Transcript {
  const t = buildTranscript(req);
  served.set(JSON.stringify([req, t.revision]), t);
  return t;
}

function transcriptChanges(req: TranscriptRequest, since: number): TranscriptChanges | null {
  const base = served.get(JSON.stringify([req, since]));
  if (!base) return null;
  const { nodes, ...rest } = serveTranscript(req);
  const cut = nodes.findIndex((n, i) => n.id !== base.nodes[i]?.id);
  const keep = cut < 0 ? nodes.length : cut;
  return {
    ...rest,
    keep,
    changed: nodes.slice(0, keep).flatMap((n, i): [number, Node][] => (n === base.nodes[i] ? [] : [[i, n]])),
    added: nodes.slice(keep),
  };
}

function toolCalls(sessionId: string): Map<string, ToolCall> {
  const m = new Map<string, ToolCall>();
  const scan = (nodes: Node[]) => {
    for (const n of nodes)
      if (n.body.kind === "assistant") for (const b of n.body.blocks) if (b.kind === "toolCall") m.set(b.toolUseId, b);
  };
  scan(mainNodes(sessionId));
  if (sessionId === RICH_ID) {
    scan(richAlt);
    Object.values(richAgentNodes).forEach(scan);
  }
  return m;
}

// ---- search -------------------------------------------------------------------------------------

function snippet(text: string, terms: string[]): SnippetPart[] {
  const lower = text.toLowerCase();
  const first = Math.min(...terms.map((t) => lower.indexOf(t)).filter((i) => i >= 0));
  const from = Math.max(0, first - 24);
  const slice = text.slice(from, from + 120);
  const prefix = from > 0 ? "…" : "";
  const re = new RegExp(`(${terms.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|")})`, "gi");
  const parts: SnippetPart[] = [];
  slice.split(re).forEach((s, i) => {
    if (s) parts.push({ text: i === 0 ? prefix + s : s, hit: i % 2 === 1 });
  });
  return parts;
}

function searchGroups(req: SearchRequest): SearchGroup[] {
  const { include, exclude } = parseQuery(req.query);
  if (include.length === 0) return [];
  const bySession = new Map<string, SearchHit[]>();
  for (const doc of allDocs()) {
    if (doc.hidden || !DEFAULT_ROLES.includes(doc.role) || supersededBy.has(doc.sessionId)) continue;
    const s = summaryOf(doc.sessionId);
    if (req.projectId && !relatedProjects(s).includes(req.projectId)) continue;
    const lower = doc.text.toLowerCase();
    if (!include.every((t) => lower.includes(t)) || exclude.some((t) => lower.includes(t))) continue;
    const hits = bySession.get(doc.sessionId) ?? [];
    hits.push({
      nodeId: doc.nodeId,
      agentId: doc.agentId,
      agentType: doc.agentId ? (richSubagents.find((a) => a.agentId === doc.agentId)?.agentType ?? null) : null,
      toolUseId: doc.toolUseId,
      role: doc.role,
      timestampMs: doc.timestampMs,
      onMainLine: doc.onMainLine,
      snippet: snippet(doc.text, include),
    });
    bySession.set(doc.sessionId, hits);
  }
  return [...bySession.entries()]
    .map(([id, hits]) => ({
      session: summaryOf(id),
      hitCount: hits.length,
      hits: hits.slice(0, req.hitsPerSession || 5),
    }))
    .sort((a, b) => b.session.lastActiveMs - a.session.lastActiveMs)
    .slice(0, req.maxSessions || 50);
}

/** Searched roles: tool output is not indexed (ADR-0004). */
const DEFAULT_ROLES: SearchRole[] = ["user", "assistant", "toolInput"];

// ---- misc ---------------------------------------------------------------------------------------

const countOf = (hay: string, needle: string) => {
  if (!needle) return 0;
  const h = hay.toLowerCase();
  const n = needle.toLowerCase();
  let c = 0;
  for (let i = h.indexOf(n); i >= 0; i = h.indexOf(n, i + n.length)) c++;
  return c;
};

function findIn(req: FindRequest): FindResult {
  const tr = buildTranscript(req);
  const matches: FindMatch[] = [];
  const add = (nodeId: string, location: FindMatch["location"], hay: string) => {
    const count = countOf(hay, req.query);
    if (count) matches.push({ nodeId, location, count });
  };
  for (const n of tr.nodes) {
    const b = n.body;
    if (
      b.kind === "userPrompt" ||
      b.kind === "compactSummary" ||
      b.kind === "system" ||
      b.kind === "toolResult" ||
      b.kind === "attachment"
    )
      add(n.id, { kind: "text" }, b.text);
    else if (b.kind === "assistant")
      for (const blk of b.blocks) {
        if (blk.kind === "text") add(n.id, { kind: "text" }, blk.text);
        else if (blk.kind === "thinking") add(n.id, { kind: "thinking" }, blk.text);
        else if (blk.kind === "toolCall") {
          add(n.id, { kind: "toolInput", toolUseId: blk.toolUseId }, blk.inputJson);
          // Claude's code (Code Mode): its output is what it returned.
          const out = blk.code
            ? blk.code.outcome && `${blk.code.outcome.log}\n${blk.code.outcome.text}`
            : blk.result?.text;
          if (out) add(n.id, { kind: "toolOutput", toolUseId: blk.toolUseId }, out);
        }
      }
  }
  return { matches, total: matches.reduce((s, m) => s + m.count, 0) };
}

function resolveJump(req: JumpRequest): JumpTarget {
  const alias = richAliases[req.nodeId];
  const nodeId = alias?.nodeId ?? req.nodeId;
  const toolUseId = req.toolUseId ?? alias?.toolUseId ?? null;
  const doc = allDocs().find(
    (d) =>
      d.sessionId === req.sessionId &&
      d.nodeId === nodeId &&
      (req.agentId ? d.agentId === req.agentId : d.agentId === null),
  );
  if (!doc) throw appError("notFound", "找不到目标消息");
  const agentPath = doc.agentId ? agentChain(doc.agentId) : [];
  const abandoned = !doc.onMainLine;
  return {
    sessionId: req.sessionId,
    scope: doc.agentId ? { kind: "subagent", agentId: doc.agentId } : { kind: "main" },
    branchChoices: abandoned ? [{ anchorKey: richBranch.anchorKey, headId: richBranch.altHeadId }] : [],
    nodeId,
    toolUseId,
    agentPath,
    inSubagent: agentPath.length > 0,
    inAbandonedBranch: abandoned,
    needsHidden: doc.hidden,
  };
}

/** The Project a session started in and every Project it edited. */
function relatedProjects(s: SessionSummary): string[] {
  return [s.projectId, ...s.editedProjectIds];
}

function listSessions(q: SessionQuery): SessionSummary[] {
  let rows = sessionData.filter((d) => !supersededBy.has(d.summary.id)).map((d) => ({ d, s: summaryOf(d.summary.id) }));
  if (q.projectIds.length) rows = rows.filter(({ s }) => relatedProjects(s).some((p) => q.projectIds.includes(p)));
  if (q.timeRange) {
    const { fromMs, toMs } = q.timeRange;
    rows = rows.filter(
      ({ s }) => (fromMs == null || s.lastActiveMs >= fromMs) && (toMs == null || s.lastActiveMs <= toMs),
    );
  }
  const drill = q.drill;
  if (drill) {
    rows = rows.filter(({ s }) => {
      switch (drill.kind) {
        case "day":
          return localDay(s.lastActiveMs) === drill.day;
        case "model":
          return s.primaryModel != null && drill.models.includes(s.primaryModel);
      }
    });
  }
  const key = (s: SessionSummary) =>
    q.sort === "lastActive"
      ? s.lastActiveMs
      : q.sort === "created"
        ? s.createdMs
        : q.sort === "messages"
          ? s.messageCount
          : q.sort === "cost"
            ? s.cost
            : s.tokens.output;
  // Ties by id, as the Host orders them.
  const byId = (a: SessionSummary, b: SessionSummary) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
  rows.sort((a, b) => (q.descending ? key(b.s) - key(a.s) || byId(b.s, a.s) : key(a.s) - key(b.s) || byId(a.s, b.s)));
  return rows.map(({ s }) => s);
}

function projects(): ProjectSummary[] {
  return projectBase.map((p) => {
    const ss = sessionData.map((d) => summaryOf(d.summary.id)).filter((s) => relatedProjects(s).includes(p.id));
    return {
      ...p,
      sessionCount: ss.length,
      liveCount: ss.filter((s) => s.live).length,
      lastActiveMs: Math.max(0, ...ss.map((s) => s.lastActiveMs)),
    };
  });
}

function sessionDetail(sessionId: string): SessionDetail {
  const s = summaryOf(sessionId);
  const p = projectBase.find((x) => x.id === s.projectId)!;
  const isRich = sessionId === RICH_ID;
  const sub = isRich ? sumTok(...richSubagents.map((a) => a.tokens)) : tok(0, 0);
  return {
    summary: s,
    cwd: p.path,
    cwdMissing: p.missing,
    projectPath: p.path,
    projectMissing: p.missing,
    durationMs: s.lastActiveMs - s.createdMs,
    models: [
      ...new Set(
        [s.primaryModel, ...(isRich ? richSubagents.map((a) => a.model) : [])].filter((m): m is string => !!m),
      ),
    ],
    tokensMain: {
      input: s.tokens.input - sub.input,
      output: s.tokens.output - sub.output,
      cacheRead: s.tokens.cacheRead - sub.cacheRead,
      cacheCreation: s.tokens.cacheCreation - sub.cacheCreation,
    },
    tokensSubagents: sub,
    modelCosts: isRich
      ? richModelCosts()
      : s.primaryModel
        ? [{ model: s.primaryModel, cost: s.cost, unpricedMessages: s.unpricedMessages }]
        : s.unpricedMessages
          ? [{ model: "unknown", cost: 0, unpricedMessages: s.unpricedMessages }]
          : [],
    outputSpeed: isRich ? 61.6 : null,
    // The turn of `ui-cases.jsonl`.
    turnSpeeds: isRich ? [{ promptId: "P1", tokensPerSec: 72.4 }] : [],
    versions: ["2.1.91"],
    files: [
      { path: `/Users/dev/.claude/projects/${s.projectId}/${sessionId}.jsonl`, size: 1_482_112, role: "main" },
      ...(isRich
        ? richSubagents.map((a) => ({
            path: `/Users/dev/.claude/projects/${s.projectId}/${sessionId}/subagents/agent-${a.agentId}.jsonl`,
            size: 48_210,
            role: a.workflowRunId ? ("workflowSubagent" as const) : ("subagent" as const),
          }))
        : []),
    ],
    forks: sessionData
      .filter((x) => x.forkOf?.id === sessionId && !supersededBy.has(x.summary.id))
      .map((x) => ({ sessionId: x.summary.id, title: x.summary.title, createdMs: x.summary.createdMs })),
    supersededBy: supersededBy.get(sessionId) ?? null,
    failedLines: 0,
    resumeCommand: `claude --resume ${sessionId}`,
    haaTasks: findData(sessionId).haaTasks,
  };
}

function getStats(req: StatsRequest): Stats {
  return buildMockStats(req);
}

const later = <T>(fn: () => T): Promise<T> =>
  new Promise((resolve, reject) =>
    setTimeout(() => {
      try {
        resolve(structuredClone(fn()));
      } catch (e) {
        reject(e);
      }
    }, LATENCY_MS),
  );

function toolDetail(sessionId: string, toolUseId: string, part: "input" | "output"): ToolDetail {
  const call = toolCalls(sessionId).get(toolUseId);
  if (!call) throw appError("notFound", "工具调用不存在");
  if (part === "input") {
    const text = JSON.stringify(JSON.parse(call.inputJson), null, 2);
    return { text, truncated: false, totalBytes: text.length, source: "inline" };
  }
  if (call.result?.persisted) {
    return {
      text: PERSISTED_FULL,
      truncated: false,
      totalBytes: call.result.persisted.sizeBytes,
      source: "persistedFile",
    };
  }
  if (!call.result) return { text: "", truncated: false, totalBytes: 0, source: "missing" };
  return { text: call.result.text, truncated: false, totalBytes: call.result.totalBytes, source: "inline" };
}

export function createMockApi(): Api {
  const subscribe = <T>(name: EventName, cb: (p: T) => void): Promise<Unlisten> => {
    listeners[name].add(cb as (p: never) => void);
    return Promise.resolve(() => listeners[name].delete(cb as (p: never) => void));
  };

  const liveSnapshot = (): LiveChanged => ({
    live: sessionData.flatMap((d) => {
      const live = summaryOf(d.summary.id).live;
      return live ? [{ sessionId: d.summary.id, state: live }] : [];
    }),
  });

  const allChanged = (): SessionsChanged => ({
    changed: sessionData.map((d) => d.summary.id),
    removed: [],
    projectsChanged: true,
  });

  let holdingStats = false;
  const statsWaiters: Array<() => void> = [];
  const flushStats = () => {
    while (statsWaiters.length > 0) statsWaiters.shift()!();
  };

  let slashList = slashCommands;
  const calls: NonNullable<Window["__cvCalls"]> = [];
  window.__cvCalls = calls;
  window.__cvMock = {
    editSlashCommands(f) {
      slashList = f(slashCommands);
    },
    emit(eventName, payload) {
      const name = normalizeEventName(eventName);
      if (name === "indexStatus") currentIndexStatus = payload as IndexStatus;
      dispatch(name, payload);
    },
    setLive(sessionId, state) {
      const before = summaryOf(sessionId).live?.status ?? null;
      liveOverrides.set(sessionId, state);
      attentionOnLive(sessionId, before, state?.status ?? null);
      dispatch("liveChanged", liveSnapshot());
    },
    appendNode(sessionId, node) {
      if (!workerFiles.has(sessionId)) findData(sessionId);
      appended.set(sessionId, [...(appended.get(sessionId) ?? []), node]);
      revisions.set(sessionId, (revisions.get(sessionId) ?? 0) + 1);
    },
    patchSubagent(agentId, patch) {
      const run = richSubagents.find((r) => r.agentId === agentId);
      if (!run) throw new Error(`no Subagent Run ${agentId}`);
      Object.assign(run, patch);
      revisions.set(RICH_ID, (revisions.get(RICH_ID) ?? 0) + 1);
    },
    forkMain(sessionId, atNodeId, node) {
      findData(sessionId);
      forks.set(sessionId, { at: atNodeId, nodes: [node] });
      revisions.set(sessionId, (revisions.get(sessionId) ?? 0) + 1);
    },
    supersede(sessionId, by) {
      findData(sessionId);
      if (by) {
        findData(by);
        supersededBy.set(sessionId, by);
      } else supersededBy.delete(sessionId);
      dispatch("sessionsChanged", {
        changed: [sessionId],
        removed: [],
        projectsChanged: true,
      } satisfies SessionsChanged);
    },
    openUrl(url) {
      dispatch("openUrl", [url]);
    },
    holdStats(on) {
      holdingStats = on;
      if (!on) flushStats();
    },
    releaseStats() {
      holdingStats = false;
      flushStats();
    },
  };

  return {
    getAppInfo: () => later((): AppInfo => appInfo),
    // Like the backend: a blank path resets to the default; the directory must exist (a mock simplification:
    // any absolute path counts as existing, a relative one does not).
    // Then the new root's Live Sessions and its full scan's changes follow the reply.
    setDataRoot: (path) =>
      later((): AppInfo => {
        const root = path?.trim() || null;
        if (root && !root.startsWith("/")) throw appError("invalidQuery", `目录不存在：${root}`);
        setTimeout(() => {
          dispatch("liveChanged", liveSnapshot());
          dispatch("sessionsChanged", allChanged());
          dispatch("indexStatus", currentIndexStatus);
        }, 0);
        return { ...appInfo, dataRoot: root ?? appInfo.dataRoot, dataRootSource: root ? "settings" : "default" };
      }),
    getIndexStatus: () => later(() => currentIndexStatus),
    rebuildIndex: () =>
      later(() => {
        const total = indexStatusSeed.filesTotal;
        dispatch("indexStatus", {
          ...indexStatusSeed,
          phase: "scanning",
          filesDone: 0,
          textReady: false,
        } satisfies IndexStatus);
        setTimeout(() => {
          currentIndexStatus = { ...indexStatusSeed, filesDone: total };
          // Like the backend: a rebuild reports every Session and the Projects as changed.
          dispatch("sessionsChanged", allChanged());
          dispatch("indexStatus", currentIndexStatus);
        }, 300);
        return null;
      }),
    listProjects: () => later(projects),
    getSidebarProjects: () => later(() => sidebarProjects),
    setSidebarProjects: (list) =>
      later(() => {
        // Like the backend: trimmed, a trailing `/` dropped, empty and repeated paths dropped.
        const out: SidebarProject[] = [];
        for (const p of list) {
          const path = p.path.trim().replace(/(.)\/+$/, "$1");
          if (path && !out.some((o) => o.path === path)) out.push({ path, nest: p.nest ?? false });
        }
        sidebarProjects = out;
        return out;
      }),
    listSessions: (q) => later(() => listSessions(q)),
    getSessionSummaries: (ids) =>
      later(() =>
        listSessions({ projectIds: [], sort: "lastActive", descending: true, timeRange: null, drill: null }).filter(
          (s) => ids.includes(s.id),
        ),
      ),
    getSession: (id) => later(() => sessionDetail(id)),
    // Only the rich Session's requests were timed.
    getTurnStats: (id) => {
      const timed = id === RICH_ID;
      return later(() => ({
        model: "claude-sonnet-5-5",
        effort: timed ? "high" : null,
        endedMs: null,
        outputTokens: 5_200,
        cost: 0.42,
        firstResponseMs: timed ? 1_240 : null,
        outputSpeed: timed ? 72.4 : null,
      }));
    },
    getTranscript: (req: TranscriptRequest) => later(() => serveTranscript(req)),
    getTranscriptChanges: (req, since) => later(() => transcriptChanges(req, since)),
    getToolDetail: (req) => later(() => toolDetail(req.sessionId, req.toolUseId, req.part)),
    getImage: (req) => later(() => ({ mediaType: req.image.mediaType, dataBase64: TINY_PNG_BASE64 })),
    search: (req) =>
      later((): SearchResponse => {
        calls.push({ method: "search", args: [req.query, req.projectId] });
        const groups = searchGroups({ ...req, maxSessions: req.maxSessions || 50 });
        return {
          groups,
          totalSessions: groups.length,
          totalHits: groups.reduce((s, g) => s + g.hitCount, 0),
          mode: "fts",
          elapsedMs: 12,
          indexComplete: currentIndexStatus.textReady,
        };
      }),
    resolveJump: (req) => later(() => resolveJump(req)),
    findInSession: (req) =>
      later(() => {
        calls.push({ method: "findInSession", args: [req.query] });
        return findIn(req);
      }),
    revealSessionFile: (sessionId, agentId) =>
      later(() => {
        calls.push({ method: "revealSessionFile", args: [sessionId, agentId] });
        return null;
      }),
    syncSession: (sessionId) =>
      later(() => {
        calls.push({ method: "syncSession", args: [sessionId] });
        return null;
      }),
    getStats: (req) =>
      holdingStats
        ? new Promise((resolve, reject) => {
            statsWaiters.push(() => {
              try {
                resolve(structuredClone(getStats(req)));
              } catch (e) {
                reject(e);
              }
            });
          })
        : later(() => getStats(req)),
    getDiagnostics: () => later(() => diagnostics),
    listSlashCommands: () => later(() => slashList),
    slashView: (_cwd, name) => later(() => slashViews[name] ?? { sections: [] }),
    exportMarkdown: (sessionId) => later(() => `## 你\n\n（${sessionId} 的对话）\n`),
    completePaths: (cwd, partial, files) => later(() => completeMockPaths(cwd, partial, files)),
    onIndexStatus: (cb) => subscribe("indexStatus", cb),
    onSessionsChanged: (cb) => subscribe<SessionsChanged>("sessionsChanged", cb),
    onLiveChanged: (cb) => subscribe("liveChanged", cb),
    onWorkerFilesChanged: (cb) => subscribe<{ sessionIds: string[] }>("workerFilesChanged", (p) => cb(p.sessionIds)),
    onPricesChanged: (cb) => subscribe("pricesChanged", cb),
    onOpenUrl: (cb) => subscribe("openUrl", cb),
    // A browser has no window theme: the page follows `data-theme` alone.
    setWindowTheme: async () => {},
    copyText: async (text) => {
      calls.push({ method: "copyText", args: [text] });
      try {
        await navigator.clipboard.writeText(text);
      } catch {
        /* clipboard unavailable in headless browsers */
      }
    },
    ...createMockCcrpc(),
    ...createMockHaa(),
    ...createMockPlan(),
  };
}
