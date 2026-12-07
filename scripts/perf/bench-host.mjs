// Real Host + WebKit measurements for issue #7: write → paint while following a Session, switching
// Sessions, the index timeline from an empty state, and the steady cost of following.
//
//   node scripts/perf/bench-host.mjs [--data <root> | --clone-real] [--scenarios rebuild,open,follow,cost]
//                                    [--no-build] [--json <file>] [--daemon-arg <arg>]…
//
// Everything is written into a private directory of its own: the data root is copied there first
// (APFS clone; --clone-real clones ~/.claude/projects), and the daemon runs on a private state dir
// with ccrpc, toh and claude replaced by stubs. Only the Transcript page (HTTP + WebSocket) is
// measured: the desktop window (Tauri IPC) and the iPhone bridge are not.
import { webkit } from "@playwright/test";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import {
  appendFileSync,
  chmodSync,
  closeSync,
  existsSync,
  fstatSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readSync,
  readdirSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const repo = path.resolve(import.meta.dirname, "../..");
// Where Cargo builds (it reads a relative CARGO_TARGET_DIR from the repo): checked, built into, run from.
const TARGET_DIR = path.resolve(repo, process.env.CARGO_TARGET_DIR ?? "target");
const nodeNow = () => performance.timeOrigin + performance.now();

// ------------------------------------------------------------------------------------------ args
const opts = { scenarios: ["rebuild", "open", "follow", "cost"], build: true, daemonArgs: [] };
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  if (a === "--data") opts.data = argv[++i];
  else if (a === "--clone-real") opts.cloneReal = true;
  else if (a === "--scenarios") opts.scenarios = argv[++i].split(",");
  else if (a === "--no-build") opts.build = false;
  else if (a === "--json") opts.json = argv[++i];
  else if (a === "--daemon-arg") {
    const v = argv[++i];
    // Only extra flags: the ones below keep the daemon on private data, loopback and stubs.
    if (/^--(data-root|state-dir|listen|port|web-dir|allow-origin)(=|$)/.test(v ?? "")) {
      console.error("--daemon-arg 不能改隔离用的参数：" + v);
      process.exit(2);
    }
    opts.daemonArgs.push(v);
  } else {
    console.error("用法见文件开头的注释。未知参数：" + a);
    process.exit(2);
  }
}

// The read-only data of this machine (CLAUDE.md): nothing is written inside these, and a data root
// that is one of them, inside one or above one is refused (--clone-real clones ~/.claude/projects).
const protectedRoots = [".claude", ".codex", ".pi/agent", ".gemini/antigravity-cli", ".haa"]
  .map((p) => path.join(homedir(), p))
  .concat(process.env.CLAUDE_CONFIG_DIR ? [process.env.CLAUDE_CONFIG_DIR] : [])
  .filter((p) => existsSync(p))
  .map((p) => realpathSync(p));
const inside = (p, root) => p === root || p.startsWith(root + path.sep);
/** realpath of `p`, or of its nearest existing ancestor joined with the rest. */
function resolveLoose(p) {
  const abs = path.resolve(p);
  let head = abs;
  while (!existsSync(head)) head = path.dirname(head);
  return path.join(realpathSync(head), path.relative(head, abs));
}
function refuseProtected(p, what, { ancestor = false } = {}) {
  const real = resolveLoose(p);
  for (const r of protectedRoots) {
    if (inside(real, r) || (ancestor && inside(r, real))) {
      throw new Error(what + " 落在只读数据 " + r + (ancestor ? " 之内或之上" : " 之内") + "：" + real);
    }
  }
}
try {
  if (opts.data) refuseProtected(opts.data, "--data", { ancestor: true });
  if (opts.json) {
    // One resolved path is both checked and written (`wx`: a new file only).
    opts.json = path.join(realpathSync(path.dirname(path.resolve(opts.json))), path.basename(opts.json));
    refuseProtected(opts.json, "--json");
  }
  refuseProtected(TARGET_DIR, "CARGO_TARGET_DIR");
} catch (e) {
  console.error(e.message);
  process.exit(2);
}

// ---------------------------------------------------------------------------------- cleanup
try {
  refuseProtected(tmpdir(), "TMPDIR");
} catch (e) {
  console.error(e.message);
  process.exit(2);
}
const priv = mkdtempSync(path.join(tmpdir(), "codeck-perf-host-"));
const privReal = realpathSync(priv);
const dataDir = path.join(priv, "data");
const stubDir = path.join(priv, "stub");
const stubLog = path.join(stubDir, "calls.log");
const daemons = new Set(); // { child, pid }
const owned = new Set(); // every process seen below a daemon
let browser = null;
let guard = null;
let cleaning = null;

function descendants(pid) {
  let out = [];
  let kids = [];
  try {
    kids = execFileSync("pgrep", ["-P", String(pid)], { encoding: "utf8" })
      .split("\n")
      .filter(Boolean);
  } catch {
    // none
  }
  for (const k of kids) out = out.concat([Number(k)], descendants(Number(k)));
  return out;
}
const alive = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};
async function stopDaemon(d) {
  if (!daemons.has(d)) return;
  const tree = descendants(d.pid);
  if (alive(d.pid)) {
    process.kill(d.pid, "SIGTERM");
    for (let i = 0; i < 50 && alive(d.pid); i++) await delay(100);
    if (alive(d.pid)) process.kill(d.pid, "SIGKILL");
  }
  for (const pid of tree) if (alive(pid)) process.kill(pid, "SIGTERM");
  for (let i = 0; i < 30 && tree.some(alive); i++) await delay(100);
  for (const pid of tree) if (alive(pid)) process.kill(pid, "SIGKILL");
  daemons.delete(d);
}
function cleanup() {
  cleaning ??= (async () => {
    clearInterval(guard);
    await browser?.close().catch(() => {});
    for (const d of [...daemons]) await stopDaemon(d);
    for (const pid of owned) if (alive(pid)) process.kill(pid, "SIGKILL");
    // Whatever was started late (after the last scan) still names the private directory.
    try {
      execFileSync("pkill", ["-KILL", "-f", path.basename(priv)]);
    } catch {
      // none left
    }
    rmSync(priv, { recursive: true, force: true });
  })();
  return cleaning;
}
let stopping = false;
for (const sig of ["SIGINT", "SIGTERM"]) {
  process.on(sig, () => {
    stopping = true;
    console.error("\n" + sig + "：清理后退出。");
    void cleanup().then(() => process.exit(130));
  });
}

// ------------------------------------------------------------------------------------- helpers
const pct = (xs, p) => {
  const s = xs.filter((x) => x != null).sort((a, b) => a - b);
  return s.length ? s[Math.ceil((s.length * p) / 100) - 1] : null;
};
const f1 = (x) => (x == null ? "-" : x.toFixed(1));
const stat = (xs) =>
  "P50 " + f1(pct(xs, 50)) + " / P95 " + f1(pct(xs, 95)) + " ms (n=" + xs.filter((x) => x != null).length + ")";

