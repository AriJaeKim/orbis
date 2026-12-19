import test from "node:test";
import assert from "node:assert/strict";
import inbox from "../web/assets/runtime_approvals.js";
const { bindInbox } = inbox;

class Element {
  constructor(tag) { this.tag = tag; this.children = []; this.style = {}; }
  set innerHTML(_) { throw Error("Unsafe rendering"); }
  addEventListener(event, handler) { this[event] = handler; }
  appendChild(child) { this.children.push(child); }
  replaceChildren(...children) { this.children = children; }
  contains(node) { return this.children.includes(node); }
  querySelectorAll(selector) {
    return this.children.flatMap(child => [
      ...(selector.split(", ").includes(child.tag) ? [child] : []),
      ...child.querySelectorAll(selector)
    ]);
  }
}

const item = { id: "apr-1", revision: "r1", kind: "clarification",
  summary: "<img onerror=bad>", state: "waiting_for_input", thread_id: "thread",
  run_id: "run", prompt_id: "prompt", action_sha256: "a".repeat(64) };

function setup(t, respond) {
  const panel = new Element(), refresh = new Element(), list = new Element(), status = {};
  globalThis.document = { createElement: tag => new Element(tag) };
  t.after(() => { delete globalThis.document; });
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url, init) => {
    calls.push([url, init]);
    return respond(calls.length, init);
  });
  bindInbox(panel, refresh, status, list);
  return { refresh, list, status, calls };
}

for (const action of ["Approve", "Reject", "Cancel"]) {
  test(action + " sends one bound action and refreshes", async t => {
    const { refresh, list, calls } = setup(t, n =>
      Response.json({ ok: true, requests: n === 1 ? [item, { ...item, state: "cancelled" }] : [] }));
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

for (const [action, unit] of [["Approve", "\u754c"], ["Reject", '"']]) {
  test(action + " checks the exact serialized UTF-8 size before sending", async t => {
    const { refresh, list, calls, status } = setup(t, () => Response.json({ ok: true, requests: [item] }));
    await refresh.click();
    const field = list.querySelectorAll("textarea")[0];
    const button = list.querySelectorAll("button").find(b => b.textContent === action);
    const overhead = Buffer.byteLength(JSON.stringify({
      decision: action.toLowerCase(), revision: item.revision, actor: "web-operator",
      attemptId: crypto.randomUUID(), action_sha256: item.action_sha256, response: ""
    }));
    const room = 4096 - overhead;
    const cost = Buffer.byteLength(JSON.stringify(unit)) - 2;
    const fits = unit.repeat(Math.floor(room / cost)) + "x".repeat(room % cost);
    assert.ok(fits.length + 1 <= field.maxLength);
    field.value = fits + "x";
    await button.click();
    assert.equal(calls.length, 1);
    assert.match(status.textContent, /4097.*4096/);
    assert.equal(list.querySelectorAll("textarea")[0].value, fits + "x");
    assert.equal(button.disabled, false);
    field.value = fits;
    await button.click();
    assert.equal(calls.length, 3);
    assert.equal(Buffer.byteLength(calls[1][1].body), 4096);
    assert.equal(JSON.parse(calls[1][1].body).response, fits);
  });
}

test("failed decision and reordered refresh keep raw drafts bound to their own request", async t => {
  const other = { ...item, id: "apr-2", kind: "plan_decision" };
  let requests = [item, other];
  const { refresh, list, calls, status } = setup(t, (_, init) => {
    if (init.method === "POST") return new Response(null, { status: 409 });
    return Response.json({ ok: true, requests });
  });
  await refresh.click();
  const [first, second] = list.querySelectorAll("textarea");
  first.value = "  keep\nthis  ";
  second.value = "other";
  const oldButton = list.querySelectorAll("button")[0];
  requests = [other, item];
  await oldButton.click();
  assert.match(status.textContent, /unconfirmed/);
  assert.deepEqual(list.querySelectorAll("textarea").map(f => f.value), ["other", first.value]);
  await oldButton.click();
  assert.equal(calls.length, 3);
  await list.children[1].querySelectorAll("button")[1].click();
  assert.equal(calls[3][0], "/v1/approvals/apr-1/decide");
  assert.equal(JSON.parse(calls[3][1].body).response, "keep\nthis");
  requests = [{ ...other, revision: "r2" }, { ...item, action_sha256: "b".repeat(64) },
    { ...item, id: "apr-3" }];
  await refresh.click();
  assert.deepEqual(list.querySelectorAll("textarea").map(f => f.value), ["", "", ""]);
});

test("failed reload keeps drafts editable and blocks stale actions until refresh", async t => {
  let requests = [item];
  const { refresh, list, calls, status } = setup(t, n => {
    if (n === 2 || n === 3) throw Error("offline");
    return Response.json({ ok: true, requests });
  });
  await refresh.click();
  const field = list.querySelectorAll("textarea")[0];
  field.value = "draft";
  await list.querySelectorAll("button")[0].click();
  assert.match(status.textContent, /unconfirmed.*unavailable/);
  assert.equal(list.querySelectorAll("textarea")[0].value, "draft");
  assert.equal(field.disabled, false);
  assert.ok(list.querySelectorAll("button").every(button => button.disabled));
  await list.querySelectorAll("button")[0].click();
  assert.equal(calls.length, 3);
  field.value = "edited";
  await refresh.click();
  assert.equal(list.querySelectorAll("textarea")[0].value, "edited");
  assert.ok(list.querySelectorAll("button").every(button => !button.disabled));
  requests = [];
  await refresh.click();
  requests = [item];
  await refresh.click();
  assert.equal(list.querySelectorAll("textarea")[0].value, "");
});
