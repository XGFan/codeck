import { expect, test, type Page } from "@playwright/test";
import { composeEnd, composeStart, enterCommittingComposition, queriesOf } from "./ime";
import { openRich } from "./helpers";
import { unfoldAll } from "./unfold";

/** Opens the rich Session as it opens (folded), once its rows are there. */
async function openRichFolded(page: Page) {
  await openRich(page, { folded: true });
  await expect(page.getByTestId("transcript").locator("[data-row]").first()).toBeVisible();
}

const calls = (page: Page) => page.evaluate(() => window.__cvCalls ?? []);

test("⌘F 命中折叠的工具输出：自动展开并高亮，Enter 步进，计数更新，esc 关闭", async ({ page }) => {
  await openRichFolded(page);
  await page.keyboard.press("Meta+f");
  const input = page.getByTestId("find-input");
  await expect(input).toBeFocused();
  // Only present inside a collapsed (and truncated) Bash output.
  await input.fill("case_0007");
  const count = page.getByTestId("find-count");
  await expect(count).toHaveText("1 / 1");
  const hit = page.locator('[data-testid="transcript"] [data-highlighted]');
  await expect(hit).toHaveCount(1);
  await expect(hit.getByTestId("tool-output")).toContainText("case_0007");
  await input.fill("has been updated");
  await expect(count).toHaveText(/^1 \/ [2-9]\d*$/);
  await expect(hit).toHaveCount(1);
  await page.screenshot({ path: process.env.SHOT ?? test.info().outputPath("reading.png") });
  const first = await hit.getAttribute("data-anchor");
  await page.keyboard.press("Enter");
  await expect(count).toHaveText(/^2 \//);
  await expect(page.locator('[data-testid="transcript"] [data-highlighted]')).not.toHaveAttribute(
    "data-anchor",
    first!,
  );
  await page.keyboard.press("Shift+Enter");
  await expect(count).toHaveText(/^1 \//);
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("find")).toHaveCount(0);
  await expect(page.locator('[data-testid="transcript"] [data-highlighted]')).toHaveCount(0);
});

test("j/k 按轮次跳转，大纲高亮当前轮；点击大纲刻度跳转", async ({ page }) => {
  await openRichFolded(page);
  const ticks = page.getByTestId("outline-tick");
  expect(await ticks.count()).toBeGreaterThan(2);
  // Jump to the first turn via the outline, then walk with j / k.
  await ticks.first().click();
  await expect(ticks.first()).toHaveAttribute("data-current", "true");
  await expect(page.locator('[data-testid="transcript"] [data-kind="userPrompt"]').first()).toBeInViewport();
  await page.keyboard.press("j");
  await expect(ticks.nth(1)).toHaveAttribute("data-current", "true");
  await expect(page.locator('[data-testid="transcript"] [data-highlighted]')).toHaveCount(1);
  await page.keyboard.press("k");
  await expect(ticks.first()).toHaveAttribute("data-current", "true");
  const last = ticks.last();
  await last.click();
  await expect(last).toHaveAttribute("data-current", "true");
  await ticks.first().hover();
  await expect(page.getByTestId("outline-tip").first()).toBeVisible();
});

test("菜单打开时 j/k 不跳轮次；关闭单键快捷键后 j/k 失效，⌘K / ⌘, / ⌘↓ / Esc 仍有效", async ({ page }) => {
  await openRichFolded(page);
  const ticks = page.getByTestId("outline-tick");
  await ticks.first().click();
  await expect(ticks.first()).toHaveAttribute("data-current", "true");

  // With a Radix dropdown menu open, j/k must not step turns even when single-key shortcuts are on.
  await page.getByTestId("header-more").click();
  await expect(page.getByTestId("header-menu")).toBeVisible();
  await page.keyboard.press("j");
  await expect(ticks.first()).toHaveAttribute("data-current", "true");
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("header-menu")).toHaveCount(0);

  // Turn off single-key shortcuts in Settings.
  await page.keyboard.press("Meta+,");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toBeVisible();
  await dialog.getByTestId("single-key-shortcuts-false").click();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  // Bare j/k no longer navigate turns.
  await page.keyboard.press("j");
  await page.waitForTimeout(150);
  await expect(ticks.first()).toHaveAttribute("data-current", "true");

  // Modifier shortcuts and Escape still work.
  await page.keyboard.press("Meta+K");
  await expect(page.getByTestId("search")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("search")).toBeHidden();

  const transcript = page.getByTestId("transcript");
  await page.keyboard.press("Meta+ArrowDown");
  await expect.poll(() => transcript.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
  await page.keyboard.press("Meta+ArrowUp");
  await expect.poll(() => transcript.evaluate((el) => el.scrollTop)).toBe(0);
});

test("大纲浮在对话左侧、滚动条浮在右侧，都不占对话区宽度；拖动滚动条滑块滚动", async ({ page }) => {
  await openRichFolded(page);
  await unfoldAll(page);
  const t = page.getByTestId("transcript");
  const pane = (await page.getByTestId("pane-conversation").boundingBox())!;
  const box = (await t.boundingBox())!;
  expect(box.width).toBeCloseTo(pane.width, 0);
  // No native scrollbar gutter.
  expect(await t.evaluate((el) => (el as HTMLElement).offsetWidth - el.clientWidth)).toBe(0);
  const outline = (await page.getByTestId("outline").boundingBox())!;
  const column = (await page.getByTestId("conversation-column").boundingBox())!;
  expect(outline.x + outline.width).toBeLessThanOrEqual(column.x);
  // The ticks sit in the middle of the outline's height, not at its top.
  const ticks = page.getByTestId("outline-tick");
  const first = (await ticks.first().boundingBox())!;
  const last = (await ticks.last().boundingBox())!;
  expect((first.y + last.y + last.height) / 2).toBeCloseTo(outline.y + outline.height / 2, 0);

  const bar = page.getByTestId("transcript-scrollbar");
  const thumb = page.getByTestId("transcript-scrollbar-thumb");
  // Scrolling shows the thumb, which fades out after a while.
  await t.evaluate((el) => (el.scrollTop = 100));
  await expect(bar).toHaveAttribute("data-visible", "true");
  await expect(bar).not.toHaveAttribute("data-visible");
  const b = (await bar.boundingBox())!;
  expect(b.x + b.width).toBeCloseTo(pane.x + pane.width, 0);
  const th = (await thumb.boundingBox())!;
  await page.mouse.move(th.x + th.width / 2, th.y + 5);
  await page.mouse.down();
  await page.mouse.move(th.x + th.width / 2, th.y + 205, { steps: 5 });
  await page.mouse.up();
  expect(await t.evaluate((el) => el.scrollTop)).toBeGreaterThan(300);
  // The wheel over the strip scrolls the transcript too.
  const before = await t.evaluate((el) => el.scrollTop);
  await page.mouse.move(b.x + b.width / 2, b.y + b.height / 2);
  await page.mouse.wheel(0, 300);
  await expect.poll(() => t.evaluate((el) => el.scrollTop)).toBeGreaterThan(before + 100);
  // A bounce at the bottom pushes the thumb past the strip for a moment (scrollTop beyond its range, which a test
  // cannot set): the strip clips it, so the page gets no scrollbar and the layout does not shift left.
  const shifted = await thumb.evaluate(async (th: HTMLElement) => {
    const width = document.documentElement.clientWidth;
    th.style.transform = `translateY(${th.parentElement!.clientHeight}px)`;
    th.style.height = `${th.offsetHeight + 1}px`; // a layout, as the measuring list does all the time
    await new Promise((r) => requestAnimationFrame(r));
    return width - document.documentElement.clientWidth;
  });
  expect(shifted).toBe(0);
});

test("复制：resume 命令、Session ID、消息；在 Finder 中显示", async ({ page }) => {
  await openRichFolded(page);
  await page.getByTestId("header-more").click();
  await page.getByRole("menuitem", { name: "复制 Resume 命令" }).click();
  const id = await page.evaluate(() => window.__cvCalls!.find((c) => c.method === "copyText")!.args[0] as string);
  expect(id).toMatch(/^claude --resume [0-9a-f-]{36}$/);
  const sid = id.replace("claude --resume ", "");

  await page.getByTestId("header-more").click();
  await page.getByRole("menuitem", { name: "复制 Session ID" }).click();
  await expect.poll(async () => (await calls(page)).at(-1)).toEqual({ method: "copyText", args: [sid] });

  await page.getByTestId("header-more").click();
  await page.getByRole("menuitem", { name: "在 Finder 中显示" }).click();
  await expect.poll(async () => (await calls(page)).at(-1)).toEqual({ method: "revealSessionFile", args: [sid, null] });

  const prompt = page
    .locator('[data-testid="transcript"] [data-kind="userPrompt"]')
    .filter({ has: page.getByTestId("copy-button") })
    .first();
  await prompt.hover();
  await prompt.getByTestId("copy-button").click();
  const copied = (await calls(page)).at(-1)!;
  expect(copied.method).toBe("copyText");
  expect(String(copied.args[0]).length).toBeGreaterThan(0);
});

test("⌘F 输入法组字期间不查找，确认后才查找", async ({ page }) => {
  await openRichFolded(page);
  await page.keyboard.press("Meta+f");
  const input = page.getByTestId("find-input");
  await expect(input).toBeFocused();
  await composeStart(input, ["c", "ca", "case"]);
  await expect(input).toHaveValue("case");
  // Longer than the 180 ms debounce: nothing may be queried while composing.
  await page.waitForTimeout(600);
  expect(await queriesOf(page, "findInSession")).toEqual([]);
  await expect(page.getByTestId("find-count")).toHaveText("");
  await composeEnd(input, "case_0007");
  await expect(page.getByTestId("find-count")).toHaveText("1 / 1");
  expect(await queriesOf(page, "findInSession")).toEqual(["case_0007"]);
});

test("⌘F 用回车确认候选词时不步进到下一处", async ({ page }) => {
  await openRichFolded(page);
  await page.keyboard.press("Meta+f");
  const input = page.getByTestId("find-input");
  const count = page.getByTestId("find-count");
  await composeStart(input, ["has"]);
  await composeEnd(input, "has been updated");
  await expect(count).toHaveText(/^1 \/ [2-9]\d*$/);
  await enterCommittingComposition(input);
  await input.press("Enter");
  await expect(count).toHaveText(/^2 \/ /);
});