/** Main Transcript files in the private copy, by size, that are safe to append to. */
function mainFiles() {
  const out = [];
  const projects = path.join(dataDir, "projects");
  for (const d of readdirSync(projects)) {
    let names = [];
    try {
      names = readdirSync(path.join(projects, d));
    } catch {
      continue;
    }
    for (const n of names) {
      if (!n.endsWith(".jsonl")) continue;
      const p = path.join(projects, d, n);
      const st = lstatSync(p);
      if (st.isFile() && st.nlink === 1 && inside(realpathSync(p), realpathSync(dataDir)))
        out.push({ path: p, size: st.size, id: n.slice(0, -6) });
    }
  }
  return out.sort((a, b) => a.size - b.size);
}

function lastEntry(file) {
  const fd = openSync(file, "r");
  try {
    const size = fstatSync(fd).size;
    const len = Math.min(size, 8 << 20);
    const buf = Buffer.alloc(len);
    readSync(fd, buf, 0, len, size - len);
    const lines = buf.toString("utf8").split("\n").reverse();
    for (const l of lines) {
      try {
        const v = JSON.parse(l);
        if ((v.type === "user" || v.type === "assistant") && typeof v.uuid === "string") return v;
      } catch {
        // partial or other line
      }
    }
  } finally {
    closeSync(fd);
  }
  return null;
}

/** Appends one turn (prompt + reply carrying `marker`) in a single write; returns Node times. */
function appendTurn(target, marker) {
  const st = lstatSync(target.path);
  if (!st.isFile() || st.nlink !== 1 || !inside(realpathSync(target.path), realpathSync(dataDir)))
    throw new Error("拒绝追加到私有副本以外：" + target.path);
  const u = randomUUID();
  const a = randomUUID();
  const ts = new Date().toISOString();
  const base = { sessionId: target.sessionId, cwd: target.cwd, timestamp: ts };
  const lines =
    JSON.stringify({
      ...base,
      type: "user",
      uuid: u,
      parentUuid: target.parent,
      message: { role: "user", content: "perf write" },
    }) +
    "\n" +
    JSON.stringify({
      ...base,
      type: "assistant",
      uuid: a,
      parentUuid: u,
      message: {
        id: "msg_" + marker,
        role: "assistant",
        model: "claude-sonnet-4-6",
        content: [{ type: "text", text: marker }],
        usage: { input_tokens: 1, output_tokens: 1 },
      },
    }) +
    "\n";
  const t0 = nodeNow();
  appendFileSync(target.path, lines);
  const t1 = nodeNow();
  target.parent = a;
  return { t0, t1 };
}

function followTarget(file) {
  const last = lastEntry(file.path);
  if (!last) throw new Error("没有可接续的消息：" + file.id);
  return { ...file, sessionId: last.sessionId ?? file.id, cwd: last.cwd ?? "/", parent: last.uuid };
}

// -------------------------------------------------------------------------------------- daemon
function hostBin() {
  return path.join(TARGET_DIR, "release", "codeck-host");
}

// The tools the Host would run (`CODECK_<NAME>` picks the binary, see ccrpc/env.rs `tool_path`).
const STUBBED = ["ccrpc", "toh", "claude", "haa"];

function writeStubs() {
  mkdirSync(stubDir, { recursive: true });
  for (const name of STUBBED) {
    const p = path.join(stubDir, name);
    // Logs the call; a watch blocks so the Host does not respawn it, and ends with its parent.
    writeFileSync(
      p,
      "#!/bin/sh\n" +
        'echo "' +
        name +
        ' $*" >> "' +
        stubLog +
        '"\n' +
        'case " $* " in *" --watch "*|*" watch "*) trap "exit 0" TERM; while kill -0 $PPID 2>/dev/null; do sleep 2; done ;; esac\n' +
        "exit 0\n",
    );
    chmodSync(p, 0o755);
  }
}

function isolatedEnv() {
  const env = { ...process.env };
  const dir = (n) => {
    const p = path.join(priv, "env", n);
    mkdirSync(p, { recursive: true });
    return p;
  };
  Object.assign(env, {
    CODECK_CCRPC: path.join(stubDir, "ccrpc"),
    CODECK_TOH: path.join(stubDir, "toh"),
    CODECK_CLAUDE: path.join(stubDir, "claude"),
    CODECK_HAA: path.join(stubDir, "haa"),
    TOH_STATE_DIR: dir("toh"),
    CCRPC_STATE_DIR: dir("ccrpc"),
    CLAUDE_CONFIG_DIR: dir("claude-config"),
    CODECK_AGY_ROOT: dir("agy"),
    CODECK_CODEX_ROOT: dir("codex"),
    CODECK_PI_ROOT: dir("pi"),
    CODECK_HAA_HOME: dir("haa"),
  });
  return env;
}

async function freePort() {
  for (let i = 0; i < 20; i++) {
    const port = 40000 + Math.floor(Math.random() * 9000);
    try {
      await fetch("http://127.0.0.1:" + port + "/health", { signal: AbortSignal.timeout(300) });
    } catch (e) {
      if (e.cause?.code === "ECONNREFUSED") return port;
    }
  }
  throw new Error("找不到空闲端口");
}

/** Starts a daemon on the private data; resolves once it is ours and answering. */
async function startDaemon(stateDir, onLine) {
  const port = await freePort();
  const t0 = nodeNow();
  const args = [
    ...["--port", String(port), "--listen", "127.0.0.1"],
    ...["--state-dir", stateDir, "--data-root", dataDir, "--web-dir", path.join(repo, "web/dist-web")],
    ...opts.daemonArgs,
  ];
  const child = spawn(hostBin(), args, { env: isolatedEnv(), stdio: ["ignore", "pipe", "pipe"] });
  const d = { child, pid: child.pid, port, base: "http://127.0.0.1:" + port, t0, log: [] };
  child.on("error", (e) => (d.spawnError = e.message));
  daemons.add(d);
  for (const s of [child.stdout, child.stderr]) {
    s.setEncoding("utf8");
    s.on("data", (chunk) => {
      for (const line of chunk.split("\n").filter(Boolean)) {
        d.log.push({ t: nodeNow() - t0, line });
        onLine?.(line);
      }
    });
  }
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (d.spawnError) throw new Error("codeck-host 起不来：" + d.spawnError);
    if (child.exitCode !== null) {
      throw new Error(
        "codeck-host 启动失败（退出码 " +
          child.exitCode +
          "）：" +
          d.log
            .slice(-3)
            .map((l) => l.line)
            .join(" | "),
      );
    }
    try {
      if ((await fetch(d.base + "/health", { signal: AbortSignal.timeout(1000) })).ok) {
        d.healthAt = nodeNow() - t0;
        break;
      }
    } catch {
      // not yet
    }
    await delay(50);
  }
  if (d.healthAt == null) throw new Error("codeck-host 60 s 内没有应答 /health");
  const info = await rpc(d, "get_app_info", {});
  const want = [path.join(stateDir, "cache"), path.join(realpathSync(stateDir), "cache")];
  if (!want.includes(info.cacheDir)) throw new Error("应答的不是本次启动的 Host：cacheDir=" + info.cacheDir);
  return d;
}

