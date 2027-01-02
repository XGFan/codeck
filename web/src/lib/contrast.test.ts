import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

type Rgb = [number, number, number];

function parseHex(hex: string): Rgb {
  const clean = hex.trim().replace(/^#/, "");
  if (!/^[0-9a-fA-F]{6}$/.test(clean)) throw new Error(`Expected 6-digit hex color, got "${hex}"`);
  return [parseInt(clean.slice(0, 2), 16), parseInt(clean.slice(2, 4), 16), parseInt(clean.slice(4, 6), 16)];
}

function relativeLuminance([r, g, b]: Rgb): number {
  const toLinear = (c: number) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

function contrastRatio(a: Rgb, b: Rgb): number {
  const l1 = relativeLuminance(a);
  const l2 = relativeLuminance(b);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

function blendOver(fg: Rgb, alpha: number, bg: Rgb): Rgb {
  return [
    Math.round(fg[0] * alpha + bg[0] * (1 - alpha)),
    Math.round(fg[1] * alpha + bg[1] * (1 - alpha)),
    Math.round(fg[2] * alpha + bg[2] * (1 - alpha)),
  ];
}

function extractBlockTokens(css: string, selector: string): Record<string, string> {
  const idx = css.indexOf(selector);
  if (idx === -1) throw new Error(`Could not find "${selector}" in index.css`);
  const start = css.indexOf("{", idx);
  let depth = 0;
  let end = -1;
  for (let i = start; i < css.length; i++) {
    if (css[i] === "{") depth++;
    else if (css[i] === "}") {
      depth--;
      if (depth === 0) {
        end = i;
        break;
      }
    }
  }
  if (end === -1) throw new Error(`Unclosed CSS block for "${selector}"`);
  const body = css.slice(start + 1, end);
  const tokens: Record<string, string> = {};
  for (const match of body.matchAll(/(--color-[\w-]+)\s*:\s*([^;]+);/g)) {
    tokens[match[1]!] = match[2]!.trim();
  }
  return tokens;
}

const css = readFileSync(path.join(import.meta.dirname, "../index.css"), "utf8");
const lightTokens = extractBlockTokens(css, "@theme");
const darkTokens = extractBlockTokens(css, ':root[data-theme="dark"]');

const CONTROL_TOKENS = [
  "--color-control-border",
  "--color-control-track",
  "--color-control-ring",
  "--color-tick-idle",
] as const;

const SURFACES = ["--color-ground", "--color-list", "--color-sidebar"] as const;

describe("WCAG 2.2 SC 1.4.11 non-text control contrast tokens", () => {
  it("defines all interactive control tokens as solid hex values in light and dark themes", () => {
    for (const token of CONTROL_TOKENS) {
      expect(lightTokens[token], `light ${token}`).toMatch(/^#[0-9a-fA-F]{6}$/);
      expect(darkTokens[token], `dark ${token}`).toMatch(/^#[0-9a-fA-F]{6}$/);
    }
  });

  it("meets >= 3.65:1 (and >= 3:1 WCAG AA) for every light-mode control token against all surfaces", () => {
    for (const token of CONTROL_TOKENS) {
      const fg = parseHex(lightTokens[token]!);
      for (const surface of SURFACES) {
        const bg = parseHex(lightTokens[surface]!);
        const ratio = contrastRatio(fg, bg);
        expect(
          ratio,
          `light ${token} (${lightTokens[token]}) vs ${surface} (${lightTokens[surface]})`,
        ).toBeGreaterThanOrEqual(3.65);
      }
    }
  });

  it("meets >= 3.28:1 (and >= 3:1 WCAG AA) for every dark-mode control token against all surfaces", () => {
    for (const token of CONTROL_TOKENS) {
      const fg = parseHex(darkTokens[token]!);
      for (const surface of SURFACES) {
        const bg = parseHex(darkTokens[surface]!);
        const ratio = contrastRatio(fg, bg);
        expect(
          ratio,
          `dark ${token} (${darkTokens[token]}) vs ${surface} (${darkTokens[surface]})`,
        ).toBeGreaterThanOrEqual(3.28);
      }
    }
  });

  it("maintains >= 4.1:1 contrast between unchecked Switch track and white thumb in both themes", () => {
    const white: Rgb = [255, 255, 255];
    expect(contrastRatio(parseHex(lightTokens["--color-control-track"]!), white)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(parseHex(darkTokens["--color-control-track"]!), white)).toBeGreaterThanOrEqual(4.14);
  });

  it("maintains >= 3.0:1 contrast for active Segmented ring against its adjacent dark-mode fill", () => {
    const ring = parseHex(darkTokens["--color-control-ring"]!);
    const ground = parseHex(darkTokens["--color-ground"]!);
    const text = parseHex(darkTokens["--color-text"]!);
    const activeFill = blendOver(text, 0.15, ground);
    const trackFill = blendOver(text, 0.06, ground);
    expect(contrastRatio(ring, activeFill)).toBeGreaterThanOrEqual(3.0);
    expect(contrastRatio(ring, trackFill)).toBeGreaterThanOrEqual(3.0);
  });

  it("preserves decorative --color-border tokens unchanged", () => {
    expect(lightTokens["--color-border"]).toBe("#e2e2df");
    expect(darkTokens["--color-border"]).toBe("#38383b");
  });
});
