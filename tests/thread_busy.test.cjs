const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
const source = html.slice(html.indexOf("const THREAD_BUSY_RETRY_MS"), html.indexOf("const onboardingDraft ="));

for (const action of ["timer", "Retry now", "Cancel", "other conflict"]) {
  test("busy thread pending send - " + action, async () => {
    let timer, calls = 0;
    const buttons = {};
    const ctx = vm.createContext({
      document: { createElement: () => ({ addEventListener(_, fn) { buttons[this.textContent] = fn; } }) },
      setTimeout(fn) { timer = fn; return fn; },
      clearTimeout(fn) { assert.equal(fn, timer); timer = null; }
    });
    vm.runInContext(source, ctx);
    const receipt = { append() {} };
    const code = action === "other conflict" ? "duplicate" : "thread_prompt_already_running";
    const pending = ctx.sendThreadPrompt(async () => ++calls === 1
      ? { status: 409, json: async () => ({ error: { code } }) }
      : { status: 200, json: async () => ({ reply: "done" }) }, receipt, new AbortController());
    await new Promise(setImmediate);
    assert.equal(calls, 1);
    if (action === "other conflict") {
      assert.equal((await pending).data.error.code, code);
      assert.equal(timer, undefined);
      return;
    }
    assert.match(receipt.textContent, /queued to send next/);
    if (action === "timer") timer();
    else buttons[action]();
    if (action === "Cancel") {
      await assert.rejects(pending, { name: "AbortError" });
      assert.equal(calls, 1);
    } else {
      assert.equal((await pending).data.reply, "done");
      assert.equal(calls, 2);
    }
    assert.equal(timer, null);
  });
}
