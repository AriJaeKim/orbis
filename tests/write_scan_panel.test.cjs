"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const {createHash, webcrypto} = require("node:crypto");
const {openPanel} = require("./operator_panel_fixture.cjs");

const saved = {rule_id: "eval_injection", path: "/work/a.py", line: 2, line_sha256: "a".repeat(64), reason: "<b>Constant</b>"};
const state = waivers => ({waivers, max_waivers: 256, rules: [{id: "eval_injection", advice: "Avoid eval."},
  {id: "unsafe_install_command", advice: "Review the command."}]});

async function open(t) {
  let waivers = [saved];
  const panel = await openPanel(t, "writeScanPanel", "write_scan_panel.js", (path, method, payload) => {
    if (method === "PUT") waivers = payload.waivers;
    return state(waivers);
  });
  Object.defineProperty(panel.win, "crypto", {value: webcrypto});
  panel.win.TextEncoder = TextEncoder;
  return panel;
}

test("lists, adds and removes waivers without sending the line", async t => {
  const {root, calls, click, input} = await open(t);
  assert.deepEqual(calls[0], ["/v1/hooks/write-scan", "GET", undefined]);
  assert.match(root.textContent, /1 of 256 waivers used/);
  assert.match(root.textContent, /<b>Constant<\/b>/);
  assert.equal(root.querySelector("b"), null);
  assert.match(root.textContent, /Avoid eval\./);
  input("path", "/work/b.py");
  input("line", "7");
  input("code", "  eval(secret)");
  input("reason", "Test only");
  await click("Add waiver");
  await new Promise(resolve => setTimeout(resolve, 50));
  const [path, method, body] = calls.at(-1);
  assert.deepEqual([path, method], ["/v1/hooks/write-scan", "PUT"]);
  assert.deepEqual(body.waivers, [saved, {rule_id: "eval_injection", path: "/work/b.py", line: 7,
    line_sha256: createHash("sha256").update("  eval(secret)").digest("hex"), reason: "Test only"}]);
  assert.doesNotMatch(JSON.stringify(calls), /secret/);
  await click("Remove");
  assert.equal(calls.at(-1)[2].waivers.length, 1);
  assert.equal(calls.at(-1)[2].waivers[0].path, "/work/b.py");
});

test("hashes every line of a continued install command locally", async t => {
  const {root, calls, click, input} = await open(t);
  assert.ok(root.querySelector('textarea[name="code"]'));
  const code = "npm install \\\n  example-package";
  input("rule_id", "unsafe_install_command");
  input("path", "/work/skill.md");
  input("line", "3");
  input("code", code);
  input("reason", "Reviewed");
  await click("Add waiver");
  await new Promise(resolve => setTimeout(resolve, 50));
  const waiver = calls.at(-1)[2].waivers.at(-1);
  assert.equal(waiver.rule_id, "unsafe_install_command");
  assert.equal(waiver.line_sha256, createHash("sha256").update(code).digest("hex"));
  assert.doesNotMatch(JSON.stringify(calls), /example-package/);
});

test("adding a waiver needs a secure page", async t => {
  const {root, win, calls, click, input} = await open(t);
  Object.defineProperty(win, "isSecureContext", {value: false});
  input("path", "/work/b.py");
  input("line", "7");
  input("code", "eval(x)");
  input("reason", "Test only");
  win.crypto.subtle && Object.defineProperty(win.crypto, "subtle", {value: undefined, configurable: true});
  await click("Add waiver");
  assert.match(root.textContent, /localhost or HTTPS/);
  assert.equal(calls.length, 1);
  delete win.crypto.subtle;
});
