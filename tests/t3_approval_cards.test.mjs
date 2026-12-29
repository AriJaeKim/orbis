import test from "node:test";
import assert from "node:assert/strict";
import {
  T3_ID_RE,
  MAX_FEEDBACK_CHARS,
  isValidT3Id,
  sanitizeFeedback,
  parseApprovalCard,
  parseApprovalSection,
  mapT3Error,
  createT3ApprovalController,
  mountInlineApprovalBar,
} from "../web/assets/t3_approval_cards.js";

const VALID_ID = "t3r-" + "a".repeat(48);
const VALID_ID_2 = "t3r-" + "b".repeat(48);
const SHA = "f".repeat(64);

class FakeEl {
  constructor(tag) {
    this.tag = tag;
    this.children = [];
    this.style = {};
    this.dataset = {};
    this.attrs = {};
    this.listeners = {};
    this.parentNode = null;
    this.textContent = "";
    this.value = "";
    this.disabled = false;
    this.hidden = false;
    this.checked = false;
  }
  set innerHTML(_) { throw new Error("Unsafe innerHTML usage"); }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  getAttribute(k) { return this.attrs[k]; }
  addEventListener(evt, fn) { (this.listeners[evt] ||= []).push(fn); }
  dispatch(evt, ev = {}) { for (const fn of this.listeners[evt] || []) fn(ev); }
  click() { if (!this.disabled) this.dispatch("click"); }
  appendChild(child) { child.parentNode = this; this.children.push(child); return child; }
  insertBefore(child, ref) {
    child.parentNode = this;
    const idx = this.children.indexOf(ref);
    if (idx < 0) this.children.push(child);
    else this.children.splice(idx, 0, child);
    return child;
  }
  replaceChildren(...nodes) {
    this.children = [];
    for (const n of nodes) this.appendChild(n);
  }
  querySelectorAll(tag) {
    return this.children.flatMap((c) => [
      ...(c.tag === tag ? [c] : []),
      ...c.querySelectorAll(tag),
    ]);
  }
  allText() {
    return [this.textContent, ...this.children.map((c) => c.allText())].join("\n");
  }
}

function makeDoc() {
  const byId = new Map();
  return {
    hidden: false,
    createElement(tag) {
      const el = new FakeEl(tag);
      Object.defineProperty(el, "id", {
        get: () => el._id || "",
        set: (v) => { el._id = v; if (v) byId.set(v, el); },
      });
      return el;
    },
    getElementById: (id) => byId.get(id) || null,
    addEventListener() {},
    removeEventListener() {},
  };
}

function makeCard(overrides = {}) {
  return {
    id: VALID_ID,
    revision: "rev-1",
    action_sha256: SHA,
    thread_id: "thr-1",
    run_id: "run-1",
    project_id: "proj-1",
    requested_by: "t3-agent",
    requested_at: "2026-12-30T00:00:00Z",
    state: "pending",
    body: {
      kind: "approval",
      title: "Run migration",
      action: "exec",
      target: "db/migrate",
      scope: "workspace",
      effect: "modifies schema",
      allowed: ["accept", "decline"],
    },
    ...overrides,
  };
}

test("strict T3 ID grammar and ApprovalSection/ApprovalCard validation", () => {
  assert.ok(T3_ID_RE.test(VALID_ID));
  assert.equal(isValidT3Id(VALID_ID), true);
  assert.equal(isValidT3Id("apr-123"), false);
  assert.equal(isValidT3Id("t3r-short"), false);
  assert.equal(isValidT3Id("t3r-" + "A".repeat(48)), false);

  assert.equal(parseApprovalCard(makeCard({ id: "apr-1" })), null);
  assert.equal(parseApprovalCard(makeCard({ body: { kind: "unknown" } })), null);
  assert.equal(parseApprovalCard(makeCard({ body: { kind: "secret", label: "x", hint: "y", delivery: "token" } })), null);
  assert.ok(parseApprovalCard(makeCard({ body: { kind: "secret", label: "x", hint: "y", delivery: "t3_only" } })));

  assert.equal(parseApprovalSection(null), null);
  assert.equal(parseApprovalSection({ status: "bogus", items: [] }).status, "unavailable");
  const parsed = parseApprovalSection({
    status: "ok",
    truncated: true,
    items: [makeCard(), makeCard({ id: "apr-bad" })],
  });
  assert.equal(parsed.status, "ok");
  assert.equal(parsed.truncated, true);
  assert.equal(parsed.items.length, 1);
});