async function rpc(d, method, args) {
  const res = await fetch(d.base + "/v1/rpc", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ method, args }),
    signal: AbortSignal.timeout(60_000),
  });
  const body = await res.json();
  if (body.error) throw new Error(method + "：" + JSON.stringify(body.error));
  return body.result;
}

const LIST_QUERY = { query: { projectIds: [], sort: "lastActive", descending: true } };
const fingerprint = (list) =>
  createHash("sha1")
    .update(
      list
        .map((s) => s.id)
        .sort()
        .join("\n"),
    )
    .digest("hex")
    .slice(0, 12);

/** No real ccrpc, toh or claude below a daemon, checked every 200 ms. */
function startGuard() {
  const bad = new RegExp("(^|/)(" + STUBBED.join("|") + ")(\\s|$)");
  guard = setInterval(() => {
    for (const d of daemons) {
      for (const pid of descendants(d.pid)) {
        owned.add(pid);
        let cmd = "";
        try {
          cmd = execFileSync("ps", ["-o", "command=", "-p", String(pid)], { encoding: "utf8" }).trim();
        } catch {
          continue;
        }
        if (bad.test(cmd) && !cmd.includes(stubDir) && !cmd.includes(realpathSync(stubDir))) {
          console.error("隔离失败：daemon 起了 " + cmd);
          void cleanup().then(() => process.exit(3));
        }
      }
    }
  }, 200);
}

// ---------------------------------------------------------------------------------------- page
function instrument(run) {
  const now = () => performance.timeOrigin + performance.now();
  const MARK = new RegExp("perfmark-" + run + "-\\d+", "g");
  // RPC sizes come from Resource Timing, which needs no read of the bodies.
  performance.setResourceTimingBufferSize?.(1_000_000);
  const P = (window.__perf = { ws: [], rpc: [], dom: {}, paint: {}, visible: {}, app: [], scan: true, watch: false });
  const NativeWS = window.WebSocket;
  window.WebSocket = class extends NativeWS {
    constructor(...a) {
      super(...a);
      this.addEventListener("message", (e) => {
        const t = now();
        const text = String(e.data);
        let event = null;
        let changed = null;
        try {
          const m = JSON.parse(text);
          event = m.event ?? null;
          changed = m.payload?.changed ?? null;
        } catch {
          // not JSON
        }
        P.ws.push({ t, event, changed, bytes: new TextEncoder().encode(text).length });
      });
    }
  };
  const nativeFetch = window.fetch.bind(window);
  window.fetch = async (input, init) => {
    const url = typeof input === "string" ? input : input.url;
    if (!url.endsWith("/v1/rpc")) return nativeFetch(input, init);
    let body = {};
    try {
      body = JSON.parse(init?.body ?? "{}");
    } catch {
      // keep empty
    }
    const rec = {
      method: body.method ?? null,
      sid: body.args?.req?.sessionId ?? body.args?.sessionId ?? null,
      start: now(),
    };
    P.rpc.push(rec);
    const res = await nativeFetch(input, init);
    rec.headers = now();
    rec.status = res.status;
    if (P.scan) {
      // Read beside the page, which gets the response at once: the probe stays off its path.
      void res
        .clone()
        .text()
        .then((text) => {
          rec.bytes = text.length;
          rec.markers = text.match(MARK) ?? [];
          try {
            const j = JSON.parse(text);
            rec.error = j == null || j.error != null || !("result" in j);
          } catch {
            rec.error = true;
          }
        })
        .catch(() => (rec.error = true))
        .finally(() => (rec.body = now()));
    }
    return res;
  };
  const seen = new Set();
  const visible = (marker) => {
    const root = document.querySelector('[data-testid="transcript-page"]');
    if (!root) return false;
    const walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    for (let n = walk.nextNode(); n; n = walk.nextNode()) {
      if (!n.nodeValue.includes(marker)) continue;
      const el = n.parentElement;
      const r = el.getBoundingClientRect();
      const box = el.closest("[data-scope]")?.getBoundingClientRect();
      const top = Math.max(0, box?.top ?? 0);
      const bottom = Math.min(window.innerHeight, box?.bottom ?? Infinity);
      const left = Math.max(0, box?.left ?? 0);
      const right = Math.min(window.innerWidth, box?.right ?? Infinity);
      return r.width > 0 && r.height > 0 && r.bottom > top && r.top < bottom && r.right > left && r.left < right;
    }
    return false;
  };
  new MutationObserver(() => {
    if (!P.watch) return;
    const root = document.querySelector('[data-testid="transcript-page"]');
    if (!root) return;
    for (const m of root.textContent.matchAll(MARK)) {
      const k = m[0];
      if (seen.has(k)) continue;
      seen.add(k);
      P.dom[k] = now();
      requestAnimationFrame(() =>
        requestAnimationFrame(() => {
          P.paint[k] = now();
          P.visible[k] = visible(k);
        }),
      );
    }
  }).observe(document, { subtree: true, childList: true, characterData: true });
  // The page's own signals to the iOS app (`ready`, `content` once drawn); no `codeckRpc`, so the
  // transport stays HTTP + WebSocket.
  const handlers = { codeck: { postMessage: (m) => P.app.push({ t: now(), ...m }) } };
  try {
    Object.defineProperty(window, "webkit", { value: { messageHandlers: handlers }, configurable: true });
  } catch {
    window.webkit = { messageHandlers: handlers };
  }
  window.codeckPage = {};
}

async function openPage(d, sessionId) {
  // Signals stay with this script, which stops the daemon before it exits.
  browser ??= await webkit.launch({ handleSIGINT: false, handleSIGTERM: false, handleSIGHUP: false });
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  await context.addInitScript(instrument, RUN);
  const page = await context.newPage();
  page.on("pageerror", (e) => {
    // A ResizeObserver loop note is how WebKit reports a layout that took two passes, not a failure.
    if (!e.message.startsWith("ResizeObserver loop")) console.error("页面错误：", e.message);
  });
  await page.goto(d.base + "/web/transcript.html?sessionId=" + encodeURIComponent(sessionId));
  await page.waitForFunction(
    (id) => window.__perf.app.some((m) => m.type === "content" && m.sessionId === id),
    sessionId,
    {
      timeout: 60_000,
    },
  );
  await page.waitForFunction(() => window.__perf.ws.some((m) => m.event === "hello"), null, { timeout: 30_000 });
  return page;
}

/** Offset of the page clock from Node's, from the tightest of 10 round trips. */
async function calibrate(page) {
  let best = null;
  for (let i = 0; i < 10; i++) {
    const a = nodeNow();
    const p = await page.evaluate(() => performance.timeOrigin + performance.now());
    const b = nodeNow();
    const s = { offset: p - (a + b) / 2, error: (b - a) / 2 };
    if (!best || s.error < best.error) best = s;
  }
  return best;
}

