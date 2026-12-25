import type { AssistantBlock, HaaTask, Node } from "@/ipc/bindings";
import type { HaaWorker } from "@/ipc/protocol/haa";
import { workerBackend } from "@/features/haa/view";
import type { Grouping, Row } from "./grouping";
import { parseJson } from "./util";

/**
 * One haa Task card. Where the conversation shows the `haa spawn` / `haa send` that dispatched it, the card stands
 * in for that call (`toolUseId`) and carries what haa recorded of the Task, or while it runs what `haa ls` says; a
 * record no call is found for is placed by its end time instead (`insertHaaTasks`).
 */
export interface HaaCard {
  /** The dispatching `Bash` call (Claude's own, or one its code made); null for a record placed by its end time. */
  toolUseId: string | null;
  worker: string | null;
  title: string | null;
  task: string | null;
  /**
   * haa's record once the Task ended (`done`, `partial`, `failed`, `aborted`); while it runs, the Worker's state
   * (`running`, `asking`); `ended` when the Worker went idle and haa's record is not in yet; null when unknown.
   */
  status: string | null;
  model: string | null;
  backend: string | null;
  /** The Worker's conversation id in its backend. */
  sessionId: string | null;
  durationMs: number | null;
  /** The `summary` of the `haa result` Claude ran for it. */
  result: string | null;
}

/** A `haa spawn` / `haa send` in the conversation. */
interface Dispatch {
  toolUseId: string;
  timeMs: number | null;
  worker: string | null;
  title: string | null;
  prompt: string | null;
  result: string | null;
}

/** Static scan of a conversation's `haa spawn`/`haa send` dispatches and worker buckets. */
export interface HaaScan {
  dispatches: readonly Dispatch[];
  byWorker: ReadonlyMap<string, readonly Dispatch[]>;
}

/** Result of pairing a conversation's dispatches with recorded and live haa Tasks. */
export interface HaaCardsResult {
  byCall: Map<string, HaaCard>;
  loose: HaaTask[];
}

// A record's Task starts a moment after the message that dispatched it is written: the command runs after it.
const SKEW_MS = 10_000;
// `haa spawn` and `haa send` start their Task right away (`send` to a busy Worker fails): one started much later
// came from somewhere else.
const WINDOW_MS = 15 * 60_000;

const SPAWN_OPTS = new Set(["--name", "--title", "--max-summary", "--agent", "--model", "--cwd", "--image"]);
const SEND_OPTS = new Set(["--title", "--max-summary", "--image"]);
const NAME = /^[a-z0-9][a-z0-9-]*$/;

/**
 * The simple commands of the shell command `s`, each as its words (quotes and escapes resolved): split at the
 * separators outside quotes (`;`, `&`, `|`, parentheses, a newline).
 */
function shellCommands(s: string): string[][] {
  const out: string[][] = [];
  let words: string[] = [];
  let cur: string | null = null;
  const word = () => {
    if (cur !== null) words.push(cur);
    cur = null;
  };
  let i = 0;
  while (i < s.length) {
    const ch = s[i]!;
    if (ch === "'") {
      const j = s.indexOf("'", i + 1);
      const end = j < 0 ? s.length : j;
      cur = (cur ?? "") + s.slice(i + 1, end);
      i = end + 1;
    } else if (ch === '"') {
      let j = i + 1;
      let buf = "";
      while (j < s.length && s[j] !== '"') {
        if (s[j] === "\\" && j + 1 < s.length) {
          buf += s[j + 1];
          j += 2;
        } else buf += s[j++];
      }
      cur = (cur ?? "") + buf;
      i = j + 1;
    } else if (ch === "\\" && i + 1 < s.length) {
      // A line continuation joins the lines; any other escape is the character.
      if (s[i + 1] !== "\n") cur = (cur ?? "") + s[i + 1];
      i += 2;
    } else if (ch === " " || ch === "\t") {
      word();
      i++;
    } else if ("\n;|&()".includes(ch)) {
      word();
      if (words.length) out.push(words);
      words = [];
      i++;
    } else {
      cur = (cur ?? "") + ch;
      i++;
    }
  }
  word();
  if (words.length) out.push(words);
  return out;
}

