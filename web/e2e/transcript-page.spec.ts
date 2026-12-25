import { expect, type Locator, type Page, test } from "@playwright/test";
import { reveal } from "./helpers";
import { unfoldAll } from "./unfold";

const RICH_ID = "7f3a9c10-0001-4000-8000-000000000001";

test("iPhone 用的对话页只渲染对话，不带 Connect 与侧栏", async ({ page }) => {
  await page.goto(`/transcript.html?sessionId=${RICH_ID}`);
  await expect(page.getByTestId("transcript-page")).toBeVisible();
  await expect(page.getByTestId("prompt-meta").first()).toBeVisible();
  await expect(page.getByTestId("pane-sessions")).toHaveCount(0);
  await expect(page.getByTestId("header")).toHaveCount(0);
  await expect(page.getByTestId("composer")).toHaveCount(0);
  await expect(page.getByTestId("connect-panel")).toHaveCount(0);
  await expect(page.getByTestId("fork-button").first()).toBeHidden();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
});

test("手机宽度下，你的消息里放不下的长路径换行，气泡不超出页面", async ({ page }) => {
  await page.setViewportSize({ width: 393, height: 852 });
  await page.goto(`/transcript.html?sessionId=${RICH_ID}`);
  const bubble = page.getByTestId("user-bubble").filter({ hasText: "接下来把限流参数" });
  await bubble.scrollIntoViewIfNeeded();
  await expect(bubble).toContainText("rate_limiting.md");
  const r = await bubble.evaluate((el) => {
    const b = el.getBoundingClientRect();
    return { left: b.left, right: b.right, width: window.innerWidth };
  });
  expect(r.left).toBeGreaterThanOrEqual(0);
  expect(r.right).toBeLessThanOrEqual(r.width);
});

const LONGHORN_ID = "48b1d0f6-0009-4000-8000-000000000009";

test.describe("手指点按", () => {
  test.use({ hasTouch: true, viewport: { width: 393, height: 852 } });

  test("点你消息里的图片块直接放大，不闪一下悬停预览", async ({ page }) => {
    await page.goto(`/transcript.html?sessionId=${LONGHORN_ID}`);
    const chip = page.getByTestId("user-bubble").filter({ hasText: "PVC" }).getByTestId("prompt-image");
    await chip.scrollIntoViewIfNeeded();
    await chip.tap();
    await expect(page.getByTestId("image-large")).toBeVisible();
    await expect(page.getByTestId("prompt-image-preview")).toHaveCount(0);
  });

  const opacity = (l: Locator) => l.evaluate((e) => getComputedStyle(e).opacity);

  test("复制按钮与工具行的展开箭头不用悬停就显示", async ({ page }) => {
    await page.goto(`/transcript.html?sessionId=${RICH_ID}`);
    const t = page.getByTestId("transcript");
    const meta = page.getByTestId("prompt-meta").last();
    await expect(meta).toBeVisible();
    expect(await opacity(meta.getByTestId("copy-button"))).toBe("1");
    const bash = t.locator('[data-tool="Bash"]').filter({ hasText: "cargo test --workspace" });
    await unfoldAll(page);
    await reveal(t, bash, "top");
    const row = bash.getByRole("button").first();
    expect(await opacity(row.locator("svg").last())).toBe("1");
    await row.tap();
    expect(await opacity(bash.getByRole("button", { name: "复制命令" }))).toBe("1");
    // Always shown, it sits above a code block's text instead of over its first line.
    const block = t.locator("pre:not([data-testid])").filter({ hasText: "令牌按秒均匀补充" });
    await reveal(t, block);
    const room = await block.evaluate((pre) => {
      const button = pre.parentElement!.querySelector("[data-testid=copy-button]")!.getBoundingClientRect();
      return pre.getBoundingClientRect().top + parseFloat(getComputedStyle(pre).paddingTop) - button.bottom;
    });
    expect(room).toBeGreaterThanOrEqual(0);
  });

  test("提问卡片里点一下带预览的选项，换成它的预览", async ({ page }) => {
    await page.goto(`/transcript.html?sessionId=${RICH_ID}`);
    const t = page.getByTestId("transcript");
    const ask = page.getByTestId("ask").filter({ hasText: "限流超限时应返回什么？" });
    await unfoldAll(page);
    await reveal(t, ask);
    const layer = ask.getByTestId("ask-question").nth(2);
    const preview = layer.getByTestId("option-preview");
    await expect(preview).toHaveAttribute("data-option", "0");
    await layer.getByText("最外层").tap();
    await expect(preview).toHaveAttribute("data-option", "1");
  });

  test("手指碰到对话记录的右边缘不会翻一屏", async ({ page }) => {
    await page.goto(`/transcript.html?sessionId=${RICH_ID}`);
    const t = page.getByTestId("transcript");
    await expect(t.locator("[data-row]").first()).toBeVisible();
    await t.evaluate((e) => (e.scrollTop = e.scrollHeight / 2));
    let last = -1;
    await expect
      .poll(async () => {
        const cur = await t.evaluate(
          (e) => new Promise<number>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(e.scrollTop)))),
        );
        const stable = cur > 0 && cur === last;
        last = cur;
        return stable;
      })
      .toBe(true);
    const before = last;
    // Off the scrollbar's thumb (halfway down, as the list is): where a click would page up.
    const box = (await t.boundingBox())!;
    await page.touchscreen.tap(box.x + box.width - 3, box.y + 80);
    await page.waitForTimeout(300);
    expect(await t.evaluate((e) => e.scrollTop)).toBe(before);
  });
});

