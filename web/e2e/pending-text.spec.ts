import { expect, test } from "@playwright/test";
import { connectTo, disableAutoConnect, state, TOOLS } from "./connect-helpers";

// The main line's text the terminal shows before the transcript has it (ccrpc's `pending_text`, from the plugin's
// MessageDisplay hook): at the transcript's end until the transcript has it.
const TOOLS_ID = "a7c63e92-0008-4000-8000-000000000008";
const PLAN = "先说方案：把重试上限改成 5";

test.describe("Connect", () => {
  test.beforeEach(({ page }) => disableAutoConnect(page));

  test("终端已显示、transcript 还没写入的正文先接在对话末尾，transcript 写入后只留一份，一轮的多留一轮再清掉", async ({
    page,
  }) => {
    await connectTo(page, TOOLS);
    await expect(state(page)).toContainText("空闲");
    const transcript = page.getByTestId("transcript");
    const emit = (m: Record<string, unknown>) => page.evaluate((msg) => window.__cvCcrpc!.emit(msg as never), m);

    await emit({ type: "pending_text", message_id: "m1", prompt_id: "p1", delta: `${PLAN}\n` });
    await emit({ type: "pending_text", message_id: "m1", prompt_id: "p1", delta: "再跑一遍重试测试。" });
    await expect(transcript.getByText(PLAN)).toHaveCount(1);
    await expect(transcript.getByText("再跑一遍重试测试。")).toBeVisible();
    await expect(transcript.locator('[data-anchor="pending-texts"]')).toHaveCount(1);

    // The transcript writes it: the very message, once.
    await page.evaluate(
      ({ sid, text }) => {
        window.__cvMock!.appendNode(sid, {
          id: "e2e-pending-written",
          timestampMs: Date.now(),
          hidden: false,
          inherited: false,
          body: {
            kind: "assistant",
            messageId: "msg-e2e-pending",
            model: null,
            usage: null,
            isApiError: false,
            blocks: [{ kind: "text", text }],
          },
        });
        window.__cvMock!.emit("sessionsChanged", { changed: [sid], removed: [], projectsChanged: false });
      },
      { sid: TOOLS_ID, text: `${PLAN}\n再跑一遍重试测试。` },
    );
    await expect(transcript.locator('[data-anchor="e2e-pending-written"]')).toBeVisible();
    await expect(transcript.locator('[data-anchor="pending-texts"]')).toHaveCount(0);
    await expect(transcript.getByText(PLAN)).toHaveCount(1);

    // One the transcript never had (cut off): it stays through the next turn, and goes when the one after starts.
    await emit({ type: "pending_text", message_id: "m2", prompt_id: "p1", delta: "说到一半" });
    await expect(transcript.getByText("说到一半")).toBeVisible();
    await emit({
      type: "turn_end",
      prompt_id: "p1",
      trigger: "prompt",
      last_text: "说到一半",
      error: null,
      aborted: false,
      restored_text: null,
      restored_uuid: null,
      background_tasks: [],
      duration_ms: 1200,
      usage: { input_tokens: 1, output_tokens: 1, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 },
      api_cost: 0,
    });
    await expect(transcript.getByText("说到一半")).toBeVisible();
    await emit({ type: "turn_start", prompt_id: "p2", trigger: "prompt" });
    await emit({ type: "pending_text", message_id: "m3", prompt_id: "p2", delta: "新一轮的正文" });
    await expect(transcript.getByText("新一轮的正文")).toBeVisible();
    await expect(transcript.getByText("说到一半")).toBeVisible();
    await emit({ type: "turn_start", prompt_id: "p3", trigger: "prompt" });
    await expect(transcript.getByText("说到一半")).toHaveCount(0);
    await expect(transcript.getByText("新一轮的正文")).toBeVisible();
  });
});

test("在 App 里，终端已显示、transcript 还没写入的正文按 App 给的 pendingTexts 接在对话末尾", async ({ page }) => {
  await page.addInitScript(() => {
    Object.assign(window, { webkit: { messageHandlers: { codeck: { postMessage: () => {} } } } });
  });
  await page.goto(`/transcript.html?sessionId=${TOOLS_ID}`);
  const transcript = page.getByTestId("transcript");
  await expect(transcript).toBeVisible();
  await page.evaluate(
    (text) => window.codeckPage!.setConnect({ pendingTexts: [{ messageId: "m1", promptId: "p1", text }] } as never),
    PLAN,
  );
  await expect(transcript.getByText(PLAN)).toBeVisible();
  await page.evaluate(() => window.codeckPage!.setConnect({ pendingTexts: [] } as never));
  await expect(transcript.getByText(PLAN)).toHaveCount(0);
});