test("XSS payloads render via textContent only and t3_only secret has zero inputs", () => {
  const doc = makeDoc();
  const xss = '<img src=x onerror="alert(1)"><script>evil()</script>';
  const ctrl = createT3ApprovalController({ document: doc });
  ctrl.setSection({
    status: "ok",
    truncated: false,
    items: [
      makeCard({
        requested_by: xss,
        body: { kind: "approval", title: xss, action: xss, target: xss, scope: xss, effect: xss, allowed: ["accept"] },
      }),
      makeCard({
        id: VALID_ID_2,
        body: { kind: "secret", label: xss, hint: xss, delivery: "t3_only" },
      }),
    ],
  });
  const box = doc.createElement("div");
  ctrl.renderInto(box, { targetDoc: doc });
  assert.equal(box.children.length, 2);
  assert.ok(box.children[0].allText().includes(xss));
  const secretCard = box.children[1];
  assert.ok(secretCard.allText().includes("Waiting in T3"));
  assert.equal(secretCard.querySelectorAll("input").length, 0);
  assert.equal(secretCard.querySelectorAll("textarea").length, 0);
  assert.equal(secretCard.querySelectorAll("button").length, 0);
});

test("202 unconfirmed locks card to Check status only and resolves on recorded", async () => {
  const doc = makeDoc();
  const calls = [];
  let refreshed = 0;
  const ctrl = createT3ApprovalController({
    document: doc,
    onRefresh: async () => { refreshed++; },
    fetchImpl: async (url, init) => {
      calls.push({ url, init, body: JSON.parse(init.body) });
      if (url.endsWith("/respond")) {
        return new Response(JSON.stringify({ ok: true, status: "unconfirmed" }), { status: 202 });
      }
      return new Response(JSON.stringify({ ok: true, status: "recorded" }), { status: 200 });
    },
  });
  const card = makeCard();
  ctrl.setSection({ status: "ok", truncated: false, items: [card] });

  const box = doc.createElement("div");
  ctrl.subscribe(() => ctrl.renderInto(box, { targetDoc: doc }));
  ctrl.renderInto(box, { targetDoc: doc });

  const acceptBtn = box.querySelectorAll("button").find((b) => b.textContent === "Accept");
  const p1 = ctrl.submitReply(card, { kind: "approval", decision: "accept" });
  // Synchronous double-submit lock prevents a second POST while in flight.
  const p2 = ctrl.submitReply(card, { kind: "approval", decision: "accept" });
  const [r1, r2] = await Promise.all([p1, p2]);
  assert.equal(r1.status, "unconfirmed");
  assert.equal(r2.locked, true);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, `/v1/approvals/${VALID_ID}/respond`);
  assert.equal(calls[0].init.credentials, "same-origin");
  assert.equal(calls[0].init.cache, "no-store");
  assert.equal(calls[0].init.redirect, "error");
  assert.equal(calls[0].init.headers.Authorization, undefined);
  assert.equal(calls[0].init.headers["X-FW-Run-Id"], undefined);

  // Reply buttons are gone; only Check status remains.
  const buttonsAfter = box.querySelectorAll("button");
  assert.deepEqual(buttonsAfter.map((b) => b.textContent), ["Check status"]);
  assert.ok(acceptBtn);

  const checkRes = await ctrl.checkStatus(card);
  assert.equal(checkRes.ok, true);
  assert.equal(calls.length, 2);
  assert.equal(calls[1].url, `/v1/approvals/${VALID_ID}/check`);
  assert.equal(calls[1].body.attemptId, calls[0].body.attemptId);
  assert.equal(calls[1].body.revision, card.revision);
  assert.equal(calls[1].body.action_sha256, card.action_sha256);
  assert.equal(refreshed, 1);
});

