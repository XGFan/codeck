import { expect, test, type Locator, type Page } from "@playwright/test";
import { connectTo, disableAutoConnect, RICH, send, state, TOOLS } from "./connect-helpers";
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

async function assertActiveTranscriptControlUnobscured(page: Page, context: string) {
  const result = await page.evaluate(() => {
    const transcript = document.querySelector<HTMLElement>('[data-testid="transcript"]');
    const active = document.activeElement as HTMLElement | null;
    if (!transcript || !active || !transcript.contains(active) || active === transcript) {
      return { inTranscript: false as const };
    }
    const tr = transcript.getBoundingClientRect();
    const ar = active.getBoundingClientRect();
    const foot = document.querySelector<HTMLElement>("[data-connect-panel]");
    const footTop = foot ? foot.getBoundingClientRect().top : tr.bottom;
    const topFadeBottom = tr.top + 16;

    const dx = Math.min(2, Math.max(0.5, ar.width / 4));
    const dy = Math.min(2, Math.max(0.5, ar.height / 4));
    const points = [
      { name: "center", x: ar.left + ar.width / 2, y: ar.top + ar.height / 2 },
      { name: "top-left", x: ar.left + dx, y: ar.top + dy },
      { name: "top-right", x: ar.right - dx, y: ar.top + dy },
      { name: "bottom-left", x: ar.left + dx, y: ar.bottom - dy },
      { name: "bottom-right", x: ar.right - dx, y: ar.bottom - dy },
    ];
    const hits = points.map((p) => {
      const hit = document.elementFromPoint(p.x, p.y);
      const ok = !!hit && (hit === active || active.contains(hit) || hit.contains(active));
      const inFoot = !!hit && !!foot && (hit === foot || foot.contains(hit));
      return {
        name: p.name,
        ok,
        inFoot,
        hitTag: hit?.tagName ?? null,
        hitTestId: hit?.getAttribute("data-testid") ?? null,
      };
    });

    return {
      inTranscript: true as const,
      tag: active.tagName.toLowerCase(),
      testId: active.getAttribute("data-testid"),
      rect: { top: ar.top, bottom: ar.bottom, height: ar.height },
      topFadeBottom,
      footTop,
      hits,
    };
  });
  if (!result.inTranscript) return false;
  const label = `${context} (${result.tag}[data-testid=${result.testId}])`;
  expect(result.rect.top, `${label} should clear the 16px top gradient fade`).toBeGreaterThanOrEqual(
    result.topFadeBottom - 0.5,
  );
  expect(result.rect.bottom, `${label} should clear the top edge of FloatingFoot`).toBeLessThanOrEqual(
    result.footTop + 0.5,
  );
  for (const h of result.hits) {
    expect(h.inFoot, `${label} ${h.name} hit FloatingFoot (${h.hitTag}[${h.hitTestId}])`).toBe(false);
    expect(h.ok, `${label} ${h.name} hit ${h.hitTag}[${h.hitTestId}] instead of active control`).toBe(true);
  }
  return true;
}