test("在 App 里，Connect 工作时对话记录末尾显示进度，和桌面一样", async ({ page }) => {
  await page.addInitScript(() => {
    Object.assign(window, { webkit: { messageHandlers: { codeck: { postMessage: () => {} } } } });
  });
  await page.goto(`/transcript.html?sessionId=${RICH_ID}`);
  await expect(page.getByTestId("prompt-meta").first()).toBeVisible();
  const progress = page.getByTestId("transcript").getByTestId("progress");
  await expect(progress).toHaveCount(0);
  const setConnect = (c: Record<string, unknown>) =>
    page.evaluate(
      (c) => window.codeckPage!.setConnect(c),
      c as Parameters<NonNullable<Window["codeckPage"]>["setConnect"]>[0],
    );
  await setConnect({ connected: true, busy: true, progress: "运行 pnpm test" });
  await expect(progress).toHaveText("运行 pnpm test");
  // At the end of the conversation, below its last row.
  const below = await progress.evaluate((p) => {
    const rows = [...document.querySelectorAll("[data-row]")];
    return p.getBoundingClientRect().top >= rows.at(-1)!.getBoundingClientRect().bottom - 1;
  });
  expect(below).toBe(true);
  await setConnect({ connected: true, busy: true });
  await expect(progress).toHaveText("工作中…");
  await setConnect({ connected: true, idle: true });
  await expect(progress).toHaveCount(0);
});

// In the app (a WKWebView with the `codeck` message handler): the ended Redis Session, two Main Line prompts.
const REDIS_ID = "91d5be38-0004-4000-8000-000000000004";

test("在 App 里，提示词下的「回退」「Fork」按 App 给的状态显示，点了交给 App", async ({ page }) => {
  await page.addInitScript(() => {
    const posted: unknown[] = [];
    Object.assign(window, {
      __posted: posted,
      webkit: { messageHandlers: { codeck: { postMessage: (m: unknown) => posted.push(m) } } },
    });
  });
  const setConnect = (c: Record<string, unknown>) =>
    page.evaluate(
      (c) => window.codeckPage!.setConnect(c),
      c as Parameters<NonNullable<Window["codeckPage"]>["setConnect"]>[0],
    );
  const posted = () => page.evaluate(() => (window as unknown as { __posted: { type: string }[] }).__posted);
  await page.goto(`/transcript.html?sessionId=${REDIS_ID}`);
  const metas = page.getByTestId("prompt-meta");
  await expect(metas).toHaveCount(2);
  // Until the app says so: no Connect, no Fork.
  await expect(page.getByTestId("rewind-button")).toHaveCount(0);
  await expect(page.getByTestId("fork-button")).toHaveCount(0);

  // Not connected: Fork from the second prompt on, shown without hovering.
  await setConnect({ canFork: true });
  await expect(metas.nth(0).getByTestId("fork-button")).toHaveCount(0);
  await expect(metas.nth(1).getByTestId("fork-button")).toBeVisible();
  await expect(page.getByTestId("rewind-button")).toHaveCount(0);
  await metas.nth(1).getByTestId("fork-button").click();
  await expect(page.getByTestId("fork-menu")).toHaveCount(0);

  // Connected and idle: 「回退」 under both.
  await setConnect({ canFork: true, connected: true, idle: true });
  await expect(page.getByTestId("rewind-button")).toHaveCount(2);
  await metas.nth(1).getByTestId("rewind-button").click();
  expect((await posted()).filter((m) => !["ready", "content", "agents"].includes(m.type))).toEqual([
    { type: "fork", nodeId: "91d5-u1" },
    { type: "rewind", nodeId: "91d5-u1" },
  ]);

  // The confirm page is being opened, then the Session is busy: no second rewind.
  await setConnect({ canFork: true, connected: true, idle: true, rewinding: "91d5-u1" });
  await expect(metas.nth(1).getByTestId("rewind-button")).toHaveText("回退中…");
  await expect(metas.nth(0).getByTestId("rewind-button")).toBeDisabled();
  await setConnect({ canFork: true, connected: true, idle: false, forking: true });
  await expect(metas.nth(0).getByTestId("rewind-button")).toBeDisabled();
  await expect(metas.nth(1).getByTestId("fork-button")).toBeDisabled();

  // Rewound to before the second prompt: marked from there on, and only the first can still be rewound to.
  await setConnect({ canFork: true, connected: true, idle: true, rewound: { uuid: "91d5-u1", withCode: false } });
  await expect(page.getByTestId("rewound-divider")).toContainText("已回退到这里");
  await expect(page.getByTestId("rewind-button")).toHaveCount(1);
  await expect(metas.nth(0).getByTestId("rewind-button")).toBeEnabled();
});

