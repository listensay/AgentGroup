import assert from "node:assert/strict";
import { test } from "node:test";
import { chromium } from "playwright";
import { preview } from "vite";

async function toRgba(page, color) {
  return page.evaluate((value) => {
    const canvas = document.createElement("canvas");
    canvas.width = 1;
    canvas.height = 1;
    const ctx = canvas.getContext("2d");
    ctx.clearRect(0, 0, 1, 1);
    ctx.fillStyle = value;
    ctx.fillRect(0, 0, 1, 1);
    const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
    return { r, g, b, a, raw: value };
  }, color);
}

async function assertNeutralGrayOrWhite(page, color, label) {
  const rgb = await toRgba(page, color);
  assert.ok(rgb.a > 0, `${label}: expected visible color, got ${color}`);
  const spread = Math.max(rgb.r, rgb.g, rgb.b) - Math.min(rgb.r, rgb.g, rgb.b);
  assert.ok(
    spread <= 12,
    `${label}: expected neutral white/gray without blue tint, got rgb(${rgb.r},${rgb.g},${rgb.b}) from ${color} (channel spread ${spread})`,
  );
}

async function assertNoBlueInShadow(page, boxShadow, label) {
  assert.notEqual(boxShadow, "none", `${label}: expected a visible box-shadow`);
  const matches = [...boxShadow.matchAll(/(?:rgba?|oklab|oklch)\([^)]+\)/g)];
  assert.ok(matches.length > 0, `${label}: expected color values in box-shadow: ${boxShadow}`);
  for (const [color] of matches) {
    await assertNeutralGrayOrWhite(page, color, `${label} shadow color`);
  }
}

function mockDesktop() {
  const agents = {
    planner: {
      name: "策划",
      role: "需求规划",
      avatar: 1,
      cli: "claude",
      position: 0,
      taboos: ["改业务代码"],
    },
    programmer: {
      name: "程序",
      role: "代码实现",
      avatar: 24,
      cli: "codex",
      position: 1,
      taboos: ["生成图片"],
    },
    tester: {
      name: "测试",
      role: "测试验收",
      avatar: 31,
      cli: "codex",
      position: 2,
      taboos: [],
    },
  };
  const messagesByGroup = {
    g1: [
      {
        id: "m1",
        authorId: null,
        authorName: null,
        text: "@程序 检查登录逻辑",
        at: 1_700_000_060_000,
      },
      {
        id: "m2",
        authorId: null,
        authorName: null,
        text: "@策划 @程序 规划并实现功能",
        at: 1_700_000_120_000,
      },
    ],
  };
  const workspace = {
    projects: [{ id: "p1", name: "AgentGroup", path: "/repo", collapsed: false }],
    groups: [
      {
        id: "g1",
        name: "群组一",
        projectId: "p1",
        topic: "直接并发验收",
        members: ["planner", "programmer", "tester"],
        draft: "",
        jobs: [
          { id: 1, agentId: "programmer", messageId: "m1", status: "running", retryCount: 0 },
          { id: 2, agentId: "planner", messageId: "m2", status: "queued", retryCount: 0 },
        ],
      },
    ],
    selected: "g1",
    agents,
    roles: [],
    messages: messagesByGroup.g1,
    collaborations: [
      {
        id: 10,
        requestId: "m2",
        anchorMessageId: "m2",
        coordinatorId: "planner",
        status: "active",
        participants: ["planner", "programmer"],
        tasks: [
          {
            id: 101,
            taskKey: "T1",
            agentId: "planner",
            title: "梳理方案",
            dependsOn: [],
            status: "queued",
            position: 0,
            attempt: 0,
          },
        ],
      },
    ],
    imported: true,
    cliTools: [
      { command: "codex", name: "Codex CLI", mcpFormat: "TOML" },
      { command: "claude", name: "Claude Code CLI", mcpFormat: "JSON" },
    ],
  };
  let sentCounter = 0;
  window.__reorderedIds = null;
  window.__savedAgent = null;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    async invoke(command, args) {
      if (command === "check_app_update") return { available: false };
      if (command === "detect_cli_environment") return { codex: "installed", claude: "installed" };
      if (command === "get_project_git_changes") return { isRepo: false, files: [] };
      if (command === "get_workspace") return structuredClone(workspace);
      if (command === "save_draft") {
        const group = workspace.groups.find((entry) => entry.id === args.groupId);
        if (group) group.draft = args.text;
        return null;
      }
      if (command === "change_workspace") {
        const change = args.change;
        if (change.type === "sendMessage") {
          sentCounter += 1;
          const group = workspace.groups.find((entry) => entry.id === change.groupId);
          const id = `sent-${sentCounter}`;
          messagesByGroup[change.groupId].push({
            id,
            authorId: null,
            authorName: null,
            text: change.text,
            at: 1_700_000_600_000 + sentCounter * 1000,
          });
          if (group) {
            group.draft = "";
            group.jobs.push({ id: 100 + sentCounter, agentId: "programmer", messageId: id, status: "running", retryCount: 0 });
          }
          workspace.messages = messagesByGroup[workspace.selected] ?? [];
        } else if (change.type === "reorderAgents") {
          window.__reorderedIds = change.ids;
          change.ids.forEach((id, index) => {
            if (workspace.agents[id]) workspace.agents[id].position = index;
          });
        } else if (change.type === "saveAgent") {
          window.__savedAgent = change;
          if (change.id && workspace.agents[change.id]) {
            workspace.agents[change.id] = {
              ...workspace.agents[change.id],
              ...change.profile,
            };
          }
        }
        return structuredClone(workspace);
      }
      return null;
    },
  };
}