for (const viewport of [
  { width: 1280, height: 800, label: "1280x800" },
  { width: 960, height: 640, label: "960x640" },
]) {
  test(`Connected 对话中 Tab 与 Shift+Tab 聚焦控件不被 FloatingFoot 或顶部渐变遮挡 (${viewport.label})`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: viewport.width, height: viewport.height });
    await disableAutoConnect(page);
    await connectTo(page, RICH);
    await expect(state(page)).toContainText("空闲");

    const transcript = page.getByTestId("transcript");
    await expect
      .poll(() => transcript.evaluate((el) => parseFloat(getComputedStyle(el).getPropertyValue("--connect-h"))))
      .toBeGreaterThan(80);
    const paddings = await transcript.evaluate((el) => {
      const cs = getComputedStyle(el);
      return {
        scrollPaddingTop: parseFloat(cs.scrollPaddingTop),
        scrollPaddingBottom: parseFloat(cs.scrollPaddingBottom),
        connectH: parseFloat(cs.getPropertyValue("--connect-h")),
      };
    });
    expect(paddings.scrollPaddingTop).toBe(20);
    expect(paddings.connectH).toBeGreaterThan(80);
    expect(Math.round(paddings.scrollPaddingBottom)).toBe(Math.round(paddings.connectH + 20));

    // Focus the first interactive control inside the transcript, then Tab forward through controls.
    await transcript.evaluate((el) => {
      el.scrollTop = 0;
      const first = el.querySelector<HTMLElement>("button:not([disabled]), a[href]");
      first?.focus();
    });
    let forwardChecked = 0;
    for (let i = 0; i < 40; i++) {
      const inTranscript = await assertActiveTranscriptControlUnobscured(page, `forward[${i}]`);
      if (inTranscript) forwardChecked++;
      else if (forwardChecked > 0) break;
      await page.keyboard.press("Tab");
    }
    expect(forwardChecked).toBeGreaterThanOrEqual(4);

    // Now Shift+Tab backward from the composer back through the transcript controls.
    await page.getByTestId("connect-input").focus();
    let backwardChecked = 0;
    for (let i = 0; i < 40; i++) {
      await page.keyboard.press("Shift+Tab");
      const inTranscript = await assertActiveTranscriptControlUnobscured(page, `backward[${i}]`);
      if (inTranscript) backwardChecked++;
      else if (backwardChecked > 0) break;
    }
    expect(backwardChecked).toBeGreaterThanOrEqual(4);
  });
}

test("输入框增高更新 --connect-h 后 Tab 聚焦控件仍不被遮挡，鼠标点击不误跳且发送消息仍吸底", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await disableAutoConnect(page);
  await connectTo(page, RICH);
  await expect(state(page)).toContainText("空闲");

  const transcript = page.getByTestId("transcript");
  const input = page.getByTestId("connect-input");

  await expect
    .poll(() => transcript.evaluate((el) => parseFloat(getComputedStyle(el).getPropertyValue("--connect-h"))))
    .toBeGreaterThan(80);
  const beforeH = await transcript.evaluate((el) => parseFloat(getComputedStyle(el).getPropertyValue("--connect-h")));
  await input.fill("line 1\nline 2\nline 3\nline 4\nline 5");
  await expect
    .poll(() => transcript.evaluate((el) => parseFloat(getComputedStyle(el).getPropertyValue("--connect-h"))))
    .toBeGreaterThan(beforeH + 20);

  const after = await transcript.evaluate((el) => {
    const cs = getComputedStyle(el);
    return {
      connectH: parseFloat(cs.getPropertyValue("--connect-h")),
      scrollPaddingBottom: parseFloat(cs.scrollPaddingBottom),
    };
  });
  expect(Math.round(after.scrollPaddingBottom)).toBe(Math.round(after.connectH + 20));

  // Shift+Tab from the taller composer back into the transcript: focused control must clear FloatingFoot.
  await input.focus();
  let foundInTranscript = false;
  for (let i = 0; i < 12; i++) {
    await page.keyboard.press("Shift+Tab");
    if (await assertActiveTranscriptControlUnobscured(page, `grown-foot[${i}]`)) {
      foundInTranscript = true;
      break;
    }
  }
  expect(foundInTranscript).toBe(true);

  // Mouse click on an already visible transcript control should not cause a viewport jump.
  const visibleCopy = transcript.getByTestId("copy-button").last();
  await visibleCopy.scrollIntoViewIfNeeded();
  const scrollBeforeClick = await transcript.evaluate((el) => el.scrollTop);
  await visibleCopy.click();
  const scrollAfterClick = await transcript.evaluate((el) => el.scrollTop);
  expect(Math.abs(scrollAfterClick - scrollBeforeClick)).toBeLessThanOrEqual(1);

  // Sending a prompt still pins the transcript to the bottom.
  await transcript.evaluate((el) => {
    el.scrollTop = 0;
  });
  await send(page, "hello from focus test");
  await expect
    .poll(() => transcript.evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight))
    .toBeLessThanOrEqual(48);
});