async function scrollToEnd(page) {
  await page.evaluate(async () => {
    for (const el of document.querySelectorAll("[data-scope]")) el.scrollTop = el.scrollHeight;
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  });
}

const perf = (page) => page.evaluate(() => window.__perf);
async function settled(page, quietMs) {
  // No RPC in flight and nothing new for quietMs.
  for (let i = 0; i < 200; i++) {
    const s = await page.evaluate(() => {
      const P = window.__perf;
      const last = Math.max(0, ...P.rpc.map((r) => r.headers ?? r.start), ...P.ws.map((w) => w.t));
      return {
        inflight: P.rpc.some((r) => r.headers == null || (P.scan && r.body == null)),
        idle: performance.timeOrigin + performance.now() - last,
      };
    });
    if (!s.inflight && s.idle >= quietMs) return;
    await delay(50);
  }
  throw new Error("页面 10 s 内没有静下来（请求未完成或事件不断）");
}

// ------------------------------------------------------------------------------------ scenarios
const results = { meta: {}, scenarios: {} };
let markerSeq = 0;
// Markers carry this run's id, so text already in a real Transcript cannot pass for one.
const RUN = randomUUID().slice(0, 8);
const nextMarker = () => "perfmark-" + RUN + "-" + ++markerSeq;

async function rebuildTimeline(d, files) {
  // The main daemon starts on an empty state: its first index is the rebuild being timed.
  const phases = {};
  const lists = [];
  let lastList = -Infinity;
  let doneMs = null;
  // The most recently written Sessions, polled every 100 ms (a few KB): when do the newest ones get listed?
  const candidates = [
    ...new Set(
      files
        .map((f) => ({ id: f.id, m: lstatSync(f.path).mtimeMs }))
        .sort((a, b) => b.m - a.m)
        .map((f) => f.id),
    ),
  ].slice(0, 50);
  const seen = [];
  // A client: reads the list on each sessions-changed event, as the apps do (without their 1 s throttle).
  const events = { firstSessionsChangedMs: null, sessionsChanged: 0 };
  const clientReads = [];
  const ws = new WebSocket(d.base.replace(/^http/, "ws") + "/v1/events");
  ws.addEventListener("message", (e) => {
    if (!String(e.data).includes('"sessions-changed-event"')) return;
    const t = nodeNow() - d.t0;
    events.sessionsChanged++;
    events.firstSessionsChangedMs ??= t;
    clientReads.push(
      rpc(d, "get_session_summaries", { sessionIds: candidates }).then((got) => ({
        t,
        ids: new Set(got.map((s) => s.id)),
      })),
    );
  });
  // Each time is when the answer arrived: an upper bound for what it reports.
  for (;;) {
    const st = await rpc(d, "get_index_status", {});
    const t = nodeNow() - d.t0;
    if (t > 30 * 60_000) throw new Error("索引 30 分钟内没有完成");
    phases[st.phase] ??= t;
    // The newest are listed while scanning; the full-text phase after it changes nothing here.
    if (phases.indexingText == null) {
      const got = await rpc(d, "get_session_summaries", { sessionIds: candidates });
      seen.push({ t: nodeNow() - d.t0, ids: new Set(got.map((s) => s.id)) });
    }
    if (t - lastList >= 1000) {
      const list = await rpc(d, "list_sessions", LIST_QUERY);
      lastList = nodeNow() - d.t0;
      lists.push({ t: lastList, n: list.length, fp: fingerprint(list) });
    }
    // A fresh index reads idle and textReady before its first scan: wait for it to hold Sessions.
    if (st.textReady && st.phase === "idle" && st.sessionsTotal > 0) {
      doneMs = t;
      break;
    }
    await delay(100);
  }
  const final = await rpc(d, "list_sessions", LIST_QUERY);
  ws.close();
  const fp = fingerprint(final);
  const newest = final.slice(0, 10).map((s) => s.id);
  const listedAt = (ids, reads = seen) => reads.find((p) => ids.every((id) => p.ids.has(id)))?.t ?? null;
  const client = await Promise.all(clientReads);
  // The last answer is itself an upper bound for both the first non-empty list and the final one.
  lists.push({ t: nodeNow() - d.t0, n: final.length, fp });
  return {
    healthMs: d.healthAt,
    phasesMs: phases,
    textReadyMs: doneMs,
    firstNonEmptyListMs: lists.find((l) => l.n > 0)?.t ?? null,
    finalListReachedMs: lists.find((l) => l.fp === fp)?.t ?? null,
    finalCount: final.length,
    listPolls: lists.length,
    newestListedMs: listedAt(newest.slice(0, 1)),
    newest10ListedMs: listedAt(newest),
    newestNotPolled: newest.filter((id) => !candidates.includes(id)).length,
    clientNewestMs: listedAt(newest.slice(0, 1), client),
    clientNewest10Ms: listedAt(newest, client),
    ...events,
  };
}

async function openScenario(d, files) {
  if (new Set(files.map((f) => f.id)).size < 4) return { skipped: "不足 4 个 Session（起始页 + 三档目标），跳过" };
  const pick = {
    p50: files[Math.floor(files.length / 2)],
    p99: files[Math.floor((files.length * 99) / 100)],
    max: files.at(-1),
  };
  // Tiers that land on the same file are one observation.
  const targets = Object.entries(pick).filter(([, f], i, all) => all.findIndex(([, g]) => g.id === f.id) === i);
  const ids = new Set(targets.map(([, f]) => f.id));
  const start = files.find((f) => !ids.has(f.id)) ?? files[0];
  // First opens of Sessions sized between the P50 and the P99 file, each opened once.
  const lo = Math.floor(files.length / 2);
  const hi = Math.floor((files.length * 99) / 100);
  const spread = [];
  for (let k = 0; k < SPREAD_N && hi > lo; k++) {
    const f = files[lo + Math.floor(((hi - lo) * k) / SPREAD_N)];
    if (!ids.has(f.id) && f.id !== start.id && !spread.some((g) => g.id === f.id)) spread.push(f);
  }
  // The daemon's resident memory as the opens go: does it fall again once the big Session is left?
  const rssMB = () =>
    Math.round(Number(execFileSync("ps", ["-o", "rss=", "-p", String(d.pid)], { encoding: "utf8" })) / 1024);
  const rss = { start: rssMB() };
  const page = await openPage(d, start.id);
  const runs = [];
  for (let round = 0; round < 5; round++) {
    for (const [tag, f] of targets) runs.push({ tag, round, size: f.size, ...(await openOnce(page, f.id)) });
  }
  rss.afterTiers = rssMB();
  for (const f of spread) runs.push({ tag: "spread", round: 0, size: f.size, ...(await openOnce(page, f.id)) });
  rss.afterSpread = rssMB();
  await delay(5000);
  rss.settled = rssMB();
  await page.context().close();
  // A first open has to have read the Session itself; a repeat may be served from the page's cache.
  const ok = runs.filter((r) => !r.err && r.shown && (r.round > 0 || r.reads > 0));
  const out = {};
  for (const [tag, f] of targets) {
    const mine = ok.filter((r) => r.tag === tag);
    out[tag] = {
      sizeMB: +(f.size / 1048576).toFixed(1),
      firstMs: mine.find((r) => r.round === 0)?.ms ?? null,
      first: mine.find((r) => r.round === 0)?.stages ?? null,
      repeat: mine.filter((r) => r.round > 0).map((r) => r.ms),
      repeatFromCache: mine.filter((r) => r.round > 0 && r.reads === 0).length,
    };
  }
  const sp = ok.filter((r) => r.tag === "spread");
  const stageCol = (k) => sp.map((r) => r.stages?.[k] ?? null);
  out.spread = {
    n: sp.length,
    sizeMB: [spread[0], spread.at(-1)].map((f) => (f ? +(f.size / 1048576).toFixed(1) : null)),
    total: sp.map((r) => r.ms),
    openToRequest: stageCol("openToRequest"),
    requestToHeaders: stageCol("requestToHeaders"),
    headersToBody: stageCol("headersToBody"),
    bodyToContent: stageCol("bodyToContent"),
  };
  out.failed = runs.length - ok.length;
  out.failures = runs
    .filter((r) => !ok.includes(r))
    .map((r) => r.tag + " 第 " + (r.round + 1) + " 次：" + (r.why ?? "首次打开没有读取"));
  out.tiers = targets.map(([tag]) => tag);
  out.rssMB = rss;
  return out;
}