test("无「排队中」/撤回/重写残留，Bot 运行时可直接发消息", async (context) => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  context.after(() => server.close());
  const browser = await chromium.launch();
  context.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1280, height: 840 } });
  page.setDefaultTimeout(4000);
  await page.addInitScript(mockDesktop);
  await page.goto(server.resolvedUrls.local[0]);

  const inputGroup = page.locator('[role="group"][data-slot="popover-anchor"]');
  const textarea = page.locator('textarea[data-slot="input-group-control"]');
  await inputGroup.waitFor();

  // Queued job uses 「启动中」, collaboration queued task uses 「待执行」, zero 「排队中」 anywhere
  await page.getByText("启动中").first().waitFor();
  assert.equal(await page.getByText("排队中").count(), 0, "界面不应再出现「排队中」文案");
  assert.equal(await inputGroup.getAttribute("data-rewriting"), null, "输入框不应保留重写高亮态");
  assert.equal(await page.getByText("重写中", { exact: true }).count(), 0);

  // Hovering message with queued job shows no recall/rewrite buttons
  const m2Row = page.locator('[data-message-id="m2"]');
  await m2Row.hover();
  assert.equal(await m2Row.getByRole("button", { name: "撤回消息" }).count(), 0, "不应存在撤回消息按钮");
  assert.equal(await m2Row.getByRole("button", { name: "重写消息" }).count(), 0, "不应存在重写消息按钮");
  assert.equal(await m2Row.getByRole("button", { name: "引用回复" }).count(), 1, "常规引用回复按钮应保留");

  // Collaboration board is visible and shows 「待执行」 instead of 「排队中」
  await page.getByText("待执行", { exact: true }).waitFor();
  assert.equal(await page.getByText("排队中").count(), 0, "协作看板不应出现「排队中」文案");

  // Sending a new message while Bot is running succeeds immediately
  await textarea.fill("@程序 并发再检查一个接口");
  await page.getByRole("button", { name: "发送", exact: true }).click();
  await page.getByText("@程序 并发再检查一个接口").waitFor();
});

