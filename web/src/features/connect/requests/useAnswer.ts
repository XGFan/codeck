import { useEffect, useRef, useState } from "react";
import { isComposingKey, popupOpen } from "@/lib/hotkeys";
import { selectOverlayOpen, useUi } from "@/state/ui";
import { answerError } from "./answers";
import type { ConnState } from "../state/conn";
import { useConnect } from "../state/store";

/** Sends an answer to a request; answered, ccrpc ends it (`request_end`, before the answer's response). */
export function useAnswer(c: ConnState) {
  const command = useConnect((s) => s.command);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const send = async (msg: Record<string, unknown>) => {
    setBusy(true);
    setError(null);
    const r = await command(c.conn, msg);
    setBusy(false);
    if (!r.success) setError(answerError(r.error));
    return r.success;
  };
  return { busy, error, send };
}

/**
 * Returns the 0-based action index for a `1`–`N` key press when single-key shortcuts are enabled and focus is inside
 * `[data-connect-requests]` (outside editable fields, agent tables, overlays, and popups), or `null` otherwise.
 */
export function numberKeyActionIndex(e: KeyboardEvent, count: number): number | null {
  const ui = useUi.getState();
  if (!ui.singleKeyShortcuts) return null;
  const el = e.target as HTMLElement | null;
  if (!el?.closest?.("[data-connect-requests]") || el.closest("[data-agent-table]")) return null;
  if (el.tagName === "TEXTAREA" || el.tagName === "INPUT" || el.tagName === "SELECT" || el.isContentEditable)
    return null;
  if (isComposingKey(e) || e.metaKey || e.ctrlKey || e.altKey) return null;
  if (selectOverlayOpen(ui) || popupOpen()) return null;
  const n = Number(e.key);
  if (Number.isInteger(n) && n >= 1 && n <= count) return n - 1;
  return null;
}

/**
 * Number keys pick the n-th button of the first card, only while single-key shortcuts are enabled and focus is inside
 * `[data-connect-requests]` (a card button, e.g. after Enter while waiting) and not in an editable field: reading the
 * transcript or using composer controls with a card pending must not answer it.
 */
export function useNumberKeys(enabled: boolean, actions: (() => void)[]) {
  const ref = useRef(actions);
  ref.current = actions;
  useEffect(() => {
    if (!enabled) return;
    const on = (e: KeyboardEvent) => {
      const idx = numberKeyActionIndex(e, ref.current.length);
      if (idx == null) return;
      e.preventDefault();
      ref.current[idx]!();
    };
    window.addEventListener("keydown", on);
    return () => window.removeEventListener("keydown", on);
  }, [enabled]);
}
