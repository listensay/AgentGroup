import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

// Run inside Windows with Node.js 22.13+ and the companion PowerShell monitor.
// Launch the published app with WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9223.
const args = process.argv.slice(2);
const option = (name, fallback) => args.find((arg) => arg.startsWith(name + "="))?.slice(name.length + 1) ?? fallback;
const root = option("--root", "C:\\AgentGroup-issue1");
const debugUrl = option("--debug-url", "http://127.0.0.1:9223");
const monitorUrl = option("--monitor-url", "http://127.0.0.1:9224");
const fixtureId = "issue1-windows-git";
const repo = join(root, "repo");
const settleMs = Number(option("--settle-ms", "5000"));

function git(...command) {
  const result = spawnSync("git", ["-C", repo, ...command], { encoding: "utf8", windowsHide: true });
  if (result.error) throw result.error;
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
}

async function setup() {
  assert.equal(process.platform, "win32", "Run the fixture setup inside Windows");
  mkdirSync(repo, { recursive: true });
  git("init", "--initial-branch=main");
  git("config", "user.name", "Issue 1 Test");
  git("config", "user.email", "issue1@example.invalid");
  git("config", "core.autocrlf", "false");
  const existing = spawnSync("git", ["-C", repo, "rev-parse", "--verify", "HEAD"], { windowsHide: true });
  if (existing.status !== 0) {
    writeFileSync(join(repo, "sample.js"), "export const value = 1;\n");
    git("add", "sample.js");
    git("commit", "-m", "Initial test fixture");
  }
  writeFileSync(join(repo, "sample.js"), "export const value = 2;\n");
  writeFileSync(join(repo, "untracked.js"), "export const added = true;\n");
  const { DatabaseSync, backup } = await import("node:sqlite");
  const dbPath = option("--database", join(process.env.APPDATA, "com.agentgroup.app", "workspace.sqlite3"));
  const db = new DatabaseSync(dbPath);
  try {
    db.exec("PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;");
    const backupPath = join(root, "workspace-before-issue1-" + Date.now() + ".sqlite3");
    await backup(db, backupPath);
    db.exec("BEGIN IMMEDIATE");
    try {
      db.prepare("INSERT INTO projects(id,name,path) VALUES(?,?,?) ON CONFLICT(id) DO NOTHING")
        .run(fixtureId, "Windows issue 1", repo);
      db.prepare("INSERT INTO chat_groups(id,project_id,name,topic) VALUES(?,?,?,?) ON CONFLICT(id) DO NOTHING")
        .run(fixtureId, fixtureId, "Git console reproduction", "Windows Git console reproduction");
      db.prepare("INSERT INTO messages(id,group_id,text) VALUES(?,?,?) ON CONFLICT(id) DO NOTHING")
        .run(fixtureId, fixtureId, "Windows Git console reproduction");
      db.prepare("UPDATE preferences SET selected=? WHERE id=1").run(fixtureId);
      db.exec("COMMIT");
    } catch (error) {
      db.exec("ROLLBACK");
      throw error;
    }
    console.log("Fixture:", repo, "Backup:", backupPath);
  } finally { db.close(); }
}

async function json(url) {
  const response = await fetch(url, { signal: AbortSignal.timeout(10000) });
  assert.equal(response.status, 200, url);
  return response.json();
}

class Cdp {
  sequence = 0;
  pending = new Map();
  constructor(socket) {
    this.socket = socket;
    socket.addEventListener("message", ({ data }) => {
      const message = JSON.parse(data);
      const entry = this.pending.get(message.id);
      if (!entry) return;
      this.pending.delete(message.id);
      clearTimeout(entry.timeout);
      if (message.error) entry.reject(new Error(JSON.stringify(message.error)));
      else entry.resolve(message.result);
    });
    socket.addEventListener("close", () => {
      for (const entry of this.pending.values()) {
        clearTimeout(entry.timeout);
        entry.reject(new Error("WebView2 debugging connection closed"));
      }
      this.pending.clear();
    });
  }
  send(method, params = {}) {
    const id = ++this.sequence;
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error("CDP timeout: " + method));
      }, 90000);
      this.pending.set(id, { resolve, reject, timeout });
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }
  async evaluate(expression) {
    const result = await this.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
    return result.result.value;
  }
}

