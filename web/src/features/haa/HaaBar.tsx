import { ChevronDown, ChevronRight } from "lucide-react";
import { cn } from "@/lib/cn";
import { formatTokens } from "@/lib/format";
import { parseWorkerPanelId, useUi, workerPanelId } from "@/state/ui";
import { HAA_KEY } from "@/features/transcript/keys";
import {
  AgentRow,
  AgentTable,
  AgentTableHead,
  AgentTableRows,
  NameCell,
  TableCount,
  useNow,
} from "@/components/AgentTable";
import type { HaaWorker, HaaWorkerState } from "@/ipc/protocol/haa";
import { useHaa } from "./store";
import {
  formatCollapsedSummary,
  formatTaskCell,
  formatTaskTooltip,
  formatWorkerDuration,
  isActiveState,
  isActiveWorker,
  readsWorkerById,
  shortModelName,
  sortWorkers,
  STATE_LABEL,
} from "./view";

const DOT_CLASS: Record<HaaWorkerState, string> = {
  running: "bg-live",
  asking: "border-[1.5px] border-live bg-transparent",
  taken: "bg-secondary/60",
  idle: "bg-secondary/50",
  dormant: "border-[1.5px] border-secondary/60 bg-transparent",
  dead: "bg-error",
};

const STATE_TEXT_CLASS: Record<HaaWorkerState, string> = {
  running: "text-live",
  asking: "text-secondary",
  taken: "text-secondary",
  idle: "text-secondary",
  dormant: "text-secondary",
  dead: "text-error",
};

/** Small 12px ring showing context usage percentage (matches Connect Header's ring). */
function CtxRing({ pct }: { pct: number }) {
  const f = Math.min(1, Math.max(0, pct / 100));
  const c = 2 * Math.PI * 9;
  return (
    <svg width="12" height="12" viewBox="0 0 24 24" className="shrink-0" aria-hidden>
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
  );
}

function ToggleButton({
  activeCount,
  total,
  open,
  onToggle,
}: {
  activeCount: number;
  total: number;
  open: boolean;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      data-testid="haa-toggle"
      aria-expanded={open}
      title={`${total} 个 Worker，${activeCount} 个在干活`}
      onClick={onToggle}
      className="inline-flex max-w-full min-w-0 cursor-pointer items-center gap-[4px] overflow-hidden rounded-sm text-left whitespace-nowrap text-secondary hover:text-text focus:outline-none focus-visible:ring-1 focus-visible:ring-accent"
    >
      <TableCount label="haa" mono active={activeCount} total={total} />
      {open ? (
        <ChevronDown size={12} className="shrink-0" aria-hidden />
      ) : (
        <ChevronRight size={12} className="shrink-0" aria-hidden />
      )}
    </button>
  );
}

/** One Worker's row; with `onOpen` (its conversation can be read) the row toggles it in the right panel. */
function WorkerRow({ w, now, onOpen, open }: { w: HaaWorker; now: number; onOpen?: () => void; open: boolean }) {
  const taskCell = formatTaskCell(w);
  const taskTooltip = formatTaskTooltip(w);

  return (
    <AgentRow testId="haa-worker" state={w.state} open={open} interactive={Boolean(onOpen)}>
      <NameCell
        dot={DOT_CLASS[w.state]}
        active={isActiveState(w.state)}
        title={[w.name, [w.agent, w.model].filter(Boolean).join(" · ")].filter(Boolean).join("\n")}
        open={open}
        onOpen={onOpen}
      >
        {w.name}
      </NameCell>
      <div className={cn("min-w-0 truncate", STATE_TEXT_CLASS[w.state])}>{STATE_LABEL[w.state]}</div>
      <div className="min-w-0 truncate text-secondary tabular-nums">{formatWorkerDuration(w, now)}</div>
      <div
        className={cn("min-w-0 truncate", taskCell.muted ? "text-secondary" : "text-text")}
        title={taskTooltip || undefined}
      >
        {taskCell.prefix && <span className="font-medium text-secondary">{taskCell.prefix}</span>}
        {taskCell.text}
      </div>
      <div className="min-w-0 truncate text-right text-secondary @max-[760px]:hidden" title={w.model}>
        {shortModelName(w.model)}
      </div>
      {w.ctx != null ? (
        <div
          className="flex min-w-0 items-center justify-end gap-[4px] overflow-hidden whitespace-nowrap text-secondary tabular-nums"
          title="上下文占用"
        >
          <CtxRing pct={w.ctx} />
          <span className="truncate">{Math.round(w.ctx)}%</span>
        </div>
      ) : (
        <div className="min-w-0 truncate text-right text-secondary">—</div>
      )}
      <div className="min-w-0 truncate text-right text-secondary tabular-nums" title="累计 token">
        {w.tokens > 0 ? formatTokens(w.tokens) : "—"}
      </div>
    </AgentRow>
  );
}

