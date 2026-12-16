import { ChevronDown, Eye, EyeOff, Power, RotateCcw, ShieldCheck, ShipWheel, Terminal, Unlink } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { termAvailable } from "@/features/terminal/bridge";
import { openTerminalWindow } from "@/features/terminal/windows";
import { api } from "@/ipc";
import { cn } from "@/lib/cn";
import { errorText } from "@/lib/errors";
import { formatTokens } from "@/lib/format";
import { useUi } from "@/state/ui";
import type { ConnState } from "./state/conn";
import type { ModelInfo } from "@/ipc/protocol/ccrpc";
import { ModelPicker } from "./Model";
import { useOpened, useOpening } from "./composer/native";
import { resumeOffer } from "./state/resume";
import { connFor, errorKey, holderConnected, isLive, lsEntryFor, useConnect } from "./state/store";

const MODES: { id: string; label: string }[] = [
  { id: "manual", label: "手动审批" },
  { id: "accept_edits", label: "自动接受编辑" },
  { id: "plan", label: "计划模式" },
  { id: "auto", label: "自动模式" },
];
/** Shown, never offered: claude started with bypass permissions allowed, and ccrpc's `set_mode` passes it by. */
const BYPASS_LABEL = "跳过审批";
/** A permission mode as the mode menu names it. */
export const modeLabel = (id: string | null) =>
  MODES.find((m) => m.id === id)?.label ?? (id === "bypass" ? BYPASS_LABEL : (id ?? "未记录"));
/** The modes that let tools run unasked: in the warning color. */
const RISKY = new Set(["auto", "bypass"]);

/** The one word for a Session's state (header, list dots): the connection's while connected, else the Live one. */
export const STATE_WORD: Record<string, string> = {
  starting: "启动中",
  idle: "空闲",
  busy: "工作中",
  waiting: "等待作答",
  exited: "已结束",
};

/** How long an opened Session stays open before 自动 Connect connects it. */
const AUTO_CONNECT_DELAY_MS = 300;

export const pill =
  "flex h-7 items-center gap-1.5 rounded-md border border-border bg-ground px-2.5 text-[12px] hover:bg-selection disabled:opacity-50 disabled:hover:bg-ground";

/** A quiet button in the input box's foot. */
export const footBtn =
  "flex h-7 items-center gap-1.5 rounded-lg px-2 hover:bg-selection/60 hover:text-text disabled:opacity-50 disabled:hover:bg-transparent";

/**
 * The connection's place in the header's title row: 「Connect 中…」 while connecting, 「关闭」 while connected,
 * 「Resume」 for an ended Session not in clay, and a failure's message; Connect, Disconnect and the Pane are in the
 * 「···」 menu ([`ConnectMenuItems`]), the other controls at the foot of the input box ([`ConnectFooter`]).
 * Keyed by Session: it also runs 自动 Connect, once per opening.
 */
