import { Check } from "lucide-react";
import { useId, useState } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/cn";
import { isComposingKey } from "@/lib/hotkeys";
import { otherChosen, questionAnswers, togglePick } from "./answers";
import type { ConnState } from "../state/conn";
import { hasPreview, OptionPreview } from "./OptionPreview";
import type { AskQuestion, QuestionEvent } from "@/ipc/protocol/ccrpc";
import { useAnswer } from "./useAnswer";

/** The questions of an AskUserQuestion to pick and submit, styled as the transcript's 「向你提问」 card. */
/**
 * `fit`: in a card of limited height (the input area's): the questions scroll, the buttons stay in sight below them.
 */
export function QuestionForm({ r, c, fit = false }: { r: QuestionEvent; c: ConnState; fit?: boolean }) {
  const { busy, error, send } = useAnswer(c);
  const uid = useId();
  const qs = Array.isArray(r.questions) ? r.questions : [];
  const [picked, setPicked] = useState<string[][]>(() => qs.map(() => []));
  const [other, setOther] = useState<string[]>(() => qs.map(() => ""));
  // One answer (single-select): the option picked or the written one, never both: typing in 其他 drops the option,
  // picking an option sets the written text aside (kept, greyed). Several (multi-select): 其他 is one more check box,
  // the written text goes with the options picked.
  const [useOther, setUseOther] = useState<boolean[]>(() => qs.map(() => false));
  // The option (question, option) under the pointer and the one with keyboard focus: whose preview is shown, the
  // pointer's first, else the last picked, else the first.
  const [hover, setHover] = useState<[number, number] | null>(null);
  const [focus, setFocus] = useState<[number, number] | null>(null);
  const otherOn = (i: number) => otherChosen(other, useOther, i);
  const answeredAt = (i: number) => !!picked[i]?.length || otherOn(i);
  const unanswered = qs.filter((_, i) => !answeredAt(i)).length;
  // As on the dialog's Review tab: submitted with some not answered (null), at least one answered.
  const ready = unanswered < qs.length;
  const submit = () =>
    void send({
      type: "answer_question",
      request_id: r.request_id,
      answers: questionAnswers(qs, picked, other, useOther),
    });
  // Claude Code's 「Chat about this」: the answers given so far go along (null: not answered), the model asks what to
  // clarify; the reply is written in the input box.
  const chat = async () => {
    const answers = questionAnswers(qs, picked, other, useOther);
    if (await send({ type: "answer_question", request_id: r.request_id, chat: true, answers }))
      document.querySelector<HTMLElement>("[data-testid=connect-input]")?.focus();
  };
  const at = <T,>(xs: T[], i: number, v: T) => xs.map((x, j) => (j === i ? v : x));
  const shown = (i: number, q: AskQuestion) => {
    const last = picked[i]?.at(-1);
    const on = (p: [number, number] | null) => (p?.[0] === i ? p[1] : null);
    return (
      on(hover) ??
      on(focus) ??
      Math.max(
        0,
        q.options.findIndex((o) => o.label === last),
      )
    );
  };
  const toggle = (i: number, q: AskQuestion, label: string) => {
    if (!q.multiSelect) setUseOther((u) => at(u, i, false));
    setPicked((p) => p.map((x, j) => (j === i ? togglePick(x, label, !!q.multiSelect) : x)));
  };
  const chooseOther = (i: number, q: AskQuestion) => {
    setUseOther((u) => at(u, i, true));
    if (!q.multiSelect) setPicked((p) => at(p, i, []));
  };
  return (
    <div className={cn("flex flex-col gap-3", fit && "min-h-0")} data-testid="question-form">
      <div className={cn("flex flex-col gap-3", fit && "min-h-0 overflow-y-auto")} data-testid="question-list">
        {qs.map((q, i) => (
          <fieldset key={i} className="m-0 flex flex-col gap-1.5 border-0 p-0">
            {/* One paragraph: a long question wraps back to the left edge, under the tag. */}
            <legend className="mb-1.5 p-0 text-[12px] leading-[1.6]">
              {q.header && (
                <span className="mr-2 inline-block rounded bg-accent-soft px-1.5 text-[11px] leading-[1.6] whitespace-nowrap text-accent">
                  {q.header}
                </span>
              )}
              <span className="font-medium">{q.question}</span>
              {q.multiSelect && <span className="ml-2 text-[11px] whitespace-nowrap text-secondary">多选</span>}
            </legend>
            <div className="flex flex-wrap items-start gap-2">
              <div className="flex min-w-0 flex-[1_1_240px] flex-col gap-1.5">
                {q.options.map((o, k) => {
                  const on = !!picked[i]?.includes(o.label);
                  return (
                    <button
                      type="button"
                      key={o.label}
                      aria-pressed={on}
                      data-testid="question-option"
                      data-card-answer
                      onClick={() => toggle(i, q, o.label)}
                      onPointerEnter={() => setHover([i, k])}
                      onPointerLeave={() => setHover(null)}
                      onFocus={() => setFocus([i, k])}
                      onBlur={() => setFocus(null)}
                      className={cn(
                        "flex items-start gap-2 rounded-md border px-2.5 py-1.5 text-left text-[12px] outline-none focus-visible:border-accent",
                        on ? "border-accent/50 bg-accent-soft" : "border-control-border hover:bg-selection/60",
                      )}
                    >
                      <Mark on={on} multi={!!q.multiSelect} className="mt-0.5" />
                      <span>
                        <span className="font-medium">{o.label}</span>
                        {o.description && <span className="ml-2 text-secondary">{o.description}</span>}
                      </span>
                    </button>
                  );
                })}
                <label
                  // Clicking the row writes in it (not the multi-select check box, the label's first control).
                  htmlFor={`${uid}-other-${i}`}
                  data-testid="question-other-row"
                  data-on={otherOn(i) || undefined}
                  className={cn(
                    "flex items-center gap-2 rounded-md border px-2.5 py-1 text-[12px] focus-within:border-accent",
                    otherOn(i) ? "border-accent/50 bg-accent-soft" : "border-control-border",
                  )}
                >
                  {q.multiSelect ? (
                    // A check box of its own: off sets the text aside; on picks up what is written (focus to write it).
                    <button
                      type="button"
                      aria-pressed={otherOn(i)}
                      aria-label="其他"
                      data-testid="question-other-toggle"
                      onClick={(e) => {
                        e.preventDefault();
                        if (otherOn(i)) setUseOther((u) => at(u, i, false));
                        else e.currentTarget.parentElement?.querySelector("input")?.focus();
                      }}
                      className="flex outline-none focus-visible:ring-1 focus-visible:ring-accent"
                    >
                      <Mark on={otherOn(i)} multi />
                    </button>
                  ) : (
                    <Mark on={otherOn(i)} multi={false} />
                  )}
                  <span className="shrink-0 text-secondary">其他：</span>
                  <input
                    id={`${uid}-other-${i}`}
                    value={other[i] ?? ""}
                    onChange={(e) => {
                      setOther((p) => at(p, i, e.target.value));
                      chooseOther(i, q);
                    }}
                    // Back to the written answer by clicking into it.
                    onFocus={() => other[i]?.trim() && chooseOther(i, q)}
                    // Enter submits only every question answered: leaving some unanswered is the button's.
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !isComposingKey(e.nativeEvent) && !unanswered && !busy) submit();
                    }}
                    placeholder="自己写答案"
                    className={cn(
                      "h-6 min-w-0 flex-1 bg-transparent outline-none placeholder:text-secondary",
                      !otherOn(i) && other[i]?.trim() && "text-secondary line-through decoration-secondary/60",
                    )}
                    data-testid="question-other"
                  />
                </label>
              </div>
              {hasPreview(q.options) && <OptionPreview options={q.options} active={shown(i, q)} />}
            </div>
          </fieldset>
        ))}
      </div>
      <div className="flex shrink-0 items-center gap-2">
        <Button size="sm" disabled={busy || !ready} onClick={submit} data-testid="submit-answer">
          提交
        </Button>
        {r.chat !== false && (
          <Button
            size="sm"
            variant="outline"
            // As in Claude Code: from a question not answered (a single question's pick is its answer at once).
            disabled={busy || !unanswered}
            title={unanswered ? "先不作答，和 Claude 聊聊这些问题" : "每道题都已作答"}
            onClick={() => void chat()}
            data-testid="chat-about-question"
          >
            先聊聊
          </Button>
        )}
        {ready && unanswered > 0 && (
          <span className="text-[12px] text-secondary" data-testid="question-unanswered">
            {unanswered} 题未作答
          </span>
        )}
        {error && <span className="text-[12px] text-error select-text">{error}</span>}
      </div>
    </div>
  );
}

/** The choice's mark: a radio dot for one answer, a check box when several can be picked. */
function Mark({ on, multi, className }: { on: boolean; multi: boolean; className?: string }) {
  return (
    <span
      aria-hidden
      className={cn(
        "flex size-3.5 shrink-0 items-center justify-center border",
        className,
        multi ? "rounded-[3px]" : "rounded-full",
        on ? "border-accent bg-accent text-white" : "border-control-border bg-ground",
      )}
    >
      {on && (multi ? <Check size={10} strokeWidth={3} /> : <span className="size-1.5 rounded-full bg-white" />)}
    </span>
  );
}
