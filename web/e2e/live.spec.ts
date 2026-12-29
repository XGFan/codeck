import { expect, test } from "@playwright/test";
import { disableAutoConnect } from "./connect-helpers";
import { openRich, openSession, RICH_TITLE } from "./helpers";

// Exercise the index’s Live state with 自动 Connect off (see connect-lifecycle.spec.ts for 自动 Connect).
test.beforeEach(({ page }) => disableAutoConnect(page));

test("实时追加消息后新内容出现且停留在底部", async ({ page }) => {
  const id = await openRich(page);
  const scroller = page.getByTestId("transcript");
  await expect.poll(() => scroller.evaluate((e) => e.scrollHeight - e.scrollTop - e.clientHeight)).toBeLessThan(60);

  await page.evaluate((sid) => {
    window.__cvMock!.appendNode(sid, {
      id: "e2e-new",
      timestampMs: Date.now(),
      hidden: false,
      inherited: false,
      body: {
        kind: "assistant",
        messageId: "m-e2e",
        model: null,
        usage: null,
        isApiError: false,
        blocks: [{ kind: "text", text: "E2E 追加的新消息" }],
      },
    });
    window.__cvMock!.emit("sessionsChanged", { changed: [sid], removed: [], projectsChanged: false });
  }, id);

  await expect(page.getByText("E2E 追加的新消息")).toBeVisible();
  await expect.poll(() => scroller.evaluate((e) => e.scrollHeight - e.scrollTop - e.clientHeight)).toBeLessThan(60);
});

test("离开底部时出现新消息提示", async ({ page }) => {
  const id = await openRich(page);
  const scroller = page.getByTestId("transcript");
  await scroller.evaluate((e) => (e.scrollTop = 0));
  await expect.poll(() => scroller.evaluate((e) => e.scrollTop)).toBeLessThan(5);
  await page.evaluate((sid) => {
    window.__cvMock!.appendNode(sid, {
      id: "e2e-new2",
      timestampMs: Date.now(),
      hidden: false,
      inherited: false,
      body: {
        kind: "assistant",
        messageId: "m-e2e2",
        model: null,
        usage: null,
        isApiError: false,
        blocks: [{ kind: "text", text: "另一条新消息" }],
      },
    });
    window.__cvMock!.emit("sessionsChanged", { changed: [sid], removed: [], projectsChanged: false });
  }, id);
  await expect(page.getByTestId("new-messages")).toBeVisible();
  // Not placed by a transform: a half-pixel translate blurs its text.
  expect(
    await page.getByTestId("new-messages").evaluate((el) => {
      const cs = getComputedStyle(el);
      return [cs.transform, cs.translate];
    }),
  ).toEqual(["none", "none"]);
  await page.getByTestId("new-messages").click();
  await expect(page.getByText("另一条新消息")).toBeVisible();
});

test("打开的 Session 转入后台后切到接替它的 Session，列表里只剩后者；接替者再转入后台时接着切过去", async ({
  page,
}) => {
  const old = await openSession(page, "排查 Redis 连接池泄漏", { folded: true });
  const next = await page
    .getByTestId("session-row")
    .filter({ hasText: "迁移表单校验到 zod" })
    .getAttribute("data-session-id");

  await page.evaluate(([o, n]) => window.__cvMock!.supersede(o, n), [old, next!]);

  const header = page.getByTestId("header");
  await expect(header.getByRole("heading", { name: "迁移表单校验到 zod" })).toBeVisible();
  await expect(page.locator(`[data-testid="session-row"][data-session-id="${old}"]`)).toHaveCount(0);
  await expect(page.locator(`[data-testid="session-row"][data-session-id="${next}"]`)).toHaveAttribute(
    "aria-selected",
    "true",
  );

  // Moved to the background again while open: on to the newest Session.
  const third = await page
    .getByTestId("session-row")
    .filter({ hasText: "优化首页首屏加载" })
    .getAttribute("data-session-id");
  await page.evaluate(([o, n]) => window.__cvMock!.supersede(o, n), [next!, third!]);
  await expect(header.getByRole("heading", { name: /优化首页首屏加载/ })).toBeVisible();
});

test("转入后台的 Session 又单独显示后，打开它不再转到之前接替它的 Session", async ({ page }) => {
  const old = await openSession(page, "排查 Redis 连接池泄漏", { folded: true });
  const next = await page
    .getByTestId("session-row")
    .filter({ hasText: "迁移表单校验到 zod" })
    .getAttribute("data-session-id");
  const header = page.getByTestId("header");
  await page.evaluate(([o, n]) => window.__cvMock!.supersede(o, n), [old, next!]);
  await expect(header.getByRole("heading", { name: "迁移表单校验到 zod" })).toBeVisible();

  // Shown again (e.g. it went on by itself): its cached detail still names the old successor until refetched.
  await page.evaluate((o) => window.__cvMock!.supersede(o, null), old);
  await page.locator(`[data-testid="session-row"][data-session-id="${old}"]`).click();
  await expect(header.getByRole("heading", { name: "排查 Redis 连接池泄漏" })).toBeVisible();
  await page.waitForTimeout(300);
  await expect(header.getByRole("heading", { name: "排查 Redis 连接池泄漏" })).toBeVisible();
});