function parseDispatchCommands(
  cmds: string[][],
  output: string | null,
): { worker: string | null; title: string | null; prompt: string | null } | null {
  const found = cmds.filter((c) => c[0] === "haa" && (c[1] === "spawn" || c[1] === "send"));
  if (found.length !== 1) return null;
  const words = found[0]!.slice(1);
  if (words.includes("--help") || words.includes("-h")) return null;
  const op = words.shift();
  const opts = op === "spawn" ? SPAWN_OPTS : SEND_OPTS;
  let worker: string | null = null;
  let title: string | null = null;
  const rest: string[] = [];
  for (let i = 0; i < words.length; i++) {
    const w = words[i]!;
    if (w === "--") {
      rest.push(...words.slice(i + 1));
      break;
    }
    if (op === "spawn" && w === "--worktree") continue;
    if (opts.has(w)) {
      const v = words[++i] ?? null;
      if (w === "--name") worker = v;
      else if (w === "--title") title = v;
      continue;
    }
    rest.push(w);
  }
  if (op === "send") worker = rest.shift() ?? null;
  else if (!worker) {
    const printed = output?.trim().split("\n")[0]?.trim();
    if (printed && NAME.test(printed)) worker = printed;
  }
  const prompt = rest.join(" ").trim();
  return { worker, title, prompt: prompt && !prompt.startsWith("@") ? prompt : null };
}

/**
 * A shell command's `haa spawn` / `haa send`: the Worker (`--name`, the name `spawn` printed, or `send`'s target),
 * `--title` and the prompt (none when read from a file, `@path`). None when it runs several: which Task is whose is
 * not known, their records go by their end time.
 */
export function parseDispatch(
  command: string,
  output: string | null,
): { worker: string | null; title: string | null; prompt: string | null } | null {
  if (!command.includes("haa")) return null;
  return parseDispatchCommands(shellCommands(command), output);
}

const commandOf = (inputJson: string): string | null => {
  const c = parseJson<{ command?: unknown }>(inputJson)?.command;
  return typeof c === "string" ? c : null;
};

/** The dispatches and the `haa result` summaries of a conversation, in order. Failed commands are left out. */
function scan(nodes: readonly Node[]) {
  const dispatches: Dispatch[] = [];
  const results: Array<{ worker: string; timeMs: number; summary: string }> = [];
  for (const n of nodes) {
    if (n.hidden || n.body.kind !== "assistant") continue;
    for (const b of n.body.blocks) {
      if (b.kind !== "toolCall" || b.name !== "Bash" || b.result?.isError) continue;
      if (!b.inputJson.includes("haa")) continue;
      const command = commandOf(b.inputJson);
      if (!command || !command.includes("haa")) continue;
      const cmds = shellCommands(command);
      const d = parseDispatchCommands(cmds, b.result?.text ?? null);
      if (d) {
        dispatches.push({ toolUseId: b.toolUseId, timeMs: n.timestampMs, ...d, result: null });
        continue;
      }
      const asked = cmds.filter((c) => c[0] === "haa" && c[1] === "result" && c[2]);
      const summary = b.result?.text && /^summary:[ \t]*(.+)$/m.exec(b.result.text)?.[1]?.trim();
      if (asked.length === 1 && summary && n.timestampMs != null)
        results.push({ worker: asked[0]![2]!, timeMs: n.timestampMs, summary });
    }
  }
  return { dispatches, results };
}

