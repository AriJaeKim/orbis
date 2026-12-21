const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const start = html.indexOf("async function updateThreadAction(");
const source = html.slice(start, html.indexOf("\n  }", start) + 4);

for (const [status, payload, expected] of [
  [413, { error: { code: "thread_store_full" } }, /HTTP 413.*thread_store_full/],
  [500, { error: { message: "Save failed" } }, /HTTP 500.*Save failed/],
  [400, { error: "invalid_title" }, /HTTP 400.*invalid_title/],
  [400, { message: "Invalid title" }, /HTTP 400.*Invalid title/],
  [503, { code: "offline" }, /HTTP 503.*offline/],
  [502, undefined, /HTTP 502/],
  [405, {}, /Install the Fleet Watch daemon update/],
  [409, {}, /active work/],
]) {
  test("thread action failure " + status + " " + JSON.stringify(payload), async () => {
    const update = vm.runInNewContext("(" + source + ")", {
      MAIN_CONSOLE_ID: "main",
      fetch: async () => new Response(JSON.stringify(payload), { status }),
    });
    await assert.rejects(update("t3:one", { pinned: true }), expected);
  });
}