test("等待作答的 Session 显示琥珀色点", async ({ page }) => {
  await page.goto("/");
  const dot = page.getByTestId("session-row").filter({ hasText: "优化首页首屏加载" }).getByTestId("live-dot");
  await expect(dot).toHaveAttribute("data-state", "waiting");
  await expect(dot).toHaveAttribute("title", "等待作答");
  await page.getByTestId("session-row").filter({ hasText: "优化首页首屏加载" }).click();
  await expect(page.getByTestId("live-state")).toHaveText("等待作答");
});

test("setLive 切换进行中标记", async ({ page }) => {
  const id = await openRich(page);
  const dot = page.getByTestId("session-row").filter({ hasText: RICH_TITLE }).getByTestId("live-dot");
  await expect(dot).toHaveAttribute("data-state", "busy");
  await page.evaluate(
    (sid) => window.__cvMock!.setLive(sid, { status: "idle", rawStatus: "idle", waitingFor: null, pid: 4242 }),
    id,
  );
  await expect(dot).toHaveAttribute("data-state", "idle");
  await expect(page.getByTestId("live-state")).toHaveText("空闲");
  await page.evaluate((sid) => window.__cvMock!.setLive(sid, null), id);
  await expect(dot).toHaveCount(0);
  await expect(page.getByTestId("live-state")).toContainText("已结束");
});

test("运行中的 Subagent 列在输入框上方的表里：点一行在右侧打开、再点收起；结束了就不再列", async ({ page }) => {
  const id = await openRich(page, { folded: true });
  const table = page.getByTestId("subagent-table");
  await expect(page.getByTestId("transcript").locator("[data-row]").first()).toBeVisible();
  await expect(table).toHaveCount(0);

  const patch = (status: string) =>
    page.evaluate(
      ([sid, s]) => {
        window.__cvMock!.patchSubagent("ag-async1", { status: s, startedMs: Date.now() - 75_000 });
        window.__cvMock!.emit("sessionsChanged", { changed: [sid], removed: [], projectsChanged: false });
      },
      [id, status] as const,
    );
  // Launched in the background, its notification not in yet.
  await patch("async_launched");
  const row = table.getByTestId("subagent-row");
  await expect(row).toHaveCount(1);
  await expect(table.getByTestId("subagent-count")).toContainText("1/1");
  await expect(row).toContainText("test-engineer");
  await expect(row).toContainText("运行中");
  await expect(row).toContainText("为限流中间件补集成测试");
  await expect(row).toContainText(/1 分 1\d 秒/);
  // Not Connected: no stop.
  await row.hover();
  await expect(row.getByTestId("subagent-stop")).toHaveCount(0);

  await row.click();
  await expect(page.getByTestId("panel-breadcrumb").getByTestId("crumb")).toHaveText([
    "test-engineer · 为限流中间件补集成测试",
  ]);
  await expect(row).toHaveAttribute("data-open", "true");
  await row.click();
  await expect(page.getByTestId("subagent-panel")).toHaveCount(0);

  await patch("completed");
  await expect(table).toHaveCount(0);
});

test("超过 2 个 Subagent 时表格可收起：默认只列运行中的，都空闲时只剩一行，点标题展开与收起", async ({ page }) => {
  const id = await openRich(page, { folded: true });
  const patch = (first: string) =>
    page.evaluate(
      ([sid, s]) => {
        const mate = { teammate: true, isAsync: false, parentAgentId: null, startedMs: Date.now() - 75_000 };
        window.__cvMock!.patchSubagent("ag-async1", { ...mate, status: s });
        for (const a of ["ag-docs", "ag-sync1"]) window.__cvMock!.patchSubagent(a, { ...mate, status: "idle" });
        window.__cvMock!.emit("sessionsChanged", { changed: [sid], removed: [], projectsChanged: false });
      },
      [id, first] as const,
    );
  await patch("running");
  const table = page.getByTestId("subagent-table");
  const toggle = table.getByTestId("subagent-toggle");
  const rows = table.getByTestId("subagent-row");
  await expect(toggle).toHaveText("Subagent1/3");
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await expect(rows).toHaveCount(1);
  await expect(rows).toContainText("运行中");
  await toggle.click();
  await expect(rows).toHaveCount(3);

  // Unfolded, it stays so as they go idle; folded then, it is one line.
  await patch("idle");
  await expect(toggle).toHaveText("Subagent0/3");
  await expect(rows).toHaveCount(3);
  await toggle.click();
  await expect(rows).toHaveCount(0);
  await expect(table.getByTestId("subagent-summary")).toHaveText("3 个空闲");
  await toggle.click();
  await expect(rows).toHaveCount(3);
});
