import type { SubagentRun, ToolCall, Transcript } from "@/ipc/bindings";
import type { Task } from "@/ipc/protocol/ccrpc";
import { type RunState, runState } from "@/features/transcript/runState";

export interface ActiveRun {
  run: SubagentRun;
  /** `idle`: a Teammate between rounds. */
  state: "running" | "idle";
  /** Its background task in ccrpc's list (Connected): what stops it. */
  task: Task | null;
}

const EMPTY_TASK_MAP = new Map<string, Task>();
const tasksCache = new WeakMap<readonly SubagentRun[], WeakMap<readonly Task[], Map<string, Task>>>();

/**
 * The Runs' background tasks in ccrpc's list, each task to one Run: by the Run's id or call; a Teammate (listed under
 * a task id of its own) by its description, a running task to the latest Run first.
 */
function computeTasksOf(runs: readonly SubagentRun[], tasks: readonly Task[]): Map<string, Task> {
  const agents = tasks.filter((t) => t.kind === "agent");
  const out = new Map<string, Task>();
  const used = new Set<Task>();
  for (const r of runs) {
    const t = agents.find((t) => t.id === r.agentId || (t.tool_use_id != null && t.tool_use_id === r.toolUseId));
    if (t) {
      out.set(r.agentId, t);
      used.add(t);
    }
  }
  const mates = runs.filter((r) => r.teammate && !out.has(r.agentId) && r.description != null);
  const byStatus = [...agents].sort((a, b) => Number(b.status === "running") - Number(a.status === "running"));
  for (const r of mates.sort((a, b) => (b.startedMs ?? 0) - (a.startedMs ?? 0))) {
    const t = byStatus.find((t) => !used.has(t) && t.description === r.description);
    if (t) {
      out.set(r.agentId, t);
      used.add(t);
    }
  }
  return out;
}

/** Memoized `tasksOf` per `(runs, tasks)` reference pair so multiple mounted teammate cards share one scan. */
export function tasksOf(runs: readonly SubagentRun[], tasks: readonly Task[]): Map<string, Task> {
  if (tasks.length === 0 || runs.length === 0) return EMPTY_TASK_MAP;
  let byTasks = tasksCache.get(runs);
  if (byTasks) {
    const hit = byTasks.get(tasks);
    if (hit) return hit;
  } else {
    byTasks = new WeakMap();
    tasksCache.set(runs, byTasks);
  }
  const out = computeTasksOf(runs, tasks);
  byTasks.set(tasks, out);
  return out;
}

/**
 * `state` (`runState`) of `run`, or `idle` when ccrpc's list (`tasks`) says so: the transcript has the end of a
 * Teammate's round only once the lead's turn is over.
 */
export function liveRunState(
  state: RunState | null,
  run: SubagentRun,
  runs: readonly SubagentRun[],
  tasks: readonly Task[],
): RunState | null {
  if (!run.teammate || state !== "running") return state;
  return tasksOf(runs, tasks).get(run.agentId)?.idle ? "idle" : state;
}

/** The Runs `agentId` was launched inside, then itself: what opens it, as its card's 「进入」 would. */
export function stackOf(runs: readonly SubagentRun[], agentId: string): string[] {
  const parent = new Map(runs.map((r) => [r.agentId, r.parentAgentId]));
  const stack: string[] = [];
  for (let id: string | null | undefined = agentId; id && !stack.includes(id); id = parent.get(id)) stack.unshift(id);
  return stack;
}

export const runName = (r: SubagentRun) =>
  (r.teammate ? (r.name ?? r.agentType) : (r.agentType ?? r.name)) ?? "Subagent";

export const runTokens = (r: SubagentRun) =>
  r.tokens.input + r.tokens.output + r.tokens.cacheRead + r.tokens.cacheCreation;

/**
 * The Subagent Runs of a main transcript that work now, or (Teammates) wait between rounds. Connected (`tasks`,
 * ccrpc's list), a background Run or Teammate is as ccrpc says, a nested one too, and one it does not list has ended;
 * otherwise as the transcript tells (`runState`): only those launched from the Main Line (a nested Run's state is
 * in its parent's transcript), a foreground one only from its call on this branch. A Workflow's agents are on its
 * card. Working first, latest first.
 */
export function activeRuns(t: Transcript, live: boolean, tasks?: readonly Task[]): ActiveRun[] {
  if (!live) return [];
  const calls = new Map<string, ToolCall>();
  for (const n of t.nodes)
    if (n.body.kind === "assistant")
      for (const b of n.body.blocks) if (b.kind === "toolCall") calls.set(b.toolUseId, b);
  const listed = tasks ? tasksOf(t.subagents, tasks) : null;
  const out: ActiveRun[] = [];
  for (const run of t.subagents) {
    if (run.workflowRunId) continue;
    const task = listed?.get(run.agentId) ?? null;
    if (!task && (run.parentAgentId || (listed && (run.isAsync || run.teammate)))) continue;
    let state: ActiveRun["state"] | null;
    if (task) state = task.status !== "running" ? null : task.idle ? "idle" : "running";
    else {
      const call = run.toolUseId ? calls.get(run.toolUseId) : undefined;
      if (!run.isAsync && !run.teammate && !call) continue;
      const s = runState(run, call, live);
      state = s === "running" || s === "idle" ? s : null;
    }
    if (state) out.push({ run, state, task });
  }
  return out.sort(
    (a, b) =>
      (a.state === "running" ? 0 : 1) - (b.state === "running" ? 0 : 1) ||
      (b.run.startedMs ?? 0) - (a.run.startedMs ?? 0),
  );
}
