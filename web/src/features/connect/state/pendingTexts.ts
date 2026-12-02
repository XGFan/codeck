// The main line's text the terminal showed before the transcript had it (ccrpc's `pending_text`: Claude Code writes a
// message once it is done, and in Code Mode only once its code's call returned, which can wait for a question): put at
// the transcript's end as shown, until the transcript has it. Pure.

import type { AssistantBlock, Node } from "@/ipc/bindings";
import type { PendingText } from "./conn";

/** The node holding them: not an entry of the transcript. */
export const PENDING_TEXTS_NODE = "pending-texts";

/** The latest messages a text is looked for in: it is of the turn going on, or of the one just before. */
const RECENT_MESSAGES = 50;

const squeezed = (s: string) => s.replace(/\s+/g, "");

/**
 * The text of the transcript's latest assistant messages, each without whitespace. A message shown is one API message,
 * which the transcript has as several text blocks around its tool calls: they go together.
 */
function writtenTexts(nodes: Node[]): string[] {
  const byMessage = new Map<string, string>();
  for (let i = nodes.length - 1; i >= 0; i--) {
    const { id, body } = nodes[i];
    if (body.kind !== "assistant") continue;
    const text = body.blocks.map((b) => (b.kind === "text" ? b.text : "")).join("");
    if (text === "") continue;
    const key = body.messageId ?? id;
    const later = byMessage.get(key);
    if (later === undefined && byMessage.size === RECENT_MESSAGES) break;
    byMessage.set(key, text + (later ?? ""));
  }
  return [...byMessage.values()].map(squeezed);
}

/**
 * `nodes` and, after them, the texts of `texts` the transcript does not have, as one assistant message. The transcript
 * has a text when one of its latest messages starts with it, whitespace aside (the message is written whole, the text
 * may be what was shown of it so far). The message takes the time of the last node (the turn's fold counts its time up
 * to there).
 */
export function withPendingTexts(nodes: Node[], texts: readonly PendingText[]): Node[] {
  if (texts.length === 0) return nodes;
  const written = writtenTexts(nodes);
  const blocks: AssistantBlock[] = [];
  for (const t of texts) {
    const shown = squeezed(t.text);
    if (shown !== "" && !written.some((w) => w.startsWith(shown))) blocks.push({ kind: "text", text: t.text });
  }
  if (blocks.length === 0) return nodes;
  const body = { kind: "assistant", messageId: null, model: null, blocks, usage: null, isApiError: false } as const;
  const timestampMs = nodes.at(-1)?.timestampMs ?? null;
  return [...nodes, { id: PENDING_TEXTS_NODE, timestampMs, hidden: false, inherited: false, body }];
}
