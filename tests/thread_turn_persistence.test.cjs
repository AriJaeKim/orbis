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
  assert.match(html, /msgs = fwPickThreadMessages\(serverMsgs, cachedMsgs, thread\);/);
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
  // Identical captions alone cannot prove that two image-only turns match.
  const photo = { role: "user", content: "", metadata: { upload_ids: ["att-current.png"] } };
  const stale = { role: "user", content: "", metadata: { upload_ids: ["att-old.png"] } };
  assert.deepEqual(pick([photo], [stale, hello], {}), [photo]);
  assert.deepEqual(pick([photo], [photo, hello], {}), [photo, hello]);
  // A manually cleared thread is never refilled from the browser cache.
  assert.deepEqual(pick([], [old, hello], { clear_events: [{ at: "2026-12-14T00:00:00Z" }] }), []);
  // A never-cleared thread with nothing on the server still shows the local turns.
  assert.deepEqual(pick([], [hi], {}), [hi]);
  assert.deepEqual(pick([], [], {}), []);
});

test("a cleared thread followed by a failed load does not bring back old turns", () => {
  assert.match(html, /if \(msgs !== cachedMsgs\) fwSyncThreadCache\(localThreadsCache, tid, msgs\);/);
  const pick = extractFunction("fwPickThreadMessages");
  const sync = extractFunction("fwSyncThreadCache");
  const old = { role: "user", content: "old question" };
  const hello = { role: "assistant", content: "hello" };
  const hi = { role: "user", content: "hi" };
  const cache = new Map([["thr_a", [old, hello]], ["thr_b", [old, hello]]]);
  // Mirrors the thread load: the server copy wins, then the cache follows it.
  const load = (tid, serverMsgs, thread) => {
    const cachedMsgs = cache.get(String(tid)) || [];
    const msgs = pick(serverMsgs, cachedMsgs, thread);
    if (msgs !== cachedMsgs) sync(cache, tid, msgs);
    return msgs;
  };
  // Cleared to nothing: the next load fails (HTTP 503) and finds no browser copy.
  assert.deepEqual(load("thr_a", [], { clear_events: [{ at: "2026-12-14T00:00:00Z" }] }), []);
  assert.equal(cache.has("thr_a"), false, "a 503 must not render the pre-clear turns");
  // Cleared and reused: the browser copy becomes the server's turns.
  assert.deepEqual(load("thr_b", [hi], { clear_events: [{ at: "2026-12-14T00:00:00Z" }] }), [hi]);
  assert.deepEqual(cache.get("thr_b"), [hi]);
  // A browser copy that only extends the server's turns is kept as it is.
  const cache2 = new Map([["thr_c", [hi, hello]]]);
  const kept = cache2.get("thr_c");
  const msgs = pick([hi], kept, {});
  assert.equal(msgs, kept);
});

test("daemon notes render as system rows, not replies", () => {
  const kind = extractFunction("fwThreadMessageKind");
  assert.equal(kind("system"), "system");
  assert.equal(kind("user"), "user");
  assert.equal(kind("assistant"), "assistant");
  assert.equal(kind(undefined), "assistant");
  assert.match(html, /renderConversation\(tid, localThr \|\| \{\}, localMsgs, \[\], false, localThr\?\.traces, null,\s*\{ keepDelegates: prevTid === tid, unavailable: true \}\)/);
  assert.match(html, /const kind = fwThreadMessageKind\(m.role\)/);
});

test("failure and stop notes are never sent back to the model as history", () => {
  const start = html.indexOf("const historyPayload = submitOpts?.history ?? (() => {");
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
  const readHistory = new Function("document", "prompt", "submitOpts", "ownsView", `${source} return historyPayload;`);
  const history = readHistory(document, 'next question', undefined, () => true);
  assert.deepEqual(readHistory(document, 'next question', undefined, () => false), []);
  assert.deepEqual(history, [
    { role: "user", content: "first question" },
    { role: "user", content: "try again" },
    { role: "assistant", content: "an answer" },
  ]);
});
