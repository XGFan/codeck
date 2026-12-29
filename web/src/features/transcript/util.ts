import { format } from "date-fns";
import type { Node } from "@/ipc/bindings";

/** 毫秒时间戳 -> "10:42"。 */
export const clock = (ms: number | null | undefined): string => (ms == null ? "" : format(ms, "HH:mm"));

/** The turn node `id` is in: from the prompt (one of `promptIds`) before it up to the next one. */
export function turnAt(nodes: readonly Node[], promptIds: ReadonlySet<string>, id: string) {
  const at = nodes.findIndex((n) => n.id === id);
  let start = at;
  while (start >= 0 && !promptIds.has(nodes[start]!.id)) start--;
  const messageIds: string[] = [];
  for (let i = Math.max(start + 1, 0); at >= 0 && i < nodes.length && !promptIds.has(nodes[i]!.id); i++) {
    const b = nodes[i]!.body;
    if (b.kind === "assistant" && b.messageId) messageIds.push(b.messageId);
  }
  return { startMs: nodes[start]?.timestampMs ?? null, messageIds };
}

/** A command prompt as typed: `/name args`, or `!line` for a `!` shell command. */
export const commandLine = (name: string, args: string): string =>
  name === "!" ? `!${args}` : `${name} ${args}`.trim();

/** Parses JSON text (a tool call's input, a result's extra); `null` when it is missing or does not parse. */
export function parseJson<T = Record<string, unknown>>(text: string | null | undefined): T | null {
  if (!text) return null;
  try {
    return JSON.parse(text) as T;
  } catch {
    return null;
  }
}

/** Pretty-prints JSON text; returns the input unchanged when it does not parse. */
export function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

/** "claude-opus-5-6" -> "Opus 5.6", as ccrpc names it (`display_name`); an id of another shape is its own name. */
export function modelName(id: string): string {
  const m = /^claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?(\[1m\])?$/.exec(id);
  if (!m) return id;
  const [, family, major, minor, long] = m;
  return `${family![0]!.toUpperCase()}${family!.slice(1)} ${major}${minor ? `.${minor}` : ""}${long ? " (1M)" : ""}`;
}

/** "claude-sonnet-5-5" -> "sonnet"; unknown model names are returned unchanged. */
export function shortModel(model: string | null | undefined): string {
  if (!model) return "";
  return /(opus|sonnet|haiku)/i.exec(model)?.[1]?.toLowerCase() ?? model;
}
