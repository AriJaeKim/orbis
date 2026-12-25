"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const SCRIPT = "thread_mailbox_panel.js";
const html = require("./support/web_page.cjs").dashboardPage();
const generatedRoutes = fs.readFileSync("web/assets/generated/v1-routes.js", "utf8");

function makeNode(tag, text) {
  const _dataset = {};
  const self = {
    tag, textContent: text ?? "", value: "", checked: false, disabled: false, hidden: false,
    name: "", placeholder: "", children: [], listeners: {}, parent: null,
    append(...items) { for (const item of items) { if (typeof item === "string") continue; item.parent = self; self.children.push(item); } },
    replaceChildren(...items) { self.children.length = 0; self.append(...items); },
    addEventListener(type, handler) { self.listeners[type] = handler; },
  };
  Object.defineProperty(self, "dataset", { get() { return _dataset; }, enumerable: true });
  return self;
}

function findAll(root, pred, out = []) {
  if (pred(root)) out.push(root);
  for (const child of root.children || []) findAll(child, pred, out);
  return out;
}

const loadRoutesModule = () => import("data:text/javascript;base64," + Buffer.from(generatedRoutes, "utf8").toString("base64"));

async function openMailbox(respond, opts = {}) {
  const routesMod = await loadRoutesModule();
  const calls = [], content = makeNode("div");
  let setup, status = "", privateFetchCalls = 0;
  const run = async action => {
    try { status = await action(); } catch (err) { status = "failed: " + err.message; }
  };
  const button = (label, action) => {
    const btn = makeNode("button", label);
    btn.click = action;
    return btn;
  };
  const fwPrivateFetch = () => {
    privateFetchCalls++;
    throw new Error("Unexpected private API route");
  };
  const request = async () => fwPrivateFetch();
  const fetch = async (path, init = {}) => {
    const method = init.method || "GET";
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({path, method, body, init});
    try {
      const res = await respond(path, method, body);
      if (res && typeof res.__status === "number") {
        return {
          status: res.__status,
          ok: res.__status >= 200 && res.__status < 300,
          json: async () => res.data,
        };
      }
      return {status: method === "POST" ? 201 : 200, ok: true, json: async () => res};
    } catch (err) {
      const m = /\bHTTP (\d{3})\b/.exec(err?.message || "");
      const code = err?.status || (m ? Number(m[1]) : 500);
      return {status: code, ok: false, json: async () => ({error: {message: err.message}})};
    }
  };
  const winListeners = {};
  const window = {
    __fwActiveChatThreadId: opts.activeThreadId ?? "",
    addEventListener(type, fn) { (winListeners[type] ||= []).push(fn); },
    fetch,
    fwPrivateFetch,
    FWOperatorPanel: {
      el: makeNode, button, request,
      mount(id, fn) {
        assert.equal(id, "threadMailboxPanel");
        setup = fn;
      },
    },
  };
  const source = fs.readFileSync("web/assets/" + SCRIPT, "utf8")
    .replaceAll('import("./generated/v1-routes.js")', "Promise.resolve(routesMod)");
  vm.runInNewContext(source, {
    window, routesMod, URLSearchParams, TextEncoder, Promise, Number, Array, Object, Set, Map, Error, String, Boolean,
  });
  const refresh = await setup(content, run);
  const forms = findAll(content, n => n.tag === "form");
  return {
    content, calls, refresh, forms, window,
    privateFetchCalls: () => privateFetchCalls,
    emit(type, ev = {}) { for (const fn of winListeners[type] || []) fn(ev); },
    status: () => status,
    findAll: pred => findAll(content, pred),
  };
}

const profRes = (path, ex = false) => ({thread_key: decodeURIComponent(path.slice(12, -8)), bindings: {ml_claude_excluded: ex}});

function defaultDirectory(path, opts = {}) {
  if (path.startsWith("/v1/threads?view=summary")) return {schema_version: 1, threads: [
    {id: "codex-main", title: "Codex Main", provider: "codex", model: "gpt-6.3-astra"},
    {id: "opus-review", title: "Opus Review", provider: "claude", model: "claude-opus-5-5"},
  ]};
  if (path === "/v1/integrations/t3/threads") return {threads: [{id: "mcp:launch:1", title: "Neon T3", model: "gemini-4-neon"}]};
  if (path === "/v1/delegates?limit=200") return {delegates: [{id: "del-1", provider: "anthropic", model: "claude-sonnet-5-5"}]};
  if (path.endsWith("/profile")) return profRes(path, opts.senderMlExcluded ?? false);
  return null;
}

const mlMsgPage = (id, to, body) => ({
  schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
  messages: [{id, seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to, kind: "note", urgency: "queue", subject: "ML Secret", body, ml_tainted: true, state: "queued"}],
});

const dirStub = (path, {threads = [], t3 = [], delegates = [], profile = null} = {}) =>
  path.endsWith("/profile") ? (profile || profRes(path)) : path.startsWith("/v1/threads") ? {threads, has_more: false}
    : path.startsWith("/v1/integrations/t3/threads") ? {threads: t3, has_more: false}
      : path.startsWith("/v1/delegates") ? {delegates, has_more: false} : null;

module.exports = {
  SCRIPT, html, generatedRoutes, makeNode, findAll, openMailbox, profRes, defaultDirectory, mlMsgPage, dirStub,
};
