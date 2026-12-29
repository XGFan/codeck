import { ChevronDown, ChevronRight } from "lucide-react";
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
      className="@container flex w-full min-w-0 flex-col overflow-x-hidden rounded-2xl bg-ground px-3.5 py-2 text-[12px] shadow-card"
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

/** With more rows than this a table folds: folded, it lists only the working ones. */
export const FOLD_OVER = 2;

/** The count as the button that folds and unfolds the table. */
export function TableToggle({
  testId,
  title,
  open,
  onToggle,
  ...count
}: {
  testId: string;
  title: string;
  open: boolean;
  onToggle: () => void;
} & Parameters<typeof TableCount>[0]) {
  const Icon = open ? ChevronDown : ChevronRight;
  return (
    <button
      type="button"
      data-testid={testId}
      aria-expanded={open}
      title={title}
      onClick={onToggle}
      className="inline-flex max-w-full min-w-0 cursor-pointer items-center gap-[4px] overflow-hidden rounded-sm text-left whitespace-nowrap text-secondary hover:text-text focus:outline-none focus-visible:ring-1 focus-visible:ring-accent"
    >
      <TableCount {...count} />
      <Icon size={12} className="shrink-0" aria-hidden />
    </button>
  );
}

/** The whole table when it is folded and none works: the toggle, and what the others do. */
export function TableSummary({ toggle, testId, text }: { toggle: ReactNode; testId: string; text: string }) {
  return (
    <div className="flex h-[24px] min-w-0 items-center gap-[12px] overflow-hidden">
      <div className="flex min-w-0 shrink-0 items-center">{toggle}</div>
      <span data-testid={testId} className="min-w-0 truncate text-[11px] text-secondary">
        {text}
      </span>
    </div>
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
      role={onOpen ? "button" : undefined}
      tabIndex={onOpen ? 0 : undefined}
      aria-pressed={onOpen ? open : undefined}
      onClick={onOpen}
      onKeyDown={
        onOpen
          ? (e) => {
              // A key on a control inside the row (its stop button) is that control's.
              if (e.target !== e.currentTarget || (e.key !== "Enter" && e.key !== " ")) return;
              e.preventDefault();
              onOpen();
            }
          : undefined
      }
      className={cn(
        AGENT_GRID,
        "h-[24px] overflow-hidden rounded px-1.5",
        onOpen &&
          "cursor-pointer hover:bg-selection/60 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent",
        open && "bg-selection hover:bg-selection",
        className,
      )}
    >
      {children}
    </div>
  );
}

/** The name cell: a state dot and the name, emphasized while it works. */
export function NameCell({
  dot,
  active,
  title,
  children,
}: {
  dot: string;
  active: boolean;
  title?: string;
  children: ReactNode;
}) {
  return (
    <div className="flex min-w-0 items-center gap-[6px] overflow-hidden whitespace-nowrap">
      <span className={cn("size-[6px] shrink-0 rounded-full", dot)} aria-hidden />
      <span
        className={cn("min-w-0 truncate", active ? "font-medium text-text" : "font-normal text-secondary")}
        title={title}
      >
        {children}
      </span>
    </div>
  );
}