/** Static scan of a conversation's `haa spawn`/`haa send` dispatches, worker buckets, and `haa result` summaries. */
export function scanHaaTasks(nodes: readonly Node[]): HaaScan {
  const { dispatches, results } = scan(nodes);
  const byWorker = new Map<string, Dispatch[]>();
  for (const d of dispatches) {
    if (!d.worker) continue;
    const bucket = byWorker.get(d.worker);
    if (bucket) bucket.push(d);
    else byWorker.set(d.worker, [d]);
  }
  if (results.length > 0) {
    for (const d of dispatches) {
      if (!d.worker || d.timeMs == null) continue;
      const next = (byWorker.get(d.worker) ?? []).find((x) => (x.timeMs ?? 0) > d.timeMs!);
      d.result =
        results.find(
          (r) => r.worker === d.worker && r.timeMs >= d.timeMs! && (next?.timeMs == null || r.timeMs < next.timeMs),
        )?.summary ?? null;
    }
  }
  return { dispatches, byWorker };
}

const startOf = (t: HaaTask) => t.endedMs - (t.durationMs ?? 0);

/** Whether `d` can have started a Task that started at `start`. */
const before = (d: Dispatch, start: number) =>
  d.timeMs != null && d.timeMs <= start + SKEW_MS && start - d.timeMs <= WINDOW_MS;

/** Pairs a pre-scanned conversation (`scanHaaTasks`) with its recorded `HaaTask`s and live `HaaWorker`s. */
export function mergeHaaCards(
  scanned: HaaScan,
  records: readonly HaaTask[],
  live: readonly HaaWorker[] = [],
): HaaCardsResult {
  const { dispatches, byWorker } = scanned;

  const recordOf = new Map<Dispatch, HaaTask>();
  const loose: HaaTask[] = [];
  for (const rec of [...records].sort((a, b) => startOf(a) - startOf(b))) {
    const open = (byWorker.get(rec.worker ?? "") ?? []).filter((d) => !recordOf.has(d));
    let pick: Dispatch | undefined;
    if (rec.durationMs != null) {
      pick = open
        .filter(
          (d) =>
            before(d, startOf(rec)) && d.timeMs! <= rec.endedMs && (!d.title || !rec.title || d.title === rec.title),
        )
        .at(-1);
    } else {
      const titled = open.filter(
        (d) => rec.title && d.title === rec.title && d.timeMs != null && d.timeMs <= rec.endedMs,
      );
      if (titled.length === 1) pick = titled[0];
    }
    if (pick) recordOf.set(pick, rec);
    else loose.push(rec);
  }

  const liveOf = new Map<Dispatch, HaaWorker>();
  const idleOf = new Map<Dispatch, HaaWorker>();
  for (const w of live) {
    const own = byWorker.get(w.name) ?? [];
    if (w.state === "running" || w.state === "asking" || w.state === "taken") {
      // Working: on the Task it started last (not known without its start).
      const d = w.startedAt != null ? own.filter((x) => before(x, w.startedAt!)).at(-1) : undefined;
      if (d && !recordOf.has(d)) liveOf.set(d, w);
    } else {
      // Its last dispatch, done by now: haa's record of it may not be read yet.
      const d = own.at(-1);
      if (d && !recordOf.has(d) && d.timeMs != null && w.lastActive != null && w.lastActive >= d.timeMs)
        idleOf.set(d, w);
    }
  }

  const byCall = new Map<string, HaaCard>();
  for (const d of dispatches) {
    const rec = recordOf.get(d);
    const w = liveOf.get(d) ?? idleOf.get(d);
    byCall.set(d.toolUseId, {
      toolUseId: d.toolUseId,
      worker: d.worker ?? rec?.worker ?? null,
      title: rec?.title ?? d.title ?? w?.title ?? null,
      task: rec?.task ?? d.prompt ?? w?.task ?? null,
      status: rec?.status ?? (liveOf.has(d) ? w!.state : idleOf.has(d) ? "ended" : null),
      model: rec?.model ?? w?.model ?? null,
      backend: rec?.backend ?? workerBackend(w?.model),
      sessionId: rec?.sessionId ?? w?.sessionId ?? null,
      durationMs: rec?.durationMs ?? null,
      result: d.result,
    });
  }
  return { byCall, loose: loose.sort((a, b) => a.endedMs - b.endedMs) };
}