const SPREAD_N = 12;

/** Opens a Session on the loaded page and times it to the page's `content` signal, split at its reads. */
function openOnce(page, sessionId) {
  return page.evaluate(async (id) => {
    const P = window.__perf;
    const t0 = performance.timeOrigin + performance.now();
    // Requests from this open on, by position: the clock steps in whole ms, so a time can tie with t0.
    const n0 = P.rpc.length;
    const a0 = P.app.length;
    window.codeckPage.open(id, []);
    for (;;) {
      const hit = P.app.slice(a0).find((m) => m.type === "content" && m.sessionId === id);
      if (hit) {
        const root = document.querySelector('[data-testid="transcript-page"]');
        const err = root?.querySelector('[data-testid="transcript-error"]') != null;
        const shown = [...(root?.querySelectorAll("[data-scope] *") ?? [])].some((el) => {
          const r = el.getBoundingClientRect();
          return r.height > 0 && r.top < window.innerHeight && r.bottom > 0 && el.textContent.trim() !== "";
        });
        // The reads this open made of the Session, once their bodies are in (an error can come with a 200).
        const read = P.rpc.slice(n0).filter((x) => x.sid === id && x.method?.startsWith("get_transcript"));
        const late = () => performance.timeOrigin + performance.now() - t0 > 30_000;
        while (read.some((x) => x.body == null) && !late()) await new Promise((r) => setTimeout(r, 5));
        if (read.some((x) => x.body == null))
          return { ms: null, err: true, shown: false, reads: read.length, why: "读取 30 s 未完成" };
        const failed = read.some((x) => x.status !== 200 || x.error);
        const why = err
          ? "页面显示错误"
          : failed
            ? "读取失败 " + read.map((x) => x.method + " " + x.status + (x.error ? " error" : "")).join("、")
            : !shown
              ? "视口里没有内容"
              : read.length === 0
                ? "首次打开没有读取；打开后的请求：" +
                  (P.rpc
                    .slice(n0)
                    .map((x) => x.method + "(" + String(x.sid).slice(0, 8) + ")")
                    .join("、") || "无")
                : undefined;
        // Split at the first read: the body is read beside the page, so `bodyToContent` holds parsing,
        // rendering and the page's two frames before it signals.
        const first = read[0];
        const last = read.at(-1);
        const stages = first && {
          openToRequest: first.start - t0,
          requestToHeaders: first.headers - first.start,
          headersToBody: first.body - first.headers,
          bodyToContent: hit.t - last.body,
          reads: read.length,
        };
        return { ms: hit.t - t0, err: err || failed, shown, reads: read.length, why, stages };
      }
      if (performance.timeOrigin + performance.now() - t0 > 30_000)
        return { ms: null, err: true, shown: false, why: "30 s 内没有 content 信号" };
      await new Promise((r) => setTimeout(r, 5));
    }
  }, sessionId);
}

