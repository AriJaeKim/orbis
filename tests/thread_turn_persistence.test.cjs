const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const html = readFileSync(join(__dirname, "..", "web", "index.html"), "utf8");

test("ordinary chat sends ask the daemon to save the turn in the thread", () => {
  const start = html.indexOf("const promptPayload = {");
  assert.notEqual(start, -1);
  const payload = html.slice(start, html.indexOf("attachments: attachmentsPayload", start));
  assert.match(
    payload,
    /submitOpts\?\.livePrompt && replyThreadId && !project\?\.mainThreadId && !submitOpts\?\.sideChat\s*\?\s*\{ log_in_thread: true \}/,
    "log_in_thread must be sent for live chat prompts only (not project main threads or Side Chat)",
  );
});

test("reopening a thread never drops turns the browser already holds", () => {
  const start = html.indexOf("const cachedMsgs = localThreadsCache.get(String(tid))");
  assert.notEqual(start, -1);
  const pick = html.slice(start, html.indexOf(";", html.indexOf("const msgs", start)) + 1);
  assert.match(pick, /const msgs = serverMsgs\.length >= cachedMsgs\.length \? serverMsgs : cachedMsgs;/);
  const choose = new Function("serverMsgs", "cachedMsgs", `${pick.slice(pick.indexOf("const msgs"))} return msgs;`);
  const server = [{ role: "user", content: "hi" }];
  const cached = [{ role: "user", content: "hi" }, { role: "assistant", content: "hello" }];
  assert.equal(choose(server, cached), cached);
  assert.equal(choose(cached, server), cached);
  assert.equal(choose([], []).length, 0);
});