/**
 * The Task cards of a conversation: one for each `haa spawn` / `haa send` in it (`byCall`, by the call's id), with
 * the record of the Task it started when one pairs with it, else what the Session's live Workers say; and the
 * records no call pairs with (`loose`). A record pairs with the latest dispatch to its Worker before it started
 * whose title does not contradict it; one without a duration only with the one dispatch carrying its title.
 */
export function haaCards(
  nodes: readonly Node[],
  records: readonly HaaTask[],
  live: readonly HaaWorker[] = [],
): HaaCardsResult {
  return mergeHaaCards(scanHaaTasks(nodes), records, live);
}

function sameCardWorker(a: HaaWorker, b: HaaWorker): boolean {
  return (
    a === b ||
    (a.name === b.name &&
      a.state === b.state &&
      a.startedAt === b.startedAt &&
      a.lastActive === b.lastActive &&
      a.title === b.title &&
      a.task === b.task &&
      a.model === b.model &&
      a.sessionId === b.sessionId)
  );
}

/** Whether two live worker slices are equal on all fields that can affect any `HaaCard`. */
export function sameCardLive(a: readonly HaaWorker[] | undefined, b: readonly HaaWorker[] | undefined): boolean {
  if (a === b) return true;
  const lenA = a?.length ?? 0;
  const lenB = b?.length ?? 0;
  if (lenA !== lenB) return false;
  for (let i = 0; i < lenA; i++) if (!sameCardWorker(a![i]!, b![i]!)) return false;
  return true;
}

function sameHaaCard(a: HaaCard, b: HaaCard): boolean {
  return (
    a.toolUseId === b.toolUseId &&
    a.worker === b.worker &&
    a.title === b.title &&
    a.task === b.task &&
    a.status === b.status &&
    a.model === b.model &&
    a.backend === b.backend &&
    a.sessionId === b.sessionId &&
    a.durationMs === b.durationMs &&
    a.result === b.result
  );
}

/** Whether two `HaaCardsResult` values have identical `byCall` cards and `loose` records. */
export function sameHaaCards(a: HaaCardsResult, b: HaaCardsResult): boolean {
  if (a === b) return true;
  if (a.byCall.size !== b.byCall.size || a.loose.length !== b.loose.length) return false;
  for (let i = 0; i < a.loose.length; i++) if (a.loose[i] !== b.loose[i]) return false;
  for (const [id, card] of a.byCall) {
    const other = b.byCall.get(id);
    if (!other || !sameHaaCard(card, other)) return false;
  }
  return true;
}

/** The card of a record no call pairs with. */
export const recordCard = (t: HaaTask): HaaCard => ({
  toolUseId: null,
  worker: t.worker,
  title: t.title,
  task: t.task,
  status: t.status,
  model: t.model,
  backend: t.backend,
  sessionId: t.sessionId,
  durationMs: t.durationMs,
  result: null,
});

/**
 * Returns the id of the last non-hidden node with `timestampMs <= endedMs`, or `null` when no such node exists.
 */
export function anchorNodeId(nodes: readonly Node[], endedMs: number): string | null {
  for (let i = nodes.length - 1; i >= 0; i--) {
    const n = nodes[i]!;
    if (!n.hidden && n.timestampMs != null && n.timestampMs <= endedMs) return n.id;
  }
  return null;
}

/**
 * Where a haa Worker was launched in the conversation that dispatched it: the last non-hidden node no later than
 * `startedMs` (else the first non-hidden node). A message without text of its own shows only its tool calls, each a
 * target of its own: the one that ran `haa spawn` (a command or Code Mode code alike), else the last.
 */
