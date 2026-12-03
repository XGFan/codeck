// A prompt just sent from the iPhone app, shown as it will be in the transcript until the transcript has it. Pure.

import type { Node } from "@/ipc/bindings";

/** The node holding it: not an entry of the transcript. */
export const SENT_PROMPT_NODE = "sent-prompt";

export interface SentPrompt {
  /** Its transcript entry; none before ccrpc answers. */
  uuid?: string;
  text: string;
  /** When it was sent, in ms. */
  at: number;
}

/** `nodes` and, after them, the prompt `sent` while they do not have it. */
export function withSentPrompt(nodes: Node[], sent: SentPrompt | null): Node[] {
  if (!sent?.text || nodes.some((n) => n.id === sent.uuid)) return nodes;
  const body: Node["body"] = {
    kind: "userPrompt",
    text: sent.text,
    images: [],
    origin: { kind: "human" },
    relayed: [],
  };
  return [...nodes, { id: SENT_PROMPT_NODE, timestampMs: sent.at, hidden: false, inherited: false, body }];
}