async function followScenario(d, file, label) {
  const target = followTarget(file);
  const page = await openPage(d, target.id);
  await scrollToEnd(page);
  await page.evaluate(() => (window.__perf.watch = true));
  const clock = await calibrate(page);
  const waitPaint = (marker, ms) =>
    page
      .waitForFunction((m) => window.__perf.paint[m] != null, marker, { timeout: ms })
      .then(() => true)
      .catch(() => false);
  // One sample first: the marker has to show up in the viewport at all.
  const probe = nextMarker();
  appendTurn(target, probe);
  if (!(await waitPaint(probe, 15_000)) || !(await perf(page)).visible[probe])
    throw new Error("追加的内容没有出现在视口里（" + label + "）");
  await settled(page, 1200);

  const idle = [];
  for (let i = 0; i < 30; i++) {
    const marker = nextMarker();
    const w = appendTurn(target, marker);
    const painted = await waitPaint(marker, 5000);
    idle.push({ marker, write: w.t1 + clock.offset, painted });
    await settled(page, 1200);
  }
  // Continuous writes: 8 groups of 8 at each gap.
  const runBursts = async (gap) => {
    const bursts = [];
    for (let g = 0; g < 8; g++) {
      const group = [];
      for (let k = 0; k < 8; k++) {
        const marker = nextMarker();
        const w = appendTurn(target, marker);
        group.push({ marker, write: w.t1 + clock.offset });
        await delay(gap);
      }
      for (const s of group)
        s.painted = await waitPaint(s.marker, Math.max(1, 5000 - (nodeNow() + clock.offset - s.write)));
      bursts.push(group);
      await settled(page, 3000);
    }
    return bursts;
  };
  const burstsByGap = { 250: await runBursts(250), 100: await runBursts(100) };
  const P = await perf(page);
  const clockEnd = await calibrate(page);
  await page.context().close();

  // The successful Transcript read of this Session that first carried the marker.
  const rpcWith = (marker) =>
    P.rpc.find(
      (r) =>
        r.markers?.includes(marker) &&
        !r.error &&
        r.status === 200 &&
        r.sid === target.sessionId &&
        r.method?.startsWith("get_transcript"),
    );
  const idleRows = idle.map((s) => {
    const painted = s.painted && P.visible[s.marker] ? P.paint[s.marker] : null;
    const paint = painted != null && painted - s.write <= 5000 ? painted : null;
    const r = rpcWith(s.marker);
    // Stages only for an unambiguous chain: exactly one event for this Session before the read, and the
    // read is this Session's first Transcript request after it. The split is at the response headers
    // (on the page's own path); the body is read beside it and is not used to split.
    const evs = r
      ? P.ws.filter(
          (w) =>
            w.event === "sessions-changed-event" &&
            w.changed?.includes(target.sessionId) &&
            w.t >= s.write &&
            w.t <= r.start,
        )
      : [];
    const firstRead =
      evs.length === 1 &&
      P.rpc.find((x) => x.sid === target.sessionId && x.method?.startsWith("get_transcript") && x.start >= evs[0].t) ===
        r;
    // A reconnect (`hello`) refetches on its own: such a sample gets no stages.
    const reconnect = P.ws.some((w) => w.event === "hello" && w.t >= s.write && w.t <= (paint ?? Infinity));
    const clean = paint != null && firstRead && !reconnect && P.dom[s.marker] >= r.headers;
    const ev = evs[0];
    return {
      total: paint == null ? null : paint - s.write,
      writeToEvent: clean ? ev.t - s.write : null,
      eventToRequest: clean ? r.start - ev.t : null,
      requestToHeaders: clean ? r.headers - r.start : null,
      headersToDom: clean ? P.dom[s.marker] - r.headers : null,
      domToPaint: clean ? paint - P.dom[s.marker] : null,
    };
  });
  const col = (rows, k) => rows.map((r) => r[k]);
  const missed = (rows) => rows.filter((r) => r.total == null).length;
  const burstSummary = (bursts, gap) => {
    const rows = bursts.map((g) =>
      g.map((s) => {
        const paint = s.painted && P.visible[s.marker] ? P.paint[s.marker] : null;
        const r = rpcWith(s.marker);
        // Painted within 5 s of the write, or missed.
        const total = paint == null || paint - s.write > 5000 ? null : paint - s.write;
        return { total, toHeaders: r ? r.headers - s.write : null };
      }),
    );
    const flat = rows.flat();
    // More than 10% missed makes a mode's quantiles meaningless (plan v3).
    if (missed(flat) > flat.length / 10)
      throw new Error("follow " + label + " 间隔 " + gap + " ms 的连续写入漏样超过 10%：" + missed(flat));
    return {
      gapMs: gap,
      n: flat.length,
      missed: missed(flat),
      total: col(flat, "total"),
      writeToHeaders: col(flat, "toHeaders"),
      groups: rows.map((g) => g.map((r) => (r.total == null ? null : Math.round(r.total)))),
    };
  };
  if (missed(idleRows) > idleRows.length / 10)
    throw new Error("follow " + label + " 空闲写入漏样超过 10%：" + missed(idleRows));
  return {
    session: { sizeMB: +(file.size / 1048576).toFixed(1) },
    clock: { offsetMs: clock.offset, errorMs: clock.error, driftMs: clockEnd.offset - clock.offset },
    idle: {
      n: idle.length,
      missed: idleRows.filter((r) => r.total == null).length,
      attributed: idleRows.filter((r) => r.writeToEvent != null).length,
      total: col(idleRows, "total"),
      writeToEvent: col(idleRows, "writeToEvent"),
      eventToRequest: col(idleRows, "eventToRequest"),
      requestToHeaders: col(idleRows, "requestToHeaders"),
      headersToDom: col(idleRows, "headersToDom"),
      domToPaint: col(idleRows, "domToPaint"),
    },
    burst: burstSummary(burstsByGap[250], 250),
    burst100: burstSummary(burstsByGap[100], 100),
  };
}

/** CPU time (s) per process and RSS (KB) of the given process trees, from one ps snapshot. */
function sample(roots) {
  const rows = execFileSync("ps", ["-A", "-o", "pid=,ppid=,time=,rss="], { encoding: "utf8" })
    .trim()
    .split("\n")
    .map((l) => l.trim().split(/\s+/));
  const kids = new Map();
  const info = new Map();
  for (const [pid, ppid, time, rss] of rows) {
    const parts = time.split(":").map(Number);
    const secs = parts.reduce((acc, x) => acc * 60 + x, 0);
    info.set(+pid, { secs, rss: +rss });
    if (!kids.has(+ppid)) kids.set(+ppid, []);
    kids.get(+ppid).push(+pid);
  }
  const out = {};
  for (const [name, { root }] of Object.entries(roots)) {
    const secs = new Map();
    let rss = 0;
    const stack = [root];
    while (stack.length) {
      const p = stack.pop();
      const i = info.get(p);
      if (i) {
        secs.set(p, i.secs);
        rss += i.rss;
      }
      stack.push(...(kids.get(p) ?? []));
    }
    out[name] = { secs, rss };
  }
  return out;
}

/** CPU seconds a tree used between two samples, per process (a process that ended loses this interval). */
const cpuBetween = (a, b) => [...b.secs].reduce((s, [pid, t]) => s + t - (a.secs.get(pid) ?? 0), 0);