test("error mapping covers 503 t3_rpc_unavailable, 503 replies_stopped, needs_enrollment, and stale 409", async () => {
  assert.match(mapT3Error(503, "t3_rpc_unavailable").message, /T3 reply channel unavailable/);
  assert.match(mapT3Error(503, "replies_stopped").message, /Emergency Stop/);
  assert.match(mapT3Error(403, "owner_enrollment_required").message, /Confirm ownership/);
  assert.match(mapT3Error(401, "owner_session_required").message, /Owner sign-in required/);

  const doc = makeDoc();
  const card = makeCard();
  for (const [status, code, expectStale] of [
    [503, "t3_rpc_unavailable", false],
    [503, "replies_stopped", false],
    [409, "stale_request", true],
  ]) {
    const ctrl = createT3ApprovalController({
      document: doc,
      fetchImpl: async () => new Response(JSON.stringify({ ok: false, error: { code } }), { status }),
    });
    ctrl.setSection({ status: "ok", truncated: false, items: [card] });
    const res = await ctrl.submitReply(card, { kind: "approval", decision: "accept" });
    assert.equal(res.ok, false);
    assert.equal(res.code, code);
    const box = doc.createElement("div");
    ctrl.renderInto(box, { targetDoc: doc });
    assert.equal(box.querySelectorAll("button").length === 0, expectStale);
  }
});

test("question card submits option IDs (never labels)", async () => {
  const doc = makeDoc();
  const sent = [];
  const ctrl = createT3ApprovalController({
    document: doc,
    fetchImpl: async (_url, init) => {
      sent.push(JSON.parse(init.body));
      return new Response(JSON.stringify({ ok: true, status: "recorded" }), { status: 200 });
    },
  });
  const qCard = makeCard({
    body: {
      kind: "question",
      questions: [{
        id: "q1", text: "Choose target", mode: "single", allow_text: false, required: true,
        options: [{ id: "opt_1", label: "Staging", description: "Safe env" }],
      }],
    },
  });
  ctrl.setSection({ status: "ok", truncated: false, items: [qCard] });
  const box = doc.createElement("div");
  ctrl.renderInto(box, { targetDoc: doc });
  const radio = box.querySelectorAll("input")[0];
  radio.checked = true;
  radio.dispatch("change");
  box.querySelectorAll("button").find((b) => b.textContent === "Submit answers").click();
  await new Promise((r) => setImmediate(r));
  assert.equal(sent.length, 1);
  assert.deepEqual(sent[0].reply, {
    kind: "question",
    answers: [{ kind: "single", question_id: "q1", option_id: "opt_1" }],
  });
});

