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
 * What changed in the skills and commands since `base` (a command added, removed or described otherwise): their
 * names, and whether a plugin's did (that takes `/reload-plugins` too); `null` when nothing did.
 */
export function slashChanges(base: SlashCommand[], now: SlashCommand[]): { names: string[]; plugins: boolean } | null {
  const [a, b] = [own(base), own(now)];
  const names = [...new Set([...a.keys(), ...b.keys()])].filter((n) => a.get(n) !== b.get(n));
  if (names.length === 0) return null;
  // A plugin's added or gone (one replaced by a Project's command too).
  const plugin = (list: SlashCommand[], n: string) => list.some((c) => c.name === n && c.source === "plugin");
  return { names, plugins: names.some((n) => plugin(base, n) || plugin(now, n)) };
}

/** Each Connection's list as claude first gave it, or as it was last reloaded or the change dismissed. */
export const baselines = new Map<string, SlashCommand[]>();

const opened = new Map<string, number>();
/** When this window first showed Connection `conn`: a list fetched before (kept for its directory) is no baseline. */
export function shownSince(conn: string): number {
  if (!opened.has(conn)) opened.set(conn, Date.now());
  return opened.get(conn)!;
}
