// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { expect, test, vi } from "vitest";

const html = readFileSync("../web/index.html", "utf8");
const script = readFileSync("../web/assets/auto_policy_ui.js", "utf8");
const start = html.lastIndexOf("  function el(tag, attrs, children)", html.indexOf("  // 1. Add Provider Opt-Out"));
const el = new Function(html.slice(start, html.indexOf("  // 1. Add Provider", start)) + "return el")();
const policy = {
  schema_version: 1, high_risk_rules: [], categories: [
    {id:"general_chat", label:"General / Chat", allowed_providers:["local","colab","cloud"], custom:false}
  ], peer_roles: {},
  auto_delegate_mode: "smart", auto_route_to_backlog: false,
  eval_on_add_provider: true, auto_adjust_capabilities: true,
  resource_guards: { max_ram_pct: 90, min_disk_free_gb: 25, max_open_prs_per_repo: 10, max_concurrent_local_requests: 1 },
  review_options: { model_families: ["google", "custom"], reviewer_count: 5, max_review_rounds: 7 }
};
function mount() {
  const api = vi.fn().mockResolvedValue({policy});
  const toast = vi.fn();
  new Function(script + "\nwindow.renderAutoPolicyForm(...arguments)")(
    document.body, policy, {presets:["openai","google","anthropic"], min_families:1, max_families:32,
      max_length:64, reviewers:[1,9], rounds:[1,10]}, el, api, toast, ["local","colab","cloud"]);
  return {api, toast};
}
function button(name: string) {
  return Array.from(document.querySelectorAll("button")).find(b => b.textContent === name)!;
}
test("edits persisted families and numbers and saves the entire policy", () => {
  const {api} = mount();
  const [count, rounds] = document.querySelectorAll<HTMLInputElement>("form input[type=number]");
  expect([count.value, rounds.value]).toEqual(["5","7"]);
  const [openai, google] = document.querySelectorAll<HTMLInputElement>("fieldset input[type=checkbox]");
  expect(google.checked).toBe(true);
  openai.click();
  document.querySelector<HTMLButtonElement>('[aria-label="Remove custom"]')!.click();
  document.querySelector<HTMLInputElement>('[aria-label="Custom model family"]')!.value = " Local-v2 ";
  button("Add family").click();
  count.value = "4";
  rounds.value = "8";
  button("Save Auto Policy").click();
  expect(api).toHaveBeenCalledWith("/v1/auto-policy", {
    method:"PUT", headers:{"Content-Type":"application/json"}, body:expect.any(String)
  });
  expect(JSON.parse(api.mock.calls[0][1].body)).toEqual({...policy, review_options:{
    model_families:["google","openai","local-v2"], reviewer_count:4, max_review_rounds:8
  }});
});
test("checks a preset added through the custom input", () => {
  const {api} = mount();
  const input = document.querySelector<HTMLInputElement>('[aria-label="Custom model family"]')!;
  const anthropic = document.querySelectorAll<HTMLInputElement>("fieldset input[type=checkbox]")[2];
  expect(anthropic.checked).toBe(false);
  input.value = " Anthropic ";
  button("Add family").click();
  expect(input.value).toBe("");
  expect(anthropic.checked).toBe(true);
  button("Save Auto Policy").click();
  expect(JSON.parse(api.mock.calls[0][1].body).review_options.model_families)
    .toEqual(["google", "custom", "anthropic"]);
});
test("blocks invalid input and surfaces server rejection", async () => {
  const {api, toast} = mount();
  const count = document.querySelector<HTMLInputElement>("form input[type=number]")!;
  count.value = "0";
  button("Save Auto Policy").click();
  expect(api).not.toHaveBeenCalled();
  count.value = "1";
  api.mockRejectedValueOnce(new Error("invalid_reviewer_count"));
  button("Save Auto Policy").click();
  await vi.waitFor(() => expect(toast).toHaveBeenCalledWith("Save failed: invalid_reviewer_count"));
});
