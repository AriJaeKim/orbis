import test from "node:test";
import assert from "node:assert/strict";
import inbox from "../web/assets/runtime_approvals.js";
const { bindInbox, createOpenRequests } = inbox;

class Element {
  constructor(tag) { this.tag = tag; this.children = []; this.style = {}; this.dataset = {}; }
  set innerHTML(_) { throw Error("Unsafe rendering"); }
  setAttribute() {}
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
const T3_ID = "t3r-" + "c".repeat(48);
const t3Card = {
  id: T3_ID, revision: "rev-1", action_sha256: "d".repeat(64),
  thread_id: "thr-9", run_id: "run-9", project_id: "proj-1",
  requested_by: "t3", requested_at: "2026-12-30T00:00:00Z", state: "pending",
  body: { kind: "approval", title: "Deploy check", action: "exec", target: "cmd", scope: "ws", effect: "run", allowed: ["accept", "decline"] },
};

function setup(t, respond, approvalsRespond = () => Response.json({ ok: true, pending: [] })) {
  const panel = new Element(), refresh = new Element(), list = new Element(), status = {};
  globalThis.document = { createElement: tag => new Element(tag), getElementById: () => null, querySelector: () => null };
  t.after(() => { delete globalThis.document; });
  const calls = [];
  let nativeCalls = 0;
  t.mock.method(globalThis, "fetch", async (url, init) => {
    if (url === "/v1/approvals") return approvalsRespond(init);
    calls.push([url, init]);
    nativeCalls++;
    return respond(nativeCalls, init);
  });
  const count = { hidden: true };
  const bound = bindInbox(panel, refresh, status, list, count);
  return { panel, refresh, list, status, calls, count, bound };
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

test("a retried decision keeps its attempt ID until the daemon confirms it", async t => {
  let fail = true;
  const { refresh, list, calls } = setup(t, (_, init) => {
    if (init.method === "POST" && fail) throw Error("offline");
    return Response.json({ ok: true, requests: [item] });
  });
  await refresh.click();
  const decide = async (text) => {
    list.querySelectorAll("textarea")[0].value = text;
    await list.querySelectorAll("button").find(b => b.textContent === "Approve").click();
    return JSON.parse(calls.filter(([, init]) => init.method === "POST").at(-1)[1].body).attemptId;
  };
  const first = await decide("go");
  assert.equal(await decide("go"), first);
  const changed = await decide("go now");
  assert.notEqual(changed, first);
  fail = false;
  assert.equal(await decide("go"), first);
  assert.notEqual(await decide("go"), first, "a confirmed attempt is not reused");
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

const refs = (items, extra = {}) => ({ status: "ok", truncated: false,
  items: items.map(({ id, revision }) => ({ id, revision, requested_at_ms: 1 })), ...extra });
const ids = list => list.querySelectorAll("strong").length;

test("stream references update the badge, and reload only an open panel that is out of date", async t => {
  let requests = [item];
  const { panel, list, calls, count, bound } = setup(t, () => Response.json({ ok: true, requests }));
  await bound.sync(refs([item]));
  assert.deepEqual([count.textContent, count.hidden, calls.length], ["1", false, 0]);
  panel.open = true;
  await bound.sync(refs([item]));
  assert.deepEqual([calls.length, ids(list)], [1, 1]);
  await bound.sync(refs([item]));
  const more = { ...item, id: "apr-2" };
  requests = [item, more];
  await bound.sync(refs([item], { truncated: true }));
  assert.deepEqual([calls.length, ids(list), count.textContent], [2, 2, "2"]);
  await bound.sync(refs([item], { truncated: true }));
  assert.deepEqual([calls.length, count.textContent], [2, "1+"]);
  await bound.sync({ status: "unavailable", truncated: false, items: [] });
  assert.deepEqual([calls.length, ids(list), count.textContent], [2, 2, "1+"]);
  requests = [{ ...item, revision: "r2" }];
  await bound.sync(refs(requests));
  assert.equal(calls.length, 3);
  requests = [];
  await bound.sync(refs([]));
  assert.deepEqual([calls.length, ids(list), count.hidden], [4, 0, true]);
});

test("a stream change never interrupts typing or a decision in flight", async t => {
  const other = { ...item, id: "apr-2" };
  let requests = [item], release;
  const { panel, refresh, list, calls, status, bound } = setup(t, (n, init) => init.method === "POST"
    ? new Promise(resolve => { release = () => resolve(Response.json({ ok: true })); })
    : Response.json({ ok: true, requests }));
  panel.open = true;
  await refresh.click();
  const row = list.children[0];
  list.querySelectorAll("textarea")[0].value = "draft";
  document.activeElement = row;
  requests = [item, other];
  await bound.sync(refs(requests));
  assert.equal(calls.length, 1);
  assert.equal(list.children[0], row);
  assert.equal(status.textContent, "Requests changed. Refresh to view.");
  document.activeElement = null;
  await refresh.click();
  assert.equal(list.querySelectorAll("textarea")[0].value, "draft");
  const decision = list.querySelectorAll("button")[0].click();
  await new Promise(resolve => setImmediate(resolve));
  const third = { ...item, id: "apr-3" };
  await bound.sync(refs([other, third]));
  assert.equal(calls.length, 3);
  requests = [other];
  release();
  await decision;
  assert.equal(calls.length, 4);
});

test("open secret prompts are polled while open and once more after they close", () => {
  const polls = [], synced = [];
  const open = createOpenRequests({ sync: approvals => synced.push(approvals) }, options => polls.push(options));
  const apply = (items, status = "ok") => open.apply({ approvals: refs([]), secrets: { status, truncated: false, items } });
  apply([]);
  assert.equal(polls.length, 0);
  apply([{ request_id: "sec_1" }]);
  apply([], "unavailable");
  assert.deepEqual(polls, [{ force: true }]);
  apply([]);
  apply([]);
  assert.equal(polls.length, 2);
  assert.equal(synced.length, 5);
  createOpenRequests(null, () => {}).apply({ approvals: refs([]), secrets: { status: "ok", items: [] } });
});

test("truncated prefix shift reloads an open panel even when shown already contains the shifted items", async t => {
  const two = { ...item, id: "apr-2" }, three = { ...item, id: "apr-3" };
  let requests = [item, two, three];
  const { panel, list, calls, bound } = setup(t, () => Response.json({ ok: true, requests }));
  panel.open = true;
  await bound.sync(refs([item, two], { truncated: true }));
  assert.deepEqual([calls.length, ids(list)], [1, 3]);
  await bound.sync(refs([item, two], { truncated: true }));
  assert.equal(calls.length, 1);
  requests = [two, three];
  await bound.sync(refs([two, three], { truncated: true }));
  assert.deepEqual([calls.length, ids(list)], [2, 2]);
});

test("reconcile recovers after a failed update when the stream reconnects with the same items", async t => {
  let fail = false;
  const { panel, refresh, list, calls, status, bound } = setup(t, () => {
    if (fail) throw Error("offline");
    return Response.json({ ok: true, requests: [item] });
  });
  panel.open = true;
  await bound.sync(refs([item]));
  assert.equal(calls.length, 1);
  assert.ok(list.querySelectorAll("button").every(button => !button.disabled));
  fail = true;
  await refresh.click();
  assert.equal(calls.length, 2);
  assert.match(status.textContent, /unavailable/);
  assert.ok(list.querySelectorAll("button").every(button => button.disabled));
  fail = false;
  await bound.sync(refs([item]));
  assert.equal(calls.length, 3);
  assert.equal(status.textContent, "1 pending");
  assert.ok(list.querySelectorAll("button").every(button => !button.disabled));
});

test("T3 section renders below native rows with distinct N+ and N+? badges and survives 503", async t => {
  let t3Resp = () => Response.json({ ok: true, pending: [], t3: { status: "ok", truncated: true, items: [t3Card] } });
  let lastInit = null;
  const { refresh, list, count, status } = setup(
    t,
    () => Response.json({ ok: true, requests: [item] }),
    (init) => { lastInit = init; return t3Resp(); },
  );
  await refresh.click();
  assert.equal(lastInit.credentials, "same-origin");
  assert.equal(lastInit.cache, "no-store");
  assert.equal(lastInit.redirect, "error");
  assert.equal(list.children.length, 2);
  assert.equal(list.children[1].className, "fw-t3-approvals-section");
  assert.equal(count.textContent, "2+");
  assert.equal(count.hidden, false);

  // needs_enrollment -> N+? badge (no fake 0) and enrollment banner
  t3Resp = () => Response.json({ ok: true, pending: [], t3: { status: "needs_enrollment", truncated: false, items: [] } });
  await refresh.click();
  assert.equal(count.textContent, "1+?");
  assert.equal(count.hidden, false);

  // 503 on /v1/approvals -> native apr-* stays functional with 1+? badge
  t3Resp = () => Response.json({ ok: false, error: { code: "t3_unavailable" } }, { status: 503 });
  await refresh.click();
  assert.equal(count.textContent, "1+?");
  assert.equal(list.children[0].tag, "article");
  assert.match(status.textContent, /1 pending/);
});

test("needs_enrollment with zero native rows shows ? badge instead of fake 0", async t => {
  const { refresh, count, status } = setup(
    t,
    () => Response.json({ ok: true, requests: [] }),
    () => Response.json({ ok: true, pending: [], t3: { status: "needs_enrollment", truncated: false, items: [] } }),
  );
  await refresh.click();
  assert.equal(count.textContent, "?");
  assert.equal(count.hidden, false);
  assert.match(status.textContent, /Confirm ownership/);
});

test("T3 module import failure does not break native approvals and shows unavailable status", async t => {
  const panel = new Element(), refresh = new Element(), list = new Element(), status = {};
  globalThis.document = { createElement: tag => new Element(tag), getElementById: () => null, querySelector: () => null };
  t.after(() => { delete globalThis.document; });
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url, init) => {
    calls.push([url, init]);
    return Response.json({ ok: true, requests: calls.length === 1 ? [item] : [] });
  });
  const count = { hidden: true };
  bindInbox(panel, refresh, status, list, count, { t3Import: () => Promise.reject(new Error("404")) });
  await refresh.click();
  assert.equal(count.textContent, "1+?");
  assert.equal(count.hidden, false);
  const approveBtn = list.children[0].querySelectorAll("button").find(b => b.textContent === "Approve");
  await approveBtn.click();
  assert.equal(calls[1][0], "/v1/approvals/apr-1/decide");
});

test("T3 fetch network error and 401 show ? unavailable instead of fake 0", async t => {
  for (const responder of [
    () => Promise.reject(new Error("network down")),
    () => Response.json({ ok: false, error: { code: "owner_session_required" } }, { status: 401 }),
  ]) {
    const { refresh, count } = setup(t, () => Response.json({ ok: true, requests: [] }), responder);
    await refresh.click();
    assert.equal(count.textContent, "?");
    assert.equal(count.hidden, false);
  }
});

test("T3 polling and badge update on boot even while inbox panel is closed", async t => {
  const { count, bound } = setup(
    t,
    () => Response.json({ ok: true, requests: [] }),
    () => Response.json({ ok: true, pending: [], t3: { status: "ok", truncated: true, items: [t3Card] } }),
  );
  await new Promise(resolve => setTimeout(resolve, 25));
  bound.stopPolling();
  assert.equal(count.textContent, "1+");
  assert.equal(count.hidden, false);
  assert.ok(bound.getT3Controller());
});

test("pending native secrets render with Enter secret and Cancel buttons calling __fwOpenSecretModal", async t => {
  const opened = [], cancelled = [];
  globalThis.__fwGetPendingSecrets = () => [{ request_id: "sec-7", label: "Deploy Key", hint: "Paste PEM", delivery: "file" }];
  globalThis.__fwOpenSecretModal = (id) => { opened.push(id); return true; };
  globalThis.__fwCancelSecretPrompt = async (id) => { cancelled.push(id); return { ok: true }; };
  t.after(() => {
    delete globalThis.__fwGetPendingSecrets;
    delete globalThis.__fwOpenSecretModal;
    delete globalThis.__fwCancelSecretPrompt;
  });
  const { refresh, list, count } = setup(t, () => Response.json({ ok: true, requests: [] }));
  await refresh.click();
  assert.equal(count.textContent, "1");
  const btns = list.querySelectorAll("button");
  btns.find(b => b.textContent === "Enter secret").click();
  await btns.find(b => b.textContent === "Cancel").click();
  assert.deepEqual(opened, ["sec-7"]);
  assert.deepEqual(cancelled, ["sec-7"]);
});

test("inbox T3 container is attached before setSection so inline edits sync immediately and across unchanged polls", async t => {
  const t3Payload = { status: "ok", truncated: false, items: [t3Card] };
  const { refresh, list, bound } = setup(
    t,
    () => Response.json({ ok: true, requests: [] }),
    () => Response.json({ ok: true, pending: [], t3: t3Payload }),
  );
  // Simulate real DOM isConnected: newly created nodes start detached until replaceChildren attaches them to a connected list.
  const origCreate = document.createElement;
  document.createElement = (tag) => {
    const node = origCreate(tag);
    node.isConnected = false;
    return node;
  };
  list.isConnected = true;
  const origReplace = list.replaceChildren.bind(list);
  list.replaceChildren = (...children) => {
    for (const prev of list.children) prev.isConnected = false;
    for (const next of children) next.isConnected = true;
    origReplace(...children);
  };

  await refresh.click();
  const ctrl = bound.getT3Controller();
  assert.ok(ctrl);
  const inboxSection = list.children.find(c => c.className === "fw-t3-approvals-section");
  assert.equal(inboxSection?.isConnected, true);

  const inlineBox = document.createElement("div");
  inlineBox.isConnected = true;
  ctrl.renderInto(inlineBox, { threadId: t3Card.thread_id, targetDoc: document, surface: "inline" });

  const inlineFb = inlineBox.querySelectorAll("textarea")[0];
  const inboxFb = inboxSection.querySelectorAll("textarea")[0];
  assert.ok(inlineFb && inboxFb);

  inlineFb.value = "inline draft before poll";
  inlineFb.input();
  assert.equal(inboxFb.value, "inline draft before poll");

  // Unchanged poll must preserve the synced inbox value.
  ctrl.setSection(t3Payload);
  assert.equal(inboxSection.querySelectorAll("textarea")[0].value, "inline draft before poll");
});