/** The page in the app: what it posts is kept. */
async function inApp(page: Page, query: string) {
  await page.addInitScript(() => {
    const posted: unknown[] = [];
    Object.assign(window, {
      __posted: posted,
      webkit: { messageHandlers: { codeck: { postMessage: (m: unknown) => posted.push(m) } } },
    });
  });
  await page.setViewportSize({ width: 393, height: 852 });
  await page.goto(`/transcript.html?${query}`);
  await expect(page.getByTestId("transcript-page")).toBeVisible();
  return {
    posted: () =>
      page.evaluate(() =>
        (window as unknown as { __posted: { type: string }[] }).__posted.filter(
          (m) => !["ready", "content", "agents"].includes(m.type),
        ),
      ),
    setConnect: (c: Record<string, unknown>) => page.evaluate((c) => window.codeckPage!.setConnect(c), c),
  };
}

test("在 App 里，点 Subagent 的「查看完整过程」交给 App 打开；它自己的一页显示完整过程，没有面包屑", async ({
  page,
}) => {
  const app = await inApp(page, `sessionId=${RICH_ID}`);
  await expect(page.getByTestId("prompt-meta").first()).toBeVisible();
  await unfoldAll(page);
  const open = page.getByRole("button", { name: "查看完整过程" }).first();
  await reveal(page.getByTestId("transcript"), open);
  await open.click();
  const [m] = (await app.posted()) as unknown as { type: string; stack: string[]; title: string }[];
  expect(m).toMatchObject({ type: "openAgent", stack: [expect.any(String)], title: expect.stringContaining(" · ") });
  // This page stays on the conversation.
  await expect(page.getByTestId("subagent-panel")).toHaveCount(0);

  await page.goto(`/transcript.html?sessionId=${RICH_ID}&agent=${m!.stack[0]}`);
  const panel = page.getByTestId("subagent-panel");
  await expect(panel.getByTestId("panel-transcript").locator("[data-row]").first()).toBeVisible();
  await expect(panel.getByTestId("panel-breadcrumb")).toBeHidden();
  expect((await panel.boundingBox())!.width).toBe(393);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
});

test("在 App 里，刚发出的提示词立刻是末尾的一条消息，对话里有了就换成它并告诉 App", async ({ page }) => {
  const app = await inApp(page, `sessionId=${REDIS_ID}`);
  const bubbles = page.getByTestId("user-bubble");
  await expect(bubbles).toHaveCount(2);
  const sent = { text: "再补一个压测", at: Date.now() };
  await app.setConnect({ connected: true, idle: true, pending: sent });
  await expect(bubbles).toHaveCount(3);
  await expect(bubbles.last()).toHaveText(sent.text);
  // Not in the transcript yet: nothing to rewind to.
  await expect(page.getByTestId("rewind-button")).toHaveCount(2);
  await app.setConnect({ connected: true, idle: true, pending: { ...sent, uuid: "not-there-yet" } });
  await expect(bubbles.last()).toHaveText(sent.text);
  expect(await app.posted()).toEqual([]);
  await app.setConnect({ connected: true, idle: true, pending: { ...sent, uuid: "91d5-u1" } });
  await expect(bubbles).toHaveCount(2);
  expect(await app.posted()).toEqual([{ type: "promptShown", nodeId: "91d5-u1" }]);
});

