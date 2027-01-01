import { Bug, Copy, Ellipsis, FolderOpen, Info } from "lucide-react";
import { Fragment, useEffect, useRef, type ReactNode } from "react";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  connFor,
  ConnectButton,
  ConnectMenuItems,
  ForkMenuItem,
  ForkPending,
  lsEntryFor,
  STATE_WORD,
  useConnect,
  useConnectDebugInfo,
  useUnindexed,
} from "@/features/connect";
import { useLeadingInset, useNarrowViewport } from "@/features/layout";
import { LiveDot } from "@/components/LiveDot";
import { api } from "@/ipc";
import type { LiveState, SessionDetail } from "@/ipc/bindings";
import { cn } from "@/lib/cn";
import { formatCost, formatDuration, formatRelative, formatSpeed, formatTokens } from "@/lib/format";
import { useSession } from "@/queries";
import { useUi } from "@/state/ui";

export function SessionHeader({ leading }: { leading?: ReactNode } = {}) {
  const sessionId = useUi((s) => s.sessionId);
  const inset = useLeadingInset();
  const { data: d, error, isStale } = useSession(sessionId);
  // A superseded Session (moved to the background, its conversation copied on) opens as the one carrying it on: on
  // fresh data only (a cached detail may predate it being shown again), and never straight back to the Session just
  // left that way (a cycle); a Session superseded while open after a redirect is followed on.
  const successor = d?.supersededBy ?? null;
  const hop = useRef<{ from: string; to: string } | null>(null);
  useEffect(() => {
    if (hop.current && sessionId !== hop.current.to) hop.current = null;
  }, [sessionId]);
  useEffect(() => {
    if (!sessionId || !successor || isStale || successor === hop.current?.from) return;
    hop.current = { from: sessionId, to: successor };
    useUi.getState().selectSession(successor);
  }, [sessionId, successor, isStale]);
  const connected = useConnect((s) => connFor(s, sessionId));
  const lsCwd = useConnect((s) => lsEntryFor(s, sessionId)?.cwd ?? null);
  // A Connected or `ccrpc ls` Session not in the index yet (a new one, before its first prompt).
  const unindexed = useUnindexed(error);
  const emptyBar = leading ? (
    <div data-tauri-drag-region="deep" className="flex min-h-[40px] shrink-0 items-center px-3 py-2">
      {leading}
    </div>
  ) : null;
  if (!sessionId) return emptyBar;
  if (!d) {
    if (!unindexed) return emptyBar;
    const cwd = connected?.cwd ?? lsCwd ?? connected?.newIn ?? null;
    return (
      <HeaderBar title="新 Session" inset={inset} leading={leading}>
        <StateWord sessionId={sessionId} live={null} lastActiveMs={null} />
        {cwd && <span className={PLACE}>{cwd}</span>}
        <span className="flex-1" />
        {/* Keyed: one per opening of a Session (自动 Connect tries once per opening). */}
        <ConnectButton key={sessionId} sessionId={sessionId} />
        <MoreMenu sessionId={sessionId} resumeCommand={null} />
      </HeaderBar>
    );
  }

  const s = d.summary;
  const project = d.projectPath.split("/").filter(Boolean).pop() ?? d.projectPath;

  return (
    <HeaderBar title={s.title} inset={inset} leading={leading}>
      <StateWord sessionId={sessionId} live={s.live} lastActiveMs={s.lastActiveMs} />
      <span className={PLACE}>
        {project}
        {s.gitBranch && ` · ${s.gitBranch}`}
      </span>
      <span className="flex-1" />
      <ForkPending sessionId={sessionId} />
      <SessionDetails d={d} />
      <ConnectButton
        key={sessionId}
        sessionId={sessionId}
        resume={{ cwd: d.cwd, cwdMissing: d.cwdMissing, live: s.live != null }}
      />
      <MoreMenu sessionId={sessionId} resumeCommand={d.resumeCommand} />
    </HeaderBar>
  );
}

/** Where the Session runs: the first to give way in a narrow window, before the title. */
const PLACE = "min-w-0 shrink-[1000] truncate";

/** One line on desktop, wrapping cleanly below 768px: the optional inline toolbar, the title, then `children`. */
function HeaderBar({
  title,
  inset,
  leading,
  children,
}: {
  title: string;
  inset: string | undefined;
  leading?: ReactNode;
  children: ReactNode;
}) {
  const narrow = useNarrowViewport();
  return (
    <header
      data-testid="header"
      data-tauri-drag-region="deep"
      className={cn(
        "flex shrink-0 items-center text-[12px] text-secondary",
        narrow ? "min-h-[40px] flex-wrap gap-x-2 gap-y-1.5 px-3 py-2" : "h-[40px] gap-2.5 pr-4 pb-2 pl-6",
        inset,
      )}
    >
      {leading}
      <h1
        title={title}
        className={cn("m-0 truncate text-[14px] font-semibold text-text", narrow ? "min-w-0 flex-1" : "min-w-24")}
      >
        {title}
      </h1>
      {children}
    </header>
  );
}

