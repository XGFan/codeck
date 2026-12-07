import { Network, Radar, Square, SquareTerminal, Workflow, type LucideIcon } from "lucide-react";
import { Popover } from "radix-ui";
import { footBtn } from "./Header";
import { useEffect, useMemo, useState } from "react";
import { useCurrentTranscript } from "@/queries";
import { useUi } from "@/state/ui";
import { scrollToNode } from "@/features/transcript/nodes/scroll";
import type { Transcript } from "@/ipc/bindings";
import type { ConnState } from "./state/conn";
import type { Task } from "@/ipc/protocol/ccrpc";
import { errorKey, useConnect } from "./state/store";
import { useOpened, useOpening } from "./composer/native";

/** The kinds in the order they are listed; an unknown kind (a newer ccrpc) goes last under its own name. */
const KINDS: { kind: string; label: string; Icon: LucideIcon }[] = [
  { kind: "shell", label: "Shell", Icon: SquareTerminal },
  { kind: "agent", label: "Subagent", Icon: Network },
  { kind: "monitor", label: "Monitor", Icon: Radar },
  { kind: "workflow", label: "Workflow", Icon: Workflow },
];
const kindOf = (kind: string) => KINDS.find((k) => k.kind === kind) ?? { kind, label: kind, Icon: SquareTerminal };

const STATUS: Record<string, string> = {
  running: "运行中",
  completed: "已完成",
  failed: "失败",
  error: "失败",
  killed: "已终止",
  stopped: "已停止",
};

/** Tasks grouped by kind, in `KINDS` order. */
function byKind(tasks: Task[]): [string, Task[]][] {
  const groups = new Map<string, Task[]>();
  for (const k of KINDS) groups.set(k.kind, []);
  for (const t of tasks) groups.set(t.kind, [...(groups.get(t.kind) ?? []), t]);
  return [...groups].filter(([, ts]) => ts.length > 0);
}

/** toolUseId → id of the main-line node that made the call. */
function toolNodes(transcript: Transcript | undefined): Map<string, string> {
  const m = new Map<string, string>();
  for (const n of transcript?.nodes ?? [])
    if (n.body.kind === "assistant") for (const b of n.body.blocks) if (b.kind === "toolCall") m.set(b.toolUseId, n.id);
  return m;
}

/** What clicking a task's name does: open its Subagent Run, or jump to the tool call that started it. */
type OpenTask = (t: Task) => { title: string; go: () => void } | null;

/**
 * Background tasks: beside the input box, a button for each kind with running tasks (Shell / Subagent / Monitor /
 * Workflow; nothing when none runs) with its count; each opens a popover listing that kind's running tasks (with
 * stop), its finished ones only on request. A Subagent opens its Subagent Run in the side panel; the others jump to
 * the tool call that started them.
 */
export function Tasks({ c }: { c: ConnState }) {
  const openSession = useUi((s) => s.sessionId);
  const setPanelStack = useUi((s) => s.setPanelStack);
  const { data: transcript } = useCurrentTranscript();
  const shown = c.sessionId === openSession ? transcript : undefined;
  const runs = useMemo(() => new Map(shown?.subagents.map((r) => [r.agentId, r])), [shown]);
  const calls = useMemo(() => toolNodes(shown), [shown]);
  // A nested run opens under its parents, as its card's 「进入」 would.
  const stackOf = (agentId: string) => {
    const stack: string[] = [];
    for (let id: string | null | undefined = agentId; id && !stack.includes(id); id = runs.get(id)?.parentAgentId)
      stack.unshift(id);
    return stack;
  };
  // The kind whose popover is open: its button stays while it is, after its last running task was stopped too.
  const [openKind, setOpenKind] = useState<string | null>(null);
  // An idle Teammate is not listed, as in the TUI.
  const listed = c.tasks.filter((t) => !t.idle);
  const running = listed.filter((t) => t.status === "running");
  // Its last task went idle: the button goes with no close event, and must not come back open.
  if (openKind && !listed.some((t) => t.kind === openKind)) setOpenKind(null);
  // `/tasks` typed: the first kind's popover, a running one's if any.
  const asked = useOpened(c.conn, "tasks");
  const take = useOpening((s) => s.take);
  const first = byKind(running)[0]?.[0] ?? byKind(listed)[0]?.[0];
  useEffect(() => {
    if (!asked) return;
    take();
    if (first) setOpenKind(first);
  }, [asked, first, take]);
  const kinds = byKind(running).map(([kind, ts]) => ({ kind, n: ts.length }));
  if (openKind && !kinds.some((k) => k.kind === openKind) && listed.some((t) => t.kind === openKind))
    kinds.push({ kind: openKind, n: 0 });
  if (kinds.length === 0) return null;

  const open: OpenTask = (t) => {
    if (t.kind === "agent") {
      // A Teammate is listed under a task id of its own: found by its description.
      const run =
        runs.get(t.id) ??
        shown?.subagents.find((r) => r.teammate && t.description != null && r.description === t.description);
      return run ? { title: "在右侧查看完整过程", go: () => setPanelStack(stackOf(run.agentId)) } : null;
    }
    const nodeId = t.tool_use_id ? calls.get(t.tool_use_id) : undefined;
    if (!nodeId) return null;
    return {
      title: "跳到启动它的工具调用",
      go: () => scrollToNode({ scope: { kind: "main" }, nodeId, toolUseId: t.tool_use_id }),
    };
  };

  return kinds.map(({ kind, n }) => (
    <KindTasks
      key={kind}
      c={c}
      kind={kind}
      n={n}
      all={listed.filter((t) => t.kind === kind)}
      open={open}
      shown={openKind === kind}
      onShown={(o) => setOpenKind(o ? kind : null)}
    />
  ));
}