test("在 App 里，先加载好的页面由 App 换上 Session", async ({ page }) => {
  await inApp(page, "");
  const contents = () =>
    page.evaluate(() =>
      (window as unknown as { __posted: { type: string }[] }).__posted.filter((m) => m.type === "content"),
    );
  expect(await contents()).toEqual([]);
  await page.evaluate((id) => window.codeckPage!.open!(id, []), REDIS_ID);
  await expect(page.getByTestId("user-bubble")).toHaveCount(2);
  await expect.poll(contents).toEqual([{ type: "content", sessionId: REDIS_ID }]);
});

test("在 App 里，新 Session 的第一条提示词在进索引之前就显示，不报读不到", async ({ page }) => {
  const app = await inApp(page, "sessionId=00000000-0000-4000-8000-00000000dead");
  await app.setConnect({ connected: true, idle: true, unindexed: true });
  await expect(page.getByTestId("transcript")).toBeVisible();
  await expect(page.getByTestId("transcript-error")).toHaveCount(0);
  const pending = { text: "第一条", at: Date.now() };
  await app.setConnect({ connected: true, unindexed: true, pending, busy: true });
  await expect(page.getByTestId("user-bubble")).toHaveText("第一条");
  // Indexed, its transcript still on its way: the message stays.
  await app.setConnect({ connected: true, pending: { ...pending, uuid: "u" }, busy: true });
  await expect(page.getByTestId("user-bubble")).toHaveText("第一条");
  await expect(page.getByTestId("progress")).toBeVisible();
});

test("在 App 里，进行中的一轮在两次工具调用之间说话时不收起，停在底部；结束后才收起", async ({ page }) => {
  const app = await inApp(page, `sessionId=${REDIS_ID}`);
  const t = page.getByTestId("transcript");
  await expect(page.getByTestId("user-bubble")).toHaveCount(2);
  const add = (id: string, body: Record<string, unknown>) =>
    page.evaluate(
      ({ sid, id, body }) => {
        const node = { id, timestampMs: Date.now(), hidden: false, inherited: false, body };
        window.__cvMock!.appendNode(sid, node as never);
        window.__cvMock!.emit("sessionsChanged", { changed: [sid], removed: [], projectsChanged: false });
      },
      { sid: REDIS_ID, id, body },
    );
  const said = (text: string) => ({ kind: "text", text });
  const read = (id: string) => ({
    kind: "toolCall",
    toolUseId: id,
    name: "Read",
    inputJson: JSON.stringify({ file_path: `/r/${id}.rs` }),
    inputTruncated: false,
    result: { text: "ok", images: [], isError: false },
  });
  const assistant = (id: string, ...blocks: unknown[]) =>
    add(id, { kind: "assistant", messageId: id, model: null, usage: null, isApiError: false, blocks });
  const fromBottom = () => t.evaluate((e) => e.scrollHeight - e.scrollTop - e.clientHeight);

  await app.setConnect({ connected: true, idle: true });
  await add("w-u", { kind: "userPrompt", text: "接着做", images: [], origin: { kind: "human" }, relayed: [] });
  await app.setConnect({ connected: true, busy: true });
  for (let i = 0; i < 8; i++)
    await assistant(`w-a${i}`, said(`第 ${i} 步。\n\n${"说明做了什么。".repeat(30)}`), read(`w-t${i}`));
  const fold = page.getByTestId("turn-fold").last();
  await assistant("w-say", said("再看一个文件"));
  await expect(t.getByText("再看一个文件")).toBeInViewport();
  await expect(t.getByText("第 7 步。")).toBeVisible();
  await expect.poll(fromBottom).toBeLessThan(4);

  await app.setConnect({ connected: true, idle: true });
  await expect(t.getByText("第 7 步。")).toHaveCount(0);
  await expect(fold).toHaveAttribute("aria-expanded", "false");
  await expect(t.getByText("再看一个文件")).toBeInViewport();
});

