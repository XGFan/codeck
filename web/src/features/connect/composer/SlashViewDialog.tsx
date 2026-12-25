import { useQuery } from "@tanstack/react-query";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { api } from "@/ipc";
import type { SlashViewSection } from "@/ipc/bindings";
import { errorText } from "@/lib/errors";
import type { ConnState } from "../state/conn";
import { effortLabel } from "../Model";
import { modeLabel } from "../Header";

/** What CoDeck itself knows of the connected Session, before what the background claude read. */
function ownSection(c: ConnState, name: string): SlashViewSection | null {
  const row = (label: string, value: string | null | undefined) => ({ label, value: value ?? "未记录", note: null });
  if (name === "status")
    return {
      title: "这个 Session",
      rows: [
        row("Session ID", c.sessionId),
        row("目录", c.cwd),
        row("模型", c.model?.name),
        row("Effort", c.effort && effortLabel(c.effort)),
        row("权限模式", modeLabel(c.mode)),
      ],
    };
  if (name === "permissions") return { title: "这个 Session", rows: [row("权限模式", modeLabel(c.mode))] };
  return null;
}

/**
 * A read-only view of a built-in command's terminal panel (`/status`, `/hooks`, `/permissions`, `/skills`): what
 * CoDeck knows of the Session, then what a background claude in its directory reads (`slash_view`).
 */
export function SlashViewDialog({ c, name, onClose }: { c: ConnState; name: string; onClose: () => void }) {
  const { data, error, isPending } = useQuery({
    queryKey: ["slashView", c.cwd, name],
    queryFn: () => api.slashView(c.cwd, name),
    staleTime: 0,
  });
  const own = ownSection(c, name);
  const read = data?.sections ?? [];
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent
        data-testid="slash-view"
        aria-describedby={undefined}
        className="max-h-[80vh] w-[560px] overflow-y-auto"
      >
        <DialogTitle className="font-mono">/{name}</DialogTitle>
        {own && <Section s={own} />}
        {isPending && <p className="m-0 text-[12.5px] text-secondary">读取中…</p>}
        {error && (
          <p role="alert" className="m-0 text-[12.5px] text-error">
            读取失败：{errorText(error)}
          </p>
        )}
        {data && read.length === 0 && (
          <p data-testid="slash-view-empty" className="m-0 text-[12.5px] text-secondary">
            没有内容
          </p>
        )}
        {read.length > 0 && (
          <>
            <p className="m-0 mt-1 text-[11.5px] text-secondary">以下由后台的 claude 在这个目录里读取</p>
            {read.map((s, i) => (
              <Section key={i} s={s} />
            ))}
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}

function Section({ s }: { s: SlashViewSection }) {
  return (
    <section data-testid="slash-view-section" className="mt-2">
      <h3 className="m-0 mb-1 text-[12px] font-semibold text-secondary">{s.title}</h3>
      <ul className="m-0 flex list-none flex-col gap-1 p-0 select-text">
        {s.rows.map((r, i) => (
          <li key={i} className="flex items-baseline gap-3 text-[12.5px]">
            {r.label && (
              <span className="w-36 shrink-0 truncate font-mono" title={r.label}>
                {r.label}
              </span>
            )}
            <span className="min-w-0 flex-1 break-words">{r.value}</span>
            {r.note && <span className="shrink-0 text-[11px] text-secondary">{r.note}</span>}
          </li>
        ))}
      </ul>
    </section>
  );
}