async function connect() {
  const pages = await json(debugUrl + "/json/list");
  const page = pages.find((item) => item.type === "page" && item.url.includes("tauri.localhost"));
  assert.ok(page, "AgentGroup WebView2 page is unavailable");
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("WebSocket connection timeout")), 10000);
    socket.addEventListener("open", () => { clearTimeout(timeout); resolve(); }, { once: true });
    socket.addEventListener("error", () => { clearTimeout(timeout); reject(new Error("WebSocket connection failed")); }, { once: true });
  });
  return new Cdp(socket);
}

async function waitFor(cdp, expression) {
  for (let i = 0; i < 1200; i++) {
    if (await cdp.evaluate(expression)) return;
    await delay(100);
    if (i > 0 && i % 200 === 0) console.log("Waiting for Git/UI completion...");
  }
  throw new Error("Timed out waiting for " + expression);
}

function summarize(name, events) {
  const starts = events.filter((event) => event.Kind === "process-start" && event.Title === "git.exe");
  const shows = events.filter((event) => event.Kind === "window-show" && event.Visible);
  const summary = {
    phase: name, gitStarts: starts.length, visibleConsoleShows: shows.length,
    gitParentIds: [...new Set(starts.map((event) => event.ParentProcessId))],
    windows: shows.slice(0, 5).map(({ ClassName, Title, ProcessId }) => ({ ClassName, Title, ProcessId })),
  };
  console.log(JSON.stringify(summary));
  return summary;
}

async function observe() {
  const cdp = await connect();
  try {
    if (!args.includes("--startup")) await json(monitorUrl + "/clear");
    await waitFor(cdp, '!!document.querySelector(\'section[aria-label="Git 变更"]\')');
    if (args.includes("--startup")) {
      await waitFor(cdp, 'document.querySelector(\'section[aria-label="Git 变更"]\').innerText.includes("untracked.js")');
    } else {
      await cdp.evaluate('document.querySelector(\'button[aria-label="刷新 Git 变更"]\').click()');
    }
    await delay(settleMs);
    const startup = summarize(args.includes("--startup") ? "startup" : "manual-refresh", (await json(monitorUrl + "/snapshot")).events);
    const panel = await cdp.evaluate('document.querySelector(\'section[aria-label="Git 变更"]\').innerText');
    assert.ok(panel.includes("main"), "Fixture branch missing from Git panel");
    assert.ok(panel.includes("sample.js"), "Modified file missing from Git panel");
    assert.ok(panel.includes("untracked.js"), "Untracked file missing from Git panel");
    console.log("Git panel:", JSON.stringify(panel));
    await delay(1000);

    await json(monitorUrl + "/clear");
    await json(monitorUrl + "/blur");
    await delay(300);
    assert.equal((await json(monitorUrl + "/focus")).ok, true, "Unable to focus AgentGroup");
    await delay(settleMs);
    const focus = summarize("focus", (await json(monitorUrl + "/snapshot")).events);

    await json(monitorUrl + "/clear");
    const marker = "Issue 1 message " + Date.now();
    await cdp.evaluate('(() => { const input = document.querySelector(\'textarea[placeholder="发送消息"]\'); if (!input) throw Error("Composer missing"); input.focus(); Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set.call(input, ' + JSON.stringify(marker) + '); input.dispatchEvent(new Event("input", { bubbles: true })); })()');
    await cdp.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
    await cdp.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
    await waitFor(cdp, "document.body.innerText.includes(" + JSON.stringify(marker) + ")");
    await delay(settleMs);
    const message = summarize("message", (await json(monitorUrl + "/snapshot")).events);

    await delay(1000);
    await json(monitorUrl + "/clear");
    await delay(settleMs);
    summarize("idle", (await json(monitorUrl + "/snapshot")).events);
    for (const phase of [startup, focus, message]) {
      assert.ok(phase.gitStarts > 0, "No Git process observed during " + phase.phase);
      if (args.includes("--expect-hidden")) assert.equal(phase.visibleConsoleShows, 0, "Visible console during " + phase.phase);
    }
    const reproduced = [startup, focus, message].some((phase) => phase.visibleConsoleShows > 0);
    console.log(reproduced ? "REPRODUCED: Windows Git console windows are visible." : "NO VISIBLE CONSOLES OBSERVED");
    if (!args.includes("--expect-hidden")) assert.ok(reproduced, "The visible-console issue was not reproduced");
  } finally { cdp.socket.close(); }
}

if (args.includes("--setup")) await setup();
else await observe();
