// The iPhone app's list of haa Workers and Subagents, a line for each (`nativeAgents.ts` tells it).
import type { SubagentRun } from "@/ipc/bindings";
import type { HaaWorker } from "@/ipc/protocol/haa";
import {
  formatTaskText,
  isActiveWorker,
  readsWorkerById,
  shortModelName,
  STATE_LABEL,
  workerSince,
} from "@/features/haa/view";
import { shortModel } from "@/features/transcript/util";
import { formatTokens } from "@/lib/format";
import { workerPanelId } from "@/state/ui";
import { type ActiveRun, runName, runTokens, stackOf } from "./activeRuns";
import { crumbLabel, workerLabel } from "./labels";

/** One line of the app's list. */
export interface NativeAgent {
  key: string;
  kind: "haa" | "subagent";
  name: string;
  /** Its state in a word, and what its dot says. */
  state: string;
  tone: "running" | "waiting" | "idle" | "dead";
  /** At work: listed without opening the whole list. */
  active: boolean;
  /** Epoch ms its time counts from; `working`: how long it has been at it, else how long ago it stopped. */
  since: number | null;
  working: boolean;
  task: string;
  /** The step it is at, in haa's words. */
  doing: string | null;
  model: string;
  /** Context use, in percent. */
  ctx: number | null;
  tokens: string | null;
  /** What opens its conversation (`openAgent`), and that page's title; null when it cannot be read. */
  stack: string[] | null;
  title: string;
  /** Its background task in ccrpc's list. */
  taskId: string | null;
}

const TONE = {
  running: "running",
  asking: "waiting",
  taken: "waiting",
  idle: "idle",
  dormant: "idle",
  dead: "dead",
} as const;

export function workerRow(w: HaaWorker): NativeAgent {
  return {
    key: `haa:${w.id}`,
    kind: "haa",
    name: w.name,
    state: STATE_LABEL[w.state],
    tone: TONE[w.state],
    active: isActiveWorker(w),
    since: workerSince(w) ?? null,
    working: w.state === "running" || w.state === "asking",
    task: formatTaskText(w),
    doing: w.state === "running" ? (w.activity ?? null) : null,
    model: shortModelName(w.model),
    ctx: w.ctx != null ? Math.round(w.ctx) : null,
    tokens: w.tokens > 0 ? formatTokens(w.tokens) : null,
    stack: w.sessionId && readsWorkerById(w.model) ? [workerPanelId(w.sessionId)] : null,
    title: workerLabel(w.name),
    taskId: null,
  };
}

export function runRow({ run, state, task }: ActiveRun, runs: readonly SubagentRun[]): NativeAgent {
  const running = state === "running";
  const tokens = runTokens(run);
  return {
    key: `run:${run.agentId}`,
    kind: "subagent",
    name: runName(run),
    state: running ? "运行中" : "空闲",
    tone: running ? "running" : "idle",
    active: running,
    since: (running ? run.startedMs : run.endedMs) ?? null,
    working: running,
    task: run.description ?? run.promptPreview ?? "",
    doing: null,
    model: shortModel(run.model),
    ctx: null,
    tokens: tokens > 0 ? formatTokens(tokens) : null,
    stack: stackOf(runs, run.agentId),
    title: crumbLabel(run, run.agentId),
    taskId: running ? (task?.id ?? null) : null,
  };
}
