import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { chromium } from "playwright";
import { preview } from "vite";

let server;
let browser;

before(async () => {
  server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  browser = await chromium.launch();
});

after(async () => {
  await browser?.close();
  await server?.close();
});

function mockDesktop({ paths, roundFileCount }) {
  const files = paths.map((path, index) => ({
    path, displayPath: path, absolutePath: `/repo/${path}`, status: "M",
    additions: 1, deletions: 1, binary: false, inRound: index < roundFileCount,
  }));
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    async invoke(command, args) {
      switch (command) {
        case "get_workspace":
          return {
            projects: [{ id: "project", name: "Project", path: "/repo", collapsed: false }],
            groups: [{ id: "group", projectId: "project", name: "Group", topic: "", draft: "", members: [], jobs: [] }],
            selected: "group", agents: {}, roles: [], messages: [], collaborations: [], imported: true,
          };
        case "get_project_git_changes":
          return { isRepo: true, branch: "main", roundFileCount, totalFileCount: files.length, files };
        case "get_project_git_diff":
          return { path: args.path, diff: `@@ -1 +1 @@\n-old\n+${args.scope}: ${args.path}\n` };
        case "plugin:opener|open_path":
          window.openedPath = args.path;
          throw new Error("Open failed");
        case "search_project_files":
          return [];
        case "check_app_update":
          return { currentVersion: "0.2.6", available: false };
      }
    },
  };
}

const nestedPaths = Array.from({ length: 9 }, (_, index) => `src/file ${index + 1}.ts`);

async function openChat(context, paths = nestedPaths, roundFileCount = paths.length) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  context.after(() => page.close());
  page.setDefaultTimeout(4000);
  page.on("pageerror", (error) => context.diagnostic(error.message));
  await page.addInitScript(mockDesktop, { paths, roundFileCount });
  await page.goto(server.resolvedUrls.local[0]);
  const panel = page.locator('section[aria-label="Git 变更"]');
  const files = panel.locator("[data-git-file]");
  if (paths.length) await files.first().waitFor();
  else await panel.getByText("工作区无变更", { exact: true }).waitFor();
  const list = panel.getByRole("list", { name: "变更文件列表" });
  return { page, panel, list, files, dialog: page.getByRole("dialog") };
}

test("one click opens the corresponding Diff without an inline preview and closing clears selection", async (context) => {
  const { panel, files, dialog } = await openChat(context);
  await files.nth(2).click();
  assert.equal(await panel.locator('[data-slot="git-inline-diff"]').count(), 0);
  await dialog.getByRole("heading", { name: "src/file 3.ts" }).waitFor();
  await dialog.getByText("round: src/file 3.ts").waitFor();
  assert.doesNotMatch(await panel.innerText(), /@@|round: src/);
  assert.equal(await panel.locator("[data-git-file].bg-accent").getAttribute("data-git-file"), "src/file 3.ts");
  await dialog.getByRole("button", { name: "关闭" }).click();
  assert.equal(await panel.locator("[data-git-file].bg-accent").count(), 0);
  await dialog.waitFor({ state: "detached" });
});

test("系统深色模式下评审两栏保持白底，语法与行内高亮保留代码原文", async (context) => {
  const { page, files, dialog } = await openChat(context);
  await page.emulateMedia({ colorScheme: "dark" });
  const before = '  const title = "<old>";';
  const after = '  const title = "<new>";';
  await page.evaluate((diff) => {
    const desktop = window.__TAURI_INTERNALS__;
    const invoke = desktop.invoke;
    desktop.invoke = async (command, args) => command === "get_project_git_diff"
      ? { path: args.path, diff }
      : invoke(command, args);
  }, `@@ -1 +1 @@\n-${before}\n+${after}`);
  await files.first().click();
  const added = dialog.locator('[data-kind="add"]');
  const removed = dialog.locator('[data-kind="del"]');
  await added.waitFor();
  const backgrounds = await dialog.locator('aside[aria-label="变更文件"]').evaluate((aside) =>
    [aside, aside.nextElementSibling].map((element) => getComputedStyle(element).backgroundColor));
  assert.deepEqual(backgrounds, ["rgb(255, 255, 255)", "rgb(255, 255, 255)"]);
  assert.equal(await removed.locator("mark").textContent(), "<old>");
  assert.equal(await added.locator("mark").textContent(), "<new>");
  assert.equal(await removed.locator("span.whitespace-pre").textContent(), `-${before}`);
  assert.equal(await added.locator("span.whitespace-pre").textContent(), `+${after}`);
  const color = (element) => getComputedStyle(element).color;
  assert.notEqual(await added.getByText("const", { exact: true }).evaluate(color), await added.getByText("title", { exact: true }).evaluate(color));
});