/**
 * Aligned status table for the haa Workers owned by `sessionId`; a linked Worker's row opens its conversation in the
 * right panel. Renders nothing when the Session has no haa Workers.
 */
export function HaaBar({ sessionId }: { sessionId: string | null }) {
  const workers = useHaa((s) => s.workers);
  const own = sessionId ? workers.filter((w) => w.owner === sessionId) : [];

  // Kept with the open Session's view (collapsed again when another is opened), not here: the bar is mounted anew
  // when the Session is Connected or Disconnected, which moves it into or out of the Connect panel.
  const open = useUi((s) => s.expanded[HAA_KEY] ?? false);
  const toggleExpanded = useUi((s) => s.toggleExpanded);
  const toggle = () => toggleExpanded(HAA_KEY);

  const panelWorker = useUi((s) => parseWorkerPanelId(s.panelStack[s.panelStack.length - 1]));
  const setPanelStack = useUi((s) => s.setPanelStack);
  const onOpenFor = (w: HaaWorker) => {
    const sid = w.sessionId;
    if (!sid || !readsWorkerById(w.model)) return undefined;
    return () => setPanelStack(panelWorker === sid ? [] : [workerPanelId(sid)]);
  };

  const total = own.length;
  const collapsible = total > 2;
  const activeCount = own.filter(isActiveWorker).length;
  const collapsedSummaryOnly = collapsible && !open && activeCount === 0;

  const visibleRaw = collapsedSummaryOnly ? [] : collapsible && !open ? own.filter(isActiveWorker) : own;
  const hasFastTick = visibleRaw.some((w) => (w.state === "running" || w.state === "asking") && w.startedAt != null);
  const hasSlowTick =
    !hasFastTick && visibleRaw.some((w) => w.state !== "running" && w.state !== "asking" && w.lastActive != null);
  const tickInterval = hasFastTick ? 1000 : hasSlowTick ? 30_000 : null;
  const now = useNow(tickInterval);

  if (total === 0) return null;

  const visible = collapsedSummaryOnly ? [] : sortWorkers(visibleRaw, now);

  return (
    <AgentTable testId="haa-workers">
      {collapsedSummaryOnly ? (
        <div className="flex h-[24px] min-w-0 items-center gap-[12px] overflow-hidden">
          <div className="flex min-w-0 shrink-0 items-center">
            <ToggleButton activeCount={activeCount} total={total} open={open} onToggle={toggle} />
          </div>
          <span data-testid="haa-summary" className="min-w-0 truncate text-[11px] text-secondary">
            {formatCollapsedSummary(own)}
          </span>
        </div>
      ) : (
        <>
          <AgentTableHead
            lead={
              collapsible ? (
                <ToggleButton activeCount={activeCount} total={total} open={open} onToggle={toggle} />
              ) : (
                <div
                  data-testid="haa-count"
                  className="flex min-w-0 items-center gap-[6px] overflow-hidden whitespace-nowrap"
                >
                  <TableCount label="haa" mono active={activeCount} total={total} />
                </div>
              )
            }
          />
          <AgentTableRows>
            {visible.map((w) => (
              <WorkerRow
                key={w.id}
                w={w}
                now={now}
                onOpen={onOpenFor(w)}
                open={w.sessionId != null && w.sessionId === panelWorker}
              />
            ))}
          </AgentTableRows>
        </>
      )}
    </AgentTable>
  );
}
