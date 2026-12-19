import test from "node:test";
import assert from "node:assert/strict";
import inbox from "../web/assets/runtime_approvals.js";
const { bindInbox } = inbox;

class Element {
  constructor(tag) { this.tag = tag; this.children = []; this.style = {}; }
  set innerHTML(_) { throw Error("Unsafe rendering"); }
  addEventListener(event, handler) { this[event] = handler; }
  appendChild(child) { this.children.push(child); }
  replaceChildren() { this.children = []; }
  querySelectorAll(selector) {
    return this.children.flatMap(child => [
      ...(selector.split(", ").includes(child.tag) ? [child] : []),
      ...child.querySelectorAll(selector)
    ]);
  }
}

for (const action of ["Approve", "Reject", "Cancel"]) {
  test(action + " sends one bound action and refreshes", async t => {
    const item = { id: "apr-1", revision: "r1", kind: "clarification",
      summary: "<img onerror=bad>", state: "waiting_for_input", thread_id: "thread",
      run_id: "run", prompt_id: "prompt", action_sha256: "a".repeat(64) };
    const panel = new Element(), refresh = new Element(), list = new Element(), status = {};
    globalThis.document = { createElement: tag => new Element(tag) };
    t.after(() => { delete globalThis.document; });
    const calls = [];
    t.mock.method(globalThis, "fetch", async (url, init) => {
      calls.push([url, init]);
      return Response.json({ ok: true, requests: calls.length === 1
        ? [item, { ...item, state: "cancelled" }] : [] });
    });
    bindInbox(panel, refresh, status, list);
    await refresh.click();
    assert.equal(list.children.length, 1);
    const fields = list.querySelectorAll("div").map(node => node.textContent);
    assert.ok(fields.includes(item.summary));
    assert.ok(fields.includes("action_sha256 = " + item.action_sha256));
    list.querySelectorAll("textarea")[0].value = "go";
    const buttons = list.querySelectorAll("button");
    const pending = buttons.find(node => node.textContent === action).click();
    assert.ok(refresh.disabled && buttons.every(button => button.disabled));
    buttons[0].click();
    await pending;
    assert.deepEqual(calls.map(([url]) => url), ["/v1/runtime-requests",
      action === "Cancel" ? "/v1/runtime-requests/apr-1/cancel" : "/v1/approvals/apr-1/decide",
      "/v1/runtime-requests"]);
    const init = calls[1][1];
    assert.equal(init.method, "POST");
    const body = JSON.parse(init.body);
    if (action === "Cancel") assert.ok(body.reason);
    else {
      assert.ok(body.attemptId && body.actor);
      assert.equal(body.decision, action.toLowerCase());
      assert.equal(body.revision, item.revision);
      assert.equal(body.action_sha256, item.action_sha256);
      assert.equal(body.response, "go");
    }
    assert.equal(list.children.length, 0);
    assert.equal(refresh.disabled, false);
  });
}
