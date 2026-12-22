import { Square } from "lucide-react";
import { useMemo } from "react";
import type { SubagentRun } from "@/ipc/bindings";
import type { Task } from "@/ipc/protocol/ccrpc";
import {
  AgentRow,
  AgentTable,
  AgentTableHead,
  AgentTableRows,
  formatIdleFor,
  NameCell,
  TableCount,
  useNow,
} from "@/components/AgentTable";
import { cn } from "@/lib/cn";
import { formatDuration, formatTokens } from "@/lib/format";
import { useCurrentTranscript } from "@/queries";
import { useUi } from "@/state/ui";
import type { ConnState } from "@/features/connect/state/conn";
import { errorKey, useConnect } from "@/features/connect/state/store";
import { useSessionLive } from "@/features/transcript/nodes/Agents";
import { shortModel } from "@/features/transcript/util";
import { type ActiveRun, activeRuns } from "./activeRuns";

/** `activeRuns` of the open Session (`sessionId`), from its main transcript and, Connected, ccrpc's tasks. */
export function useActiveSubagents(sessionId: string | null, c?: ConnState | null): ActiveRun[] {
  const { data } = useCurrentTranscript();
  const live = useSessionLive(sessionId);
  const shown = data && data.sessionId === sessionId && data.scope.kind === "main" ? data : undefined;
  const tasks = c && c.sessionId === sessionId ? c.tasks : undefined;
  return useMemo(() => (shown ? activeRuns(shown, live, tasks) : []), [shown, live, tasks]);
}

const total = (r: SubagentRun) => r.tokens.input + r.tokens.output + r.tokens.cacheRead + r.tokens.cacheCreation;

/** Stops the Run's background task: shown in place of the tokens while the pointer is on its row. */
function StopButton({ c, task }: { c: ConnState; task: Task }) {
  const command = useConnect((s) => s.command);
  const setError = useConnect((s) => s.setError);
  const idle = c.state === "idle";
  return (
    <button
      type="button"
      data-testid="subagent-stop"
      aria-label="停止"
      title={idle ? "停止" : "空闲时才能停止"}
      disabled={!idle}
      onClick={async (e) => {
        e.stopPropagation();
        const r = await command(c.conn, { type: "stop_task", task_id: task.id });
        if (!r.success) setError(errorKey(c), `停止失败：${r.error?.message ?? ""}`);
      }}
      className="relative z-10 hidden size-5 items-center justify-center justify-self-end rounded hover:bg-ground group-hover:flex group-focus-within:flex disabled:opacity-40"
    >
      <Square size={10} aria-hidden />
    </button>
  );
}

function SubagentRow({
  a,
  now,
  open,
  onOpen,
  c,
}: {
  a: ActiveRun;
  now: number;
  open: boolean;
  onOpen: () => void;
  c?: ConnState | null;
}) {
  const { run, state, task } = a;
  const running = state === "running";
  const name = (run.teammate ? (run.name ?? run.agentType) : (run.agentType ?? run.name)) ?? "Subagent";
  const since = running ? run.startedMs : run.endedMs;
  const ms = since == null ? null : Math.max(0, now - since);
  const time = ms == null ? "—" : running ? (ms < 1000 ? "0 秒" : formatDuration(ms, "detail")) : formatIdleFor(ms);
  const tokens = total(run);
  const stop = c && task && running ? <StopButton c={c} task={task} /> : null;
  return (
    <AgentRow
      testId="subagent-row"
      state={state}
      open={open}
      interactive
      className="group"
      attrs={{ "data-agent-id": run.agentId }}
    >
      <NameCell
        dot={running ? "bg-live" : "bg-secondary/50"}
        active={running}
        title={[name, run.model].filter(Boolean).join("\n")}
        open={open}
        onOpen={onOpen}
      >
        {name}
      </NameCell>
      <div className={cn("min-w-0 truncate", running ? "text-live" : "text-secondary")}>
        {running ? "运行中" : "空闲"}
      </div>
      <div className="min-w-0 truncate text-secondary tabular-nums">{time}</div>
      <div className="min-w-0 truncate text-text" title={run.promptPreview ?? undefined}>
        {run.description ?? run.promptPreview ?? ""}
      </div>
      <div className="min-w-0 truncate text-right text-secondary @max-[760px]:hidden" title={run.model ?? undefined}>
        {shortModel(run.model)}
      </div>
      {/* No context figure for a Subagent: the column stays, so that the table lines up with the haa one. */}
      <div />
      <div className="flex min-w-0 justify-end">
        <span
          className={cn("truncate text-secondary tabular-nums", stop && "group-focus-within:hidden group-hover:hidden")}
          title="累计 token"
        >
          {tokens > 0 ? formatTokens(tokens) : "—"}
        </span>
        {stop}
      </div>
    </AgentRow>
  );
}

/**
 * Status table of the open Session's working Subagents (`activeRuns`), laid out as the haa Workers' one but apart
 * from it; a row toggles its Run in the right panel. Connected (`c`), a running background one stops from its row.
 * Renders nothing when none works.
 */
export function SubagentBar({ sessionId, c }: { sessionId: string | null; c?: ConnState | null }) {
  const runs = useActiveSubagents(sessionId, c);
  const { data } = useCurrentTranscript();
  // A nested Run opens under its parents, as its card's 「进入」 would.
  const stackOf = (agentId: string) => {
    const parent = new Map(data?.subagents.map((r) => [r.agentId, r.parentAgentId]));
    const stack: string[] = [];
    for (let id: string | null | undefined = agentId; id && !stack.includes(id); id = parent.get(id)) stack.unshift(id);
    return stack;
  };
  const top = useUi((s) => s.panelStack.at(-1) ?? null);
  const setPanelStack = useUi((s) => s.setPanelStack);
  const working = runs.filter((a) => a.state === "running").length;
  const now = useNow(working > 0 ? 1000 : runs.length > 0 ? 30_000 : null);
  if (runs.length === 0) return null;
  return (
    <AgentTable testId="subagent-table">
      <AgentTableHead
        context={false}
        lead={
          <div
            data-testid="subagent-count"
            className="flex min-w-0 items-center gap-[6px] overflow-hidden whitespace-nowrap"
          >
            <TableCount label="Subagent" active={working} total={runs.length} />
          </div>
        }
      />
      <AgentTableRows>
        {runs.map((a) => (
          <SubagentRow
            key={a.run.agentId}
            a={a}
            now={now}
            c={c}
            open={top === a.run.agentId}
            onOpen={() => setPanelStack(top === a.run.agentId ? [] : stackOf(a.run.agentId))}
          />
        ))}
      </AgentTableRows>
    </AgentTable>
  );
}
