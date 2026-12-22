import { useEffect, useState, type ReactNode } from "react";
import { cn } from "@/lib/cn";

// The status tables above the input box: one for haa Workers, one for Subagents. Both use one column template, so
// that stacked they line up: name, state, time, Task, model (hidden when narrow), context, tokens.
export const AGENT_GRID =
  "grid min-w-0 items-center gap-x-[12px] grid-cols-[108px_52px_72px_minmax(0,1fr)_128px_52px_52px] @max-[760px]:grid-cols-[108px_52px_72px_minmax(0,1fr)_52px_52px]";

const MINUTE_MS = 60_000;
const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;

/** How long ago something went idle, coarsely: 刚刚 / N 分钟 / N 小时 / N 天. */
export function formatIdleFor(ms: number): string {
  if (ms < MINUTE_MS) return "刚刚";
  if (ms < HOUR_MS) return `${Math.floor(ms / MINUTE_MS)} 分钟`;
  if (ms < DAY_MS) return `${Math.floor(ms / HOUR_MS)} 小时`;
  return `${Math.floor(ms / DAY_MS)} 天`;
}

/** Current timestamp, ticking every `intervalMs` while non-null. */
export function useNow(intervalMs: number | null): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (intervalMs == null) return;
    setNow(Date.now());
    const t = window.setInterval(() => setNow(Date.now()), intervalMs);
    return () => window.clearInterval(t);
  }, [intervalMs]);
  return now;
}

/** The table's box; `data-agent-table` keeps Esc and the request cards' number keys off a focus inside it. */
export function AgentTable({ testId, children }: { testId: string; children: ReactNode }) {
  return (
    <div
      data-testid={testId}
      data-agent-table=""
      className="@container flex w-full min-w-0 flex-col overflow-x-hidden rounded-2xl border border-border bg-ground px-3.5 py-2 text-[12px] shadow-[0_2px_10px_rgba(0,0,0,0.04)]"
    >
      {children}
    </div>
  );
}

/** What the table lists and how many of them work: `haa 1/2`, `Subagent 2/2`. */
export function TableCount({
  label,
  active,
  total,
  mono = false,
}: {
  label: string;
  active: number;
  total: number;
  mono?: boolean;
}) {
  return (
    <>
      <span className={cn("shrink-0 text-[11px] font-medium", mono && "font-mono")}>{label}</span>
      <span className={cn("truncate text-[11px] tabular-nums", active > 0 && "text-live")}>
        {active}/{total}
      </span>
    </>
  );
}

/** The header row: `lead` (the count, or the toggle) over the name column; no context column title without data. */
export function AgentTableHead({ lead, context = true }: { lead: ReactNode; context?: boolean }) {
  return (
    <div className={cn(AGENT_GRID, "h-[26px] border-b border-border text-[11px] text-secondary")}>
      <div className="flex min-w-0 items-center overflow-hidden">{lead}</div>
      <div className="min-w-0 truncate">状态</div>
      <div className="min-w-0 truncate">时长</div>
      <div className="min-w-0 truncate">Task</div>
      <div className="min-w-0 truncate text-right @max-[760px]:hidden">模型</div>
      <div className="min-w-0 truncate text-right">{context ? "上下文" : ""}</div>
      <div className="min-w-0 truncate text-right">token</div>
    </div>
  );
}

/** The rows' scroller; rows pad themselves by as much as it reaches out, so a row's highlight clears its text. */
export function AgentTableRows({ children }: { children: ReactNode }) {
  return <div className="-mx-1.5 max-h-[45vh] overflow-x-hidden overflow-y-auto">{children}</div>;
}

/** One row; with `onOpen` it toggles the row's conversation in the right panel (`open`: the panel shows it). */
export function AgentRow({
  testId,
  state,
  open,
  onOpen,
  attrs,
  className,
  children,
}: {
  testId: string;
  state: string;
  open: boolean;
  onOpen?: () => void;
  attrs?: Record<`data-${string}`, string | undefined>;
  className?: string;
  children: ReactNode;
}) {
  return (
    <div
      data-testid={testId}
      data-state={state}
      data-open={open || undefined}
      {...attrs}
      onClick={
        onOpen
          ? (e) => {
              // Clicks on native buttons inside the row (NameCell or StopButton) handle themselves.
              if ((e.target as HTMLElement).closest("button")) return;
              onOpen();
            }
          : undefined
      }
      className={cn(
        AGENT_GRID,
        "relative h-[24px] overflow-hidden rounded-[5px] px-1.5",
        onOpen && "cursor-pointer hover:bg-selection/60",
        open && "bg-selection hover:bg-selection",
        className,
      )}
    >
      {children}
    </div>
  );
}

/** The name cell: a state dot and the name, emphasized while it works; with `onOpen`, a native row action button. */
export function NameCell({
  dot,
  active,
  title,
  open = false,
  onOpen,
  children,
}: {
  dot: string;
  active: boolean;
  title?: string;
  open?: boolean;
  onOpen?: () => void;
  children: ReactNode;
}) {
  const content = (
    <>
      <span className={cn("size-[6px] shrink-0 rounded-full", dot)} aria-hidden />
      <span
        className={cn("min-w-0 truncate", active ? "font-medium text-text" : "font-normal text-secondary")}
        title={title}
      >
        {children}
      </span>
    </>
  );
  if (onOpen) {
    return (
      <div className="flex min-w-0 items-center">
        <button
          type="button"
          aria-pressed={open}
          onClick={onOpen}
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-[6px] text-left whitespace-nowrap outline-none after:pointer-events-none after:absolute after:inset-0 after:rounded-[5px] after:content-[''] focus-visible:after:ring-1 focus-visible:after:ring-accent focus-visible:after:ring-inset"
        >
          {content}
        </button>
      </div>
    );
  }
  return <div className="flex min-w-0 items-center gap-[6px] overflow-hidden whitespace-nowrap">{content}</div>;
}
