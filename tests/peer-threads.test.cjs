"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");
const asset = path => fs.readFileSync(__dirname + "/../web/assets/" + path, "utf8");
const flush = () => new Promise(resolve => setImmediate(resolve));

async function setup(t) {
  const dom = new JSDOM('<section id="tab-overview" class="is-active"><div id="chatsThreadList"><button>Local</button></div></section>',
    { runScripts: "outside-only", pretendToBeVisual: true });
  const win = dom.window;
  t.after(() => win.close());
  win.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  const calls = [];
  const row = { thread_id: "same", source: "t3", title: "Build", status: "running" };
  const peer = { host_id: "pc.example", host_name: "Ariels-PC", is_local: false, status: "online",
    threads: [row], recent: [{ ...row, title: "Draft", source: "daemon", status: "recent" }] };
  const hosts = [{ ...peer, is_local: true, host_name: "This computer" }, peer,
    { host_name: "DESKTOP-5PR6M9A", host_id: "desk", status: "unauthorized", threads: null, is_local: false }];
  let fail;
  win.fwVisibleInterval = fn => { win.tick = fn; };
  win.fwPrivateFetch = async (url, opts) => {
    if (url === "/v1/fleet/threads") return { ok: true, json: async () => ({ hosts }) };
    const body = JSON.parse(opts.body);
    calls.push({ url, method: opts.method, body });
    if (fail) return { ok: false, status: 403, json: async () => ({}) };
    return { ok: true, json: async () => ({ thread_id: "same", source: body.source,
      ...body.message ? { accepted: true } : { messages: [{ role: "assistant", content: "<b>Remote</b>" }] } }) };
  };
  win.routes = await import("data:text/javascript;base64," + Buffer.from(asset("generated/v1-routes.js")).toString("base64"));
  win.eval(asset("operator_panel.js"));
  win.eval(asset("bundles/fleet-threads.js").replaceAll('import("/assets/generated/v1-routes.js")', "Promise.resolve(window.routes)"));
  await flush();
  const doc = win.document;
  const button = title => [...doc.querySelectorAll("button")].find(b => b.textContent.includes(title));
  return { win, doc, peer, calls, button, deny: value => { fail = value; } };
}

test("Chat groups linked peers, keeps local IDs separate, and inspects native history read-only", async t => {
  const { doc, calls, button } = await setup(t);
  assert.deepEqual([...doc.querySelectorAll("[data-host-name]")].map(n => n.textContent), ["Ariels-PC", "DESKTOP-5PR6M9A"]);
  assert.match(doc.body.textContent, /unauthorized/);
  assert.equal(doc.querySelector("#chatsThreadList").textContent, "Local");
  button("Draft").click();
  await flush();
  assert.deepEqual(calls, [{ url: "/v1/peers?scope=thread_proxy", method: "POST",
    body: { peer_id: "pc.example", thread_id: "same", source: "daemon" } }]);
  assert.match(doc.querySelector("dialog").textContent, /<b>Remote<\/b>/);
  assert.match(doc.querySelector("dialog").textContent, /Read-only/);
  assert.equal(doc.querySelector("dialog b, dialog textarea"), null);
});

test("T3 follow-up is pinned to the remote target and retries keep the same key", async t => {
  const { win, doc, calls, button, deny } = await setup(t);
  button("Build").click();
  await flush();
  assert.equal(calls.length, 1);
  assert.doesNotMatch(doc.querySelector("dialog").textContent, /Read-only/);
  const draft = doc.querySelector("textarea");
  draft.value = "continue";
  draft.dispatchEvent(new win.Event("input"));
  deny(true);
  button("Send to").click();
  await flush();
  assert.match(doc.body.textContent, /unconfirmed/);
  assert.equal(draft.value, "continue");
  deny(false);
  button("Send to").click();
  await flush();
  const { client_request_id } = calls[1].body;
  assert.ok(client_request_id);
  assert.deepEqual(calls[2].body, { peer_id: "pc.example", thread_id: "same", source: "t3", message: "continue", client_request_id });
  assert.equal(draft.value, "");
  assert.match(doc.body.textContent, /Accepted on Ariels-PC/);
});

test("Peer goes offline during inspection without disabling local chat", async t => {
  const { win, doc, peer, button, deny } = await setup(t);
  deny(true);
  button("Build").click();
  await flush();
  assert.match(doc.body.textContent, /History unavailable/);
  peer.status = "unreachable";
  await win.tick();
  assert.match(doc.querySelector("dialog").textContent, /History unavailable\. Check peer access\./);
  assert.equal(doc.querySelector("textarea").disabled, true);
  assert.equal(button("Send to").disabled, true);
  assert.equal(button("Local").disabled, false);
});

test("a denied history read shows the access copy and keeps draft and send disabled", async t => {
  const { doc, button, deny } = await setup(t);
  deny(true);
  button("Build").click();
  await flush();
  assert.match(doc.querySelector("dialog.fw-peer-chat-dialog").textContent, /History unavailable\. Check peer access\./);
  assert.equal(doc.querySelector("textarea").disabled, true);
  assert.equal(button("Send to").disabled, true);
});

test("linked computer chat counts are singular for one and plural otherwise", async t => {
  const { win, doc, peer } = await setup(t);
  const summary = () => doc.querySelector("summary").textContent;
  for (const [threads, expected] of [[[], "0 chats"], [peer.threads, "1 chat"], [[...peer.threads, ...peer.threads], "2 chats"]]) {
    Object.assign(peer, { threads, recent: [] });
    await win.tick();
    assert.equal(summary(), "Ariels-PC " + expected);
  }
});

test("drawer and peer modal scrims are dimmed and mobile filter pills wrap without clipping", () => {
  const css = asset("styles/visual-consistency-sweep.css").replaceAll("\r\n", "\n");
  for (const selector of [".fw-chats-backdrop", "dialog.fw-peer-chat-dialog::backdrop"]) {
    const rule = css.slice(css.indexOf("\n" + selector + " {") + 1).split("}")[0];
    assert.match(rule, /background: rgba\(0, 0, 0, 0\.72\) !important/, selector);
  }
  assert.doesNotMatch(asset("bundles/fleet-threads.js"), /var\(--panel\)/);
  const chips = css.slice(css.indexOf("@media (max-width: 1023px) {\n  html body #chatsFilterChips"));
  for (const rule of [/flex-wrap: wrap !important/, /overflow: visible !important/, /mask-image: none !important/, /flex: 1 0 auto !important/]) {
    assert.match(chips, rule);
  }
});
