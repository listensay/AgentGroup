import assert from "node:assert/strict";
import { test } from "node:test";
import { chromium } from "playwright";
import { preview } from "vite";

function mockDesktop({ status = "running", extraTasks = false, canResume = false, otherGroup = false } = {}) {
  const agents = {
    git: { name: "Git助手", role: "版本管理", cli: "codex" },
    build: { name: "构建与发布（DevOps）", role: "发布", cli: "codex" },
  };
  const tasks = [
    { id: 1, taskKey: "T1", title: "提交并推送代码，发布 v0.2.8 标签并核验远端", agentId: "git", dependsOn: [], status: "completed", resultMessageId: "result", resultSummary: "已推送" },
    { id: 2, taskKey: "T2", title: "跟进 v0.2.8 构建，核验安装包和更新签名，发布 GitHub 正式版", description: "核验各平台安装包、更新签名和下载链接。\n确认版本信息后发布正式版。", agentId: "build", dependsOn: ["T1"], status },
  ];
  if (extraTasks) {
    agents.qa = { name: "测试与验收", role: "测试", cli: "codex" };
    agents.docs = { name: "文档助手", role: "文档", cli: "codex" };
    tasks.push(
      { id: 3, taskKey: "T3", title: "检查正式版下载链接，验证安装和自动更新流程", agentId: "qa", dependsOn: ["T2"], status: "waiting" },
      { id: 4, taskKey: "T4", title: "更新版本发布说明，补充升级步骤和兼容性信息", agentId: "docs", dependsOn: ["T2"], status: "waiting" },
    );
  }
  const jobs = [{ id: 3, agentId: "build", messageId: "request", status, collaborationId: 1, collaborationTaskId: 2, canResume }];
  if (status === "interrupted") {
    jobs[0].error = "上次执行已中断";
    tasks[1].status = "failed";
    tasks[1].error = jobs[0].error;
  }
  if (status === "retrying") {
    Object.assign(jobs[0], { error: "HTTP 502 Bad Gateway", retryAt: Date.now() + 45000, retryCount: 2 });
    tasks[1].status = "queued";
  }
  const workspace = {
    cliTools: [{ command: "codex", name: "Codex CLI", mcpFormat: "TOML" }],
    projects: [{ id: "project", name: "AgentGroup", path: "/repo", collapsed: false }],
    groups: [{ id: "group", projectId: "project", name: "版本发布", topic: "", draft: "", members: Object.keys(agents), jobs }],
    selected: "group", agents, roles: [], imported: true,
    messages: [
      { id: "request", authorName: null, text: "发布版本", at: 1 },
      { id: "result", replyTo: "request", authorName: "Git助手", authorId: "git", text: "已推送", at: 2 },
    ],
    collaborations: [{ id: 1, status: tasks[1].status === "failed" ? "failed" : "active", anchorMessageId: "request", tasks }],
  };
  if (otherGroup) {
    workspace.groups.push({ ...workspace.groups[0], id: "other", name: "日常讨论", jobs: [] });
    workspace.selected = "other";
  }
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    async invoke(command, args) {
      if (command === "get_workspace") return workspace;
      if (command === "change_workspace") {
        window.lastAction = args.change;
        if (args.change.type === "selectGroup") workspace.selected = args.change.id;
        return workspace;
      }
      if (command === "check_app_update") return { available: false };
      if (command === "get_project_git_changes") return { isRepo: false, files: [] };
    },
  };
}

test("中断任务支持定位、继续和确认重新执行，等待重试支持立即执行或停止", async (context) => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  context.after(() => server.close());
  const browser = await chromium.launch();
  context.after(() => browser.close());
  const open = async (status, width) => {
    const page = await browser.newPage({ viewport: { width, height: 840 } });
    page.setDefaultTimeout(4000);
    await page.addInitScript(mockDesktop, { status, canResume: true });
    await page.goto(server.resolvedUrls.local[0]);
    await page.locator('[data-job-id="3"]').waitFor();
    return page;
  };
  const page = await open("interrupted", 1440);
  const board = page.getByRole("region", { name: "当前协作进度" });
  assert.doesNotMatch(await board.innerText(), /执行失败|失败 1/);
  assert.equal(await board.getByText("已中断", { exact: true }).count(), 2);
  await page.getByRole("button", { name: /^已中断/ }).click();
  await page.getByRole("menuitem", { name: /版本发布/ }).click();
  const job = page.locator('[data-job-id="3"][data-highlighted]');
  await job.getByRole("button", { name: "继续" }).click();
  assert.deepEqual(await page.evaluate(() => window.lastAction), { type: "retryJob", id: 3 });
  const task = page.getByRole("article", { name: /任务 T2/ });
  await task.getByRole("button", { name: "重新执行" }).click();
  const dialog = page.getByRole("alertdialog", { name: "重新执行任务" });
  await dialog.getByRole("button", { name: "取消" }).click();
  assert.equal(await page.evaluate(() => window.lastAction.type), "retryJob");
  await task.getByRole("button", { name: "重新执行" }).click();
  await dialog.getByRole("button", { name: "重新执行" }).click();
  assert.deepEqual(await page.evaluate(() => window.lastAction), { type: "restartJob", id: 3 });
  const retry = await open("retrying", 390);
  const waiting = retry.locator('[data-job-id="3"]');
  assert.match(await waiting.innerText(), /等待重试 · \d+ 秒/);
  assert.equal(await waiting.getByRole("button", { name: "立即重试" }).evaluate((button) => getComputedStyle(button).fontSize), "14px");
  await waiting.getByRole("button", { name: "立即重试" }).click();
  assert.deepEqual(await retry.evaluate(() => window.lastAction), { type: "retryJob", id: 3 });
  await waiting.getByRole("button", { name: "停止重试" }).click();
  assert.deepEqual(await retry.evaluate(() => window.lastAction), { type: "cancelRetry", id: 3 });
  assert.ok(await retry.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
});

