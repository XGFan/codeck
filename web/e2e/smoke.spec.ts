import { expect, test } from "@playwright/test";
import { openRich } from "./helpers";
import { disableAutoConnect } from "./connect-helpers";

test("两栏布局与统计、设置入口可见", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByTestId("pane-sessions")).toBeVisible();
  await expect(page.getByTestId("pane-conversation")).toBeVisible();
  await expect(page.getByTestId("nav-quota")).toBeVisible();
  await expect(page.getByTestId("settings-button")).toBeVisible();
  // No bar under the conversation: quota/stats and settings are at the foot of the Session list, without the index count
  // (in Settings; here it changed while typing)…
  const sessions = page.getByTestId("pane-sessions");
  await expect(sessions.getByTestId("statusbar")).toBeVisible();
  await expect(sessions.getByTestId("statusbar")).not.toContainText("已索引");
  await expect(sessions.getByTestId("nav-quota")).toBeVisible();
  await expect(page.getByTestId("pane-conversation").getByTestId("settings-button")).toHaveCount(0);
  // In the window's bottom-left corner, settings first.
  const pane = (await sessions.boundingBox())!;
  const settingsBox = (await sessions.getByTestId("settings-button").boundingBox())!;
  const quotaBox = (await sessions.getByTestId("nav-quota").boundingBox())!;
  expect(settingsBox.x - pane.x).toBeLessThan(10);
  expect(settingsBox.x).toBeLessThan(quotaBox.x);
  // …and join the toolbar while the list is hidden.
  await page.keyboard.press("Control+Meta+L");
  await expect(sessions).toBeHidden();
  await expect(page.getByTestId("toolbar").getByTestId("nav-quota")).toBeVisible();
  await expect(page.getByTestId("toolbar").getByTestId("settings-button")).toBeVisible();
  const toolbarSettings = (await page.getByTestId("toolbar").getByTestId("settings-button").boundingBox())!;
  const toolbarQuota = (await page.getByTestId("toolbar").getByTestId("nav-quota").boundingBox())!;
  expect(toolbarSettings.x).toBeLessThan(toolbarQuota.x);
  await expect(page.getByTestId("statusbar")).toHaveCount(0);
});

test("索引状态到达时按到一半的设置按钮仍然有效", async ({ page }) => {
  // Paused clock: the app renders, but no IPC reply (the mock answers on a timer) arrives until it runs.
  await page.clock.install();
  await page.clock.pauseAt(Date.now() + 1000);
  await page.goto("/");
  const button = page.getByTestId("settings-button");
  await expect(button).toBeVisible();
  await expect(page.getByTestId("statusbar")).toHaveCount(0);
  const box = (await button.boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  // The index status arrives between the press and the release.
  await page.clock.runFor(1000);
  await expect(page.getByTestId("statusbar")).toHaveCount(1);
  await page.mouse.up();
  await expect(page.getByTestId("settings")).toBeVisible();
});

test.describe(() => {
  test.beforeEach(({ page }) => disableAutoConnect(page));

  test("触摸板下拉不会把整个页面拉出空白", async ({ page }) => {
    await page.goto("/");
    // Rubber-banding itself is a trackpad gesture Playwright cannot drive; the root opt-out is what prevents it.
    expect(await page.evaluate(() => getComputedStyle(document.documentElement).overscrollBehaviorY)).toBe("none");
  });
});

test("很长的标题收成省略号：标题栏一行放得下按钮，页面不被撑宽", async ({ page }) => {
  await page.setViewportSize({ width: 960, height: 600 });
  await openRich(page, { folded: true });
  const header = page.getByTestId("header");
  await header.getByRole("heading").evaluate((h) => (h.textContent = "很长的标题".repeat(40)));
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(960);
  const more = (await header.getByTestId("header-more").boundingBox())!;
  expect(more.x + more.width).toBeLessThanOrEqual(960);
  await header.getByRole("button", { name: "更多统计" }).hover();
  const card = (await page.getByTestId("session-details").boundingBox())!;
  expect(card.x + card.width).toBeLessThanOrEqual(960);
});
