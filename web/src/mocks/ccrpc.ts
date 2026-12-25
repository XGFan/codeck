// Wire-replay ccrpc for the mock API (`pnpm dev:mock`, E2E): each `src/mocks/data/connect/*.jsonl` is a
// recorded `wire.jsonl` (`{t, dir: "send" | "recv", msg}`, plus `{dir: "exit", code, stderr}` and an
// optional first `{dir: "meta", ls: {...}}` that overrides the `ccrpc ls` entry) and shows up as one
// `ls` entry. A meta `session_id` (and `holder_id`) is also written into the recorded `ready`, so a
// recording can stand for a Session of CoDeck's mock data and keeps its ids when re-recorded. Connecting replays what ccrpc printed up to the first
// recorded command; each command sent that matches the next recorded one (by type) replays what
// followed it, with the response's id rewritten. Queries the recording does not have (get_state,
// get_tasks) are answered from what was replayed (the background tasks from `ready` and the `tasks` events). `new-session` and `resume*` are not listed: `ccrpcNew` opens
// the first; `ccrpcResume` opens `resume` (its `started` names the Session asked for), `resume-asks` (`resumeAsks`), or
// `resume-failed` for the Session `RESUME_FAILS` (claude cannot find it: `start_failed`, then exit 1); `ccrpcNew` opens
// `new-failed` once a test set `newFails`. A `session_exit`
// is followed by ccrpc's exit 0 (unless the recording has its own exit line there), as in protocol 6. `fork*` are not listed either: `ccrpcFork`
// opens `fork` (before a prompt), `fork-session` (the whole Session), `fork-warning` (restoring code: the rewind's ⚠
// confirm card first) or `fork-failed` (once a test set `forkFails`). A recording whose meta has `on_request`
// stands for a Session other tests need out of `ccrpc ls`: it is listed once a test (or the console) calls
// `__cvCcrpc.list(name)`. `__cvCcrpc.remoteConn(name)` and `remoteDisconnect(conn)` stand for an iPhone on the LAN; what
// has to be there before the app starts (`snapshot`, `lan`) comes from an init script's `window.__cvCcrpcPreset`.

import type { InMsg, LsEntry, ModelInfo, QueueItem, RequestEvent, Task } from "@/ipc/protocol/ccrpc";
import type { Api, Unlisten } from "@/ipc/api";
import type {
  AnalyzerInfo,
  AppError,
  LanDevicesEvent,
  LanStatus,
  LaunchRule,
  NotifySettings,
  PushError,
  PairedDevice,
  PairingOffer,
} from "@/ipc/bindings";
import { projectBase } from "@/mocks/data/projects";

/** A rejected IPC call as the backend rejects it (`AppError`, not an `Error`). */
export const appError = (code: AppError["code"], message: string): AppError => ({ code, message });

interface WireLine {
  t?: number;
  dir: "send" | "recv" | "exit" | "meta";
  msg?: Record<string, unknown>;
  code?: number | null;
  stderr?: string;
  ls?: Partial<LsEntry>;
  /** On the meta line: `ccrpcConnect` returns this long after the replay starts (events before the id). */
  connect_delay_ms?: number;
  /** On the meta line: listed in `ccrpc ls` only once asked for (`__cvCcrpc.list(name)`). */
  on_request?: boolean;
}

interface Fixture {
  name: string;
  lines: WireLine[];
  ls: LsEntry;
  connectDelayMs: number;
  onRequest: boolean;
}

