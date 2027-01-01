import { expect, test, type Page } from "@playwright/test";
import { disableAutoConnect } from "./connect-helpers";
import { openStats, RICH_TITLE } from "./helpers";

const NARROW = { width: 320, height: 568 };
const DESKTOP = { width: 1280, height: 800 };

async function expectNoHorizontalOverflow(page: Page, expectedWidth = 320) {
  const metrics = await page.evaluate(() => ({
    scrollWidth: document.documentElement.scrollWidth,
    innerWidth: window.innerWidth,
  }));
  expect(metrics.scrollWidth).toBe(expectedWidth);
  expect(metrics.innerWidth).toBe(expectedWidth);
}

test.describe("320x568 narrow viewport reflow and overlay drawers", () => {
  test("主对话与 HeaderBar 无横向溢出，Session 抽屉可打开、选中后关闭、支持遮罩与 Esc 且不覆盖桌面偏好", async ({
    page,
  }) => {
    await page.setViewportSize(NARROW);
    await page.goto("/");

    const conv = page.getByTestId("pane-conversation");
    await expect(conv).toBeVisible();
    expect(Math.round((await conv.boundingBox())!.width)).toBe(320);
    await expect(page.getByTestId("pane-sessions")).toHaveCount(0);
    await expect(page.getByTestId("sidebar-resize")).toHaveCount(0);
    await expectNoHorizontalOverflow(page);

    // Open the Session drawer from the top toolbar.
    const toggle = page.getByTestId("sessions-toggle");
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expect(toggle).toHaveAttribute("aria-controls", "sessions-drawer");
    await toggle.focus();
    await toggle.click();

    const drawer = page.locator("#sessions-drawer");
    await expect(drawer).toBeVisible();
    await expect(drawer).toHaveAttribute("role", "dialog");
    await expect(drawer).toHaveAttribute("aria-modal", "true");
    await expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect((await drawer.boundingBox())!.width).toBeLessThanOrEqual(320);
    await expectNoHorizontalOverflow(page);

    // Keyboard focus stays trapped inside the drawer.
    for (let i = 0; i < 6; i++) {
      await page.keyboard.press("Tab");
      const inside = await page.evaluate(() => {
        const d = document.getElementById("sessions-drawer");
        return d != null && d.contains(document.activeElement);
      });
      expect(inside).toBe(true);
    }

    // Pressing Escape dismisses the drawer and restores focus to the trigger.
    await page.keyboard.press("Escape");
    await expect(drawer).toHaveCount(0);
    await expect(toggle).toBeFocused();

    // Backdrop click also dismisses the drawer.
    await toggle.click();
    await expect(drawer).toBeVisible();
    await page.getByTestId("sessions-drawer-backdrop").click({ position: { x: 310, y: 200 }, force: true });
    await expect(drawer).toHaveCount(0);

    // Selecting a Session loads it and closes the drawer automatically.
    await toggle.click();
    await expect(drawer).toBeVisible();
    await drawer.getByTestId("session-row").filter({ hasText: RICH_TITLE }).click();
    await expect(drawer).toHaveCount(0);

    const header = page.getByTestId("header");
    await expect(header.getByRole("heading", { name: RICH_TITLE })).toBeVisible();
    expect(Math.round((await conv.boundingBox())!.width)).toBe(320);
    await expectNoHorizontalOverflow(page);

    // HeaderBar stays within 320px and exposes SessionDetails, ConnectButton, and MoreMenu.
    const headerScrollWidth = await header.evaluate((el) => el.scrollWidth);
    expect(headerScrollWidth).toBeLessThanOrEqual(320);
    const infoBtn = header.getByRole("button", { name: "更多统计" });
    const moreBtn = header.getByTestId("header-more");
    const connectBtn = header.getByRole("button", { name: /Connect|关闭/ });
    await expect(infoBtn).toBeVisible();
    await expect(connectBtn).toBeVisible();
    await expect(moreBtn).toBeVisible();
    for (const btn of [infoBtn, connectBtn, moreBtn]) {
      const box = (await btn.boundingBox())!;
      expect(box.x).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width).toBeLessThanOrEqual(320.5);
    }
    await moreBtn.click();
    await expect(page.getByTestId("header-menu")).toBeVisible();
    await page.keyboard.press("Escape");

    // Desktop persisted `collapsed.sessions` preference was never overwritten.
    const persisted = await page.evaluate(() => localStorage.getItem("codeck.collapsedPanes"));
    expect(persisted).toBeNull();
  });

  test("设置与统计在 320x568 下占满 320px 且无溢出；设置导航抽屉按 Esc 不关闭设置页", async ({ page }) => {
    await page.setViewportSize(NARROW);
    await page.goto("/");

    // Open Settings from the inline toolbar.
    await page.getByTestId("settings-button").click();
    const settings = page.getByTestId("settings");
    await expect(settings).toBeVisible();

    const main = settings.locator("main");
    await expect(main).toBeVisible();
    expect(Math.round((await main.boundingBox())!.width)).toBe(320);
    await expectNoHorizontalOverflow(page);

    // Open the Settings nav drawer via the narrow header menu button.
    const menuBtn = page.getByTestId("settings-menu-button");
    await expect(menuBtn).toHaveAttribute("aria-expanded", "false");
    await expect(menuBtn).toHaveAttribute("aria-controls", "settings-nav-drawer");
    await menuBtn.focus();
    await menuBtn.click();

    const navDrawer = page.locator("#settings-nav-drawer");
    await expect(navDrawer).toBeVisible();
    await expect(navDrawer).toHaveAttribute("role", "dialog");
    await expect(menuBtn).toHaveAttribute("aria-expanded", "true");
    expect((await navDrawer.boundingBox())!.width).toBeLessThanOrEqual(320);
    await expectNoHorizontalOverflow(page);

    // Escape closes ONLY the nav drawer (not SettingsView) and restores focus to menuBtn.
    await page.keyboard.press("Escape");
    await expect(navDrawer).toHaveCount(0);
    await expect(settings).toBeVisible();
    await expect(menuBtn).toBeFocused();

    // Switch to Stats via the nav drawer; drawer closes and Stats fills 320px with 0 overflow.
    await menuBtn.click();
    await navDrawer.getByRole("tab", { name: "统计" }).click();
    await expect(navDrawer).toHaveCount(0);
    await expect(page.getByTestId("stats")).toBeVisible();
    expect(Math.round((await main.boundingBox())!.width)).toBe(320);
    await expectNoHorizontalOverflow(page);

    // Back button returns to the conversation.
    await page.getByTestId("settings-back").click();
    await expect(settings).toHaveCount(0);

    // Also verify opening Stats directly from toolbar works cleanly.
    await openStats(page);
    await expectNoHorizontalOverflow(page);
  });

  test("SubagentPanel 在 320x568 下以全宽覆盖层打开，Esc 关闭并恢复焦点", async ({ page }) => {
    await disableAutoConnect(page);
    await page.setViewportSize(NARROW);
    await page.goto("/");

    await page.getByTestId("sessions-toggle").click();
    await page.locator("#sessions-drawer").getByTestId("session-row").filter({ hasText: RICH_TITLE }).click();
    await expect(page.getByTestId("header").getByRole("heading", { name: RICH_TITLE })).toBeVisible();

    // Open the unlinked subagent card visible near the bottom of the rich mock session.
    const openSubagent = page.getByRole("button", { name: "查看完整过程" }).first();
    await openSubagent.scrollIntoViewIfNeeded();
    await openSubagent.focus();
    await openSubagent.click();

    const panel = page.getByTestId("subagent-panel");
    await expect(panel).toBeVisible();
    const box = (await panel.boundingBox())!;
    expect(Math.round(box.width)).toBe(320);
    await expect(panel.getByTestId("panel-breadcrumb")).toBeVisible();
    await expect(panel.getByTestId("panel-close")).toBeVisible();
    await expectNoHorizontalOverflow(page);

    // Escape closes the subagent sheet and restores focus to the trigger in the transcript.
    await page.keyboard.press("Escape");
    await expect(panel).toHaveCount(0);
    await expect(openSubagent).toBeFocused();
  });

  test("1280x800 桌面视口保持侧栏、拖拽条与交通灯左侧留白行为不变", async ({ page }) => {
    await disableAutoConnect(page);
    await page.setViewportSize(DESKTOP);
    await page.goto("/");

    const sessions = page.getByTestId("pane-sessions");
    const conv = page.getByTestId("pane-conversation");
    await expect(sessions).toBeVisible();
    await expect(page.getByTestId("sidebar-resize")).toBeVisible();
    expect(Math.round((await sessions.boundingBox())!.width)).toBe(320);
    expect(Math.round((await conv.boundingBox())!.width)).toBe(960);

    // Open a session and collapse the sidebar on desktop: header receives traffic-light inset padding.
    await sessions.getByTestId("session-row").filter({ hasText: RICH_TITLE }).click();
    const header = page.getByTestId("header");
    await expect(header.getByRole("heading", { name: RICH_TITLE })).toBeVisible();

    await page.getByTestId("sessions-toggle").click();
    await expect(sessions).toBeHidden();
    const paddingLeft = await header.evaluate((el) => parseFloat(getComputedStyle(el).paddingLeft));
    expect(paddingLeft).toBeGreaterThanOrEqual(148);
  });
});
