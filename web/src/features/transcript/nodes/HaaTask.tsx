import { Bot } from "lucide-react";
import type { Node } from "@/ipc/bindings";
import { formatDuration } from "@/lib/format";
import { isReadById } from "@/features/haa/view";
import type { ToolCallBlock } from "../grouping";
import type { HaaCard } from "../haaTasks";
import { AgentCardFrame, type CardTone, CardStatus, OpenLink } from "./AgentCard";
import { Anchor } from "./Anchor";
import { useTranscriptCtx } from "./scroll";

function lastModelSegment(model: string | null | undefined): string {
  if (!model) return "";
  const i = model.lastIndexOf("/");
  return i >= 0 ? model.slice(i + 1) : model;
}

/** haa's word for a Task (its record's status, the Worker's state while it runs) as the card says it. */
const STATUS: Record<string, [CardTone, string]> = {
  done: ["done", "已完成"],
  failed: ["failed", "失败"],
  aborted: ["neutral", "已中止"],
  partial: ["neutral", "部分完成"],
  running: ["running", "运行中"],
  asking: ["neutral", "等待中"],
  taken: ["neutral", "接管中"],
  ended: ["neutral", "已结束"],
};

/**
 * A haa Task card, laid out as a Subagent's: the Worker's name and a 「haa」 tag, the Task's title, model and duration,
 * its state; the task and the `haa result` summary; its Worker's conversation opens on the right. With `node` /
 * `call` it stands in for the `haa spawn` / `haa send` that dispatched the Task.
 */
export function HaaTaskCard({ card, node, call }: { card: HaaCard; node?: Node; call?: ToolCallBlock }) {
  const { activeWorkerId, openWorker } = useTranscriptCtx();
  const sessionId = isReadById(card.backend) ? card.sessionId : null;
  const active = Boolean(sessionId) && activeWorkerId === sessionId;
  const [tone, label] = card.status ? (STATUS[card.status] ?? ["neutral", card.status]) : [null, null];
  const meta = [lastModelSegment(card.model), formatDuration(card.durationMs, "detail")].filter(Boolean).join(" · ");
  const body = (
    <AgentCardFrame
      testId="haa-task-card"
      attrs={{ "data-worker": card.worker ?? undefined, "data-session-id": card.sessionId ?? undefined }}
      active={active}
      icon={<Bot size={14} strokeWidth={1.5} className="shrink-0 text-agy" aria-hidden />}
      title={card.worker ?? "haa Worker"}
      tags={
        <span className="rounded border border-agy/35 px-1 font-mono text-[11px] leading-[16px] text-agy">haa</span>
      }
      heading={card.title ?? card.task ?? ""}
      meta={meta}
      status={tone && <CardStatus tone={tone} label={label!} testId="haa-task-status" state={card.status!} />}
      task={card.task}
      result={card.result ? { text: card.result, failed: card.status === "failed" } : null}
      open={
        sessionId ? (
          <OpenLink
            active={active}
            label="查看完整过程 →"
            testId="haa-task-open"
            onOpen={() => openWorker(sessionId)}
          />
        ) : (
          <span className="text-secondary">对话未关联</span>
        )
      }
    />
  );
  return node && call ? (
    <Anchor nodeId={node.id} toolUseId={call.toolUseId} className="w-full rounded-[10px]">
      {body}
    </Anchor>
  ) : (
    body
  );
}