/** One kind's button (`n` of them running) and its popover. */
function KindTasks({
  c,
  kind,
  n,
  all,
  open,
  shown,
  onShown,
}: {
  c: ConnState;
  kind: string;
  n: number;
  all: Task[];
  open: OpenTask;
  shown: boolean;
  onShown: (open: boolean) => void;
}) {
  const command = useConnect((s) => s.command);
  const setError = useConnect((s) => s.setError);
  const [showDone, setShowDone] = useState(false);
  const k = kindOf(kind);
  const done = all.length - n;
  // None running (the last one just stopped, the popover still open): the finished ones.
  const list = showDone || n === 0 ? all : all.filter((t) => t.status === "running");
  const name = (t: Task) => t.description || t.command || t.id;

  return (
    <Popover.Root open={shown} onOpenChange={onShown}>
      <Popover.Trigger className={footBtn} data-testid={`tasks-${kind}`} title={`后台运行中：${n} 个 ${k.label}`}>
        <k.Icon size={14} strokeWidth={1.7} aria-hidden />
        {n} {k.label}
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          align="start"
          sideOffset={4}
          className="z-50 w-96 rounded-md border border-border bg-ground p-2 shadow-lg"
        >
          <ul className="max-h-80 space-y-0.5 overflow-y-auto" data-testid="tasks-list" data-kind={kind}>
            {list.map((t) => {
              const target = open(t);
              const sub = (t.kind === "shell" || t.kind === "monitor") && t.command !== name(t) ? t.command : null;
              return (
                <li key={t.id} className="flex items-center gap-2 rounded px-2 py-1 text-[12px]">
                  <div className="min-w-0 flex-1">
                    {target ? (
                      <Popover.Close
                        data-testid={t.kind === "agent" ? "task-open" : "task-jump"}
                        onClick={target.go}
                        title={target.title}
                        className="block max-w-full truncate text-left text-accent hover:underline"
                      >
                        {name(t)}
                      </Popover.Close>
                    ) : (
                      <span className="block truncate" title={t.command ?? t.description ?? ""}>
                        {name(t)}
                      </span>
                    )}
                    {sub && (
                      <span className="block truncate font-mono text-[11px] text-secondary" title={sub}>
                        {sub}
                      </span>
                    )}
                  </div>
                  <span className="shrink-0 text-secondary">{STATUS[t.status] ?? t.status}</span>
                  {t.status === "running" && (
                    <button
                      type="button"
                      disabled={c.state !== "idle"}
                      aria-label="停止"
                      title={c.state !== "idle" ? "空闲时才能停止" : "停止"}
                      className="flex size-5 shrink-0 items-center justify-center rounded hover:bg-selection disabled:opacity-40"
                      onClick={async () => {
                        const r = await command(c.conn, { type: "stop_task", task_id: t.id });
                        if (!r.success) setError(errorKey(c), `停止失败：${r.error?.message ?? ""}`);
                      }}
                    >
                      <Square size={10} aria-hidden />
                    </button>
                  )}
                </li>
              );
            })}
          </ul>
          {done > 0 && (
            <button
              type="button"
              onClick={() => setShowDone((v) => !v)}
              className="mt-1 px-2 text-[11px] text-secondary hover:text-text"
              data-testid="tasks-done"
            >
              {showDone ? "隐藏已结束的" : `显示已结束的（${done}）`}
            </button>
          )}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