async function costScenario(d, file) {
  const target = followTarget(file);
  const page = await openPage(d, target.id);
  await page.evaluate(() => (window.__perf.scan = false));
  await scrollToEnd(page);
  await settled(page, 2000);
  // The browser Playwright started: the child of this process that is not a daemon.
  const daemonTree = new Set([...daemons].flatMap((x) => [x.pid, ...descendants(x.pid)]));
  const commandOf = (p) => {
    try {
      return execFileSync("ps", ["-o", "command=", "-p", String(p)], { encoding: "utf8" });
    } catch {
      return ""; // already gone
    }
  };
  const browserPid = descendants(process.pid).find((p) => !daemonTree.has(p) && /webkit|pw_run/i.test(commandOf(p)));
  if (!browserPid) throw new Error("找不到 WebKit 进程");
  const roots = () => ({
    daemon: { root: d.pid },
    webkit: { root: browserPid },
  });
  const windowRun = async (writing) => {
    const t0 = nodeNow();
    const pageT0 = await page.evaluate(() => performance.timeOrigin + performance.now());
    let prev = sample(roots());
    const cpu = { daemon: 0, webkit: 0 };
    let peak = { daemon: prev.daemon.rss, webkit: prev.webkit.rss };
    let next = t0;
    while (nodeNow() - t0 < 60_000) {
      if (writing && nodeNow() >= next) {
        appendTurn(target, "perfcost-" + ++markerSeq);
        next += 300;
      }
      const s = sample(roots());
      for (const k of ["daemon", "webkit"]) cpu[k] += cpuBetween(prev[k], s[k]);
      prev = s;
      peak = { daemon: Math.max(peak.daemon, s.daemon.rss), webkit: Math.max(peak.webkit, s.webkit.rss) };
      await delay(writing ? Math.max(0, Math.min(300, next - nodeNow())) : 1000);
    }
    const last = sample(roots());
    for (const k of ["daemon", "webkit"]) cpu[k] += cpuBetween(prev[k], last[k]);
    const wall = (nodeNow() - t0) / 1000;
    const P = await perf(page);
    const inWin = (t) => t >= pageT0 && t <= pageT0 + wall * 1000;
    const rpcBytes = await page.evaluate(
      ([a, b]) =>
        performance
          .getEntriesByType("resource")
          .filter((e) => e.name.endsWith("/v1/rpc") && performance.timeOrigin + e.startTime >= a)
          .filter((e) => performance.timeOrigin + e.startTime <= b)
          .reduce((s, e) => ({ encoded: s.encoded + e.encodedBodySize, decoded: s.decoded + e.decodedBodySize }), {
            encoded: 0,
            decoded: 0,
          }),
      [pageT0, pageT0 + wall * 1000],
    );
    const count = (xs, key) => xs.reduce((m, x) => ((m[x[key] ?? "?"] = (m[x[key] ?? "?"] ?? 0) + 1), m), {});
    return {
      seconds: +wall.toFixed(1),
      cpuPct: {
        daemon: +((100 * cpu.daemon) / wall).toFixed(1),
        webkit: +((100 * cpu.webkit) / wall).toFixed(1),
      },
      peakRssMB: { daemon: Math.round(peak.daemon / 1024), webkit: Math.round(peak.webkit / 1024) },
      events: count(
        P.ws.filter((w) => inWin(w.t)),
        "event",
      ),
      // UTF-8 bytes of the frames the page received; RPC bodies are not read here (probes off).
      wsBytes: P.ws.filter((w) => inWin(w.t)).reduce((s, w) => s + w.bytes, 0),
      // Response bodies of the window's RPCs: as sent (gzip) and as decoded.
      rpcBytes,
      rpc: count(
        P.rpc.filter((r) => inWin(r.start)),
        "method",
      ),
    };
  };
  const writing = await windowRun(true);
  await settled(page, 2000);
  const idleWin = await windowRun(false);
  await page.context().close();
  // Outside the windows: what one whole Session list, and the summary of one changed Session, move over the wire.
  const listBody = JSON.stringify({ method: "list_sessions", args: LIST_QUERY });
  const oneBody = JSON.stringify({ method: "get_session_summaries", args: { sessionIds: [target.sessionId] } });
  const curl = (body, compressed) => {
    const hdr = path.join(priv, "list.headers");
    const out = path.join(priv, "list.body");
    const size = execFileSync(
      "curl",
      [
        "-s",
        ...(compressed ? ["--compressed"] : []),
        "-D",
        hdr,
        "-o",
        out,
        "-w",
        "%{size_download}",
        "-X",
        "POST",
        "-H",
        "content-type: application/json",
        "--data",
        body,
        d.base + "/v1/rpc",
      ],
      { encoding: "utf8" },
    );
    const headers = execFileSync("cat", [hdr], { encoding: "utf8" });
    return {
      wireBytes: +size,
      bodyBytes: lstatSync(out).size,
      encoding: /content-encoding:\s*(\S+)/i.exec(headers)?.[1] ?? "identity",
    };
  };
  return {
    writing,
    idle: idleWin,
    listSessions: { compressed: curl(listBody, true), plain: curl(listBody, false) },
    oneSummary: { compressed: curl(oneBody, true), plain: curl(oneBody, false) },
  };
}