test("inline approval bar mounts before composer and tracks fw:active-thread-changed", () => {
  const doc = makeDoc();
  const parent = doc.createElement("div");
  const composer = doc.createElement("div");
  composer.id = "promptComposer";
  parent.appendChild(composer);

  const listeners = {};
  const win = {
    __fwActiveChatThreadId: "t3:thr-1",
    addEventListener: (e, fn) => { listeners[e] = fn; },
    removeEventListener: (e) => { delete listeners[e]; },
  };
  const ctrl = createT3ApprovalController({ document: doc, window: win });
  const card1 = makeCard({ id: VALID_ID, thread_id: "thr-1" });
  const card2 = makeCard({ id: VALID_ID_2, thread_id: "thr-2" });
  ctrl.setSection({ status: "ok", truncated: false, items: [card1, card2] });

  const mounted = mountInlineApprovalBar(ctrl, { document: doc, window: win, composerEl: composer });
  assert.equal(parent.children[0], mounted.bar);
  assert.equal(parent.children[1], composer);
  assert.equal(mounted.bar.hidden, false);
  assert.equal(mounted.bar.children.length, 1);
  assert.equal(mounted.bar.children[0].dataset.t3ApprovalId, VALID_ID);

  // Switch active thread to thr-2
  win.__fwActiveChatThreadId = "thr-2";
  listeners["fw:active-thread-changed"]({ detail: { threadKey: "thr-2" } });
  assert.equal(mounted.bar.hidden, false);
  assert.equal(mounted.bar.children[0].dataset.t3ApprovalId, VALID_ID_2);

  // Switch to unrelated thread -> bar hides
  win.__fwActiveChatThreadId = "main-console";
  listeners["fw:active-thread-changed"]({ detail: { threadKey: "main-console" } });
  assert.equal(mounted.bar.hidden, true);
  assert.equal(mounted.bar.children.length, 0);
  mounted.destroy();
});

test("server-projected non-pending card.state blocks fresh reply buttons", () => {
  const doc = makeDoc();
  const ctrl = createT3ApprovalController({ document: doc });
  for (const [state, expectCheck] of [
    ["sending", false],
    ["recorded", false],
    ["unconfirmed", true],
    ["unavailable", false],
  ]) {
    const card = makeCard({ state });
    ctrl.setSection({ status: "ok", truncated: false, items: [card] });
    const box = doc.createElement("div");
    ctrl.renderInto(box, { targetDoc: doc });
    const btnLabels = box.querySelectorAll("button").map((b) => b.textContent);
    assert.equal(btnLabels.includes("Accept"), false, `${state} must not render Accept`);
    assert.equal(btnLabels.includes("Decline"), false, `${state} must not render Decline`);
    assert.equal(btnLabels.includes("Check status"), expectCheck, `${state} Check status button`);
  }
});

test("setSection preserves unconfirmed attemptId across offline, unavailable, and null sections", async () => {
  const doc = makeDoc();
  const card = makeCard();
  const ctrl = createT3ApprovalController({
    document: doc,
    fetchImpl: async () => new Response(JSON.stringify({ ok: true, status: "unconfirmed" }), { status: 202 }),
  });
  ctrl.setSection({ status: "ok", truncated: false, items: [card] });
  await ctrl.submitReply(card, { kind: "approval", decision: "accept" });
  const attemptBefore = ctrl.getState(card).attemptId;
  assert.ok(attemptBefore);

  ctrl.setSection({ status: "offline", truncated: false, items: [] });
  ctrl.setSection({ status: "unavailable", truncated: false, items: [] });
  ctrl.setSection(null);
  ctrl.setSection({ status: "ok", truncated: true, items: [] });
  assert.equal(ctrl.getState(card).status, "unconfirmed");
  assert.equal(ctrl.getState(card).attemptId, attemptBefore);
});

