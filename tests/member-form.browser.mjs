import assert from "node:assert/strict";
import { test } from "node:test";
import { chromium } from "playwright";
import { preview } from "vite";

function mockDesktop() {
  const workspace = {
    projects: [], groups: [], roles: [], messages: [], collaborations: [], imported: true,
    cliTools: [
      { command: "codex", name: "Codex CLI", mcpFormat: "TOML" },
      { command: "claude", name: "Claude Code CLI", mcpFormat: "JSON" },
      { command: "agy", name: "Agy CLI", mcpFormat: "JSON" },
      { command: "demo", name: "Demo CLI", mcpFormat: "TOML" },
    ],
    agents: { developer: { name: "开发", role: "代码实现", avatar: 24, cli: "codex", model: "custom" } },
  };
  let failOnce = true;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    async invoke(command, args) {
      if (command === "get_workspace") return workspace;
      if (command === "check_app_update") return { available: false };
      if (command === "detect_cli_environment") return { demo: "installed" };
      if (command === "get_cli_models") {
        if (args.cli === "claude" && failOnce) {
          failOnce = false;
          throw new Error("读取失败");
        }
        return { defaultModel: args.cli, models: [{ id: "small", name: "轻量模型" }] };
      }
      if (command === "change_workspace") {
        window.savedProfile = args.change.profile;
        workspace.agents[args.change.id] = args.change.profile;
        return workspace;
      }
    },
  };
}

test("Bot 表单保留自定义模型，切换 CLI 后支持重试、选择和恢复默认", async (context) => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
  context.after(() => server.close());
  const browser = await chromium.launch();
  context.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(4000);
  await page.addInitScript(mockDesktop);
  await page.goto(server.resolvedUrls.local[0]);
  const button = (name) => page.getByRole("button", { name, exact: true });
  await button("Bot管理").click();
  await button("编辑 开发").click();
  const dialog = page.getByRole("dialog", { name: "编辑 Bot" });
  const model = dialog.getByRole("combobox", { name: "模型" });
  await model.getByText("custom").waitFor();
  assert.equal(await model.getAttribute("data-slot"), "select-trigger");
  assert.equal(await dialog.getByRole("heading").evaluate((title) => getComputedStyle(title).fontSize), "16px");
  assert.ok(await dialog.getByRole("button").evaluateAll((buttons) => buttons.every((button) => getComputedStyle(button).fontSize === "14px")));
  assert.equal(await button("保存").evaluate((save) => getComputedStyle(save).backgroundColor), "rgb(20, 71, 230)");
  await dialog.getByRole("radio", { name: /Claude Code CLI/ }).click();
  await model.getByText("读取失败").waitFor();
  assert.ok(await model.isDisabled());
  await button("重试").click();
  await model.getByText("CLI 默认（claude）").waitFor();
  await model.click();
  await page.getByRole("option", { name: "轻量模型" }).click();
  await button("保存").click();
  await dialog.waitFor({ state: "hidden" });
  assert.equal(await page.evaluate(() => window.savedProfile.model), "small");
  await button("编辑 开发").click();
  await model.getByText("轻量模型").waitFor();
  await model.click();
  await page.getByRole("option", { name: /CLI 默认/ }).click();
  await button("保存").click();
  await dialog.waitFor({ state: "hidden" });
  assert.equal(await page.evaluate(() => window.savedProfile.model), undefined);
  await button("编辑 开发").click();
  await dialog.getByRole("radio", { name: /Demo CLI/ }).click();
  await model.getByText("CLI 默认（demo）").waitFor();
  await button("保存").click();
  await dialog.waitFor({ state: "hidden" });
  assert.equal(await page.evaluate(() => window.savedProfile.cli), "demo");
  await page.getByText("Demo CLI", { exact: true }).waitFor();
  await button("设置").click();
  await page.getByRole("row", { name: /Demo CLI.*已安装/ }).waitFor();
});