test("从其他群组定位中断任务，缺失会话时仅可确认重新执行", async (context) => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  context.after(() => server.close());
  const browser = await chromium.launch();
  context.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(4000);
  await page.addInitScript(mockDesktop, { status: "interrupted", otherGroup: true });
  await page.goto(server.resolvedUrls.local[0]);
  await page.getByRole("button", { name: /^已中断/ }).click();
  await page.getByRole("menuitem", { name: /版本发布/ }).click();
  const job = page.locator('[data-job-id="3"][data-highlighted]');
  await job.waitFor();
  assert.deepEqual(await page.evaluate(() => window.lastAction), { type: "selectGroup", id: "group" });
  assert.equal(await job.getByRole("button", { name: "继续" }).count(), 0);
  await job.getByRole("button", { name: "重新执行" }).click();
  await page.getByRole("alertdialog", { name: "重新执行任务" }).waitFor();
  assert.equal(await page.evaluate(() => window.lastAction.type), "selectGroup");
});

test("协作进度使用图标操作，阶段卡片定位回复和执行任务，重试独立生效", async (context) => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  context.after(() => server.close());
  const browser = await chromium.launch();
  context.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(4000);
  await page.addInitScript(mockDesktop);
  await page.goto(server.resolvedUrls.local[0]);
  const board = page.getByRole("region", { name: "当前协作进度" });
  const locate = board.getByRole("button", { name: "定位消息" });
  const cancel = board.getByRole("button", { name: "终止协作" });
  const progress = await board.getByText("已完成 1/2").boundingBox();
  for (const action of [locate, cancel]) {
    assert.equal(await action.textContent(), "");
    const icon = await action.locator("svg").boundingBox();
    assert.equal(icon.width, 14);
    assert.ok(icon.x > progress.x + progress.width);
    assert.equal(icon.y + icon.height / 2, progress.y + progress.height / 2);
  }
  const list = board.getByRole("list");
  assert.equal(await list.getByRole("button", { name: "详情", exact: true }).count(), 2);
  assert.doesNotMatch(await list.innerText(), /定位消息/);
  assert.ok(await list.evaluate((element) => element.scrollHeight === element.clientHeight));
  const background = (badge) => getComputedStyle(badge).backgroundColor;
  const task = board.getByRole("article", { name: /任务 T1/ });
  const dependent = board.getByRole("article", { name: /任务 T2/ });
  const firstColor = await task.getByText("T1", { exact: true }).evaluate(background);
  assert.notEqual(firstColor, await dependent.getByText("T2", { exact: true }).evaluate(background));
  assert.equal(firstColor, await dependent.getByText("T1", { exact: true }).evaluate(background));
  const details = task.getByRole("button", { name: "详情", exact: true });
  for (const width of [1440, 1024, 768]) {
    await page.setViewportSize({ width, height: 840 });
    for (const [card, ownerName] of [[task, "Git助手"], [dependent, "构建与发布（DevOps）"]]) {
      const action = card.getByRole("button", { name: "详情", exact: true });
      const owner = card.getByText(ownerName, { exact: true });
      assert.equal(await action.evaluate((button) => getComputedStyle(button).fontSize), await owner.evaluate((element) => getComputedStyle(element).fontSize));
      const detailsBounds = await action.boundingBox();
      const ownerBounds = await owner.boundingBox();
      assert.ok(await action.evaluate((button) => {
        const row = button.parentElement;
        const bounds = row.getBoundingClientRect();
        const rightPadding = parseFloat(getComputedStyle(row).paddingRight);
        return getComputedStyle(row).justifyContent === "space-between"
          && Math.abs(button.getBoundingClientRect().right - bounds.right + rightPadding) < 1;
      }));
      assert.ok(detailsBounds.x > ownerBounds.x + ownerBounds.width);
      assert.ok(Math.abs(detailsBounds.y + detailsBounds.height / 2 - ownerBounds.y - ownerBounds.height / 2) < 1);
      if (card === dependent) {
        const dependencyBounds = await card.getByText("T1", { exact: true }).boundingBox();
        assert.ok(detailsBounds.x > dependencyBounds.x + dependencyBounds.width);
        assert.ok(Math.abs(detailsBounds.y + detailsBounds.height / 2 - dependencyBounds.y - dependencyBounds.height / 2) < 1);
      }
      assert.ok(await card.evaluate((element) => element.scrollWidth <= element.clientWidth));
    }
  }
  await page.setViewportSize({ width: 1440, height: 840 });
  await details.click();
  const resultDialog = page.getByRole("dialog", { name: "阶段 1 · T1 详情" });
  await resultDialog.getByText("执行结果", { exact: true }).waitFor();
  await resultDialog.getByText("已推送", { exact: true }).waitFor();
  assert.equal(await page.locator("[data-highlighted]").count(), 0);
  await resultDialog.press("Escape");
  await resultDialog.waitFor({ state: "hidden" });
  assert.ok(await details.evaluate((button) => button === document.activeElement));
  await dependent.getByRole("button", { name: "详情", exact: true }).click();
  const taskDialog = page.getByRole("dialog", { name: "阶段 2 · T2 详情" });
  await taskDialog.getByText("任务说明", { exact: true }).waitFor();
  await taskDialog.getByText("核验各平台安装包、更新签名和下载链接。", { exact: false }).waitFor();
  await taskDialog.getByText("依赖任务", { exact: true }).waitFor();
  await taskDialog.getByText("提交并推送代码，发布 v0.2.8 标签并核验远端", { exact: true }).waitFor();
  await taskDialog.getByRole("button", { name: "关闭", exact: true }).click();
  await taskDialog.waitFor({ state: "hidden" });
  await locate.click();
  await page.locator('[data-message-id="request"][data-highlighted]').waitFor();
  await board.getByRole("article", { name: /任务 T1/ }).click();
  await page.locator('[data-message-id="result"][data-highlighted]').waitFor();
  await board.getByRole("button", { name: /T2/ }).press("Enter");
  await page.locator('[data-job-id="3"][data-highlighted]').waitFor();
  await cancel.click();
  await page.getByRole("alertdialog", { name: "终止协作" }).waitFor();

  const failed = await browser.newPage();
  failed.setDefaultTimeout(4000);
  await failed.addInitScript(mockDesktop, { status: "failed" });
  await failed.goto(server.resolvedUrls.local[0]);
  await failed.getByRole("article", { name: /任务 T2/ }).getByRole("button", { name: "重试" }).click();
  assert.deepEqual(await failed.evaluate(() => window.lastAction), { type: "retryJob", id: 3 });
  assert.equal(await failed.locator("[data-highlighted]").count(), 0);
});

