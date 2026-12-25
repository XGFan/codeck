// What a drag of the mouse or ⌘A selects: content (a conversation, a path), not the interface (index.css).
import { expect, test, type Locator, type Page } from "@playwright/test";
import { connectTo, disableAutoConnect, send, TOOLS } from "./connect-helpers";
import { openApp, openRich, openStats, revealTranscript, settled } from "./helpers";

test.beforeEach(({ page }) => disableAutoConnect(page));

const selected = (page: Page) => page.evaluate(() => getSelection()?.toString().trim() ?? "");

/** Drags from the start of the first text in `from` to the end of the last in `to`; what that selected. */
async function dragSelect(page: Page, from: Locator, to: Locator = from) {
  await settled(from);
  const edge = (target: Locator, last: boolean) =>
    target.evaluate((el, last) => {
      const texts = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      const boxes: DOMRect[] = [];
      while (texts.nextNode()) {
        const range = document.createRange();
        range.selectNodeContents(texts.currentNode);
        boxes.push(...[...range.getClientRects()].filter((r) => r.width > 2));
      }
      const r = boxes.at(last ? -1 : 0)!;
      return { x: last ? r.right - 1 : r.left + 1, y: r.top + r.height / 2 };
    }, last);
  const a = await edge(from, false);
  const b = await edge(to, true);
  await page.evaluate(() => getSelection()?.removeAllRanges());
  await page.mouse.move(a.x, a.y);
  await page.mouse.down();
  await page.mouse.move(b.x, b.y, { steps: 8 });
  const text = await selected(page);
  // Let go off the rows, so none is opened.
  await page.mouse.move(1, 1);
  await page.mouse.up();
  return text;
}

test("浮层、菜单与设置里的界面文字拖不出选区，路径仍可复制", async ({ page }) => {
  await openApp(page);
  await page.keyboard.press("Meta+n");
  const targets = page.getByTestId("new-session-target");
  expect(await dragSelect(page, targets.first(), targets.nth(1))).toBe("");
  await page.keyboard.press("Escape");

  await page.keyboard.press("Meta+k");
  const hits = page.getByTestId("search-session");
  expect(await dragSelect(page, hits.first(), hits.nth(1))).toBe("");
  // The input is still one: ⌘A in it takes what was typed.
  const input = page.getByTestId("search").getByRole("combobox");
  await input.fill("令牌桶");
  await input.press("Meta+a");
  await input.pressSequentially("限流");
  await expect(input).toHaveValue("限流");
  await page.keyboard.press("Escape");

  await page.keyboard.press("Meta+,");
  expect(await dragSelect(page, page.getByTestId("set-theme"))).toBe("");
  await page.getByRole("tab", { name: "数据" }).click();
  expect(await dragSelect(page, page.getByTestId("set-root-path"))).toBe("/Users/dev/.claude");
  await page.keyboard.press("Escape");

  await openStats(page);
  expect(await dragSelect(page, page.getByTestId("quota-strip"))).toBe("");
});

test("标题栏的文字不可选中；对话只选出正文，不夹带按钮与时间", async ({ page }) => {
  await openRich(page, { folded: true });
  const header = page.getByTestId("header");
  expect(await dragSelect(page, header.getByRole("heading"))).toBe("");
  expect(await dragSelect(page, header.getByTestId("session-cost"))).toBe("");

  const bubble = page.getByTestId("user-bubble").first();
  await revealTranscript(page, bubble);
  expect(await dragSelect(page, bubble)).toBe((await bubble.innerText()).trim());

  // Across the prompt's meta line and the fold under it, into the next text.
  await page.getByTestId("transcript").click({ position: { x: 4, y: 200 } });
  await page.keyboard.press("Meta+a");
  const all = await selected(page);
  expect(all).toContain((await bubble.innerText()).trim());
  expect(all).not.toMatch(/复制|已处理|Cost|条消息/);
});

test("iPhone 用的对话页：正文可选中，按钮与时间不可", async ({ page }) => {
  await page.goto("/transcript.html?sessionId=7f3a9c10-0001-4000-8000-000000000001");
  const meta = page.getByTestId("prompt-meta").first();
  await expect(meta).toBeVisible();
  await meta.scrollIntoViewIfNeeded();
  expect(await dragSelect(page, meta)).toBe("");
  const bubble = page.getByTestId("user-bubble").first();
  await revealTranscript(page, bubble);
  expect(await dragSelect(page, bubble)).toBe((await bubble.innerText()).trim());
});

test("审批卡：命令可选中，标题与选项不可", async ({ page }) => {
  await connectTo(page, TOOLS);
  await send(page, "MOCK-TOOL please");
  const card = page.getByTestId("permission-card");
  await expect(card).toContainText("touch mock-tool.txt");
  expect(await dragSelect(page, card.getByRole("heading"), card.getByTestId("allow"))).not.toMatch(/允许|等待审批/);
  expect(await dragSelect(page, card.getByTestId("tool-body").locator("pre"))).toBe("touch mock-tool.txt");
});