test("named 503 refusals (incl. t3_writer_elsewhere) are no-send rejections; unnamed 5xx stays unconfirmed; 429 reply_busy recovers", async () => {
  const doc = makeDoc();
  const card = makeCard();
  for (const code of [
    "t3_unavailable",
    "t3_writer_elsewhere",
    "state_unavailable",
    "auth_unavailable",
    "replies_stopped",
    "t3_rpc_unavailable",
  ]) {
    const ctrl503 = createT3ApprovalController({
      document: doc,
      fetchImpl: async () => new Response(JSON.stringify({ ok: false, error: { code } }), { status: 503 }),
    });
    ctrl503.setSection({ status: "ok", truncated: false, items: [card] });
    const r503 = await ctrl503.submitReply(card, { kind: "approval", decision: "accept" });
    assert.equal(r503.status, "error", `${code} must not lock check-only`);
    assert.equal(ctrl503.getState(card).attemptId, null, `${code} must clear attemptId`);
    const box = doc.createElement("div");
    ctrl503.renderInto(box, { targetDoc: doc });
    const labels = box.querySelectorAll("button").map((b) => b.textContent);
    assert.ok(labels.includes("Accept"), `${code} keeps reply buttons retryable`);
    assert.equal(labels.includes("Check status"), false, `${code} must not lock to Check status`);
  }

  // Unnamed 5xx remains unconfirmed with attemptId preserved
  const ctrl500 = createT3ApprovalController({
    document: doc,
    fetchImpl: async () => new Response(JSON.stringify({ ok: false }), { status: 503 }),
  });
  ctrl500.setSection({ status: "ok", truncated: false, items: [card] });
  const r500 = await ctrl500.submitReply(card, { kind: "approval", decision: "accept" });
  assert.equal(r500.status, "unconfirmed");
  assert.ok(ctrl500.getState(card).attemptId);

  let mode = "busy";
  const ctrl429 = createT3ApprovalController({
    document: doc,
    fetchImpl: async (url) => {
      if (url.endsWith("/respond") && mode === "busy") {
        return new Response(JSON.stringify({ ok: false, error: { code: "reply_busy" } }), { status: 429 });
      }
      if (url.endsWith("/check")) {
        return new Response(JSON.stringify({ ok: true, status: "unknown" }), { status: 200 });
      }
      return new Response(JSON.stringify({ ok: true, status: "recorded" }), { status: 200 });
    },
  });
  ctrl429.setSection({ status: "ok", truncated: false, items: [card] });
  const r429 = await ctrl429.submitReply(card, { kind: "approval", decision: "accept" });
  assert.equal(r429.status, "unconfirmed");
  const checkRes = await ctrl429.checkStatus(card);
  assert.equal(checkRes.recovered, true);
  assert.equal(ctrl429.getState(card).status, "idle");
  assert.equal(ctrl429.getState(card).attemptId, null);

  mode = "ok";
  const retryRes = await ctrl429.submitReply(card, { kind: "approval", decision: "accept" });
  assert.equal(retryRes.ok, true);
});

test("unchanged poll setSection preserves DOM nodes so typing in feedback does not lose focus", () => {
  const doc = makeDoc();
  const ctrl = createT3ApprovalController({ document: doc });
  const box = doc.createElement("div");
  ctrl.subscribe(() => ctrl.renderInto(box, { targetDoc: doc }));

  ctrl.setSection({ status: "ok", truncated: false, items: [makeCard()] });
  const articleBefore = box.children[0];
  const fbBefore = box.querySelectorAll("textarea")[0];
  assert.ok(fbBefore);
  fbBefore.value = "typing draft";
  fbBefore.dispatch("input");

  // Identical 5s poll payload must not replace DOM nodes
  ctrl.setSection({ status: "ok", truncated: false, items: [makeCard()] });
  assert.equal(box.children[0], articleBefore);
  assert.equal(box.querySelectorAll("textarea")[0], fbBefore);
  assert.equal(fbBefore.value, "typing draft");

  // Server state change must re-render
  ctrl.setSection({ status: "ok", truncated: false, items: [makeCard({ state: "recorded" })] });
  assert.notEqual(box.children[0], articleBefore);
  assert.equal(box.querySelectorAll("textarea").length, 0);
});

