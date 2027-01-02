import { expect, test, type Locator, type Page } from "@playwright/test";
import { connectTo, disableAutoConnect, RICH, state, TOOLS } from "./connect-helpers";
import { openApp } from "./helpers";

type Rgba = [number, number, number, number];

function parseColor(cssColor: string): Rgba {
  const m = cssColor.match(/rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:[,/\s]+([\d.]+))?\s*\)/);
  if (!m) throw new Error(`Unsupported CSS color: "${cssColor}"`);
  return [Number(m[1]), Number(m[2]), Number(m[3]), m[4] === undefined ? 1 : Number(m[4])];
}

function compositeOver(fg: Rgba, bg: Rgba): Rgba {
  const a = fg[3];
  return [fg[0] * a + bg[0] * (1 - a), fg[1] * a + bg[1] * (1 - a), fg[2] * a + bg[2] * (1 - a), 1];
}

function relativeLuminance([r, g, b]: Rgba): number {
  const toLinear = (c: number) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

function contrastRatio(a: Rgba, b: Rgba): number {
  const l1 = relativeLuminance(a);
  const l2 = relativeLuminance(b);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

/** Resolve a CSS color (including color-mix / oklab) to an rgb()/rgba() string via a hidden 1x1 canvas or probe. */
async function readColors(
  locator: Locator,
): Promise<{ borderTopColor: string; backgroundColor: string; borderTopWidth: number }> {
  return locator.evaluate((el) => {
    const cs = getComputedStyle(el);
    const toRgba = (color: string) => {
      const canvas = document.createElement("canvas");
      canvas.width = 1;
      canvas.height = 1;
      const ctx = canvas.getContext("2d")!;
      ctx.fillStyle = color;
      ctx.fillRect(0, 0, 1, 1);
      const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
      return `rgba(${r}, ${g}, ${b}, ${a! / 255})`;
    };
    return {
      borderTopColor: toRgba(cs.borderTopColor),
      backgroundColor: toRgba(cs.backgroundColor),
      borderTopWidth: parseFloat(cs.borderTopWidth) || 0,
    };
  });
}

async function readTokenRgba(page: Page, token: string): Promise<Rgba> {
  const raw = await page.evaluate((t) => {
    const probe = document.createElement("span");
    probe.style.color = `var(${t})`;
    document.body.appendChild(probe);
    const color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  }, token);
  return parseColor(raw);
}

for (const theme of ["light", "dark"] as const) {
  test(`非文本控件对比度在 ${theme} 主题下满足 WCAG 2.2 SC 1.4.11 (>= 3:1)`, async ({ page }) => {
    await page.addInitScript((t) => {
      localStorage.setItem("codeck.theme", JSON.stringify({ value: t }));
    }, theme);

    await openApp(page);
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);

    const ground = await readTokenRgba(page, "--color-ground");
    const decorativeBorder = await readTokenRgba(page, "--color-border");

    // Open Settings -> General
    await page.getByTestId("settings-button").click();
    const settings = page.getByTestId("settings");
    await expect(settings).toBeVisible();

    // 1. Decorative Section card stays at --color-border.
    const sectionCard = settings.locator("section > div.rounded-xl").first();
    const sectionColors = await readColors(sectionCard);
    expect(parseColor(sectionColors.borderTopColor)).toEqual(decorativeBorder);

    // 2. Segmented control outer border and active radio option border.
    const themeGroup = settings.getByRole("radiogroup", { name: "界面主题" });
    const groupColors = await readColors(themeGroup);
    expect(groupColors.borderTopWidth).toBeGreaterThanOrEqual(1);
    const groupBorder = parseColor(groupColors.borderTopColor);
    expect(contrastRatio(groupBorder, ground), `${theme} Segmented container border vs ground`).toBeGreaterThanOrEqual(
      3.0,
    );

    const activeThemeOption = settings.getByTestId(`theme-${theme}`);
    await expect(activeThemeOption).toHaveAttribute("aria-checked", "true");
    const activeOptColors = await readColors(activeThemeOption);
    expect(activeOptColors.borderTopWidth).toBeGreaterThanOrEqual(1);
    const activeOptBorder = parseColor(activeOptColors.borderTopColor);
    const trackBg = compositeOver(parseColor(groupColors.backgroundColor), ground);
    expect(contrastRatio(activeOptBorder, trackBg), `${theme} Segmented active ring vs track`).toBeGreaterThanOrEqual(
      3.0,
    );

    // 3. Unchecked Switch track vs ground and white thumb.
    const autoConnect = settings.getByTestId("auto-connect");
    if ((await autoConnect.getAttribute("aria-checked")) === "true") {
      await autoConnect.click();
    }
    await expect(autoConnect).toHaveAttribute("aria-checked", "false");
    const switchColors = await readColors(autoConnect);
    const switchTrack = parseColor(switchColors.backgroundColor);
    expect(contrastRatio(switchTrack, ground), `${theme} Switch unchecked track vs ground`).toBeGreaterThanOrEqual(3.0);
    expect(
      contrastRatio(switchTrack, [255, 255, 255, 1]),
      `${theme} Switch unchecked track vs white thumb`,
    ).toBeGreaterThanOrEqual(3.0);

    // 4. Settings select & time input borders.
    const weekdaySelect = settings.getByRole("combobox", { name: "重置日" });
    const selectColors = await readColors(weekdaySelect);
    expect(
      contrastRatio(parseColor(selectColors.borderTopColor), ground),
      `${theme} Settings select border vs ground`,
    ).toBeGreaterThanOrEqual(3.0);

    const timeInput = settings.getByLabel("重置时间");
    const timeColors = await readColors(timeInput);
    expect(
      contrastRatio(parseColor(timeColors.borderTopColor), ground),
      `${theme} Settings time input border vs ground`,
    ).toBeGreaterThanOrEqual(3.0);

    // 5. Outline Button & base Input on Data settings tab.
    await settings.getByRole("tab", { name: "数据" }).click();
    const rootInput = settings.getByTestId("set-root-input");
    await expect(rootInput).toBeVisible();
    const inputColors = await readColors(rootInput);
    expect(
      contrastRatio(parseColor(inputColors.borderTopColor), ground),
      `${theme} Input border vs ground`,
    ).toBeGreaterThanOrEqual(3.0);

    const rebuildBtn = settings.getByTestId("set-rebuild");
    const btnColors = await readColors(rebuildBtn);
    expect(
      contrastRatio(parseColor(btnColors.borderTopColor), ground),
      `${theme} Outline Button border vs ground`,
    ).toBeGreaterThanOrEqual(3.0);

    await page.keyboard.press("Escape");
    await expect(settings).toHaveCount(0);

    // 6. Outline unselected turn ticks.
    await disableAutoConnect(page);
    await connectTo(page, RICH);
    await expect(page.getByTestId("outline")).toBeVisible();
    const idleTick = page.locator('[data-testid="outline-tick"]:not([data-current]) > span').first();
    await expect(idleTick).toBeVisible();
    const tickColors = await readColors(idleTick);
    expect(
      contrastRatio(parseColor(tickColors.backgroundColor), ground),
      `${theme} Outline idle tick vs ground`,
    ).toBeGreaterThanOrEqual(3.0);

    // 7. QuestionForm unchecked Mark, option button, and other-row borders.
    await connectTo(page, TOOLS);
    await expect(state(page)).toContainText("空闲");
    await page.evaluate(() =>
      window.__cvCcrpc!.emit({
        type: "question",
        request_id: "toolu_e2e_contrast",
        tool_use_id: "toolu_e2e_contrast",
        agent_id: "a1b2c3d4e5f6",
        from_code: false,
        questions: [
          {
            question: "Which color?",
            header: "Color",
            multiSelect: false,
            options: [
              { label: "Red", description: "warm" },
              { label: "Blue", description: "cool" },
            ],
          },
        ],
      }),
    );

    const qForm = page.getByTestId("question-form");
    await expect(qForm).toBeVisible();
    const firstOpt = qForm.getByTestId("question-option").first();
    const optColors = await readColors(firstOpt);
    expect(
      contrastRatio(parseColor(optColors.borderTopColor), ground),
      `${theme} QuestionForm option border vs ground`,
    ).toBeGreaterThanOrEqual(3.0);

    const otherRow = qForm.getByTestId("question-other-row");
    const otherColors = await readColors(otherRow);
    expect(
      contrastRatio(parseColor(otherColors.borderTopColor), ground),
      `${theme} QuestionForm other-row border vs ground`,
    ).toBeGreaterThanOrEqual(3.0);

    const uncheckedMark = firstOpt.locator("span[aria-hidden]").first();
    const markColors = await readColors(uncheckedMark);
    expect(
      contrastRatio(parseColor(markColors.borderTopColor), ground),
      `${theme} QuestionForm unchecked mark border vs ground`,
    ).toBeGreaterThanOrEqual(3.0);
  });
}