export function launchTarget(
  nodes: readonly Node[],
  startedMs: number,
): { nodeId: string; toolUseId: string | null } | null {
  const nodeId = anchorNodeId(nodes, startedMs) ?? nodes.find((n) => !n.hidden)?.id;
  if (!nodeId) return null;
  const body = nodes.find((n) => n.id === nodeId)!.body;
  if (body.kind !== "assistant" || body.blocks.some((b) => b.kind === "text")) return { nodeId, toolUseId: null };
  const calls = body.blocks.filter((b): b is Extract<AssistantBlock, { kind: "toolCall" }> => b.kind === "toolCall");
  const spawn = calls.find((c) => c.inputJson.includes("haa spawn")) ?? calls[calls.length - 1];
  return { nodeId, toolUseId: spawn?.toolUseId ?? null };
}

function rowContainsNode(row: Row, nodeId: string): boolean {
  if (row.kind === "group") return row.items.some((it) => it.node.id === nodeId);
  if (row.kind === "compact") return row.boundary.id === nodeId || row.summary?.id === nodeId;
  if (row.kind === "apiRetry") return row.nodes.some((n) => n.id === nodeId);
  return "node" in row && row.node?.id === nodeId;
}

function lastRowForNode(grouping: Grouping, nodeId: string): number | undefined {
  for (let i = grouping.rows.length - 1; i >= 0; i--) {
    if (rowContainsNode(grouping.rows[i]!, nodeId)) return i;
  }
  return grouping.index.get(nodeId);
}

/**
 * Finds the row index in `grouping` to place a task after: the last row containing the last non-hidden node with
 * `timestampMs <= endedMs` (falling back to earlier qualifying nodes if a node produced no row), or `null` to place
 * before the first row.
 */
function anchorRowIndex(grouping: Grouping, nodes: readonly Node[], endedMs: number): number | null {
  for (let i = nodes.length - 1; i >= 0; i--) {
    const n = nodes[i]!;
    if (n.hidden || n.timestampMs == null || n.timestampMs > endedMs) continue;
    const idx = lastRowForNode(grouping, n.id);
    if (idx !== undefined) return idx;
  }
  return null;
}

const taskRowKey = (order: number, task: HaaTask) =>
  `haa-task:${order}:${task.endedMs}:${task.sessionId ?? task.worker ?? ""}`;

/**
 * Inserts the cards of haa Task records no dispatching call pairs with (`haaCards`' `loose`) at the top level of
 * `grouping.rows`, after the row of the last node no later than the Task's end (after `foldTurns`, so these never
 * fold into 「已处理 N 分」 and only anchor to nodes on the active branch). Remaps `grouping.index` to match.
 */
export function insertHaaTasks(grouping: Grouping, nodes: readonly Node[], tasks: readonly HaaTask[]): Grouping {
  if (tasks.length === 0) return grouping;

  const beforeFirst: Array<{ order: number; task: HaaTask }> = [];
  const afterRow = new Map<number, Array<{ order: number; task: HaaTask }>>();

  for (let order = 0; order < tasks.length; order++) {
    const task = tasks[order]!;
    const idx = anchorRowIndex(grouping, nodes, task.endedMs);
    if (idx === null) {
      beforeFirst.push({ order, task });
    } else {
      const bucket = afterRow.get(idx);
      if (bucket) bucket.push({ order, task });
      else afterRow.set(idx, [{ order, task }]);
    }
  }

  const out: Row[] = [];
  const remap: number[] = new Array(grouping.rows.length);
  const row = (order: number, task: HaaTask, turn: number): Row => ({
    kind: "haaTask",
    key: taskRowKey(order, task),
    turn,
    card: recordCard(task),
    node: null,
    call: null,
    role: null,
  });

  for (const { order, task } of beforeFirst) out.push(row(order, task, -1));
  for (let i = 0; i < grouping.rows.length; i++) {
    const r = grouping.rows[i]!;
    remap[i] = out.length;
    out.push(r);
    for (const { order, task } of afterRow.get(i) ?? []) out.push(row(order, task, r.turn));
  }

  const index = new Map([...grouping.index].map(([k, v]) => [k, remap[v] ?? v]));
  return { ...grouping, rows: out, index };
}