export function ConnectButton({
  sessionId,
  resume,
}: {
  sessionId: string;
  resume?: { cwd: string | null; cwdMissing: boolean; live: boolean };
}) {
  const entry = useConnect((s) => lsEntryFor(s, sessionId));
  const c = useConnect((s) => connFor(s, sessionId));
  const taken = useConnect((s) => (entry ? holderConnected(s, entry.holder_id) : false));
  const connect = useConnect((s) => s.connect);
  const error = useConnect((s) => s.errors[sessionId]);
  const ccrpcError = useConnect((s) => s.lsError ?? s.infoError);
  const startResume = useConnect((s) => s.resume);
  const resuming = useConnect((s) => !!s.resuming[sessionId]);
  const connecting = useConnect((s) => !!s.connecting[sessionId]);
  /** This opening (the button is keyed by Session) has had a connection, or tried one: 自动 Connect is done. */
  const autoTried = useRef(false);
  if (c || connecting) autoTried.current = true;
  // 自动 Connect: opening a Session that can be Connected connects it, once per opening (not again after a
  // Disconnect, a failure or an ended connection, nor when it was connected already when opened); only after it stays
  // open a moment, so passing over Sessions with ↑↓ connects none of them.
  const autoConnect = useUi((s) => s.autoConnect);
  const autoHolder =
    autoConnect && entry?.plugin && !connecting && !c && !taken && !error && !resuming && !ccrpcError
      ? entry.holder_id
      : null;
  useEffect(() => {
    if (!autoHolder || autoTried.current) return;
    const t = window.setTimeout(() => {
      autoTried.current = true;
      void connect(autoHolder, sessionId);
    }, AUTO_CONNECT_DELAY_MS);
    return () => window.clearTimeout(t);
    // connect and sessionId do not change (the button is keyed by Session).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autoHolder]);

  // A Resume on its way: until ccrpc names the Session, or its failure is dealt with.
  if (resuming)
    return (
      <span data-testid="resume-pending" className={cn(pill, "opacity-60")}>
        <RotateCcw size={13} strokeWidth={1.6} aria-hidden />
        Resume 中…
      </span>
    );
  if (connecting)
    return (
      <span data-testid="connect-pending" className={cn(pill, "opacity-60")}>
        <ShipWheel size={13} strokeWidth={1.6} aria-hidden />
        Connect 中…
      </span>
    );
  // Connected: 「关闭」 (Disconnect is in the 「···」 menu).
  if (c && isLive(c)) return <ConnectClose c={c} />;
  // Not in clay: an ended Session can be resumed (not one running elsewhere).
  if (!entry) {
    const offer = resume ? resumeOffer({ ...resume, ccrpcError }) : ({ kind: "hidden" } as const);
    if (offer.kind === "hidden") return error ? <ConnectError errKey={sessionId} text={error} /> : null;
    return (
      <>
        {error && <ConnectError errKey={sessionId} text={error} />}
        <button
          type="button"
          data-testid="resume-button"
          disabled={offer.kind === "disabled"}
          title={
            offer.kind === "disabled"
              ? offer.why
              : "在新的 clay Pane 里 claude --resume，从 Main Line 末尾继续，然后 Connect"
          }
          onClick={() => resume?.cwd && void startResume(sessionId, resume.cwd)}
          className={pill}
        >
          <RotateCcw size={13} strokeWidth={1.6} aria-hidden />
          Resume
        </button>
      </>
    );
  }
  return error ? <ConnectError errKey={sessionId} text={error} /> : null;
}

/**
 * The header 「···」 menu's items for a Session running in a clay Pane (`ccrpc ls`), then a separator when `separated`:
 * 「Connect」 when not connected (disabled until its ccrpc plugin has reported; not offered while its Holder is
 * connected for another Session, after `/clear` there), 「Disconnect」 while connected (closes ccrpc's stdin; the
 * Session keeps running), 「在 ToH 隐藏」/「在 ToH 打开」, which hides the Pane on the ToH Mac Client (its hidden
 * window) or shows it again — iOS and web list it either way; not offered when ccrpc is too old to say — and
 * 「显示 Terminal」 (desktop only, ADR-0015).
 */
export function ConnectMenuItems({ sessionId, separated = true }: { sessionId: string; separated?: boolean }) {
  const entry = useConnect((s) => lsEntryFor(s, sessionId));
  const c = useConnect((s) => connFor(s, sessionId));
  const taken = useConnect((s) => (entry ? holderConnected(s, entry.holder_id) : false));
  const connect = useConnect((s) => s.connect);
  const disconnect = useConnect((s) => s.disconnect);
  const setPaneHidden = useConnect((s) => s.setPaneHidden);
  const setError = useConnect((s) => s.setError);
  const resuming = useConnect((s) => !!s.resuming[sessionId]);
  const connecting = useConnect((s) => !!s.connecting[sessionId]);
  const live = c && isLive(c) ? c : null;
  const canConnect = !live && entry && !taken && !resuming;
  const pane = entry && entry.hidden != null ? { holder: entry.holder_id, hidden: entry.hidden } : null;
  const terminal = termAvailable && entry ? entry : null;
  if (!live && !canConnect && !pane && !terminal) return null;
  return (
    <>
      {live && (
        <DropdownMenuItem
          data-testid="connect-disconnect"
          title="Disconnect 后 Session 照常运行"
          onSelect={() => void disconnect(live.conn)}
        >
          <Unlink size={13} strokeWidth={1.5} aria-hidden />
          Disconnect
        </DropdownMenuItem>
      )}
      {canConnect && (
        <DropdownMenuItem
          data-testid="connect-button"
          disabled={!entry.plugin || connecting}
          title="经 ccrpc Connect，在这里发提示词、作答审批"
          className="data-[disabled]:text-secondary"
          onSelect={() => void connect(entry.holder_id, sessionId)}
        >
          <ShipWheel size={13} strokeWidth={1.5} aria-hidden />
          Connect
          {!entry.plugin && (
            <span className="ml-3 text-[11.5px] text-secondary">ccrpc 插件未加载，重启 claude 后可用</span>
          )}
        </DropdownMenuItem>
      )}
      {pane && (
        <DropdownMenuItem
          data-testid="pane-visibility"
          data-hidden={pane.hidden}
          title={
            pane.hidden
              ? "Pane 在 ToH Mac 的隐藏窗口里，点击放回普通窗口"
              : "把 Pane 收进 ToH Mac 的隐藏窗口，iOS 与 web 照常显示"
          }
          onSelect={() => void setPaneHidden(pane.holder, sessionId, !pane.hidden)}
        >
          {pane.hidden ? (
            <Eye size={13} strokeWidth={1.5} aria-hidden />
          ) : (
            <EyeOff size={13} strokeWidth={1.5} aria-hidden />
          )}
          {pane.hidden ? "在 ToH 打开" : "在 ToH 隐藏"}
        </DropdownMenuItem>
      )}
      {terminal && (
        <DropdownMenuItem
          data-testid="pane-terminal"
          title="在 CoDeck 的窗口里打开这个 Pane 的终端"
          onSelect={() =>
            void openTerminalWindow(terminal.holder_id, terminal.title ?? terminal.cwd?.split("/").pop() ?? "").catch(
              (e: unknown) => setError(sessionId, `打开终端窗口失败：${errorText(e)}`),
            )
          }
        >
          <Terminal size={13} strokeWidth={1.5} aria-hidden />
          显示 Terminal
        </DropdownMenuItem>
      )}
      {separated && <DropdownMenuSeparator />}
    </>
  );
}

/**
 * 「关闭」: disconnects and ends the Session with its Pane (ccrpc `exit`, aborting a running turn first). A running
 * turn or background task is ended only after a confirmation: asked first for the tasks CoDeck knows of, and when
 * Claude Code says on exit that some still run (its own monitors are not among the tasks ccrpc lists).
 */
function ConnectClose({ c }: { c: ConnState }) {
  const close = useConnect((s) => s.close);
  const [confirming, setConfirming] = useState(false);
  const [closing, setClosing] = useState(false);
  // Claude Code said on exit that background work still runs.
  const [tasksRan, setTasksRan] = useState(false);
  const busy = c.state === "busy" || c.state === "waiting";
  const running = c.tasks.filter((t) => t.status === "running").length;
  const go = async (stopTasks: boolean) => {
    setConfirming(false);
    setClosing(true);
    const r = await close(c.conn, stopTasks);
    setClosing(false);
    if (r === "tasks_running") {
      setTasksRan(true);
      setConfirming(true);
    }
  };
  // `/exit` typed: as a click here.
  const asked = useOpened(c.conn, "close");
  const take = useOpening((s) => s.take);
  useEffect(() => {
    if (!asked) return;
    take();
    if (busy || running > 0) setConfirming(true);
    else void go(false);
    // Once per ask.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [asked]);
  const ends = [busy && "中止本轮", running > 0 ? `停掉 ${running} 个后台任务` : tasksRan && "停掉后台任务"]
    .filter(Boolean)
    .join("、");
  return (
    <>
      <button
        type="button"
        data-testid="connect-close"
        disabled={closing || !(busy || c.state === "idle")}
        onClick={() => (busy || running > 0 ? setConfirming(true) : void go(false))}
        className={pill}
        title="Disconnect，并结束 Session、关闭它的 Pane"
      >
        <Power size={13} strokeWidth={1.6} aria-hidden />
        {closing ? "关闭中…" : "关闭"}
      </button>
      <Dialog open={confirming} onOpenChange={setConfirming}>
        <DialogContent data-testid="connect-close-confirm" className="w-[400px]">
          <DialogTitle>关闭 Session？</DialogTitle>
          <DialogDescription className="text-[13px] text-secondary">
            将{ends}，结束 Session 并关闭它的 Pane。
          </DialogDescription>
          <div className="mt-4 flex justify-end gap-2">
            <Button variant="outline" onClick={() => setConfirming(false)}>
              取消
            </Button>
            <Button data-testid="connect-close-ok" onClick={() => void go(running > 0 || tasksRan)}>
              关闭
            </Button>
          </div>
        </DialogContent>
      </Dialog>
    </>
  );
}

/** A connect error, in the header (there is no input box yet); a click closes it. */
function ConnectError({ errKey, text }: { errKey: string; text: string }) {
  const setError = useConnect((s) => s.setError);
  return (
    <button
      type="button"
      data-testid="connect-error"
      title="关闭"
      onClick={() => setError(errKey, null)}
      className="max-w-72 truncate text-[12px] text-error"
    >
      {text}
    </button>
  );
}

/** Until a main-line hook reports the capacity: 1M for the `[1m]` models, else 200K. */
const estimatedWindow = (model: ModelInfo | null) => {
  const key = model?.id ?? model?.name;
  return key && /\[1m\]|1m/i.test(key) ? 1_000_000 : 200_000;
};

/** How full the context is, as a small ring (Codex style). */
function ContextRing({ tokens, capacity }: { tokens: number; capacity: number }) {
  const f = Math.min(1, tokens / capacity);
  const c = 2 * Math.PI * 9;
  return (
    <span
      className="flex shrink-0 items-center gap-1.5 text-secondary"
      title={`上下文 ${formatTokens(tokens)} / ${formatTokens(capacity)}`}
      data-testid="connect-context"
    >
      <svg width="14" height="14" viewBox="0 0 24 24" aria-hidden>
        <circle cx="12" cy="12" r="9" fill="none" stroke="currentColor" strokeOpacity="0.2" strokeWidth="3" />
        <circle
          cx="12"
          cy="12"
          r="9"
          fill="none"
          stroke="currentColor"
          strokeWidth="3"
          strokeDasharray={`${f * c} ${c}`}
          transform="rotate(-90 12 12)"
        />
      </svg>
      {formatTokens(tokens)}
    </span>
  );
}

/**
 * The foot of the input box (Codex style): the permission mode at the left (`set_mode`; idle or busy; 自动模式
 * stands out), then `children` (pasted images, background tasks); context use and the model at the right, before
 * the send button. Errors show above the box, the connection state in the header.
 */
export function ConnectFooter({ c, children }: { c: ConnState; children?: React.ReactNode }) {
  const command = useConnect((s) => s.command);
  const setError = useConnect((s) => s.setError);
  const live = isLive(c);
  const mode = MODES.find((m) => m.id === c.mode);
  const setMode = async (id: string) => {
    const r = await command(c.conn, { type: "set_mode", mode: id });
    if (!r.success) setError(errorKey(c), `切换权限模式失败：${r.error?.message ?? ""}`);
  };
  return (
    <div data-testid="connect-controls" className="flex min-w-0 flex-1 items-center gap-1 text-[12.5px] text-secondary">
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button
            type="button"
            data-testid="connect-mode"
            disabled={!live || !(c.state === "idle" || c.state === "busy")}
            className={cn(footBtn, RISKY.has(c.mode ?? "") && "text-live-waiting")}
          >
            <ShieldCheck size={14} strokeWidth={1.7} aria-hidden />
            {mode?.label ?? (c.mode === "bypass" ? BYPASS_LABEL : c.mode) ?? "权限模式"}
            <ChevronDown size={11} className="opacity-60" aria-hidden />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start">
          {MODES.map((m) => (
            <DropdownMenuItem
              key={m.id}
              onSelect={() => void setMode(m.id)}
              className={cn(m.id === c.mode && "font-semibold")}
            >
              {m.label}
            </DropdownMenuItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
      {children}
      <span className="flex-1" />
      {c.contextTokens != null && (
        <ContextRing tokens={c.contextTokens} capacity={c.contextWindowSize ?? estimatedWindow(c.model)} />
      )}
      <ModelPicker c={c} />
    </div>
  );
}

/** What to paste when reporting a connection problem: ids, cwd and the connection's log directory; null when not connected. */
export function useConnectDebugInfo(sessionId: string | null): string | null {
  const c = useConnect((s) => connFor(s, sessionId));
  const entry = useConnect((s) => lsEntryFor(s, sessionId));
  const logDir = useLogDir(c);
  if (!c || c.procExit) return null;
  const cwd = c.cwd ?? entry?.cwd ?? null;
  return [
    `holder_id: ${c.holderId ?? "-"}`,
    `session_id: ${c.sessionId ?? "-"}`,
    `cwd: ${cwd ?? "-"}`,
    `logs: ${logDir ?? "-"}`,
  ].join("\n");
}

/** The connection's log directory; asked again once a new Session's directory is renamed after `ready`. */
function useLogDir(c: ConnState | null): string | null {
  const [dir, setDir] = useState<string | null>(null);
  const conn = c?.conn;
  const holder = c?.holderId;
  useEffect(() => {
    if (!conn) return;
    let gone = false;
    void api.ccrpcLogDir(conn).then(
      (d) => !gone && setDir(d),
      () => {},
    );
    return () => {
      gone = true;
    };
  }, [conn, holder]);
  return conn ? dir : null;
}