// ----------------------------------------------------------------------------------------- main
async function main() {
  console.log("私有目录：" + privReal);
  if (opts.build) {
    execFileSync("cargo", ["build", "--release", "-p", "codeck-host"], {
      cwd: repo,
      stdio: "inherit",
      env: { ...process.env, CARGO_TARGET_DIR: TARGET_DIR },
    });
    execFileSync("pnpm", ["build:web"], { cwd: repo, stdio: "inherit" });
  }
  const src = opts.cloneReal
    ? path.join(homedir(), ".claude/projects")
    : opts.data
      ? path.resolve(opts.data)
      : path.join(repo, "crates/codeck-core/tests/fixtures/basic");
  const clone = (from, to) => {
    try {
      execFileSync("cp", ["-cR", from, to]);
      results.meta.copy = "APFS clone";
    } catch {
      // A failed clone may have left part of the target: start the plain copy from nothing.
      rmSync(to, { recursive: true, force: true });
      execFileSync("cp", ["-R", from, to]);
      results.meta.copy = "plain copy";
    }
  };
  if (opts.cloneReal) {
    mkdirSync(dataDir);
    clone(src, path.join(dataDir, "projects"));
  } else clone(src, dataDir);
  writeStubs();
  startGuard();

  const files = mainFiles();
  if (!files.length) throw new Error("私有副本里没有主 Transcript 文件");
  const total = files.reduce((s, f) => s + f.size, 0);
  results.meta = {
    ...results.meta,
    source: opts.cloneReal ? "clone of ~/.claude/projects" : opts.data ? "copy of --data" : "fixture basic",
    files: files.length,
    totalMB: Math.round(total / 1048576),
  };
  console.log("数据：" + results.meta.source + "，" + files.length + " 个主文件，" + results.meta.totalMB + " MB");

  const d = await startDaemon(path.join(priv, "state"));
  // claude (plan usage) and haa run only through local methods: the Host must refuse them here.
  for (const [method, args] of [
    ["get_plan_usage", { refresh: true }],
    ["haa_watch", { on: true, id: 1 }],
  ]) {
    const refused = await rpc(d, method, args).then(
      () => false,
      (e) => e.message.includes("只供桌面应用使用"),
    );
    if (!refused) throw new Error("Host 经 HTTP 没有按本地方法拒绝 " + method);
  }
  results.meta.localMethodsRefused = ["get_plan_usage", "haa_watch"];
  console.log("daemon 就绪：pid " + d.pid + "，端口 " + d.port + "，health " + f1(d.healthAt) + " ms");
  const rebuild = await rebuildTimeline(d, files);
  if (opts.scenarios.includes("rebuild")) {
    results.scenarios.rebuild = rebuild;
    console.log("\n[rebuild] 从空状态启动（从 spawn 计时）");
    console.log(
      "  health " +
        f1(rebuild.healthMs) +
        " ms；全文索引完成 " +
        f1(rebuild.textReadyMs) +
        " ms；各阶段首次出现 " +
        JSON.stringify(Object.fromEntries(Object.entries(rebuild.phasesMs).map(([k, v]) => [k, Math.round(v)]))),
    );
    console.log(
      "  首个非空列表 " +
        f1(rebuild.firstNonEmptyListMs) +
        " ms；列表达到最终快照 " +
        f1(rebuild.finalListReachedMs) +
        " ms（" +
        rebuild.finalCount +
        " 个，每 1 s 轮询）",
    );
    console.log(
      "  最新 Session 进入列表 " +
        f1(rebuild.newestListedMs) +
        " ms，最新 10 个 " +
        f1(rebuild.newest10ListedMs) +
        " ms" +
        (rebuild.newestNotPolled ? "（" + rebuild.newestNotPolled + " 个不在按 mtime 取的候选里，没测到）" : "") +
        "；客户端看到最新 1 个 " +
        f1(rebuild.clientNewestMs) +
        " ms，最新 10 个 " +
        f1(rebuild.clientNewest10Ms) +
        " ms；首个 sessions-changed 事件 " +
        f1(rebuild.firstSessionsChangedMs) +
        " ms（共 " +
        rebuild.sessionsChanged +
        " 个）",
    );
  }
  const byPct = (p) => files[Math.min(files.length - 1, Math.floor((files.length * p) / 100))];

  if (opts.scenarios.includes("open")) {
    const o = await openScenario(d, files);
    results.scenarios.open = o;
    if (o.skipped) console.log("\n[open] " + o.skipped);
    else {
      console.log("\n[open] codeckPage.open 到页面的 content 信号（同一文件的档位只算一次）");
      for (const tag of o.tiers)
        console.log(
          "  " +
            tag +
            " (" +
            o[tag].sizeMB +
            " MB)：首次 " +
            f1(o[tag].firstMs) +
            " ms；重复 " +
            stat(o[tag].repeat) +
            "，其中 " +
            o[tag].repeatFromCache +
            " 次没有再读",
        );
      const s = o.spread;
      console.log(
        "  首次打开 " + s.n + " 个不同的 Session（" + s.sizeMB[0] + "–" + s.sizeMB[1] + " MB）：" + stat(s.total),
      );
      for (const k of ["openToRequest", "requestToHeaders", "headersToBody", "bodyToContent"])
        console.log("    " + k + " " + stat(s[k]));
      console.log(
        "  daemon 常驻内存（MB）：开始 " +
          o.rssMB.start +
          "，三档后 " +
          o.rssMB.afterTiers +
          "，再开 " +
          s.n +
          " 个后 " +
          o.rssMB.afterSpread +
          "，5 s 后 " +
          o.rssMB.settled,
      );
      if (o.failed) console.log("  失败 " + o.failed + " 次：" + o.failures.join("；"));
    }
  }
  if (opts.scenarios.includes("follow")) {
    results.scenarios.follow = {};
    for (const [tag, f] of [
      ["p50", byPct(50)],
      ["p99", byPct(99)],
    ]) {
      const r = await followScenario(d, f, tag);
      results.scenarios.follow[tag] = r;
      console.log(
        "\n[follow " +
          tag +
          " (" +
          r.session.sizeMB +
          " MB)] 时钟偏移误差 ±" +
          f1(r.clock.errorMs) +
          " ms，漂移 " +
          f1(r.clock.driftMs) +
          " ms",
      );
      console.log(
        "  空闲 写入→绘制 " + stat(r.idle.total) + "，漏样 " + r.idle.missed + "，可分段 " + r.idle.attributed,
      );
      for (const k of ["writeToEvent", "eventToRequest", "requestToHeaders", "headersToDom", "domToPaint"])
        console.log("    " + k + " " + stat(r.idle[k]));
      for (const b of [r.burst, r.burst100]) {
        console.log("  连续（8 组 × 8 次，间隔 " + b.gapMs + " ms）写入→绘制 " + stat(b.total) + "，漏样 " + b.missed);
        console.log("    写入→含该 marker 的响应头 " + stat(b.writeToHeaders));
        console.log("    各组 " + JSON.stringify(b.groups));
      }
    }
  }
  if (opts.scenarios.includes("cost")) {
    const c = await costScenario(d, byPct(50));
    results.scenarios.cost = c;
    console.log("\n[cost] 开着 P50 Session");
    for (const [k, w] of [
      ["写入窗口（每 300 ms 一次）", c.writing],
      ["空闲窗口", c.idle],
    ])
      console.log(
        "  " +
          k +
          " " +
          w.seconds +
          " s：CPU daemon " +
          w.cpuPct.daemon +
          "%，WebKit " +
          w.cpuPct.webkit +
          "%；峰值 RSS daemon " +
          w.peakRssMB.daemon +
          " MB，WebKit " +
          w.peakRssMB.webkit +
          " MB；事件 " +
          JSON.stringify(w.events) +
          "（" +
          Math.round(w.wsBytes / 1024) +
          " KB）；RPC " +
          JSON.stringify(w.rpc) +
          "（响应体线上 " +
          Math.round(w.rpcBytes.encoded / 1024) +
          " KB，解压后 " +
          Math.round(w.rpcBytes.decoded / 1024) +
          " KB）",
      );
    for (const [name, l] of [
      ["list_sessions", c.listSessions],
      ["get_session_summaries（1 个）", c.oneSummary],
    ])
      console.log(
        "  " +
          name +
          "：解压后 " +
          (l.compressed.bodyBytes / 1024).toFixed(1) +
          " KB，线上 " +
          (l.compressed.wireBytes / 1024).toFixed(1) +
          " KB（" +
          l.compressed.encoding +
          "）；不压缩 " +
          (l.plain.wireBytes / 1024).toFixed(1) +
          " KB",
      );
  }

  // Warm start: the same state again, index already built.
  await stopDaemon(d);
  const warm = await startDaemon(path.join(priv, "state"));
  let firstList = null;
  for (let i = 0; i < 300 && firstList == null; i++) {
    if ((await rpc(warm, "list_sessions", LIST_QUERY)).length > 0) firstList = nodeNow() - warm.t0;
    else await delay(20);
  }
  results.scenarios.warmStart = { healthMs: warm.healthAt, firstNonEmptyListMs: firstList };
  console.log(
    "\n[warm start] 已有索引重启：health " +
      f1(warm.healthAt) +
      " ms，首个非空列表 " +
      f1(firstList) +
      " ms（从 spawn 计时）",
  );
  await stopDaemon(warm);

  const calls = existsSync(stubLog)
    ? execFileSync("sort", ["-u", stubLog], { encoding: "utf8" }).trim().split("\n")
    : [];
  results.meta.stubCalls = calls;
  console.log("\n桩的调用：" + (calls.length ? calls.join("；") : "无"));
  // The ccrpc each Host actually started, from its own log: it has to be the stub.
  let started = [];
  try {
    started = execFileSync("grep", ["-rhoIE", "start ccrpc=\\S+", path.join(priv, "state", "logs")], {
      encoding: "utf8",
    })
      .trim()
      .split("\n")
      .filter(Boolean);
  } catch (e) {
    // Exit 1: the Host logged no start, nothing to check. Anything else is a failure to read the logs.
    if (e.status !== 1) throw e;
  }
  const stray = started.filter((l) => !l.includes(stubDir) && !l.includes(realpathSync(stubDir)));
  if (stray.length) throw new Error("Host 起的 ccrpc 不是桩：" + stray.join("；"));
  console.log("Host 日志里的 ccrpc：" + (started.length ? [...new Set(started)].join("；") : "未记录"));
  // A new file only (`wx`): never through an existing file or link.
  if (opts.json) writeFileSync(opts.json, JSON.stringify(results, null, 2), { flag: "wx" });
}

try {
  await main();
} catch (e) {
  // After a signal the step in flight fails as its browser closes: that is the stop, not a failure.
  if (!stopping) {
    console.error("失败：" + (e?.message ?? e));
    process.exitCode = 1;
  }
} finally {
  await cleanup();
  const left = (() => {
    try {
      // By name: the processes may carry /var/… while realpath gives /private/var/….
      return execFileSync("pgrep", ["-fl", path.basename(priv)], { encoding: "utf8" }).trim();
    } catch {
      return "";
    }
  })();
  if (left) {
    console.error("仍有进程引用私有目录：" + left);
    process.exitCode = 1;
  }
}
