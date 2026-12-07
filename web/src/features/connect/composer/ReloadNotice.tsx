import { RefreshCw } from "lucide-react";
import { useEffect, useState } from "react";
import type { SlashCommand } from "@/ipc/bindings";
import type { ConnState } from "../state/conn";
import { useConnect } from "../state/store";
import { ErrorNotice, NoticeCard } from "../Notice";
import { baselines, fromClaude, shownSince, slashChanges } from "./reload";

/**
 * Skills or commands changed since this Connection's claude read them (a newer list than the one it started with):
 * offered to Reload (`/reload-skills`, and `/reload-plugins` for a plugin's), while idle. Dismissed, the list as it is
 * becomes the one compared with.
 */
export function ReloadNotice({
  c,
  commands,
  fetchedAt,
}: {
  c: ConnState;
  commands: SlashCommand[] | undefined;
  fetchedAt: number;
}) {
  const command = useConnect((s) => s.command);
  const [, compared] = useState(0);
  const [reloading, setReloading] = useState(false);
  const [done, setDone] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Claude's list for the Session's directory (a new Session has none until it started: the list then is another
  // directory's), fetched since this Connection was shown.
  const since = shownSince(c.conn);
  const claude = c.cwd && commands && fetchedAt >= since && fromClaude(commands) ? commands : null;
  useEffect(() => {
    if (claude && !baselines.has(c.conn)) baselines.set(c.conn, claude);
  }, [c.conn, claude]);
  const base = baselines.get(c.conn);
  const change = base && claude ? slashChanges(base, claude) : null;
  const settle = () => {
    if (claude) baselines.set(c.conn, claude);
    compared((n) => n + 1);
  };
  const reload = async () => {
    if (!change || reloading) return;
    setReloading(true);
    setError(null);
    for (const name of change.plugins ? ["reload-skills", "reload-plugins"] : ["reload-skills"]) {
      const r = await command(c.conn, { type: "slash", command: name });
      if (!r.success) {
        setReloading(false);
        return setError(`Reload 失败：${r.error?.message ?? r.error?.code ?? ""}`);
      }
    }
    setReloading(false);
    setDone(true);
    settle();
  };
  const names = change?.names ?? [];
  return (
    <>
      {change && (
        <NoticeCard
          testId="slash-changed"
          icon={<RefreshCw size={17} strokeWidth={1.7} />}
          title="检测到 skill 或命令有改动"
          desc={
            names
              .slice(0, 3)
              .map((n) => `/${n}`)
              .join("、") + (names.length > 3 ? ` 等 ${names.length} 个` : "")
          }
          onClose={settle}
          action={{
            label: reloading ? "Reload 中…" : "Reload",
            primary: true,
            disabled: reloading || c.state !== "idle",
            title: c.state === "idle" ? "让这个 Session 重新读取 skill 与命令" : "空闲时可 Reload",
            testId: "slash-reload",
            onClick: () => void reload(),
          }}
        />
      )}
      {error && <ErrorNotice text={error} onClose={() => setError(null)} />}
      {done && !change && (
        <NoticeCard
          testId="slash-reloaded"
          icon={<RefreshCw size={17} strokeWidth={1.7} />}
          title="已提交 Reload"
          onClose={() => setDone(false)}
        />
      )}
    </>
  );
}
