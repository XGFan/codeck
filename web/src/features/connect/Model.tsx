import { ChevronDown } from "lucide-react";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { keepOpenWhileComposing } from "@/lib/hotkeys";
import type { ConnState } from "./state/conn";
import type { ModelInfo } from "@/ipc/protocol/ccrpc";
import { errorKey, isLive, useConnect } from "./state/store";
import { useOpened, useOpening } from "./composer/native";

const FAMILIES = ["opus", "fable", "sonnet", "haiku"] as const;

/** The family a model belongs to, for the check mark among the aliases. */
export const modelFamily = (model: ModelInfo | null) => {
  const key = (model?.id ?? model?.name)?.toLowerCase();
  return FAMILIES.find((f) => key?.includes(f)) ?? null;
};

/**
 * The context's capacity until a main-line hook reports it (a Connect to an idle Session has none yet): 1M for the
 * `[1m]` models and Claude's since 4.6; 200K for those before and for models not known.
 */
export function estimatedWindow(model: ModelInfo | null): number {
  const key = model?.id ?? model?.name ?? "";
  if (/1m/i.test(key)) return 1_000_000;
  const m = /(?:opus|fable|mythos|sonnet|haiku)(?:[- ](\d{1,2})(?!\d)(?:[-.](\d{1,2})(?!\d))?)?/i.exec(key);
  if (!m) return 200_000;
  // A name without a version is the newest.
  return m[1] && Number(m[1]) * 100 + Number(m[2] ?? 0) < 406 ? 200_000 : 1_000_000;
}

/** Effort levels as Desktop shows them: xhigh is 「Extra」. */
export const EFFORTS = [
  { level: "low", label: "Low" },
  { level: "medium", label: "Medium" },
  { level: "high", label: "High" },
  { level: "xhigh", label: "Extra" },
  { level: "max", label: "Max" },
] as const;

export const effortLabel = (effort: string) =>
  EFFORTS.find((e) => e.level === effort)?.label ?? effort.charAt(0).toUpperCase() + effort.slice(1);

/** The aliases `/model` takes; 默认 follows the account's default. */
const MODELS = [
  { alias: "default", label: "默认" },
  { alias: "opus", label: "Opus" },
  { alias: "fable", label: "Fable" },
  { alias: "sonnet", label: "Sonnet" },
  { alias: "haiku", label: "Haiku" },
] as const;

/**
 * The model and effort picker at the right of the input box's foot (as in Claude Code Desktop): the model,
 * with its effort level in grey; a menu of models, 「Effort ›」 (only for a model that has levels) and
 * 「其他模型…」 for a name typed in a dialog. Idle only — Claude Code takes `/model` and `/effort` then;
 * what is picked also becomes the default for new Sessions, as in the terminal. Switching mid-conversation,
 * Claude Code may ask first (a choice card above the box).
 */