test("switching files clears open errors, copies the selected Diff and references its path in the draft", async (context) => {
  const { page, files, dialog } = await openChat(context);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await files.first().click();
  await dialog.getByRole("button", { name: "打开文件" }).click();
  await dialog.getByRole("alert").filter({ hasText: "无法打开文件" }).waitFor();
  assert.equal(await page.evaluate(() => window.openedPath), "/repo/src/file 1.ts");
  await dialog.getByText("file 2.ts", { exact: true }).click();
  await dialog.getByText("round: src/file 2.ts").waitFor();
  assert.equal(await dialog.getByRole("alert").count(), 0);
  assert.equal(await dialog.getByText("round: src/file 1.ts").count(), 0);
  await dialog.getByRole("button", { name: "复制 Diff" }).click();
  await dialog.getByText("已复制").waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), "@@ -1 +1 @@\n-old\n+round: src/file 2.ts\n");
  await dialog.getByRole("button", { name: "引用到对话" }).click();
  await dialog.waitFor({ state: "detached" });
  assert.equal(await page.locator("textarea").inputValue(), '#"src/file 2.ts" ');
});

for (const action of ["加载 Diff", "打开文件", "复制 Diff"]) {
  test(`切换文件后忽略上一文件的「${action}」结果`, async (context) => {
    const { page, files, dialog } = await openChat(context);
    await page.evaluate((action) => {
      const pending = new Promise((resolve) => { window.finishAction = resolve; });
      function delayResult() {
        window.actionPending = true;
        return pending;
      }
      const desktop = window.__TAURI_INTERNALS__;
      const invoke = desktop.invoke;
      desktop.invoke = async (command, args) => {
        if (command === "plugin:opener|open_path") await delayResult();
        if (action === "加载 Diff" && command === "get_project_git_diff" && args.path === "src/file 1.ts") {
          await delayResult();
        }
        return invoke(command, args);
      };
      navigator.clipboard.writeText = delayResult;
    }, action);
    await files.first().click();
    if (action !== "加载 Diff") await dialog.getByRole("button", { name: action }).click();
    await page.waitForFunction(() => window.actionPending);
    await dialog.getByText("file 2.ts", { exact: true }).click();
    await dialog.getByText("round: src/file 2.ts").waitFor();
    await page.evaluate(() => {
      window.finishAction();
      return new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
    });
    assert.match(await dialog.innerText(), /round: src\/file 2.ts/);
    assert.deepEqual(await dialog.getByText(/无法打开文件|已复制/).allTextContents(), []);
  });
}

async function assertListAtTop({ panel, list, files }, paths) {
  assert.equal(await panel.getByText(/展开全部|收起文件列表/).count(), 0);
  assert.deepEqual(await files.evaluateAll((rows) => rows.map((row) => row.dataset.gitFile)), paths);
  const layout = await list.evaluate((element) => {
    const bounds = element.getBoundingClientRect();
    const rows = [...element.querySelectorAll("[data-git-file]")].map((row) => row.getBoundingClientRect());
    return {
      scrollTop: element.scrollTop,
      overflow: getComputedStyle(element).overflowY,
      overflows: element.scrollHeight > element.clientHeight,
      visible: rows.filter((row) => row.bottom > bounds.top && row.top < bounds.bottom).length,
      fits: rows[0].top === bounds.top && rows[Math.min(3, rows.length) - 1].bottom === bounds.bottom,
      uniform: rows.every((row) => row.height === rows[0].height),
    };
  });
  assert.equal(layout.scrollTop, 0);
  assert.equal(layout.visible, Math.min(3, paths.length));
  assert.ok(layout.fits && layout.uniform, "列表应贴合完整的等高文件行");
  assert.equal(layout.overflows, paths.length > 3);
  if (paths.length <= 3) assert.notEqual(layout.overflow, "scroll");
}

