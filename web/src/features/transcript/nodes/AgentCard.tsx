import type { ReactNode } from "react";
import { Check, Loader, X } from "lucide-react";
import { cn } from "@/lib/cn";

export type CardTone = "running" | "done" | "failed" | "neutral";

/** A card's state at the end of its head row: spinner while running, ✓ done (green), ✕ failed (red), else words. */
export function CardStatus({
  tone,
  label,
  testId,
  state,
}: {
  tone: CardTone;
  label: string;
  testId: string;
  state: string;
}) {
  return (
    <span
      data-testid={testId}
      data-state={state}
      className={cn(
        "flex shrink-0 items-center gap-1 text-[12px]",
        tone === "done" ? "text-live" : tone === "failed" ? "text-error" : "text-secondary",
      )}
    >
      {tone === "running" && <Loader size={12} strokeWidth={2} className="animate-spin" aria-hidden />}
      {tone === "done" && <Check size={12} strokeWidth={2.2} aria-hidden />}
      {tone === "failed" && <X size={12} strokeWidth={2.2} aria-hidden />}
      {label}
    </span>
  );
}

/**
 * The card a Subagent Run or a haa Task is shown as: icon, type, tags, description, meta, state; the task and its
 * result in two lines each; links, and opening the full process on the right.
 */
export function AgentCardFrame({
  testId,
  attrs,
  active,
  icon,
  title,
  tags,
  heading,
  meta,
  status,
  task,
  result,
  links,
  open,
}: {
  testId: string;
  attrs?: Record<`data-${string}`, string | undefined>;
  /** The right panel shows it. */
  active: boolean;
  icon: ReactNode;
  title: ReactNode;
  tags?: ReactNode;
  heading: ReactNode;
  meta: string;
  status: ReactNode;
  task: string | null;
  result: { text: string; failed: boolean } | null;
  links?: ReactNode;
  /** The footer's right end: what opens the full process, or why it can't be. */
  open: ReactNode;
}) {
  return (
    <div
      data-testid={testId}
      {...attrs}
      data-active={active || undefined}
      className={cn(
        "flex w-full flex-col gap-1.5 rounded-[10px] border px-3 py-2.5",
        active
          ? "border-accent bg-accent-soft/40 shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-accent)_12%,transparent)]"
          : "border-border bg-ground",
      )}
    >
      <div className="flex flex-wrap items-center gap-2">
        {icon}
        <span className="font-semibold">{title}</span>
        {tags}
        <span className="min-w-[120px] flex-1 truncate">{heading}</span>
        {meta && <span className="text-[12px] text-secondary">{meta}</span>}
        {status}
      </div>
      {task && (
        <div className="line-clamp-2 text-[12px] text-text/80">
          <span className="text-secondary">任务</span>
          <span className="ml-3">{task}</span>
        </div>
      )}
      {result && (
        <div className="line-clamp-2 text-[12px] text-text/80">
          <span className={result.failed ? "text-error" : "text-live"}>{result.failed ? "失败" : "结果"}</span>
          <span className="ml-3">{result.text}</span>
        </div>
      )}
      <div className="flex items-center gap-3 text-[12px]">
        {links}
        <span className="flex-1" />
        {open}
      </div>
    </div>
  );
}

/** 「查看完整过程 →」, or 「正在右侧查看」 while the right panel shows it. */
export function OpenLink({
  active,
  label,
  testId,
  onOpen,
}: {
  active: boolean;
  label: string;
  testId: string;
  onOpen: () => void;
}) {
  return active ? (
    <span className="font-semibold text-accent">正在右侧查看</span>
  ) : (
    <button type="button" data-testid={testId} onClick={onOpen} className="font-semibold text-accent hover:underline">
      {label}
    </button>
  );
}