const raw = import.meta.glob("/src/mocks/data/connect/*.jsonl", {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;

function parse(name: string, text: string): Fixture {
  const lines = text
    .split("\n")
    .filter((l) => l.trim())
    .map((l) => JSON.parse(l) as WireLine);
  const metaLine = lines.find((l) => l.dir === "meta");
  const meta = metaLine?.ls ?? {};
  const readyLine = lines.find((l) => l.dir === "recv" && l.msg?.type === "ready");
  // A meta `session_id` / `holder_id` stands in for the recorded one, so re-recording keeps the ids stable.
  if (readyLine?.msg && meta.session_id) readyLine.msg = { ...readyLine.msg, session_id: meta.session_id };
  if (readyLine?.msg && meta.holder_id) readyLine.msg = { ...readyLine.msg, holder_id: meta.holder_id };
  const ready = readyLine?.msg ?? {};
  const ls: LsEntry = {
    holder_id: String(ready.holder_id ?? name),
    session_id: (ready.session_id as string | null) ?? null,
    status: "idle",
    cwd: (ready.cwd as string | null) ?? `/mock/${name}`,
    plugin: true,
    hidden: false,
    claude_pid: null,
    version: (ready.claude_version as string | null) ?? null,
    title: name,
    ...meta,
  };
  return {
    name,
    lines: lines.filter((l) => l.dir !== "meta"),
    ls,
    connectDelayMs: metaLine?.connect_delay_ms ?? 0,
    onRequest: !!metaLine?.on_request,
  };
}

const fixtures: Fixture[] = Object.entries(raw)
  .map(([path, text]) => parse(path.replace(/^.*\//, "").replace(/\.jsonl$/, ""), text))
  .sort((a, b) => a.name.localeCompare(b.name));

interface Conn {
  fx: Fixture;
  cursor: number;
  state: unknown;
  /** The last `session_info` (or `ready`): what a synthesized one changes. */
  info: Record<string, unknown>;
  closed: boolean;
  /** The background tasks as `ready` or the last `tasks` event said: what `get_tasks` answers, `stop_task` changes. */
  tasks: Task[];
  /** The requests reported and not ended, by id: what `abort` and a synthesized answer end. */
  requests: Map<string, RequestEvent>;
  /** The TUI's queue as the last `queue` event said: what `edit_queue` takes back. */
  queue: QueueItem[];
  /** What follows `ready` waits this long (claude still starting). */
  startMs?: number;
  /** Started by a client on the LAN: a Connect to the same Holder gets this connection. */
  remote?: boolean;
}

/** The display name ccrpc derives from a model id (`claude-opus-4-7` → `Opus 4.7`); anything else as it is. */
function modelName(model: string): string {
  const m = /^claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?(\[1m\])?$/i.exec(model.trim());
  if (!m) return model;
  return `${m[1]!.charAt(0).toUpperCase()}${m[1]!.slice(1).toLowerCase()} ${m[2]}${m[3] ? `.${m[3]}` : ""}${m[4] ? " (1M)" : ""}`;
}

/** What `/model <alias>` sets in the mock: the display name ccrpc reports at once, and its effort mark. */
const MOCK_MODELS: Record<string, { model: ModelInfo; effort: string | null }> = {
  default: { model: { id: null, name: "Opus 4.7" }, effort: "xhigh" },
  opus: { model: { id: null, name: "Opus 4.7" }, effort: "xhigh" },
  fable: { model: { id: null, name: "Fable 5.1" }, effort: "high" },
  sonnet: { model: { id: null, name: "Sonnet 4.5" }, effort: null },
  haiku: { model: { id: null, name: "Haiku 4.5" }, effort: null },
};

type LineCb = (conn: string, msg: InMsg) => void;
type ExitCb = (conn: string, code: number | null, stderr: string) => void;
type LsCb = (ls: LsEntry[]) => void;
const lineCbs = new Set<LineCb>();
const exitCbs = new Set<ExitCb>();
const lsCbs = new Set<LsCb>();
const lsEndedCbs = new Set<(message: string) => void>();
const remoteConnCbs = new Set<(conn: string, holderId: string | null) => void>();
const closingCbs = new Set<(conn: string) => void>();
const notificationCbs = new Set<(url: string) => void>();
const attentionCbs = new Set<(done: string[]) => void>();
/** The Host's 「已完成」, as the mock keeps it: a turn that ended (busy → idle) while the window looked elsewhere. */
const done = new Set<string>();
/** What the window last said it looks at (`setViewing`). */
let viewingNow: string | null = null;
/** Sessions whose cache the Host is refreshing (`keepAliveEvent`): their status changes are the `/btw` panel's. */
const refreshing = new Set<string>();
const emitDone = () => {
  for (const cb of attentionCbs) cb([...done]);
};

/** A Live Session's status went `from` → `to` (null: not Live): 「已完成」 as the Host would keep it. */
export function attentionOnLive(sessionId: string, from: string | null, to: string | null) {
  if (refreshing.has(sessionId) || from === to) return;
  const was = done.has(sessionId);
  if (from === "busy" && to === "idle" && viewingNow !== sessionId) done.add(sessionId);
  else done.delete(sessionId);
  if (was !== done.has(sessionId)) emitDone();
}
const keepAliveCbs = new Set<(e: { sessionId: string; active: boolean; error: string | null }) => void>();
const lanDevicesCbs = new Set<(e: LanDevicesEvent) => void>();
const conns = new Map<string, Conn>();
/** Holders whose Pane ended (`exit` with `close_pane`): gone from `ccrpc ls`. */
const closedPanes = new Set<string>();
/** Holders hidden or shown with `ccrpcSetPaneHidden` (over the recording's `hidden`). */
const paneHidden = new Map<string, boolean>();
let seq = 0;

/** What the E2E tests look at. */
export interface CcrpcProbe {
  sent: { conn: string; msg: Record<string, unknown> }[];
  /** `ccrpcWatchSessions(true)` calls (each starts a `ccrpc ls --watch` in the app). */
  watchStarts: number;
  /** A `ccrpc ls --watch` is running. */
  watching: boolean;
  guiLog: string[];
  badge: number;
  /** The user clicks a notification (the Host's) with this link. */
  clickNotification: (url: string) => void;
  /** `setViewing` calls, in order. */
  viewing: (string | null)[];
  /** 「设置 › 通知」 as last saved. */
  notify: NotifySettings;
  /** The last push that failed, as `notifySettings` reports it. */
  lastPushError: PushError | null;
  /** `testBark` calls, in order. */
  barkTests: { server: string; deviceKey: string }[];
  /** Why the next `testBark` fails; null: it succeeds. */
  barkTestError: string | null;
  /** 「缓存保活」 as last saved (minutes, 0 = off). */
  keepAlive: number;
  /** 「断线自动继续」 as last saved. */
  autoContinue: boolean;
  /** The Host starts (`active`) or ends refreshing this Session's prompt cache. */
  keepAliveEvent: (sessionId: string, active: boolean, error?: string) => void;
  images: number;
  /** `ccrpcSetAnalyzer` calls. */
  analyzerSaves: number;
  /** `ccrpcOpenAnalyzerRecords` calls. */
  recordsOpened: number;
  /** `ccrpcSetPaneHidden` calls, in order. */
  paneHides: { holderId: string; hidden: boolean }[];
  /** 「新开的 Pane」 as last saved (`ccrpcSetHideNewPanes`). */
  hideNewPanes: boolean;
  /** Set by a test: what the directory picker returns (default `/tmp/mock-new`; null = cancelled). */
  pickDir?: string | null;
  /** Set by a test: the next Resume's `ready` names the Session already (the plugin checked in first). */
  resumeNamedInReady?: boolean;
  /** `ccrpcFork` calls, in order. */
  forks: { sessionId: string; cwd: string; at: string | null; restore: string | null; title: string }[];
  /** Set by a test: the next Fork fails (`fork-failed.jsonl`). */
  forkFails?: boolean;
  /** Set by a test: the next 「新建 Session」 fails (`new-failed.jsonl`). */
  newFails?: boolean;
  /** Set by a test: the next Resumes' claude first asks whether to resume (`resume-asks.jsonl`). */
  resumeAsks?: boolean;
  /** Set by a test: a new or resumed Session's claude takes this long after `ready` to start and name the Session. */
  newStartMs?: number;
  /** Recordings with `on_request` a test put into `ccrpc ls`, by name. */
  listed: string[];
  /** Puts a recording with `on_request` into `ccrpc ls` (pushed to the watch at once). */
  list: (name: string) => void;
  /** Sends `msg` on every open connection, as if ccrpc had written it (what no recording has). */
  emit: (msg: Record<string, unknown>) => void;
  /** The next command of this type is refused (after a moment, as ccrpc would answer). */
  failNext?: string;
  /** Set by a test: Claude Code runs a monitor of its own (not in `tasks`), so `exit` asks about it. */
  monitorRunning?: boolean;
  /** 「局域网访问」 as the mock Host has it (a test's change shows at the next refresh). */
  lan: LanStatus;
  /** Set by a test: the next `lanSetEnabled` is refused with this. */
  lanFails?: string;
  /** Paired LAN devices in the mock Host (presettable via `__cvCcrpcPreset`). */
  lanDevices: PairedDevice[];
  /** Current active pairing offer in the mock Host (null when none, cancelled, or redeemed). */
  lanOffer: PairingOffer | null;
  /** Offer ids passed to `lanPairCancel`, in order. */
  lanCancelled: string[];
  /** Set by a test: the next `lanPairStart` is refused with this. */
  lanPairFails?: string;
  /** Set by a test: the next `lanRemoveDevice` is refused with this. */
  lanRemoveFails?: string;
  /** Set by a test: `onLanDevices` rejects with this message until cleared. */
  lanSubscribeFails?: string;
  /** Set by a test: while true, `lanDevices()` holds its captured snapshot until `releaseLanDevices()`. */
  holdLanDevices?: boolean;
  /** Number of `lanDevices()` calls currently waiting on `releaseLanDevices()`. */
  heldLanDevices: number;
  /** Resolves all held `lanDevices()` calls with their captured snapshots and clears `holdLanDevices`. */
  releaseLanDevices: () => void;
  /** Set by a test: while true, `onLanDevices()` waits until `releaseLanSubscribe()`. */
  holdLanSubscribe?: boolean;
  /** Resolves all held `onLanDevices()` registrations and clears `holdLanSubscribe`. */
  releaseLanSubscribe: () => void;
  /** Set by a test: lifetime in ms for the next `lanPairStart` offer (consumed once). */
  lanOfferTtlMs?: number;
  /** Set by a test: next `lanPairStart` emits a redeem event for this device name before resolving (consumed once). */
  lanPairEarlyRedeem?: string;
  /** Simulates a phone redeeming the active pairing offer: adds a device, clears the offer, emits `lan-devices-event`. */
  lanRedeem: (name?: string) => PairedDevice;
  /** Simulates a paired device connecting over WSS: updates `lastSeenAt` and emits `lan-devices-event` with null pairing fields. */
  lanTouchDevice: (id: string, at?: number) => PairedDevice;
  /** What `connectSnapshot` lists: the Host's connections, as `HostConn`s. */
  snapshot: Record<string, unknown>[];
  /** A client on the LAN starts a connection replaying the recording `name`; returns its id. */
  remoteConn: (name: string) => string;
  /** A client on the LAN Disconnects `conn`: the closing event, then its exit. */
  remoteDisconnect: (conn: string) => void;
}
const probe: CcrpcProbe = {
  sent: [],
  watchStarts: 0,
  watching: false,
  guiLog: [],
  badge: 0,
  clickNotification: (url) => {
    for (const cb of notificationCbs) cb(url);
  },
  viewing: [],
  notify: {
    waitingMinutes: 3,
    doneMinutes: 3,
    escalateMinutes: 5,
    barkServer: "https://api.day.app",
    barkDeviceKey: "",
  },
  lastPushError: null,
  barkTests: [],
  barkTestError: null,
  keepAlive: 40,
  autoContinue: true,
  keepAliveEvent: (sessionId, active, error) => {
    if (active) refreshing.add(sessionId);
    else refreshing.delete(sessionId);
    for (const cb of keepAliveCbs) cb({ sessionId, active, error: error ?? null });
  },
  images: 0,
  analyzerSaves: 0,
  recordsOpened: 0,
  paneHides: [],
  hideNewPanes: false,
  forks: [],
  listed: [],
  list: (name) => {
    probe.listed.push(name);
    later(pushLs);
  },
  emit: (msg) => {
    for (const id of conns.keys()) emit(id, msg as unknown as InMsg);
  },
  lan: { enabled: false, addresses: [], error: null },
  lanDevices: [],
  lanOffer: null,
  lanCancelled: [],
  heldLanDevices: 0,
  releaseLanDevices: () => {
    probe.holdLanDevices = false;
    const pending = lanDevicesResolvers;
    lanDevicesResolvers = [];
    probe.heldLanDevices = 0;
    for (const resolve of pending) resolve();
  },
  releaseLanSubscribe: () => {
    probe.holdLanSubscribe = false;
    const pending = lanSubscribeResolvers;
    lanSubscribeResolvers = [];
    for (const resolve of pending) resolve();
  },
  lanRedeem: (name = "iPhone") => {
    const offer = probe.lanOffer;
    if (!offer) throw new Error("没有待配对的报价");
    if (Date.now() >= offer.expiresAt) {
      probe.lanOffer = null;
      throw new Error("配对码已过期");
    }
    const device: PairedDevice = {
      id: `dev${String(++lanDeviceSeq).padStart(9, "0")}`,
      name,
      pairedAt: Date.now(),
      lastSeenAt: null,
    };
    probe.lanOffer = null;
    probe.lanDevices = [...probe.lanDevices, device];
    emitLanDevices(offer.id, device.id);
    return device;
  },
  lanTouchDevice: (id, at = Date.now()) => {
    const idx = probe.lanDevices.findIndex((d) => d.id === id);
    if (idx < 0) throw new Error(`没有设备 ${id}`);
    const updated: PairedDevice = { ...probe.lanDevices[idx]!, lastSeenAt: at };
    probe.lanDevices = probe.lanDevices.map((d, i) => (i === idx ? updated : d));
    emitLanDevices(null, null);
    return updated;
  },
  snapshot: [],
  remoteConn: (name) => {
    const fx = fixtures.find((f) => f.name === name);
    if (!fx) throw new Error(`没有 ${name} 的录制`);
    const id = open(fx);
    conns.get(id)!.remote = true;
    // After the replay's first events: the Host does not promise this comes first.
    later(() => remoteConnCbs.forEach((cb) => cb(id, fx.ls.holder_id)));
    return id;
  },
  remoteDisconnect: (id) => {
    const c = conns.get(id);
    if (!c || c.closed) return;
    c.closed = true;
    closingCbs.forEach((cb) => cb(id));
    later(() => exitCbs.forEach((cb) => cb(id, 0, "")));
  },
};

declare global {
  interface Window {
    /** E2E spy on the mock ccrpc. */
    __cvCcrpc?: CcrpcProbe;
    /** Set by an init script: what the probe starts with. */
    __cvCcrpcPreset?: Partial<CcrpcProbe>;
  }
}

const later = (f: () => void) => setTimeout(f, 0);

const REQUEST_TYPES = new Set<string>([
  "permission_request",
  "question",
  "choice",
  "rewind",
  "dialog",
  "unrecognized",
  "btw",
] satisfies RequestEvent["type"][]);

/** What `ccrpc ls --json` lists: the recordings that stand for a running Pane, as hidden or shown since. */
function lsNow(): LsEntry[] {
  return fixtures
    .filter(
      (f) =>
        !f.name.startsWith("new-") &&
        !f.name.startsWith("resume-") &&
        f.name !== "resume" &&
        !f.name.startsWith("fork") &&
        (!f.onRequest || probe.listed.includes(f.name)) &&
        !closedPanes.has(f.ls.holder_id),
    )
    .map((f) => ({ ...f.ls, hidden: paneHidden.get(f.ls.holder_id) ?? f.ls.hidden }));
}

/** `ccrpc ls --watch` prints the list (on start and on every change). */
function pushLs() {
  if (!probe.watching) return;
  const ls = lsNow();
  for (const cb of lsCbs) cb(ls);
}

function emit(id: string, msg: InMsg) {
  const c = conns.get(id);
  if (!c || c.closed) return;
  if (msg.type === "state") c.state = msg;
  if (msg.type === "queue") c.queue = msg.items;
  if (msg.type === "tasks") c.tasks = msg.tasks;
  if (msg.type === "ready") {
    c.tasks = msg.tasks;
    c.queue = msg.queue;
    c.requests = new Map(msg.requests.map((r) => [r.request_id, r]));
  }
  if (REQUEST_TYPES.has(msg.type)) c.requests.set((msg as RequestEvent).request_id, msg as RequestEvent);
  if (msg.type === "request_end") c.requests.delete(msg.request_id);
  if (msg.type === "session_exit" || msg.type === "session_changed") c.requests.clear();
  if (msg.type === "session_info" || msg.type === "ready") {
    const { mode, model, effort, context_tokens, context_window_size } = msg;
    c.info = { mode, model, effort: effort ?? null, context_tokens, context_window_size };
  } else if (msg.type === "session_changed") {
    c.info = { ...c.info, context_tokens: null, context_window_size: null };
  }
  for (const cb of lineCbs) cb(id, msg);
}

/** ccrpc's process ends (once). */
function endProcess(id: string, code: number | null, stderr: string) {
  const c = conns.get(id);
  if (!c || c.closed) return;
  c.closed = true;
  for (const cb of exitCbs) cb(id, code, stderr);
}

/** Replays from the cursor up to the next recorded command (or the end). */
function replay(id: string, rewrite?: { from: unknown; to: unknown }) {
  const c = conns.get(id);
  if (!c) return;
  const out: WireLine[] = [];
  while (c.cursor < c.fx.lines.length && c.fx.lines[c.cursor]!.dir !== "send") out.push(c.fx.lines[c.cursor++]!);
  let i = 0;
  const step = () => {
    if (i >= out.length) return;
    const l = out[i++]!;
    if (l.dir === "exit") return endProcess(id, l.code ?? null, l.stderr ?? "");
    let msg = l.msg as unknown as InMsg;
    if (rewrite && msg.type === "response" && msg.id === rewrite.from) msg = { ...msg, id: rewrite.to as string };
    emit(id, msg);
    if (msg.type === "session_exit" && !out.slice(i).some((x) => x.dir === "exit")) later(() => endProcess(id, 0, ""));
    if (msg.type === "ready" && c.startMs) setTimeout(step, c.startMs);
    else later(step);
  };
  later(step);
}

function respond(
  id: string,
  msg: Record<string, unknown>,
  data: Record<string, unknown> | null,
  error?: string,
  code = "mock",
) {
  const r: InMsg = {
    type: "response",
    id: msg.id as string,
    command: String(msg.type),
    success: error === undefined,
    ...(error === undefined ? { data: data ?? {} } : { error: { code, message: error } }),
  };
  later(() => emit(id, r));
}

/** Ends the requests `which` picks, as ccrpc does before the response of the command that ended them. */
function endRequests(id: string, c: Conn, which: (r: RequestEvent) => boolean) {
  for (const r of [...c.requests.values()].filter(which))
    later(() => emit(id, { type: "request_end", request_id: r.request_id }));
}

/** claude exited: the state, `session_exit`, then ccrpc itself exits 0. */
function sessionEnds(id: string) {
  later(() => emit(id, { type: "state", state: "exited", waiting: null }));
  later(() => emit(id, { type: "session_exit" }));
  later(() => endProcess(id, 0, ""));
}

function synth(id: string, c: Conn, msg: Record<string, unknown>) {
  switch (msg.type) {
    case "get_state": {
      const s = (c.state ?? { state: "idle", waiting: null }) as Record<string, unknown>;
      return respond(id, msg, { ...s, ...c.info, requests: [...c.requests.values()], queue: c.queue, tasks: c.tasks });
    }
    case "get_tasks":
      return respond(id, msg, { tasks: c.tasks });
    case "stop_task": {
      const tasks = c.tasks.map((t) => (t.id === msg.task_id ? { ...t, status: "stopped" } : t));
      later(() => emit(id, { type: "tasks", tasks }));
      return respond(id, msg, {});
    }
    // ↑ on the empty input box: what the person typed comes back (messages from another agent stay queued).
    case "edit_queue": {
      if ((c.state as { state?: string } | null)?.state !== "busy") return respond(id, msg, null, "not_busy");
      const items = c.queue.filter((q) => q.editable);
      if (items.length === 0) return respond(id, msg, null, "bad_request");
      later(() => emit(id, { type: "queue", items: c.queue.filter((q) => !q.editable) }));
      return respond(id, msg, { items });
    }
    // ✕ on a queued item: it leaves the queue, the others are queued again (under new ids, in their order).
    case "cancel_queue": {
      if ((c.state as { state?: string } | null)?.state !== "busy") return respond(id, msg, null, "not_busy");
      const removed = c.queue.find((q) => q.id === msg.queue_id);
      if (!removed) return respond(id, msg, null, "not_found", "not_found");
      if (!removed.editable) return respond(id, msg, null, "bad_request", "bad_request");
      const kept = c.queue.filter((q) => q !== removed);
      const items = kept.map((q) => (q.editable ? { ...q, id: `${q.id}r` } : q));
      const requeued = items.filter((q, i) => q !== kept[i]).map((q) => q.id);
      later(() => emit(id, { type: "queue", items }));
      return respond(id, msg, { removed, requeued });
    }
    // ctrl+enter: the TUI's queue goes out at once.
    case "send_now":
      later(() => emit(id, { type: "queue", items: [] }));
      return respond(id, msg, {});
    // `/model X`, `/effort X`: ccrpc says what was set at once (the command's output, the TUI's mark).
    case "set_model":
    case "set_effort": {
      if (c.state && (c.state as { state?: string }).state !== "idle") return respond(id, msg, null, "not_idle");
      if (msg.type === "set_model") c.info.context_window_size = null;
      const next =
        msg.type === "set_model"
          ? (MOCK_MODELS[String(msg.model)] ?? {
              model: { id: null, name: modelName(String(msg.model)) },
              effort: null,
            })
          : { model: c.info.model, effort: String(msg.level) };
      respond(id, msg, {});
      later(() => emit(id, { type: "session_info", ...c.info, ...next } as unknown as InMsg));
      return;
    }
    // Esc; like ccrpc, the main line's requests end and the state changes before the reply.
    case "abort":
      endRequests(id, c, (r) => r.type === "btw" || !("agent_id" in r && r.agent_id));
      later(() => emit(id, { type: "state", state: "idle", waiting: null }));
      return respond(id, msg, { state: "idle" });
    // `/exit`; with `close_pane` the Pane ends too and leaves `ccrpc ls`. Background work still running makes Claude
    // Code ask first: without `stop_tasks` nothing ends.
    case "exit": {
      if (c.state && (c.state as { state?: string }).state !== "idle") return respond(id, msg, null, "not_idle");
      const running = probe.monitorRunning || c.tasks.some((t) => t.status === "running");
      if (running && !msg.stop_tasks)
        return respond(id, msg, null, "还有后台任务在运行：加 stop_tasks 退出并停掉它们", "tasks_running");
      if (msg.close_pane) {
        closedPanes.add(c.fx.ls.holder_id);
        later(pushLs);
      }
      respond(id, msg, {});
      sessionEnds(id);
      return;
    }
    // A slash command no recording has: it leaves the input box and nothing else is said (a panel or a local command that
    // leaves no record, as ccrpc finds after 2 s). `/exit` ends claude (the Pane stays).
    case "prompt": {
      const text = String(msg.text ?? "");
      if (!text.startsWith("/")) return respond(id, msg, null, `录制里没有 ${String(msg.type)}`);
      if (c.state && (c.state as { state?: string }).state !== "idle") return respond(id, msg, null, "not_idle");
      respond(id, msg, { delivered_as: "command", uuid: null, prompt_id: null });
      if (/^\/exit(\s|$)/.test(text)) sessionEnds(id);
      return;
    }
    // Shift+Tab to a mode: said at once.
    case "set_mode":
      respond(id, msg, {});
      later(() => emit(id, { type: "session_info", ...c.info, mode: String(msg.mode) } as unknown as InMsg));
      return;
    // `/reload-plugins` (the Reload notice): run, nothing to show.
    case "slash":
      if (c.state && (c.state as { state?: string }).state !== "idle") return respond(id, msg, null, "not_idle");
      return respond(id, msg, {});
    // `/rename`, answered once the transcript has the title.
    case "rename":
      if (c.state && (c.state as { state?: string }).state !== "idle") return respond(id, msg, null, "not_idle");
      return respond(id, msg, { title: String(msg.title).trim() });
    case "answer_question":
      // Not in the recording (a question emitted by a test): answered, so it ends.
      endRequests(id, c, (r) => r.request_id === msg.request_id);
      return respond(id, msg, { state: "busy" });
    default:
      return respond(id, msg, null, `录制里没有 ${String(msg.type)}`);
  }
}

function open(fx: Fixture, startMs?: number): string {
  const id = `mock${++seq}`;
  conns.set(id, {
    fx,
    cursor: 0,
    state: null,
    info: {},
    closed: false,
    tasks: [],
    requests: new Map(),
    queue: [],
    startMs,
  });
  replay(id);
  return id;
}

const subscribe = <T>(set: Set<T>, cb: T): Promise<Unlisten> => {
  set.add(cb);
  return Promise.resolve(() => void set.delete(cb));
};

type CcrpcApi = Pick<
  Api,
  | "ccrpcInfo"
  | "ccrpcSetAnalyzer"
  | "ccrpcTestAnalyzer"
  | "ccrpcAnalyzerRecords"
  | "ccrpcOpenAnalyzerRecords"
  | "ccrpcSetLaunchRules"
  | "ccrpcSetHideNewPanes"
  | "ccrpcSetPaneHidden"
  | "ccrpcWatchSessions"
  | "ccrpcConnect"
  | "ccrpcNew"
  | "ccrpcResume"
  | "ccrpcFork"
  | "ccrpcSend"
  | "ccrpcDisconnect"
  | "ccrpcGuiLog"
  | "ccrpcLogDir"
  | "ccrpcSaveImage"
  | "pickDir"
  | "setBadge"
  | "setViewing"
  | "attentionDone"
  | "onAttention"
  | "notifySettings"
  | "setNotifySettings"
  | "testBark"
  | "keepAliveMinutes"
  | "setKeepAliveMinutes"
  | "autoContinue"
  | "setAutoContinue"
  | "onKeepAlive"
  | "onNotificationClick"
  | "onCcrpcLine"
  | "onCcrpcExit"
  | "onCcrpcLs"
  | "onCcrpcLsEnded"
  | "connectSnapshot"
  | "onCcrpcRemoteConn"
  | "onCcrpcClosing"
  | "lanStatus"
  | "lanSetEnabled"
  | "lanPairStart"
  | "lanPairCancel"
  | "lanDevices"
  | "lanRemoveDevice"
  | "onLanDevices"
>;

/** The Session whose Resume fails in the mock: claude cannot find it (`resume-failed.jsonl`). */
export const RESUME_FAILS = "c04e77a2-0003-4000-8000-000000000003";

/** The launch rules saved in the mock settings (trimmed, rules without arguments dropped, like the backend). */
let launchRules: LaunchRule[] = [];

/** The analyzer as the mock app has it: a key from the login shell, nothing saved in the settings. */
const analyzer: { apiKey: string | null; baseUrl: string | null; model: string | null } = {
  apiKey: null,
  baseUrl: null,
  model: null,
};
const SHELL_KEY = "sk-shell-0000abcd";
function analyzerInfo(): AnalyzerInfo {
  const key = analyzer.apiKey ?? SHELL_KEY;
  return {
    enabled: true,
    keySource: analyzer.apiKey ? "settings" : "shell",
    keyHint: key.slice(-4),
    baseUrl: analyzer.baseUrl,
    model: analyzer.model,
    shellBaseUrl: null,
    shellModel: null,
  };
}

const ANALYSES_DIR = "/mock/.local/share/ccrpc/analyses";

/** Where the mock app listens with 「局域网访问」 on. */
const MOCK_LAN_ADDRESS = "192.168.2.50:38471";
const MOCK_PAIR_TTL_MS = 5 * 60_000;
const MOCK_PAIR_FP = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const MOCK_PAIR_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 21 21" shape-rendering="crispEdges"><rect width="21" height="21" fill="#fff"/><path d="M1 1h7v7H1zM2 2v5h5V2zM3 3h3v3H3zM13 1h7v7h-7zM14 2v5h5V2zM15 3h3v3h-3zM1 13h7v7H1zM2 14v5h5v-5zM3 15h3v3H3zM11 11h3v3h-3zM16 15h4v4h-4z" fill="#000"/></svg>';
let lanOfferSeq = 0;
let lanDeviceSeq = 0;
let lanDevicesResolvers: (() => void)[] = [];
let lanSubscribeResolvers: (() => void)[] = [];

function emitLanDevices(pairedOffer: string | null, pairedDevice: string | null) {
  const event: LanDevicesEvent = { devices: [...probe.lanDevices], pairedOffer, pairedDevice };
  for (const cb of lanDevicesCbs) cb(event);
}

export function createMockCcrpc(): CcrpcApi {
  window.__cvCcrpc = Object.assign(probe, window.__cvCcrpcPreset);
  return {
    ccrpcInfo: async () => ({
      ccrpcPath: "/mock/bin/ccrpc",
      doctor: [
        { level: "ok", text: "ok\ttoh\t/mock/bin/toh" },
        { level: "fail", text: "fail\tplugin\tccrpc 插件未启用" },
      ],
      analyzer: analyzerInfo(),
      launchRules,
      hideNewPanes: probe.hideNewPanes,
      logRoot: "/mock/Logs/dev.joy.codeck/ccrpc",
    }),
    ccrpcWatchSessions: async (on) => {
      probe.watching = on;
      if (on) {
        probe.watchStarts++;
        later(pushLs);
      }
    },
    ccrpcSetHideNewPanes: async (hide) => (probe.hideNewPanes = hide),
    ccrpcSetPaneHidden: async (holderId, hidden) => {
      probe.paneHides.push({ holderId, hidden });
      if (!fixtures.some((f) => f.ls.holder_id === holderId)) throw appError("internal", `没有会话 ${holderId}`);
      paneHidden.set(holderId, hidden);
      later(pushLs);
    },
    ccrpcSetAnalyzer: async (apiKey, baseUrl, model) => {
      probe.analyzerSaves++;
      const blank = (v: string | null) => (v?.trim() ? v.trim() : null);
      if (apiKey !== null) analyzer.apiKey = blank(apiKey);
      analyzer.baseUrl = blank(baseUrl);
      analyzer.model = blank(model);
      return analyzerInfo();
    },
    // A key ending in "bad" is refused like a wrong key; otherwise the test passes.
    ccrpcTestAnalyzer: async (apiKey, _baseUrl, model) => {
      const key = apiKey?.trim() || analyzer.apiKey || SHELL_KEY;
      if (key.endsWith("bad")) throw appError("internal", "分析器请求失败：http status: 401");
      return { model: model?.trim() || "deepseek-flash", elapsedMs: 2345 };
    },
    ccrpcAnalyzerRecords: async () => ({
      dir: ANALYSES_DIR,
      records: [
        {
          file: `${ANALYSES_DIR}/1793936310091-78130.json`,
          at: "2026-11-06T03:38:30Z",
          learned: true,
          title: "Computer Use wants to control these apps",
          error: null,
        },
        {
          file: `${ANALYSES_DIR}/1793891869922-60211.json`,
          at: "2026-11-05T15:17:49Z",
          learned: false,
          title: null,
          error: "分析器认为屏幕上没有等待作答的菜单",
        },
      ],
    }),
    ccrpcOpenAnalyzerRecords: async () => {
      probe.recordsOpened++;
      return null;
    },
    ccrpcSetLaunchRules: async (rules) => {
      launchRules = rules
        .map((r) => ({ dir: r.dir.trim().replace(/\/+$/, ""), args: r.args.trim() }))
        .filter((r) => r.args);
      return launchRules;
    },
    ccrpcConnect: async (holderId) => {
      const fx = fixtures.find((f) => f.ls.holder_id === holderId);
      if (!fx) throw appError("internal", `没有 ${holderId} 的录制`);
      const shared = [...conns].find(([, c]) => c.remote && !c.closed && c.fx === fx)?.[0];
      if (shared) return shared;
      const id = open(fx);
      // Tauri does not promise the command's answer before the connection's first events.
      if (fx.connectDelayMs) await new Promise((r) => setTimeout(r, fx.connectDelayMs));
      return id;
    },
    ccrpcResume: async (sessionId) => {
      const name = sessionId === RESUME_FAILS ? "resume-failed" : probe.resumeAsks ? "resume-asks" : "resume";
      const fx = fixtures.find((f) => f.name === name);
      if (!fx) throw appError("internal", `没有 ${name} 的录制`);
      const inReady = !!probe.resumeNamedInReady;
      probe.resumeNamedInReady = false;
      const lines = fx.lines
        .filter((l) => !(inReady && l.msg?.type === "started"))
        .map((l) =>
          l.msg?.type === "started" || (inReady && l.msg?.type === "ready")
            ? { ...l, msg: { ...l.msg, session_id: sessionId } }
            : l,
        );
      return open({ ...fx, lines }, probe.newStartMs);
    },
    ccrpcFork: async (sessionId, cwd, at, restore, title) => {
      probe.forks.push({ sessionId, cwd, at, restore, title });
      const name = probe.forkFails
        ? "fork-failed"
        : at == null
          ? "fork-session"
          : restore === "both"
            ? "fork-warning"
            : "fork";
      probe.forkFails = false;
      const fx = fixtures.find((f) => f.name === name);
      if (!fx) throw appError("internal", `没有 ${name} 的录制`);
      // The Origin Session is the one asked for.
      const lines = fx.lines.map((l) =>
        l.msg?.type === "fork" && l.msg.origin ? { ...l, msg: { ...l.msg, origin: sessionId } } : l,
      );
      return open({ ...fx, lines });
    },
    ccrpcNew: async (cwd) => {
      if (projectBase.some((p) => p.path === cwd && p.missing)) throw appError("invalidQuery", `${cwd} 不是目录`);
      const name = probe.newFails ? "new-failed" : "new-session";
      probe.newFails = false;
      const fx = fixtures.find((f) => f.name === name);
      if (!fx) throw appError("internal", `没有 ${name} 的录制`);
      return open(fx, probe.newStartMs);
    },
    ccrpcSend: async (id, m) => {
      const msg = m as Record<string, unknown>;
      probe.sent.push({ conn: id, msg });
      const c = conns.get(id);
      if (!c || c.closed) throw appError("invalidQuery", "ccrpc 已退出");
      if (probe.failNext === msg.type) {
        probe.failNext = undefined;
        return void setTimeout(() => respond(id, msg, null, "mock 拒绝"), 300);
      }
      // `prompt` with `if_busy: "steer"` goes as a prompt or a steer by the state ccrpc finds as it runs: here, as the
      // recording has it next (whatever the app was showing).
      const next = c.fx.lines[c.cursor];
      const as = msg.type === "prompt" && msg.if_busy === "steer" && next?.msg?.type === "steer" ? "steer" : msg.type;
      // A slash command replays only its own recording (the next one may be another command).
      const slash = [msg.text, next?.msg?.text].some((t) => typeof t === "string" && t.startsWith("/"));
      if (next?.dir === "send" && next.msg?.type === as && (!slash || next.msg?.text === msg.text)) {
        c.cursor++;
        replay(id, { from: next.msg?.id, to: msg.id });
        return;
      }
      synth(id, c, msg);
    },
    ccrpcDisconnect: async (id) => {
      const c = conns.get(id);
      // Like the backend: a connection whose ccrpc has exited is unknown.
      if (!c || c.closed) throw appError("invalidQuery", "ccrpc 已退出");
      c.closed = true;
      later(() => exitCbs.forEach((cb) => cb(id, 0, "")));
    },
    ccrpcGuiLog: async (_conn, text) => {
      probe.guiLog.push(text);
    },
    ccrpcLogDir: async (id) => (conns.get(id)?.closed ? null : `/mock/Logs/dev.joy.codeck/ccrpc/${id}`),
    ccrpcSaveImage: async (_b64, ext) => `/mock/Caches/dev.joy.codeck/images/${++probe.images}.${ext}`,
    pickDir: async () => (probe.pickDir === undefined ? "/tmp/mock-new" : probe.pickDir),
    setBadge: async (n) => {
      probe.badge = n;
    },
    onNotificationClick: (cb) => subscribe(notificationCbs, cb),
    setViewing: async (sessionId) => {
      probe.viewing.push(sessionId);
      viewingNow = sessionId;
      if (sessionId != null && done.delete(sessionId)) emitDone();
    },
    attentionDone: async () => [...done],
    onAttention: (cb) => subscribe(attentionCbs, cb),
    notifySettings: async () => ({ settings: { ...probe.notify }, lastPushError: probe.lastPushError }),
    setNotifySettings: async (s) => {
      probe.notify = { ...s, barkServer: s.barkServer.trim().replace(/\/+$/, "") || "https://api.day.app" };
      return { settings: { ...probe.notify }, lastPushError: probe.lastPushError };
    },
    testBark: async (server, deviceKey) => {
      probe.barkTests.push({ server, deviceKey });
      if (probe.barkTestError) throw appError("internal", probe.barkTestError);
    },
    keepAliveMinutes: async () => probe.keepAlive,
    setKeepAliveMinutes: async (m) => (probe.keepAlive = m),
    autoContinue: async () => probe.autoContinue,
    setAutoContinue: async (on) => (probe.autoContinue = on),
    onKeepAlive: (cb) => subscribe(keepAliveCbs, cb),
    onCcrpcLine: (cb) => subscribe(lineCbs, cb),
    onCcrpcExit: (cb) => subscribe(exitCbs, cb),
    onCcrpcLs: (cb) => subscribe(lsCbs, cb),
    onCcrpcLsEnded: (cb) => subscribe(lsEndedCbs, cb),
    connectSnapshot: async () => JSON.stringify(probe.snapshot),
    onCcrpcRemoteConn: (cb) => subscribe(remoteConnCbs, cb),
    onCcrpcClosing: (cb) => subscribe(closingCbs, cb),
    lanStatus: async () => probe.lan,
    lanSetEnabled: async (on) => {
      if (probe.lanFails) {
        const why = probe.lanFails;
        probe.lanFails = undefined;
        throw appError("internal", why);
      }
      if (!on) probe.lanOffer = null;
      return (probe.lan = { enabled: on, addresses: on ? [MOCK_LAN_ADDRESS] : [], error: null });
    },
    lanPairStart: async () => {
      if (probe.lanPairFails) {
        const why = probe.lanPairFails;
        probe.lanPairFails = undefined;
        throw appError("internal", why);
      }
      if (!probe.lan.enabled) throw appError("invalidQuery", "先打开局域网访问。");
      if (probe.lan.addresses.length === 0) throw appError("invalidQuery", "没有可用的局域网地址。");
      const n = ++lanOfferSeq;
      const ttl = probe.lanOfferTtlMs ?? MOCK_PAIR_TTL_MS;
      probe.lanOfferTtlMs = undefined;
      const hosts = probe.lan.addresses.map((a) => a.split(":")[0]).join(",");
      const port = probe.lan.addresses[0]!.split(":")[1] ?? "38471";
      const key = `mockkey${String(n).padStart(15, "0")}`;
      const offer: PairingOffer = {
        id: `offer-${n}`,
        url: `codeck://pair?h=${hosts}&p=${port}&fp=${MOCK_PAIR_FP}&k=${key}`,
        svg: MOCK_PAIR_SVG,
        expiresAt: Date.now() + ttl,
      };
      probe.lanOffer = offer;
      const earlyName = probe.lanPairEarlyRedeem;
      probe.lanPairEarlyRedeem = undefined;
      if (earlyName !== undefined) {
        // Simulate Host emitting `lan-devices-event` before the `lanPairStart` invoke reply arrives.
        probe.lanRedeem(earlyName);
        await new Promise((r) => setTimeout(r, 20));
      }
      return offer;
    },
    lanPairCancel: async (id) => {
      probe.lanCancelled.push(id);
      if (probe.lanOffer?.id === id) probe.lanOffer = null;
    },
    lanDevices: async () => {
      const snapshot = [...probe.lanDevices];
      if (probe.holdLanDevices) {
        probe.heldLanDevices++;
        await new Promise<void>((resolve) => lanDevicesResolvers.push(resolve));
      }
      return snapshot;
    },
    lanRemoveDevice: async (id) => {
      if (probe.lanRemoveFails) {
        const why = probe.lanRemoveFails;
        probe.lanRemoveFails = undefined;
        throw appError("internal", why);
      }
      const next = probe.lanDevices.filter((d) => d.id !== id);
      if (next.length !== probe.lanDevices.length) {
        probe.lanDevices = next;
        emitLanDevices(null, null);
      }
    },
    onLanDevices: async (cb) => {
      if (probe.holdLanSubscribe) {
        await new Promise<void>((resolve) => lanSubscribeResolvers.push(resolve));
      }
      if (probe.lanSubscribeFails) throw appError("internal", probe.lanSubscribeFails);
      return subscribe(lanDevicesCbs, cb);
    },
  };
}
