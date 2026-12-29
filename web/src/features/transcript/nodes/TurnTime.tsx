import { format } from "date-fns";
import { useState } from "react";
import { effortLabel } from "@/features/connect/Model";
import { formatCost, formatDuration, formatSpeed, formatTokens } from "@/lib/format";
import { cn } from "@/lib/cn";
import { useTurnStats } from "@/queries";
import { fitsAbove } from "../tools/parts";
import { clock, modelName } from "../util";
import { useTranscriptCtx } from "./scroll";

/** About the card's height with every row. */
const CARD_H = 190;

/** When a turn's answer was written; hovered with a mouse, a card with what the turn took. */
export function TurnTime({ nodeId, timeMs }: { nodeId: string; timeMs: number | null }) {
  const [card, setCard] = useState<"above" | "below" | null>(null);
  if (timeMs == null) return null;
  return (
    <span
      data-testid="answer-time"
      className="relative"
      onPointerEnter={(e) => {
        if (e.pointerType === "mouse") setCard(fitsAbove(e.currentTarget, CARD_H) ? "above" : "below");
      }}
      onPointerLeave={() => setCard(null)}
    >
      {clock(timeMs)}
      {card && <TurnCard nodeId={nodeId} timeMs={timeMs} below={card === "below"} />}
    </span>
  );
}

function TurnCard({ nodeId, timeMs, below }: { nodeId: string; timeMs: number; below: boolean }) {
  const { sessionId, turnOf } = useTranscriptCtx();
  const { startMs, messageIds } = turnOf(nodeId);
  const { data: s, isPending } = useTurnStats(sessionId, messageIds);
  // The answer's own time is that of its first block; a Session not in the index has only that.
  const ms = isPending || startMs == null ? null : (s?.endedMs ?? timeMs) - startMs;
  const model = s?.model && [modelName(s.model), s.effort && effortLabel(s.effort)].filter(Boolean).join(" · ");
  const rows: [string, string | null | undefined][] = [
    ["时间", format(timeMs, "M月d日 HH:mm:ss")],
    ["模型", model],
    ["用时", formatDuration(ms, "detail")],
    ["首次响应", s?.firstResponseMs != null ? `${(s.firstResponseMs / 1000).toFixed(1)} 秒` : null],
    ["输出", s?.outputTokens ? formatTokens(s.outputTokens) : null],
    ["输出速度", s?.outputSpeed != null ? formatSpeed(s.outputSpeed) : null],
    ["Cost", s?.cost != null ? formatCost(s.cost) : null],
  ];
  return (
    <span
      role="tooltip"
      data-testid="turn-card"
      className={cn(
        "fade-in pointer-events-none absolute left-0 z-30 grid w-max grid-cols-[1fr_auto] gap-x-6 gap-y-1 rounded-xl bg-ground px-3 py-2.5 tabular-nums shadow-float",
        below ? "top-full mt-1.5" : "bottom-full mb-1.5",
      )}
    >
      {rows.map(
        ([label, value]) =>
          value && (
            <span key={label} className="contents">
              <span>{label}</span>
              <span className="text-right text-text">{value}</span>
            </span>
          ),
      )}
    </span>
  );
}
