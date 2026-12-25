import { useEffect, useRef } from "react";
import { useUi } from "@/state/ui";

interface HotkeyOptions {
  enableInInputs?: boolean;
}

/** combo 形如 "Meta+K"、"Meta+Shift+F"、"Escape"；修饰键顺序无关，大小写不敏感。 */
function parseCombo(combo: string): { key: string; mods: Set<string> } {
  const parts = combo.split("+").map((p) => p.toLowerCase());
  return {
    key: parts[parts.length - 1] ?? "",
    mods: new Set(parts.slice(0, -1)),
  };
}

/** True when `combo` is a single-character shortcut without Meta, Ctrl, or Alt (WCAG 2.1.4). */
export function isSingleKeyCombo(combo: string): boolean {
  const { key, mods } = parseCombo(combo);
  return [...key].length === 1 && !mods.has("meta") && !mods.has("ctrl") && !mods.has("alt");
}

function matches(e: KeyboardEvent, combo: string): boolean {
  const { key, mods } = parseCombo(combo);
  return (
    e.key.toLowerCase() === key &&
    e.metaKey === mods.has("meta") &&
    e.ctrlKey === mods.has("ctrl") &&
    e.altKey === mods.has("alt") &&
    e.shiftKey === mods.has("shift")
  );
}

/** The key goes to an IME composition (e.g. Esc cancelling pinyin candidates); WebKit reports keyCode 229. */
export function isComposingKey(e: KeyboardEvent): boolean {
  return e.isComposing || e.keyCode === 229;
}

/** `onEscapeKeyDown` for dialogs with text inputs: Esc during a composition only cancels the composition. */
export function keepOpenWhileComposing(e: KeyboardEvent) {
  if (isComposingKey(e)) e.preventDefault();
}

/** A dialog or a popup (radix menu, popover) is open. */
export function popupOpen(): boolean {
  return document.querySelector("[role=dialog], [data-radix-popper-content-wrapper]") != null;
}

function inEditable(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (!el) return false;
  return el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.isContentEditable;
}

export function useHotkey(
  combo: string,
  handler: (e: KeyboardEvent) => void,
  { enableInInputs = false }: HotkeyOptions = {},
) {
  const ref = useRef(handler);
  ref.current = handler;
  useEffect(() => {
    const singleKey = isSingleKeyCombo(combo);
    const onKeyDown = (e: KeyboardEvent) => {
      if (singleKey && !useUi.getState().singleKeyShortcuts) return;
      if (isComposingKey(e) || (!enableInInputs && inEditable(e.target))) return;
      if (!matches(e, combo)) return;
      e.preventDefault();
      ref.current(e);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [combo, enableInInputs]);
}
