import { describe, expect, it } from "vitest";
import { isSingleKeyCombo } from "./hotkeys";

describe("isSingleKeyCombo", () => {
  it("detects unmodified and Shift-only single-character shortcuts", () => {
    for (const combo of ["j", "k", "J", "1", "?", "Shift+j", "Shift+?"]) {
      expect(isSingleKeyCombo(combo), combo).toBe(true);
    }
  });

  it("excludes modifier shortcuts using Meta, Ctrl, or Alt", () => {
    for (const combo of [
      "Meta+K",
      "Meta+N",
      "Meta+,",
      "Meta+f",
      "Ctrl+Meta+L",
      "Alt+j",
      "Ctrl+1",
      "Meta+Shift+F",
      "Meta+ArrowUp",
      "Meta+ArrowDown",
    ]) {
      expect(isSingleKeyCombo(combo), combo).toBe(false);
    }
  });

  it("excludes named non-character keys", () => {
    for (const combo of ["Escape", "Enter", "ArrowUp", "ArrowDown", "Tab", ""]) {
      expect(isSingleKeyCombo(combo), combo).toBe(false);
    }
  });
});
