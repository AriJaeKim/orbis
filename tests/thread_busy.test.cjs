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

for (const action of ["Confirm", "Cancel", "abort"]) {
  test("delegate confirmation waits for explicit consent and preserves the exact request - " + action, async () => {
    const buttons = {};
    const ctx = vm.createContext({
      document: { createElement: () => ({ addEventListener(_, fn) { buttons[this.textContent] = fn; } }) },
      setTimeout() { assert.fail("confirmation must not have a retry timer"); }
    });
    vm.runInContext(source, ctx);
    const controller = new AbortController();
    const receipt = { append() {} };
    const original = { thread_id: "origin", prompt_id: "one", prompt: "Send email", delegate_mode: "full",
      history: [{ role: "user", content: "earlier" }], attachments: [{ upload_id: "att-one.png" }] };
    let body = JSON.stringify(original);
    const requests = [];
    const pending = ctx.sendThreadPrompt(async () => {
      requests.push(JSON.parse(body));
      const code = "auto_delegate_requires_confirmation";
      return requests.length === 1
        ? { status: 409, json: async () => ({ error: action === "Cancel" ? code : { code } }) }
        : { status: 200, json: async () => ({ reply: "sent" }) };
    }, receipt, controller, () => { body = ctx.inlinePromptBody(body); });
    await new Promise(setImmediate);
    assert.deepEqual(requests, [original]);
    assert.match(receipt.textContent, /without starting a worker/);
    assert.doesNotMatch(receipt.textContent, /auto_delegate_requires_confirmation|Retry/);
    if (action === "abort") controller.abort();
    else buttons[action]();
    buttons.Confirm();
    buttons.Cancel();
    if (action === "Confirm") {
      assert.equal((await pending).data.reply, "sent");
      assert.deepEqual(requests, [original, { ...original, delegate_mode: "off" }]);
    } else {
      await assert.rejects(pending, { name: "AbortError" });
      assert.equal(requests.length, 1);
    }
  });
}