async function scrollToLastDiff({ page, list, files, dialog }, path, scope) {
  await list.hover();
  const outerScrollTop = () => list.evaluate((element) => element.closest('[data-slot="scroll-area-viewport"]').scrollTop);
  const initialOuterScroll = await outerScrollTop();
  const distance = await list.evaluate((element) => element.scrollHeight - element.clientHeight);
  await page.mouse.wheel(0, distance);
  await page.waitForFunction((element) => element.scrollTop > 0 &&
    element.scrollTop + element.clientHeight === element.scrollHeight, await list.elementHandle());
  assert.equal(await outerScrollTop(), initialOuterScroll);
  await files.last().click();
  await dialog.getByRole("heading", { name: path, exact: true }).waitFor();
  await dialog.getByText(`+${scope}: ${path}`, { exact: true }).waitFor();
  assert.equal(await dialog.getByRole("listitem").count(), await files.count());
  await page.keyboard.press("Escape");
  await dialog.waitFor({ state: "detached" });
  assert.ok(await list.evaluate((element) => element.scrollTop > 0));
}

test("无变更时显示空状态，不保留文件列表或展开收起按钮", async (context) => {
  const { panel, list } = await openChat(context, []);
  assert.equal(await list.count(), 0);
  assert.equal(await panel.getByText(/展开全部|收起文件列表/).count(), 0);
});

for (const count of [1, 2, 3]) {
  test(`${count} 个文件按内容显示，无滚动条或展开收起按钮`, async (context) => {
    const paths = ["README.md", "src/index.ts", "package.json"].slice(0, count);
    await assertListAtTop(await openChat(context, paths), paths);
  });
}

for (const directory of ["", "src/"]) {
  test(`${directory ? "子目录" : "根目录"} 4 个文件只显示 3 行，滚动打开第 4 项 Diff`, async (context) => {
    const paths = Array.from({ length: 4 }, (_, index) => `${directory}file ${index + 1}.ts`);
    const chat = await openChat(context, paths);
    await assertListAtTop(chat, paths);
    await scrollToLastDiff(chat, paths.at(-1), "round");
  });
}

test("本轮 3 项与全部 4 项切换时，仅全部列表可滚动", async (context) => {
  const paths = ["README.md", "src/index.ts", "package.json", "src/lib/chat.ts"];
  const roundPaths = paths.slice(0, 3);
  const chat = await openChat(context, paths, roundPaths.length);
  await assertListAtTop(chat, roundPaths);
  await chat.panel.getByRole("tab", { name: "全部 4" }).click();
  await assertListAtTop(chat, paths);
  await scrollToLastDiff(chat, paths.at(-1), "all");
  await chat.panel.getByRole("tab", { name: "本轮 3" }).click();
  await assertListAtTop(chat, roundPaths);
});

test("本轮与全部双向切换时回到顶部，滚动打开对应范围的末项 Diff", async (context) => {
  const paths = [...nestedPaths.slice(0, 7), "README.md", "src/index.ts"];
  const roundPaths = paths.slice(0, 8);
  const chat = await openChat(context, paths, roundPaths.length);
  await assertListAtTop(chat, roundPaths);
  await scrollToLastDiff(chat, "README.md", "round");
  await chat.panel.getByRole("tab", { name: "全部 9" }).click();
  await assertListAtTop(chat, paths);
  await scrollToLastDiff(chat, "src/index.ts", "all");
  await chat.panel.getByRole("tab", { name: "本轮 8" }).click();
  await assertListAtTop(chat, roundPaths);
});
