import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { mount } from "../web/assets/token_efficiency.js";

import { createRequire } from "node:module";
import { dashboardPage } from "./support/web_page.cjs";
const { JSDOM } = createRequire(new URL("../desktop/package.json", import.meta.url))("jsdom");

async function fixture() {
  globalThis.window = new JSDOM("<section></section>").window;
  globalThis.document = window.document;
  window.confirm = () => true;
  const calls = [];
  const root = document.querySelector("section");
  const backup = "claude-1800000000000000000-abcdef-config";
  const status = { rtk_available: true, providers: [
    { provider: "claude", drift: "drifted", current: { enable_tool_search: false },
      recommended: { enable_tool_search: true, auto_compact_window: 155000, max_mcp_output_tokens: 12000 },
      backups: [backup] },
    { provider: "codex", drift: "missing_file", current: {}, backups: [],
      recommended: { model_auto_compact_token_limit: 160000, tool_output_token_limit: 10000,
        model_reasoning_effort: "medium" } },
    { provider: "gemini", drift: "aligned", current: {}, recommended: {}, backups: [] }
  ]};
  await mount(root, async (path, options) => {
    const body = options && JSON.parse(options.body);
    calls.push([path, body, options?.method]);
    const data = !options ? status : { changes: [{ provider: "claude",
      diff: [{ field: "max_mcp_output_tokens", before: 4000, after: 8000 }] }] };
    return { ok: true, data };
  });
  const all = () => Array.from(root.querySelectorAll("*"));
  const find = fn => all().find(fn);
  async function click(label) {
    find(n => n.tagName === "BUTTON" && n.textContent === label).click();
    await new Promise(resolve => setImmediate(resolve));
  }
  return { calls, find, click, backup, output: root.querySelector('[role="status"]'),
    checks: all().filter(n => n.type === "checkbox" && !n.name) };
}

test("settings card is mounted and embedded for desktop", () => {
  const read = path => readFileSync(new URL("../" + path, import.meta.url), "utf8");
  const html = dashboardPage();
  assert.match(html, /mount\(document.getElementById\("fwTokenEfficiency"\), apiJson\)/);
  assert.match(read("rust/crates/fw-daemon/src/web_host_routes/web_ui/embedded_assets.rs"),
    /web\/assets\/token_efficiency\.js/);
});

test("preview and confirmed apply carry only selected edited fields", async () => {
  const { calls, find, click, output, checks } = await fixture();
  assert.equal(calls[0][0], "/v1/token-efficiency/status");
  assert.ok(find(n => n.textContent === "rtk detected on PATH"));
  assert.ok(checks[2].disabled);
  checks[0].checked = true;
  find(n => n.name === "max_mcp_output_tokens").value = 8000;
  await click("Preview Diff");
  assert.deepEqual(calls[1], ["/v1/token-efficiency/apply", { providers: ["claude"],
    dry_run: true, claude: { enable_tool_search: true, max_mcp_output_tokens: 8000,
      auto_compact_window: 155000 } }, "POST"]);
  assert.match(output.textContent, /4000 .* 8000/);
  window.confirm = () => false;
  await click("Install / Apply");
  assert.equal(calls.length, 2);
  window.confirm = () => true;
  await click("Install / Apply");
  assert.equal(calls[2][1].dry_run, false);
  assert.equal(calls[3][0], calls[0][0]);
});

test("invalid inputs stop locally and Codex effort is editable", async () => {
  const { calls, find, click, checks } = await fixture();
  await click("Preview Diff");
  checks[1].checked = true;
  const tokens = find(n => n.name === "tool_output_token_limit");
  tokens.value = 999;
  await click("Preview Diff");
  assert.equal(calls.length, 1);
  tokens.value = 5000;
  find(n => n.name === "model_reasoning_effort").value = "high";
  await click("Preview Diff");
  assert.equal(calls[1][1].codex.model_reasoning_effort, "high");
  assert.equal(calls[1][1].codex.tool_output_token_limit, 5000);
});

test("restore passes the exact backup ID then refreshes", async () => {
  const { calls, find, click, backup } = await fixture();
  find(n => n.getAttribute("aria-label") === "Claude Code backup").value = backup;
  await click("Restore Backup");
  assert.deepEqual(calls[1], ["/v1/token-efficiency/rollback",
    { provider: "claude", backup_id: backup }, "POST"]);
  assert.equal(calls[2][0], calls[0][0]);
});
