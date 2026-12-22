import type { SlashCommand } from "@/ipc/bindings";

/**
 * The list is claude's (the Host falls back to the built-in commands it knows when claude gives none, and that
 * table has no `/compact`): only such a list says what the Session's claude could know.
 */
export const fromClaude = (list: SlashCommand[]) => list.some((c) => c.name === "compact");

/** The commands that are not built in, by name, with where they come from and what describes them. */
const own = (list: SlashCommand[]) =>
  new Map(
    list
      .filter((c) => c.source !== "builtin")
      .map((c) => [c.name, `${c.source}\n${c.description ?? ""}\n${c.argumentHint ?? ""}`]),
  );

/**
 * The plugins' commands that changed since `base` (added, removed or described otherwise; one replaced by a Project's
 * command too); `null` when none did. Others are left out: claude watches the skill directories itself, and the list
 * does not tell a skill from a `commands/*.md`, which it does not watch.
 */
export function pluginChanges(base: SlashCommand[], now: SlashCommand[]): string[] | null {
  const [a, b] = [own(base), own(now)];
  const plugin = (list: SlashCommand[], n: string) => list.some((c) => c.name === n && c.source === "plugin");
  const names = [...new Set([...a.keys(), ...b.keys()])].filter(
    (n) => a.get(n) !== b.get(n) && (plugin(base, n) || plugin(now, n)),
  );
  return names.length > 0 ? names : null;
}

/** Each Connection's list as claude first gave it, or as it was last reloaded or the change dismissed. */
export const baselines = new Map<string, SlashCommand[]>();

const opened = new Map<string, number>();
/** When this window first showed Connection `conn`: a list fetched before (kept for its directory) is no baseline. */
export function shownSince(conn: string): number {
  if (!opened.has(conn)) opened.set(conn, Date.now());
  return opened.get(conn)!;
}