test("Bot 管理白灰拖拽排序、输入框文件拖拽与禁止标签功能完好", async (context) => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  context.after(() => server.close());
  const browser = await chromium.launch();
  context.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1280, height: 840 } });
  page.setDefaultTimeout(4000);
  await page.addInitScript(mockDesktop);
  await page.goto(server.resolvedUrls.local[0]);

  // 1) Composer file drag white/gray styling
  const inputGroup = page.locator('[role="group"][data-slot="popover-anchor"]');
  await inputGroup.waitFor();
  await inputGroup.evaluate((el) => {
    const dt = new DataTransfer();
    dt.items.add(new File(["x"], "a.png", { type: "image/png" }));
    el.dispatchEvent(new DragEvent("dragover", { bubbles: true, cancelable: true, dataTransfer: dt }));
  });
  await page.waitForFunction(() => document.querySelector('[role="group"][data-slot="popover-anchor"]')?.getAttribute("data-dragging-files") === "true");
  await page.waitForTimeout(200);
  const composerDragStyle = await inputGroup.evaluate((el) => {
    const cs = getComputedStyle(el);
    return {
      borderTopColor: cs.borderTopColor,
      backgroundColor: cs.backgroundColor,
      boxShadow: cs.boxShadow,
    };
  });
  await assertNeutralGrayOrWhite(page, composerDragStyle.borderTopColor, "输入框文件拖拽边框");
  await assertNeutralGrayOrWhite(page, composerDragStyle.backgroundColor, "输入框文件拖拽背景");
  if (composerDragStyle.boxShadow !== "none") {
    await assertNoBlueInShadow(page, composerDragStyle.boxShadow, "输入框文件拖拽阴影");
  }
  await inputGroup.evaluate((el) => {
    el.dispatchEvent(new DragEvent("dragleave", { bubbles: true, cancelable: true }));
  });
  await page.waitForFunction(() => document.querySelector('[role="group"][data-slot="popover-anchor"]')?.getAttribute("data-dragging-files") === null);

  // 2) Bot directory taboos ("禁止") display & white/gray drag-and-drop
  await page.getByRole("button", { name: "Bot管理", exact: true }).click();
  const firstHandle = page.getByRole("button", { name: "拖动排序 策划" });
  const thirdRow = page.locator('tr[data-agent-id="tester"]');
  await firstHandle.waitFor();
  await thirdRow.waitFor();

  // Verify column header is "禁止" with no "特长" or "禁忌" residuals
  await page.getByRole("columnheader", { name: "禁止", exact: true }).waitFor();
  assert.equal(await page.getByText("特长").count(), 0, "Bot 管理列表不应再出现「特长」");
  assert.equal(await page.getByText("禁忌").count(), 0, "Bot 管理列表不应再出现「禁忌」");

  // Verify existing taboos badges render
  const plannerRow = page.locator('tr[data-agent-id="planner"]');
  await plannerRow.getByText("改业务代码", { exact: true }).waitFor();

  // Edit programmer taboos ("禁止") and save
  const programmerRow = page.locator('tr[data-agent-id="programmer"]');
  await programmerRow.getByText("生成图片", { exact: true }).waitFor();
  await programmerRow.getByRole("button", { name: "编辑 程序", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.waitFor();
  assert.equal(await dialog.getByText("特长").count(), 0, "Bot 编辑弹窗不应再出现「特长」");
  assert.equal(await dialog.getByText("禁忌").count(), 0, "Bot 编辑弹窗不应再出现「禁忌」");
  await dialog.getByText("禁止", { exact: true }).waitFor();
  await dialog.getByRole("button", { name: "移除禁止 生成图片", exact: true }).click();
  await dialog.getByPlaceholder("如：生成图片、识别图片").fill("直接部署");
  await dialog.getByPlaceholder("如：生成图片、识别图片").press("Enter");
  await page.getByRole("button", { name: "保存", exact: true }).click();
  await dialog.waitFor({ state: "hidden" });
  await programmerRow.getByText("直接部署", { exact: true }).waitFor();
  assert.equal(await programmerRow.getByText("生成图片", { exact: true }).count(), 0);
  const savedAgent = await page.evaluate(() => window.__savedAgent);
  assert.equal("strengths" in (savedAgent?.profile ?? {}), false, "保存的 Bot 数据不应再包含 strengths 字段");
  assert.deepEqual(savedAgent?.profile?.taboos, ["直接部署"]);

  // Drag reorder with neutral white/gray visual styling
  const handleBox = await firstHandle.boundingBox();
  const thirdBox = await thirdRow.boundingBox();
  assert.ok(handleBox && thirdBox);

  const startX = handleBox.x + handleBox.width / 2;
  const startY = handleBox.y + handleBox.height / 2;
  const endY = thirdBox.y + thirdBox.height * 0.75;

  await page.mouse.move(startX, startY);
  await page.mouse.down();
  await page.mouse.move(startX, startY + 20, { steps: 4 });
  await page.mouse.move(startX, endY, { steps: 8 });

  const placeholderRow = page.locator('tr[data-dragging="true"]');
  const overlay = page.locator('[data-drag-overlay="true"]');
  await placeholderRow.waitFor();
  await overlay.waitFor();

  const botDragStyles = await page.evaluate(() => {
    const row = document.querySelector('tr[data-dragging="true"]');
    const cell = row?.querySelector("td");
    const ov = document.querySelector('[data-drag-overlay="true"]');
    const ovGrip = ov?.querySelector("svg");
    const rowCs = row ? getComputedStyle(row) : null;
    const cellCs = cell ? getComputedStyle(cell) : null;
    const ovCs = ov ? getComputedStyle(ov) : null;
    const gripCs = ovGrip ? getComputedStyle(ovGrip) : null;
    return {
      rowBg: rowCs?.backgroundColor ?? "",
      cellBorderTopColor: cellCs?.borderTopColor ?? "",
      cellBorderTopStyle: cellCs?.borderTopStyle ?? "",
      cellBorderBottomColor: cellCs?.borderBottomColor ?? "",
      overlayBg: ovCs?.backgroundColor ?? "",
      overlayBorderColor: ovCs?.borderTopColor ?? "",
      overlayShadow: ovCs?.boxShadow ?? "",
      gripColor: gripCs?.color ?? "",
    };
  });

  await assertNeutralGrayOrWhite(page, botDragStyles.rowBg, "Bot 拖拽占位槽背景");
  assert.equal(botDragStyles.cellBorderTopStyle, "dashed", "Bot 拖拽占位槽应为虚线边框");
  await assertNeutralGrayOrWhite(page, botDragStyles.cellBorderTopColor, "Bot 拖拽占位槽上边框");
  await assertNeutralGrayOrWhite(page, botDragStyles.cellBorderBottomColor, "Bot 拖拽占位槽下边框");
  const overlayBgRgb = await toRgba(page, botDragStyles.overlayBg);
  assert.deepEqual({ r: overlayBgRgb.r, g: overlayBgRgb.g, b: overlayBgRgb.b }, { r: 255, g: 255, b: 255 }, "Bot 拖拽悬浮层应为纯白底");
  await assertNeutralGrayOrWhite(page, botDragStyles.overlayBorderColor, "Bot 拖拽悬浮层边框");
  await assertNoBlueInShadow(page, botDragStyles.overlayShadow, "Bot 拖拽悬浮层阴影");
  await assertNeutralGrayOrWhite(page, botDragStyles.gripColor, "Bot 拖拽悬浮层手柄图标");

  await page.mouse.up();
  await overlay.waitFor({ state: "hidden" });
  assert.deepEqual(await page.evaluate(() => window.__reorderedIds), ["programmer", "tester", "planner"]);
});