export function ModelPicker({ c }: { c: ConnState }) {
  const command = useConnect((s) => s.command);
  const setError = useConnect((s) => s.setError);
  const [other, setOther] = useState("");
  const [open, setOpen] = useState(false);
  const [otherOpen, setOtherOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const openingOtherRef = useRef(false);
  const composingRef = useRef(false);
  const idle = isLive(c) && c.state === "idle";
  // `/model`, `/effort` typed: this menu.
  const asked = useOpened(c.conn, "model");
  const take = useOpening((s) => s.take);
  useEffect(() => {
    if (!asked) return;
    take();
    if (idle) setOpen(true);
  }, [asked, idle, take]);
  useEffect(() => {
    if (!idle) setOtherOpen(false);
  }, [idle]);
  const family = modelFamily(c.model);
  const run = async (msg: Record<string, unknown>, what: string) => {
    setOpen(false);
    const r = await command(c.conn, msg);
    if (!r.success) setError(errorKey(c), `${what}失败：${r.error?.message ?? r.error?.code ?? ""}`);
  };
  const setModel = (model: string) => void run({ type: "set_model", model }, "切换模型");
  const submitOther = (e: FormEvent) => {
    e.preventDefault();
    if (composingRef.current || !idle) return;
    const name = other.trim();
    if (!name) return;
    setOther("");
    setOtherOpen(false);
    setModel(name);
  };
  return (
    <>
      <DropdownMenu
        open={open}
        onOpenChange={(next) => {
          if (next) openingOtherRef.current = false;
          setOpen(next);
        }}
      >
        <DropdownMenuTrigger asChild>
          <button
            ref={triggerRef}
            type="button"
            data-testid="connect-model"
            disabled={!idle}
            title={idle ? "切换模型与思考等级" : "空闲时可切换模型与思考等级"}
            className="ml-1 flex h-7 max-w-56 items-center gap-1.5 rounded-lg px-2 text-text/90 hover:bg-selection/60 disabled:hover:bg-transparent data-[state=open]:bg-selection/60"
          >
            <span className="truncate">{c.model ? c.model.name : "模型"}</span>
            {c.effort && (
              <span data-testid="connect-effort" className="shrink-0 text-secondary">
                {effortLabel(c.effort)}
              </span>
            )}
            <ChevronDown size={11} className="shrink-0 opacity-60" aria-hidden />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="end"
          side="top"
          className="min-w-56"
          data-testid="model-menu"
          onCloseAutoFocus={(e) => {
            if (openingOtherRef.current) {
              openingOtherRef.current = false;
              e.preventDefault();
            }
          }}
        >
          <DropdownMenuLabel>模型 · 也会成为新 Session 的默认</DropdownMenuLabel>
          {MODELS.map((m) => (
            <DropdownMenuCheckboxItem
              key={m.alias}
              checked={m.alias === family}
              onCheckedChange={() => setModel(m.alias)}
            >
              {m.label}
            </DropdownMenuCheckboxItem>
          ))}
          {c.effort && (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuSub>
                <DropdownMenuSubTrigger data-testid="effort-trigger">
                  Effort
                  <span className="ml-auto text-secondary">{effortLabel(c.effort)}</span>
                </DropdownMenuSubTrigger>
                <DropdownMenuSubContent className="w-64" data-testid="effort-menu">
                  <div className="px-2 pt-1 pb-1.5 text-[12px] leading-snug text-secondary">
                    思考等级越高，回答越周全，但更慢、更耗用量。
                  </div>
                  {EFFORTS.map((e) => (
                    <DropdownMenuCheckboxItem
                      key={e.level}
                      checked={e.level === c.effort}
                      onCheckedChange={() => void run({ type: "set_effort", level: e.level }, "切换思考等级")}
                    >
                      {e.label}
                    </DropdownMenuCheckboxItem>
                  ))}
                </DropdownMenuSubContent>
              </DropdownMenuSub>
            </>
          )}
          <DropdownMenuSeparator />
          <DropdownMenuItem
            data-testid="other-model-trigger"
            onSelect={() => {
              openingOtherRef.current = true;
              setOpen(false);
              setOtherOpen(true);
            }}
          >
            其他模型…
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      <Dialog open={otherOpen} onOpenChange={setOtherOpen}>
        <DialogContent
          data-testid="other-model-dialog"
          className="w-[400px]"
          onEscapeKeyDown={keepOpenWhileComposing}
          onCloseAutoFocus={(e) => {
            e.preventDefault();
            if (idle) triggerRef.current?.focus();
          }}
        >
          <DialogTitle>其他模型</DialogTitle>
          <DialogDescription className="text-[13px] text-secondary">
            输入模型名以切换当前模型，也会成为新 Session 的默认。
          </DialogDescription>
          <form className="mt-3" onSubmit={submitOther}>
            <Input
              value={other}
              onChange={(e) => setOther(e.target.value)}
              onCompositionStart={() => {
                composingRef.current = true;
              }}
              onCompositionEnd={() => {
                composingRef.current = false;
              }}
              placeholder="模型名，如 claude-opus-4-6"
              aria-label="模型名"
              data-testid="other-model"
              autoFocus
            />
            <div className="mt-4 flex justify-end gap-2">
              <Button type="button" variant="outline" onClick={() => setOtherOpen(false)}>
                取消
              </Button>
              <Button type="submit" disabled={!idle || !other.trim()}>
                切换
              </Button>
            </div>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );
}
