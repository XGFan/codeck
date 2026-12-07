// Real filesystem/Engine, production browser rendering with the mock transport.
// Usage: node scripts/perf/bench-append-paint.mjs <bench_watcher executable> <mock dist>
import { chromium } from "@playwright/test";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, resolve, sep } from "node:path";
import { createInterface } from "node:readline/promises";
import { setTimeout as delay } from "node:timers/promises";

const [exe, dist] = process.argv.slice(2).map((x) => resolve(x));
const MIME = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml" };
const server = createServer(async (req, res) => {
  const url = new URL(req.url, "http://127.0.0.1");
  const file = resolve(dist, "." + (url.pathname === "/" ? "/index.html" : url.pathname));
  if (!file.startsWith(dist + sep)) return res.writeHead(404).end();
  try {
    const body = await readFile(file);
    res.writeHead(200, { "content-type": MIME[extname(file)] ?? "application/octet-stream" });
    res.end(body);
  } catch {
    if (!res.headersSent) res.writeHead(404);
    res.end();
  }
});
server.listen(0, "127.0.0.1");
await once(server, "listening");
const origin = "http://127.0.0.1:" + server.address().port;
let browser, child;
try {
  browser = await chromium.launch({ headless: true, args: ["--disable-background-networking"] });
  const context = await browser.newContext();
  await context.route("**/*", (route) =>
    new URL(route.request().url()).origin === origin ? route.continue() : route.abort(),
  );
  const page = await context.newPage();
  page.on("pageerror", (error) => console.error(error));
  await page.addInitScript(() => {
    localStorage.setItem("codeck.autoConnect", '{"on":false}');
    window.paintTimes = {};
    const queued = new Set();
    new MutationObserver(() => {
      const text = document.querySelector('[data-testid="transcript"]')?.textContent ?? "";
      for (const [marker] of text.matchAll(/marker-[0-9]+/g)) {
        if (queued.has(marker)) continue;
        queued.add(marker);
        requestAnimationFrame(() =>
          requestAnimationFrame(() => {
            window.paintTimes[marker] = performance.timeOrigin + performance.now();
          }),
        );
      }
    }).observe(document, { subtree: true, childList: true, characterData: true });
  });
  await page.goto(origin);
  const row = page.getByTestId("session-row").filter({ hasText: "为 /v1/chat 接口增加令牌桶限流中间件" });
  await row.click();
  const sid = await row.getAttribute("data-session-id");
  await page.getByTestId("transcript").waitFor();
  child = spawn(exe, ["--stream"], { stdio: ["pipe", "pipe", "inherit"] });
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  if ((await lines.next()).value !== "ready") throw Error("synthetic watcher not ready");

  const collected = [];
  for (let burst = 0; burst < 6; burst++) {
    const pending = [];
    for (let pos = 0; pos < 4; pos++) {
      const start = performance.timeOrigin + performance.now();
      child.stdin.write("append\n");
      const { value } = await lines.next();
      const event = JSON.parse(value);
      await page.evaluate(
        ({ marker, sid }) => {
          window.__cvMock.appendNode(sid, {
            id: marker,
            timestampMs: Date.now(),
            hidden: false,
            inherited: false,
            body: {
              kind: "assistant",
              messageId: marker,
              model: null,
              usage: null,
              isApiError: false,
              blocks: [{ kind: "text", text: marker }],
            },
          });
          window.__cvMock.emit("sessionsChanged", { changed: [sid], removed: [], projectsChanged: false });
        },
        { sid, marker: event.marker },
      );
      pending.push(
        (async () => {
          const seen = await page.waitForFunction((marker) => window.paintTimes[marker], event.marker, {
            timeout: 5000,
          });
          const sample = { burst, pos, paintMs: (await seen.jsonValue()) - start, ...event };
          collected.push(sample);
          console.log(JSON.stringify(sample));
        })(),
      );
    }
    await Promise.all(pending);
    await delay(1075);
  }
  const report = (group, name) => {
    const sorted = group.map((x) => x.paintMs).sort((a, b) => a - b);
    const p = (n) => sorted[Math.ceil(sorted.length * n) - 1].toFixed(1);
    console.log(`${name}: P50 ${p(0.5)} ms; P95 ${p(0.95)} ms; n=${sorted.length}`);
  };
  report(
    collected.filter(({ pos }) => pos === 0),
    "idle write to paint proxy",
  );
  report(
    collected.filter(({ pos }) => pos > 0),
    "burst write to paint proxy",
  );
} finally {
  child?.stdin.end();
  child?.kill();
  await browser?.close();
  server.close();
}