test("阶段标注在任务卡内，默认显示两张，滚动列表查看后续并行任务", async (context) => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  context.after(() => server.close());
  const browser = await chromium.launch();
  context.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1460, height: 720 } });
  page.setDefaultTimeout(4000);
  await page.addInitScript(mockDesktop, { extraTasks: true });
  await page.goto(server.resolvedUrls.local[0]);
  const list = page.getByRole("list", { name: "协作任务依赖顺序" });
  const cards = list.getByRole("article");
  await cards.last().waitFor();
  assert.deepEqual(await cards.getByText(/^阶段 /).allTextContents(), ["阶段 1", "阶段 2", "阶段 3 · 并行 2", "阶段 3 · 并行 2"]);
  const visibleCards = () => list.evaluate((element) => {
    const bounds = element.getBoundingClientRect();
    return Array.from(element.children, (card) => {
      const rect = card.getBoundingClientRect();
      if (rect.bottom <= bounds.top || rect.top >= bounds.bottom) return "hidden";
      return rect.top >= bounds.top - 1 && rect.bottom <= bounds.bottom + 1 ? "full" : "partial";
    });
  });
  assert.deepEqual(await visibleCards(), ["full", "full", "hidden", "hidden"]);
  await list.hover();
  const outerScrollTop = () => list.evaluate((element) => element.closest('[data-slot="scroll-area-viewport"]').scrollTop);
  const before = await outerScrollTop();
  const distance = await list.evaluate((element) => element.scrollHeight - element.clientHeight);
  await page.mouse.wheel(0, distance);
  await page.waitForFunction((element) => element.scrollTop + element.clientHeight === element.scrollHeight, await list.elementHandle());
  assert.deepEqual(await visibleCards(), ["hidden", "hidden", "full", "full"]);
  assert.equal(await outerScrollTop(), before);
  const waitingTask = cards.last();
  await waitingTask.getByRole("button", { name: "详情", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "阶段 3 · T4 详情" });
  await dialog.getByText("等待依赖", { exact: true }).waitFor();
  await page.locator('[data-slot="dialog-overlay"]').click({ position: { x: 8, y: 8 } });
  await dialog.waitFor({ state: "hidden" });
});