/** 「ⓘ」: what the Session took, on hover or focus. Cost comes per model (main + Subagents), then what was left out. */
function SessionDetails({ d }: { d: SessionDetail }) {
  const s = d.summary;
  const t = s.tokens;
  const perModel = d.modelCosts.length > 1 ? d.modelCosts : [];
  const row = (label: string, value: string) => (
    <>
      <span>{label}</span>
      <span className="text-right text-text">{value}</span>
    </>
  );
  return (
    <span className="group/info relative flex shrink-0 items-center">
      <button
        type="button"
        aria-label="更多统计"
        className="flex size-7 items-center justify-center rounded-lg text-text hover:bg-selection focus-ring"
      >
        <Info size={14} strokeWidth={1.8} aria-hidden />
      </button>
      <span
        role="tooltip"
        data-testid="session-details"
        className="invisible absolute top-full right-0 z-20 mt-1.5 flex w-max max-w-[calc(100vw-24px)] flex-col gap-2 rounded-xl bg-ground px-3 py-2.5 tabular-nums opacity-0 shadow-float transition-opacity duration-150 group-focus-within/info:visible group-focus-within/info:opacity-100 group-hover/info:visible group-hover/info:opacity-100"
      >
        <span data-testid="session-cost" className={DETAIL_GRID}>
          {row("Cost", `${formatCost(s.cost)}${s.unpricedMessages > 0 ? "+" : ""}`)}
          {/* One model is all of it: the row 「模型」 below names it. */}
          {perModel.map((m) => (
            <Fragment key={m.model}>
              <span className="pl-3 text-tertiary">{m.model}</span>
              <span className="text-right">{m.unpricedMessages > 0 ? "无价格" : formatCost(m.cost)}</span>
            </Fragment>
          ))}
          {s.unpricedMessages > 0 && (
            <span className="col-span-2 text-tertiary">{s.unpricedMessages} 条消息的模型无价格，未计入</span>
          )}
        </span>
        <span className={cn(DETAIL_GRID, "border-t border-border pt-2")}>
          {row("时长", formatDuration(d.durationMs))}
          {row("消息", `${s.messageCount} 条`)}
          {row("工具调用", `${s.toolCallCount} 次`)}
          {s.subagentCount > 0 && row("Subagent", `${s.subagentCount} 个`)}
          {perModel.length === 0 && s.primaryModel && row("模型", s.primaryModel)}
          {row("输出", formatTokens(t.output))}
          {d.outputSpeed != null && row("输出速度", formatSpeed(d.outputSpeed))}
          {/* Two rows, no brackets: a full-width bracket's built-in space throws off the right-aligned column. */}
          {row("输入", formatTokens(t.input + t.cacheRead + t.cacheCreation))}
          {row("缓存读取", formatTokens(t.cacheRead))}
        </span>
      </span>
    </span>
  );
}

const DETAIL_GRID = "grid grid-cols-[1fr_auto] gap-x-6 gap-y-1";

/**
 * The Session's state in one word, after a dot while its process runs: the connection's state while
 * connected (ccrpc sees the turn through hooks), else the Live one; 「已结束 · 3 分钟前」 once it ended.
 */
function StateWord({
  sessionId,
  live,
  lastActiveMs,
}: {
  sessionId: string;
  live: LiveState | null;
  lastActiveMs: number | null;
}) {
  const c = useConnect((st) => connFor(st, sessionId));
  // A new Session is starting from the click on (before ccrpc's `ready`).
  const connected = c && (c.ready || c.newIn != null) && !c.procExit && !c.sessionExited ? c : null;
  const status = connected ? connected.state : (live?.status ?? null);
  if (!status) {
    return (
      <span data-testid="live-state" className="shrink-0">
        {lastActiveMs != null ? `已结束 · ${formatRelative(lastActiveMs)}` : "已结束"}
      </span>
    );
  }
  const waiting = status === "waiting";
  return (
    <span
      data-testid="live-state"
      className={cn(
        "flex shrink-0 items-center gap-1.5",
        waiting ? "font-medium text-live-waiting" : status !== "idle" && "font-medium text-live",
      )}
    >
      <LiveDot state={waiting ? "waiting" : status === "busy" ? "busy" : "idle"} />
      <span data-testid={connected ? "connect-state" : undefined} data-state={status}>
        {STATE_WORD[status] ?? status}
      </span>
    </span>
  );
}

/**
 * 「···」: Connect / Disconnect and the Pane first (for a Session in clay), then what used to crowd the title row, and
 * the connection's debug info while connected. A Session not in the index yet (`resumeCommand` null) has only the
 * connection's items.
 */
function MoreMenu({ sessionId, resumeCommand }: { sessionId: string; resumeCommand: string | null }) {
  const showHidden = useUi((s) => s.showHidden);
  const setShowHidden = useUi((s) => s.setShowHidden);
  const debug = useConnectDebugInfo(sessionId);
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          data-testid="header-more"
          aria-label="更多操作"
          className="flex size-7 shrink-0 items-center justify-center rounded-lg text-text hover:bg-selection data-[state=open]:bg-selection focus-ring"
        >
          <Ellipsis size={14} strokeWidth={1.8} aria-hidden />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" data-testid="header-menu">
        <ConnectMenuItems sessionId={sessionId} separated={resumeCommand != null || debug != null} />
        {resumeCommand != null && (
          <>
            <DropdownMenuCheckboxItem checked={showHidden} onCheckedChange={(v) => setShowHidden(v === true)}>
              显示系统消息
            </DropdownMenuCheckboxItem>
            <DropdownMenuSeparator />
            <ForkMenuItem sessionId={sessionId} />
            <DropdownMenuItem onSelect={() => void api.copyText(resumeCommand)}>
              <Copy size={13} strokeWidth={1.8} aria-hidden />
              复制 Resume 命令
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={() => void api.copyText(sessionId)}>
              <Copy size={13} strokeWidth={1.8} aria-hidden />
              复制 Session ID
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={() => void api.revealSessionFile(sessionId, null)}>
              <FolderOpen size={13} strokeWidth={1.8} aria-hidden />在 Finder 中显示
            </DropdownMenuItem>
          </>
        )}
        {debug && (
          <DropdownMenuItem onSelect={() => void api.copyText(debug)}>
            <Bug size={13} strokeWidth={1.8} aria-hidden />
            复制排查信息
          </DropdownMenuItem>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
