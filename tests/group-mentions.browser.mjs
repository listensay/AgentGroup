import assert from "node:assert/strict";
import { test } from "node:test";
import { chromium } from "playwright";
import { preview } from "vite";

function mockDesktop() {
  const agents = {
    planner: { name: "策划", role: "需求规划与任务派发", avatar: 1, cli: "claude" },
    artist: { name: "美术", role: "视觉设计与素材制作", avatar: 18, cli: "agy" },
    programmer: { name: "程序", role: "代码实现与修复", avatar: 24, cli: "codex" },
    tester: { name: "测试", role: "测试与验收", avatar: 31, cli: "codex" },
    assistant: { name: "群助手AI", role: "群组命名", avatar: 20, cli: "claude" },
    writer: { name: "文案", role: "文案撰写与校对", avatar: 45, cli: "codex" },
  };
  const workspace = {
    projects: [{ id: "project", name: "AgentGroup", path: "/repo", collapsed: false }],
    groups: [], agents, messages: [], collaborations: [], imported: true,
    roles: Object.keys(agents).filter((id) => id !== "writer").map((id) => ({ id, name: agents[id].name })),
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    async invoke(command, args) {
      if (command === "check_app_update") return { available: false };
      if (command === "get_workspace") return workspace;
      if (command === "change_workspace") {
        window.savedGroup = args.change;
        workspace.groups = [{ ...args.change, id: "group", draft: "", jobs: [] }];
        workspace.selected = "group";
        return workspace;
      }
    },
  };
}

test("新建群组默认全选，需求和聊天只提及已选 Bot", async (context) => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  context.after(() => server.close());
  const browser = await chromium.launch();
  context.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(4000);
  await page.addInitScript(mockDesktop);
  await page.goto(server.resolvedUrls.local[0]);
  await page.getByRole("button", { name: "新建群组", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "新建群组" });
  const field = dialog.locator("textarea");
  const options = page.getByRole("option");
  assert.equal(await dialog.getByRole("checkbox").count(), 5);
  assert.equal(await dialog.getByRole("checkbox", { checked: true }).count(), 5);
  await field.fill("@");
  await options.first().waitFor();
  assert.equal(await options.count(), 5);
  await field.press("Escape");
  await options.first().waitFor({ state: "hidden" });
  await dialog.getByRole("checkbox", { name: /测试/ }).click();
  await field.fill("请 @");
  await options.first().waitFor();
  const selected = await options.allTextContents();
  assert.equal(selected.length, 4);
  assert.doesNotMatch(selected.join(""), /测试|群助手/);
  await field.press("ArrowDown");
  await field.press("Enter");
  assert.equal(await field.inputValue(), "请 @美术 ");
  await dialog.getByRole("checkbox", { name: /美术/ }).click();
  assert.equal(await dialog.locator("[data-mention]").count(), 0);
  await field.fill("@文");
  await options.filter({ hasText: "文案" }).click();
  assert.equal(await field.inputValue(), "@文案 ");
  await field.press("Enter");
  await page.keyboard.insertText("优化首页文案");
  await dialog.getByRole("button", { name: "创建群组" }).click();
  const chat = page.getByPlaceholder("发送消息");
  await chat.waitFor();
  const saved = await page.evaluate(() => window.savedGroup);
  assert.equal(saved.topic, "@文案 \n优化首页文案");
  assert.deepEqual(saved.members, ["planner", "programmer", "writer"]);
  await chat.fill("@");
  await options.first().waitFor();
  assert.deepEqual(await options.allTextContents(), selected.filter((label) => !label.includes("美术")));
  await chat.press("Tab");
  assert.equal(await chat.inputValue(), "@策划 ");
});