test("在 App 里，点 haa Worker 卡片的「查看完整过程」交给 App 打开；它自己的一页显示完整对话，没有面包屑", async ({
  page,
}) => {
  const ORIGIN_ID = "2b8d41e5-0002-4000-8000-000000000002";
  const app = await inApp(page, `sessionId=${ORIGIN_ID}`);
  // The card stands in for the `haa spawn` in its turn's process.
  await unfoldAll(page);
  const open = page.getByTestId("haa-task-card").filter({ hasText: "agy-web" }).getByTestId("haa-task-open");
  await reveal(page.getByTestId("transcript"), open);
  await open.click();
  const [m] = (await app.posted()) as unknown as { type: string; stack: string[]; title: string }[];
  expect(m).toMatchObject({ type: "openAgent", stack: [expect.any(String)], title: "haa Worker · agy-web" });
  // This page stays on the conversation.
  await expect(page.getByTestId("worker-panel")).toHaveCount(0);

  await page.goto(`/transcript.html?sessionId=${ORIGIN_ID}&agent=${encodeURIComponent(m!.stack[0]!)}`);
  const panel = page.getByTestId("worker-panel");
  await expect(panel.getByTestId("panel-transcript")).toContainText(
    "已完成侧栏分组、头部返回行与 E2E 用例，所有测试通过。",
  );
  await expect(panel.getByTestId("panel-breadcrumb")).toBeHidden();
  expect((await panel.boundingBox())!.width).toBe(393);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
});

test("在 App 里，Live Session 的 haa Worker 与 Subagent 交给 App 列出；Worker 的一页显示正在做的一步", async ({
  page,
}) => {
  await inApp(page, `sessionId=${RICH_ID}`);
  await expect(page.getByTestId("prompt-meta").first()).toBeVisible();
  const agents = () =>
    page.evaluate(() => {
      const posted = (window as unknown as { __posted: { type: string; agents?: Record<string, unknown>[] }[] })
        .__posted;
      return posted.filter((m) => m.type === "agents").at(-1)?.agents ?? [];
    });
  await expect.poll(() => page.evaluate(() => window.__cvHaa!.watching)).toBe(true);
  const worker = {
    id: "w1",
    owner: RICH_ID,
    name: "alpha",
    state: "running" as const,
    model: "codex/gpt-6.2-sol",
    tokens: 18_400,
    title: "修复限流边界",
    activity: "cargo test",
    startedAt: Date.now() - 15_000,
    sessionId: "01a21cbf-0000-7000-8000-0000000000c1",
  };
  await page.evaluate((w) => window.__cvHaa!.emit([w, { ...w, id: "w2", owner: "another", name: "stranger" }]), worker);
  await expect
    .poll(async () => (await agents()).filter((a) => a.kind === "haa"))
    .toEqual([
      expect.objectContaining({
        name: "alpha",
        task: "修复限流边界",
        stack: [`haa:${worker.sessionId}`],
        active: true,
      }),
    ]);
  await page.evaluate(() => window.__cvHaa!.emit([]));
  await expect.poll(async () => (await agents()).filter((a) => a.kind === "haa")).toEqual([]);

  await page.goto(`/transcript.html?sessionId=${RICH_ID}&agent=${encodeURIComponent(`haa:${worker.sessionId}`)}`);
  await expect(page.getByTestId("worker-panel").getByTestId("panel-transcript")).toContainText("评审完成");
  await expect.poll(() => page.evaluate(() => window.__cvHaa!.watching)).toBe(true);
  await page.evaluate((w) => window.__cvHaa!.emit([w]), worker);
  await expect(page.getByTestId("worker-activity")).toHaveText("正在做：cargo test");
});

test("在 App 里，查找由 App 的查找栏驱动，提示词目录可以跳到一条", async ({ page }) => {
  await inApp(page, `sessionId=${RICH_ID}`);
  await expect(page.getByTestId("prompt-meta").first()).toBeVisible();
  const last = () =>
    page.evaluate(() => {
      const posted = (window as unknown as { __posted: { type: string }[] }).__posted;
      return posted.filter((m) => m.type === "find").at(-1);
    });
  await page.evaluate(() => window.codeckPage!.find!("the"));
  await expect.poll(async () => (await last()) as object).toMatchObject({ query: "the", index: 0, error: null });
  const total = ((await last()) as unknown as { total: number }).total;
  expect(total).toBeGreaterThan(1);
  await page.evaluate(() => window.codeckPage!.findStep!(-1));
  await expect.poll(last).toMatchObject({ index: total - 1 });
  await expect(page.getByTestId("find")).toHaveCount(0);
  await page.evaluate(() => window.codeckPage!.find!(null));

  const { turns } = await page.evaluate(() => window.codeckPage!.turns!());
  expect(turns.length).toBeGreaterThan(1);
  await page.evaluate((id) => window.codeckPage!.goToTurn!(id), turns[0]!.nodeId);
  await expect.poll(() => page.evaluate(() => window.codeckPage!.turns!().current)).toBe(turns[0]!.turn);
});
