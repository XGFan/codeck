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
      outlineOffset: parseFloat(cs.outlineOffset) || 0,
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

for (const theme of ["light", "dark"] as const) {
  test(`弹窗搜索栏在 ${theme} 主题聚焦时显示内嵌 accent 焦点环`, async ({ page }) => {
    await page.addInitScript((t) => {
      localStorage.setItem("codeck.theme", JSON.stringify({ value: t }));
    }, theme);
    await openApp(page);
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    const accent = await readAccentRgb(page);

    // 1. AddProjectDialog
    await page.getByTestId("add-project-button").click();
    const addProject = page.getByTestId("add-project");
    await expect(addProject).toBeVisible();
    const addInput = addProject.getByLabel("按名称或路径筛选");
    await addInput.focus();
    await expect(addInput).toBeFocused();
    const addBar = addInput.locator("..");
    const addOutline = await readOutline(addBar);
    expect(addOutline.outlineStyle).toBe("solid");
    expect(addOutline.outlineWidth).toBeGreaterThanOrEqual(2);
    expect(addOutline.outlineOffset).toBeLessThan(0);
    expect(addOutline.outlineColor).toBe(accent);
    await page.keyboard.press("Escape");
    await expect(addProject).toBeHidden();

    // 2. NewSessionDialog (⌘N)
    await page.keyboard.press("Meta+n");
    const newSession = page.getByTestId("new-session-dialog");
    await expect(newSession).toBeVisible();
    const newInput = newSession.locator("[cmdk-input]");
    await newInput.focus();
    await expect(newInput).toBeFocused();
    const newBar = newInput.locator("..");
    const newOutline = await readOutline(newBar);
    expect(newOutline.outlineStyle).toBe("solid");
    expect(newOutline.outlineWidth).toBeGreaterThanOrEqual(2);
    expect(newOutline.outlineOffset).toBeLessThan(0);
    expect(newOutline.outlineColor).toBe(accent);
    await page.keyboard.press("Escape");
    await expect(newSession).toBeHidden();

    // 3. Global search overlay (⌘K)
    await page.keyboard.press("Meta+k");
    const search = page.getByTestId("search");
    await expect(search).toBeVisible();
    const searchInput = search.locator("[cmdk-input]");
    await expect(searchInput).toBeFocused();
    const searchBar = searchInput.locator("..");
    const searchOutline = await readOutline(searchBar);
    expect(searchOutline.outlineStyle).toBe("solid");
    expect(searchOutline.outlineWidth).toBeGreaterThanOrEqual(2);
    expect(searchOutline.outlineOffset).toBeLessThan(0);
    expect(searchOutline.outlineColor).toBe(accent);
  });

  test(`审批卡片主按钮焦点环与拒绝输入框语义标签在 ${theme} 主题下生效`, async ({ page }) => {
    await page.addInitScript((t) => {
      localStorage.setItem("codeck.theme", JSON.stringify({ value: t }));
    }, theme);
    await disableAutoConnect(page);
    await connectTo(page, TOOLS);
    await expect(state(page)).toContainText("空闲");
    const accent = await readAccentRgb(page);

    await send(page, "MOCK-TOOL please");
    const card = page.getByTestId("permission-card");
    await expect(card).toBeVisible();

    // Tabbing onto primary Allow OptionRow shows a 2px accent outline distinct from resting fill.
    const allow = card.getByTestId("allow");
    const restingOutline = await readOutline(allow);
    expect(restingOutline.outlineStyle).toBe("none");

    await page.getByTestId("connect-input").press("Enter");
    await expect(allow).toBeFocused();
    // Move via keyboard so :focus-visible is guaranteed active on the button.
    await page.keyboard.press("Tab");
    await page.keyboard.press("Shift+Tab");
    await expect(allow).toBeFocused();
    const focusedAllow = await readOutline(allow);
    expect(focusedAllow.outlineStyle).toBe("solid");
    expect(focusedAllow.outlineWidth).toBeGreaterThanOrEqual(2);
    expect(focusedAllow.outlineColor).toBe(accent);

    // Deny message input has an explicit <label htmlFor> matching visible label and focus-ring-within on its <form>.
    const denyInput = card.getByRole("textbox", { name: /^拒绝，并告诉 Claude：/ });
    await expect(denyInput).toHaveAttribute("data-testid", "deny-message");
    const labelCheck = await denyInput.evaluate((el) => {
      const input = el as HTMLInputElement;
      const labels = Array.from(input.labels ?? []);
      return {
        id: input.id,
        labelCount: labels.length,
        labelHtmlFor: labels[0]?.htmlFor ?? null,
        labelText: labels[0]?.textContent?.trim() ?? null,
      };
    });
    expect(labelCheck.id).not.toBe("");
    expect(labelCheck.labelCount).toBe(1);
    expect(labelCheck.labelHtmlFor).toBe(labelCheck.id);
    expect(labelCheck.labelText).toBe("拒绝，并告诉 Claude：");

    await card.getByText("拒绝，并告诉 Claude：").click();
    await expect(denyInput).toBeFocused();
    const denyFormOutline = await readOutline(denyInput.locator(".."));
    expect(denyFormOutline.outlineStyle).toBe("solid");
    expect(denyFormOutline.outlineWidth).toBeGreaterThanOrEqual(2);
    expect(denyFormOutline.outlineColor).toBe(accent);
  });
}

