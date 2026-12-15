const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const html = readFileSync(join(__dirname, "..", "web", "index.html"), "utf8");

function extractFunction(name) {
  const start = html.indexOf(`function ${name}(`);
  assert.notEqual(start, -1, `missing ${name}`);
  const open = html.indexOf("{", start);
  let depth = 0;
  for (let i = open; i < html.length; i++) {
    if (html[i] === "{") depth++;
    else if (html[i] === "}" && --depth === 0) {
      return new Function(`${html.slice(start, i + 1)}; return ${name};`)();
    }
  }
  throw new Error(`unterminated ${name}`);
}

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

test("reopening a thread prefers the server's turns over the browser copy", () => {
  assert.match(html, /const msgs = fwPickThreadMessages\(serverMsgs, cachedMsgs, thread\);/);
  const pick = extractFunction("fwPickThreadMessages");
  const hi = { role: "user", content: "hi" };
  const hello = { role: "assistant", content: "hello" };
  const old = { role: "user", content: "old question" };
  // The browser copy only extends the server's turns while a reply is still being saved.
  assert.deepEqual(pick([hi], [hi, hello], {}), [hi, hello]);
  assert.deepEqual(pick([hi, hello], [hi], {}), [hi, hello]);
  // A server copy that differs (cleared and reused, redacted, or holding notes) wins.
  assert.deepEqual(pick([hi], [old, hi, hello], {}), [hi]);
  const note = { role: "system", content: "Prompt failed: offline (HTTP 503)" };
  assert.deepEqual(pick([hi, note], [hi, hello, hi], {}), [hi, note]);
  // A manually cleared thread is never refilled from the browser cache.
  assert.deepEqual(pick([], [old, hello], { clear_events: [{ at: "2026-12-14T00:00:00Z" }] }), []);
  // A never-cleared thread with nothing on the server still shows the local turns.
  assert.deepEqual(pick([], [hi], {}), [hi]);
  assert.deepEqual(pick([], [], {}), []);
});

test("daemon notes render as system rows, not replies", () => {
  const kind = extractFunction("fwThreadMessageKind");
  assert.equal(kind("system"), "system");
  assert.equal(kind("user"), "user");
  assert.equal(kind("assistant"), "assistant");
  assert.equal(kind(undefined), "assistant");
  assert.equal((html.match(/const kind = fwThreadMessageKind\(/g) || []).length, 2, "both thread renderers use it");
});

test("failure and stop notes are never sent back to the model as history", () => {
  const start = html.indexOf("const historyPayload = (() => {");
  assert.notEqual(start, -1);
  const end = html.indexOf("})();", start) + "})();".length;
  const source = html.slice(start, end);
  const row = (kind, text) => ({
    dataset: { kind, rawMessage: text },
    querySelector: () => null,
  });
  const rows = [
    row("user", "first question"),
    row("system", "Prompt failed: provider offline (HTTP 503)"),
    row("user", "try again"),
    row("system", "Prompt stopped."),
    row("assistant", "an answer"),
  ];
  const document = { querySelectorAll: () => rows };
  const history = new Function("document", "prompt", `${source} return historyPayload;`)(document, "next question");
  assert.deepEqual(history, [
    { role: "user", content: "first question" },
    { role: "user", content: "try again" },
    { role: "assistant", content: "an answer" },
  ]);
});
