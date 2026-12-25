import { expect, test, type Locator, type Page } from "@playwright/test";
import { connectTo, disableAutoConnect, send, state, TOOLS } from "./connect-helpers";
import { openApp, openStats } from "./helpers";

interface FocusInfo {
  tag: string;
  role: string | null;
  testId: string | null;
  label: string | null;
  matchesFocusVisible: boolean;
  outlineStyle: string;
  outlineWidth: number;
  outlineOffset: number;
  outlineColor: string;
  boxShadow: string;
  isAccentOrPressed: boolean;
}

async function readActiveFocus(page: Page): Promise<FocusInfo | null> {
  return page.evaluate(() => {
    const el = document.activeElement as HTMLElement | null;
    if (!el || el === document.body || el === document.documentElement) return null;
    const style = getComputedStyle(el);
    return {
      tag: el.tagName.toLowerCase(),
      role: el.getAttribute("role"),
      testId: el.getAttribute("data-testid"),
      label: el.getAttribute("aria-label") ?? el.textContent?.trim().slice(0, 40) ?? null,
      matchesFocusVisible: el.matches(":focus-visible"),
      outlineStyle: style.outlineStyle,
      outlineWidth: parseFloat(style.outlineWidth) || 0,
      outlineOffset: parseFloat(style.outlineOffset) || 0,
      outlineColor: style.outlineColor,
      boxShadow: style.boxShadow,
      isAccentOrPressed:
        el.classList.contains("focus-ring") &&
        (el.classList.contains("bg-accent") ||
          el.getAttribute("aria-pressed") === "true" ||
          el.getAttribute("aria-selected") === "true" ||
          el.getAttribute("data-state") === "active"),
    };
  });
}

async function tabAndVerifyVisibleFocus(page: Page, maxTabs: number): Promise<FocusInfo[]> {
  const visited: FocusInfo[] = [];
  const seen = new Set<string>();
  for (let i = 0; i < maxTabs; i++) {
    await page.keyboard.press("Tab");
    const info = await readActiveFocus(page);
    if (!info || info.role === "dialog") continue;
    const key = `${info.tag}|${info.role}|${info.testId}|${info.label}`;
    if (seen.has(key)) break;
    seen.add(key);
    visited.push(info);
    expect(info.matchesFocusVisible, `Element ${key} should match :focus-visible`).toBe(true);
    expect(info.outlineStyle, `Element ${key} should not have outline-style: none`).not.toBe("none");
    expect(info.outlineWidth, `Element ${key} should have non-zero outline width`).toBeGreaterThanOrEqual(2);
    if (info.role === "listbox") {
      expect(info.outlineStyle, `Listbox ${key} should use solid outline`).toBe("solid");
      expect(info.outlineOffset, `Listbox ${key} should use inset outline-offset`).toBeLessThan(0);
    }
    if (info.isAccentOrPressed) {
      expect(info.outlineOffset, `Accent/pressed control ${key} should offset outline by 2px`).toBeGreaterThanOrEqual(
        2,
      );
      expect(info.boxShadow, `Accent/pressed control ${key} should render an inner contrast ring`).not.toBe("none");
    }
  }
  return visited;
}

for (const theme of ["light", "dark"] as const) {
  test(`键盘 Tab 遍历工作区在 ${theme} 主题下均有可见焦点环`, async ({ page }) => {
    await page.addInitScript((t) => {
      localStorage.setItem("codeck.theme", JSON.stringify({ value: t }));
    }, theme);
    await openApp(page);
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);

    // Tab through workspace stops (toolbar, sidebar controls, listboxes, statusbar).
    const visited = await tabAndVerifyVisibleFocus(page, 40);
    expect(visited.length).toBeGreaterThanOrEqual(8);

    // Every visible role="listbox" in the sidebar should be visited with an inset outline.
    const listboxes = visited.filter((v) => v.role === "listbox");
    expect(listboxes.length).toBeGreaterThanOrEqual(2);
  });
}

test("统计与设置弹窗中的控件在键盘聚焦时显示可见焦点环", async ({ page }) => {
  await openApp(page);

  // Open Stats dialog and tab through its header & range picker controls.
  await openStats(page);
  const statsVisited = await tabAndVerifyVisibleFocus(page, 12);
  expect(statsVisited.length).toBeGreaterThanOrEqual(3);
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("stats")).toBeHidden();

  // Open Settings dialog and tab through its tabs & controls.
  await page.getByTestId("settings-button").click();
  await expect(page.getByTestId("settings")).toBeVisible();
  const settingsVisited = await tabAndVerifyVisibleFocus(page, 10);
  expect(settingsVisited.length).toBeGreaterThanOrEqual(3);
});

test("点一个 Session 后按 ↑↓：列表里有选中行时不画外框", async ({ page }) => {
  await openApp(page);
  const list = page.getByRole("listbox", { name: "Session 列表" });
  await list.getByTestId("session-row").first().click();
  await page.keyboard.press("ArrowDown");
  await expect(list.getByTestId("session-row").nth(1)).toHaveAttribute("aria-selected", "true");
  await expect(list).toBeFocused();
  const focus = await readActiveFocus(page);
  expect(focus?.matchesFocusVisible).toBe(true);
  expect(focus?.outlineStyle).toBe("none");
});

test("鼠标点击按钮不会残留持续焦点轮廓", async ({ page }) => {
  await openApp(page);
  const recentToggle = page.getByTestId("recent-toggle");
  await recentToggle.click();
  const style = await recentToggle.evaluate((el) => {
    const cs = getComputedStyle(el);
    return { matchesFocusVisible: el.matches(":focus-visible"), outlineStyle: cs.outlineStyle };
  });
  expect(style.matchesFocusVisible).toBe(false);
  expect(style.outlineStyle).toBe("none");
});

async function readOutline(locator: Locator) {
  return locator.evaluate((el) => {
    const cs = getComputedStyle(el);
    return {
      outlineStyle: cs.outlineStyle,
      outlineWidth: parseFloat(cs.outlineWidth) || 0,
      outlineColor: cs.outlineColor,
    };
  });
}

async function readAccentRgb(page: Page) {
  return page.evaluate(() => {
    const probe = document.createElement("span");
    probe.style.color = "var(--color-accent)";
    document.body.appendChild(probe);
    const color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  });
}

test("审批卡片：键盘焦点落在「允许」上时有焦点框，拒绝输入框由文字标签命名", async ({ page }) => {
  await disableAutoConnect(page);
  await connectTo(page, TOOLS);
  await expect(state(page)).toContainText("空闲");
  const accent = await readAccentRgb(page);

  await send(page, "MOCK-TOOL please");
  const card = page.getByTestId("permission-card");
  const allow = card.getByTestId("allow");
  await expect(allow).toBeVisible();
  expect((await readOutline(allow)).outlineStyle).toBe("none");

  await page.getByTestId("connect-input").press("Enter");
  await expect(allow).toBeFocused();
  expect(await readOutline(allow)).toMatchObject({ outlineStyle: "solid", outlineWidth: 2, outlineColor: accent });

  await card.getByText("拒绝，并告诉 Claude：").click();
  await expect(card.getByRole("textbox", { name: /^拒绝，并告诉 Claude：/ })).toBeFocused();
});