test("多选题「其他」行将切换按钮移出 label，点击标题聚焦输入框且焦点环可见", async ({ page }) => {
  await disableAutoConnect(page);
  await connectTo(page, TOOLS);
  await expect(state(page)).toContainText("空闲");
  const accent = await readAccentRgb(page);

  await page.evaluate(() =>
    window.__cvCcrpc!.emit({
      type: "question",
      request_id: "toolu_e2e_focus_multi",
      tool_use_id: "toolu_e2e_focus_multi",
      agent_id: "a1b2c3d4e5f6",
      from_code: false,
      questions: [
        {
          question: "防住哪些情况？",
          header: "目标",
          multiSelect: true,
          options: [{ label: "系统睡眠", description: "后台任务中断" }],
        },
      ],
    }),
  );

  const card = page.getByTestId("question-card");
  const otherRow = card.getByTestId("question-other-row");
  const toggle = card.getByTestId("question-other-toggle");
  const otherInput = card.getByRole("textbox", { name: /^其他：/ });
  await expect(otherInput).toHaveAttribute("data-testid", "question-other");

  // Toggle button must NOT be nested inside any <label>, and the row itself is a <div>.
  const structure = await otherRow.evaluate((row) => {
    const btn = row.querySelector<HTMLButtonElement>('[data-testid="question-other-toggle"]');
    const input = row.querySelector<HTMLInputElement>('[data-testid="question-other"]');
    const label = row.querySelector("label");
    return {
      rowTag: row.tagName.toLowerCase(),
      toggleInsideLabel: !!btn?.closest("label"),
      labelHtmlFor: label?.htmlFor ?? null,
      labelText: label?.textContent?.trim() ?? null,
      inputId: input?.id ?? null,
    };
  });
  expect(structure.rowTag).toBe("div");
  expect(structure.toggleInsideLabel).toBe(false);
  expect(structure.inputId).not.toBe("");
  expect(structure.labelHtmlFor).toBe(structure.inputId);
  expect(structure.labelText).toBe("其他：");

  // Clicking "其他：" focuses the text input and activates focus-ring-within on the row.
  await otherRow.getByText("其他：").click();
  await expect(otherInput).toBeFocused();
  const rowOutline = await readOutline(otherRow);
  expect(rowOutline.outlineStyle).toBe("solid");
  expect(rowOutline.outlineWidth).toBeGreaterThanOrEqual(2);
  expect(rowOutline.outlineColor).toBe(accent);

  // Shift+Tab from input lands on the toggle button with a 2px accent focus-ring.
  await page.keyboard.press("Shift+Tab");
  await expect(toggle).toBeFocused();
  const toggleOutline = await readOutline(toggle);
  expect(toggleOutline.outlineStyle).toBe("solid");
  expect(toggleOutline.outlineWidth).toBeGreaterThanOrEqual(2);
  expect(toggleOutline.outlineColor).toBe(accent);
});