test("feedback is capped to 500 chars and strips control chars including newlines before sending", async () => {
  const doc = makeDoc();
  const sent = [];
  const ctrl = createT3ApprovalController({
    document: doc,
    fetchImpl: async (_url, init) => {
      sent.push(JSON.parse(init.body));
      return new Response(JSON.stringify({ ok: true, status: "recorded" }), { status: 200 });
    },
  });
  ctrl.setSection({ status: "ok", truncated: false, items: [makeCard()] });
  const box = doc.createElement("div");
  ctrl.renderInto(box, { targetDoc: doc });
  const fb = box.querySelectorAll("textarea")[0];
  assert.equal(fb.maxLength, MAX_FEEDBACK_CHARS);
  assert.equal(MAX_FEEDBACK_CHARS, 500);

  fb.value = "line1\r\nline2\t\x00\x07" + "x".repeat(600);
  fb.dispatch("input");
  box.querySelectorAll("button").find((b) => b.textContent === "Accept").click();
  await new Promise((r) => setImmediate(r));

  assert.equal(sent.length, 1);
  const sentFb = sent[0].reply.feedback;
  assert.equal(Array.from(sentFb).length, 500);
  assert.doesNotMatch(sentFb, /[\u0000-\u001F\u007F-\u009F]/);
  assert.ok(sentFb.startsWith("line1 line2 "));
  assert.equal(sanitizeFeedback("\r\n\t\x00  "), "");
});

test("disconnected containers are pruned during render and draft sync", () => {
  const doc = makeDoc();
  const ctrl = createT3ApprovalController({ document: doc });
  ctrl.setSection({ status: "ok", truncated: false, items: [makeCard()] });

  const liveBox = doc.createElement("div");
  liveBox.isConnected = true;
  const detachedBox = doc.createElement("div");
  detachedBox.isConnected = true;
  ctrl.renderInto(liveBox, { targetDoc: doc, surface: "inbox" });
  ctrl.renderInto(detachedBox, { targetDoc: doc, surface: "inline" });

  const liveFb = liveBox.querySelectorAll("textarea")[0];
  const detachedFb = detachedBox.querySelectorAll("textarea")[0];
  liveFb.value = "synced";
  liveFb.dispatch("input");
  assert.equal(detachedFb.value, "synced");

  // Detach detachedBox; subsequent sync must prune it and stop updating it
  detachedBox.isConnected = false;
  liveFb.value = "after-detach";
  liveFb.dispatch("input");
  assert.equal(detachedFb.value, "synced");

  // A container rendered while initially detached stays registered once attached, then prunes on later detach
  const lateBox = doc.createElement("div");
  lateBox.isConnected = false;
  ctrl.renderInto(lateBox, { targetDoc: doc, surface: "inline" });
  lateBox.isConnected = true;
  const lateFb = lateBox.querySelectorAll("textarea")[0];
  liveFb.value = "late-attached";
  liveFb.dispatch("input");
  assert.equal(lateFb.value, "late-attached");
  lateBox.isConnected = false;
  liveFb.value = "late-detached";
  liveFb.dispatch("input");
  assert.equal(lateFb.value, "late-attached");
});

test("radio names are namespaced per surface and drafts sync between inbox and inline bar", () => {
  const doc = makeDoc();
  const ctrl = createT3ApprovalController({ document: doc });
  const qCard = makeCard({
    body: {
      kind: "question",
      questions: [{
        id: "q1", text: "Pick", mode: "single", allow_text: false, required: true,
        options: [
          { id: "o1", label: "One", description: "" },
          { id: "o2", label: "Two", description: "" },
        ],
      }],
    },
  });
  ctrl.setSection({ status: "ok", truncated: false, items: [qCard] });
  const inboxBox = doc.createElement("div");
  const inlineBox = doc.createElement("div");
  ctrl.renderInto(inboxBox, { targetDoc: doc, surface: "inbox" });
  ctrl.renderInto(inlineBox, { threadId: "thr-1", targetDoc: doc, surface: "inline" });

  const inboxRadios = inboxBox.querySelectorAll("input");
  const inlineRadios = inlineBox.querySelectorAll("input");
  assert.notEqual(inboxRadios[0].name, inlineRadios[0].name);
  assert.match(inboxRadios[0].name, /^t3q-inbox-/);
  assert.match(inlineRadios[0].name, /^t3q-inline-/);

  inboxRadios[1].checked = true;
  inboxRadios[1].dispatch("change");
  assert.equal(inlineRadios[1].checked, true);
  assert.equal(inlineRadios[0].checked, false);
});
