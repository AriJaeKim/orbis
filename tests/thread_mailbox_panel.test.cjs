"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const SCRIPT = "thread_mailbox_panel.js";
const html = fs.readFileSync("web/index.html", "utf8");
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
  if (path === "/v1/delegates") return {delegates: [{id: "del-1", provider: "anthropic", model: "claude-sonnet-5-5"}]};
  if (path.endsWith("/profile")) return profRes(path, opts.senderMlExcluded ?? false);
  return null;
}

test("index.html mounts threadMailboxPanel and loads the script", () => {
  assert.ok(html.includes('id="threadMailboxPanel"'));
  assert.ok(html.includes('src="/assets/' + SCRIPT + '"'));
  assert.ok(generatedRoutes.includes('getMessages: "/v1/messages"'));
  assert.ok(generatedRoutes.includes('postMessagesIdAck: "/v1/messages/{id}/ack"'));
});

test("populates recipients, disables Claude-bound options when ml_tainted, and enforces 4096B UTF-8 cap", async () => {
  const panel = await openMailbox(path => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages")) {
      return {schema_version: 1, messages: [], latest_sequence: 0, discarded_through: 0, next_since: 0, has_more: false};
    }
    throw new Error("Unexpected: " + path);
  });
  await panel.refresh();
  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const claudeOpts = select.children.filter(o => o.dataset?.claudeBound === "true");
  const safeOpts = select.children.filter(o => o.value && o.dataset?.claudeBound === "false");
  assert.equal(claudeOpts.length, 2); // orbis:opus-review and delegate:del-1
  assert.equal(safeOpts.length, 2);   // orbis:codex-main and t3:mcp:launch:1
  assert.ok(claudeOpts.every(o => o.disabled === false));

  // Toggle ml_tainted on -> Claude-bound options become disabled
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  mlToggle.checked = true;
  mlToggle.listeners.change();
  assert.ok(claudeOpts.every(o => o.disabled === true));
  assert.ok(safeOpts.every(o => o.disabled === false));

  // Live UTF-8 byte counter (4-byte emoji * 1025 = 4100 B > 4096 B)
  const body = panel.findAll(n => n.name === "body")[0];
  const counter = panel.findAll(n => n.textContent.includes("/ 4096 B"))[0];
  const sendBtn = panel.findAll(n => n.textContent === "Send message")[0];
  body.value = "😀".repeat(1025);
  body.listeners.input();
  assert.match(counter.textContent, /^4100 \/ 4096 B/);
  assert.equal(sendBtn.disabled, true);
});

test("paginates forward, acknowledges message, and withholds ml_tainted payloads in Claude-bound view", async () => {
  const pages = [
    {
      schema_version: 1, latest_sequence: 4, discarded_through: 1, next_since: 2, has_more: true,
      messages: [{
        id: "msg-2", seq: 2, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to: "orbis:opus-review",
        kind: "handoff", urgency: "steer", subject: "Secret ML Weights", body: "RAG embedding vectors",
        ml_tainted: true, state: "queued",
      }],
    },
    {
      schema_version: 1, latest_sequence: 4, discarded_through: 1, next_since: 4, has_more: false,
      messages: [{
        id: "msg-4", seq: 4, ts: "2026-12-20T00:01:00Z", from: "orbis:codex-main", to: "orbis:opus-review",
        kind: "note", urgency: "queue", subject: "Clean update", body: "UI layout ready",
        ml_tainted: false, state: "delivered",
      }],
    },
  ];
  const panel = await openMailbox((path, method) => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) return pages.shift();
    if (path === "/v1/messages/msg-4/ack" && method === "POST") {
      return {schema_version: 1, message: {id: "msg-4", state: "acked"}, already_acked: false};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "opus-review"});
  await panel.refresh();

  // Claude-bound view MUST withhold ml_tainted subject/body
  const allText = panel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(allText, /Secret ML Weights/);
  assert.doesNotMatch(allText, /RAG embedding vectors/);
  assert.match(allText, /ML-tainted payload withheld in Claude-bound view/);
  assert.match(allText, /discarded through sequence 1/i);

  // Load next page and acknowledge msg-4
  const nextBtn = panel.findAll(n => n.textContent.startsWith("Load next"))[0];
  assert.equal(nextBtn.disabled, false);
  await nextBtn.click();
  assert.ok(panel.calls.some(c => c.path.includes("since=2")));
  assert.equal(nextBtn.disabled, true);
  const ackBtns = panel.findAll(n => n.textContent === "Acknowledge");
  await ackBtns[1].click();
  assert.ok(panel.calls.some(c => c.path === "/v1/messages/msg-4/ack" && c.method === "POST"));
});

test("renders scrubbed receipt.id and error.code on 409 claude_ml_context_excluded", async () => {
  const panel = await openMailbox((path, method) => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {schema_version: 1, messages: [], latest_sequence: 0, discarded_through: 0, next_since: 0, has_more: false};
    }
    if (path === "/v1/messages" && method === "POST") {
      return {
        __status: 409,
        data: {
          schema_version: 1,
          error: {code: "claude_ml_context_excluded", message: null},
          receipt: {id: "msg-refused-42", state: "refused", refusal_reason: "claude_ml_context_excluded"},
        },
      };
    }
    throw new Error("Unexpected: " + method + " " + path);
  });
  await panel.refresh();
  const customTo = panel.findAll(n => n.name === "custom_to")[0];
  const subject = panel.findAll(n => n.name === "subject")[0];
  const body = panel.findAll(n => n.name === "body")[0];
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  customTo.value = "orbis:opaque-worker";
  subject.value = "RAG note";
  body.value = "Vector index status";
  mlToggle.checked = true;
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const refusal = panel.findAll(n => n.textContent.includes("claude_ml_context_excluded"))[0];
  assert.ok(refusal && refusal.hidden === false);
  assert.match(refusal.textContent, /msg-refused-42/);
});

test("sender ml_claude_excluded and replying to ml_tainted message lock out Claude recipients", async () => {
  const panel = await openMailbox(path => {
    const dir = defaultDirectory(path, {senderMlExcluded: true});
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {
        schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
        messages: [{
          id: "msg-tainted", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to: "orbis:codex-main",
          kind: "note", urgency: "queue", subject: "ML note", body: "Tainted body", ml_tainted: true, state: "queued",
        }],
      };
    }
    throw new Error("Unexpected: " + path);
  });
  await panel.refresh();
  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const claudeOpts = select.children.filter(o => o.dataset?.claudeBound === "true");
  assert.ok(claudeOpts.every(o => o.disabled === true));

  const replyBtn = panel.findAll(n => n.textContent === "Reply")[0];
  replyBtn.click();
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  assert.equal(mlToggle.checked, true);
  assert.ok(claudeOpts.every(o => o.disabled === true));
});

test("makeNode enforces read-only dataset getter matching browser DOM", () => {
  const node = makeNode("option", "Recipient");
  assert.throws(() => { node.dataset = {claudeBound: "true"}; }, TypeError);
  node.dataset.claudeBound = "true";
  assert.equal(node.dataset.claudeBound, "true");
});

test("ml_claude_excluded non-Claude delegate is not mislabeled Claude-bound and can receive ml_tainted messages", async () => {
  const panel = await openMailbox((path, method, body) => {
    if (path.startsWith("/v1/delegates")) {
      return {schema_version: 1, delegates: [{id: "codex-ml", provider: "codex", model: "gpt-6.3-astra", ml_claude_excluded: true}], has_more: false};
    }
    const dir = defaultDirectory(path); if (dir) return dir;
    if (path.startsWith("/v1/messages?")) return {schema_version: 1, messages: [], latest_sequence: 0, discarded_through: 0, next_since: 0, has_more: false};
    if (path === "/v1/messages" && method === "POST") {
      assert.equal(body.to, "delegate:codex-ml"); assert.equal(body.ml_tainted, true);
      return {schema_version: 1, message: {id: "msg-ml-ok", to: "delegate:codex-ml", state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  });
  await panel.refresh();
  const select = panel.findAll(n => n.name === "recipient_select")[0], mlOpt = select.children.find(o => o.value === "delegate:codex-ml");
  assert.ok(mlOpt); assert.equal(mlOpt.dataset.claudeBound, "false"); assert.doesNotMatch(mlOpt.textContent, /Claude-bound/);
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0]; mlToggle.checked = true; mlToggle.listeners.change();
  assert.equal(mlOpt.disabled, false); select.value = "delegate:codex-ml";
  panel.findAll(n => n.name === "subject")[0].value = "ML metrics"; panel.findAll(n => n.name === "body")[0].value = "Eval loss dropped";
  panel.forms[1].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(panel.status(), "Sent msg-ml-ok");
});

test("withholds ml_tainted payloads fail-closed when directory lookup fails or active binding is unverified", async () => {
  const taintedPage = () => ({
    schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
    messages: [{id: "msg-secret", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to: "orbis:codex-main",
      kind: "handoff", urgency: "steer", subject: "Secret RAG Corpus", body: "Private weights payload", ml_tainted: true, state: "queued"}],
  });
  const failedDirPanel = await openMailbox(path => {
    if (path.startsWith("/v1/threads?view=summary")) throw new Error("HTTP 503 · unavailable");
    const dir = defaultDirectory(path); if (dir) return dir;
    if (path.startsWith("/v1/messages?")) return taintedPage();
    throw new Error("Unexpected: " + path);
  }, {activeThreadId: "codex-main"});
  await failedDirPanel.refresh();
  const failedText = failedDirPanel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(failedText, /Secret RAG Corpus/); assert.doesNotMatch(failedText, /Private weights payload/);
  assert.match(failedText, /ML-tainted payload withheld/);
  const unverifiedPanel = await openMailbox(path => defaultDirectory(path) || (path.startsWith("/v1/messages?") ? taintedPage() : null), {activeThreadId: "mystery-thread"});
  await unverifiedPanel.refresh();
  const unverifiedText = unverifiedPanel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(unverifiedText, /Secret RAG Corpus/); assert.match(unverifiedText, /ML-tainted payload withheld/);
});

test("clears rendered ml_tainted rows immediately when active thread switches to Claude-bound thread", async () => {
  const panel = await openMailbox(path => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {
        schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
        messages: [{
          id: "msg-live", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to: "orbis:codex-main",
          kind: "handoff", urgency: "steer", subject: "Sensitive ML Plan", body: "Colab Qwen weights",
          ml_tainted: true, state: "queued",
        }],
      };
    }
    throw new Error("Unexpected: " + path);
  }, {activeThreadId: "codex-main"});
  await panel.refresh();
  assert.match(panel.findAll(() => true).map(n => n.textContent).join("\n"), /Sensitive ML Plan/);

  // Switch active thread to Claude-bound thread and emit host event -> stale rows cleared immediately
  panel.window.__fwActiveChatThreadId = "opus-review";
  panel.emit("fw:active-thread-changed", {detail: {threadKey: "opus-review"}});
  const inboxList = panel.findAll(n => n.tag === "ol")[0];
  assert.equal(inboxList.children.length, 0);
  const afterText = panel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(afterText, /Sensitive ML Plan/);
  assert.doesNotMatch(afterText, /Colab Qwen weights/);
});

test("treats unresolved or evicted reply_to parent fail-closed as ml_tainted", async () => {
  const panel = await openMailbox((path, method, body) => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {schema_version: 1, messages: [], latest_sequence: 0, discarded_through: 0, next_since: 0, has_more: false};
    }
    if (path === "/v1/messages" && method === "POST") {
      assert.equal(body.ml_tainted, true);
      assert.equal(body.reply_to, "msg-evicted-99");
      return {schema_version: 1, message: {id: "msg-reply-ok", to: "orbis:codex-main", state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  });
  await panel.refresh();

  const replyTo = panel.findAll(n => n.name === "reply_to")[0];
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const claudeOpts = select.children.filter(o => o.dataset.claudeBound === "true");
  replyTo.value = "msg-evicted-99";
  replyTo.listeners.input();
  assert.equal(mlToggle.checked, true);
  assert.ok(claudeOpts.every(o => o.disabled === true));

  // Attempting to submit to Claude recipient with evicted reply_to is blocked client-side
  panel.findAll(n => n.name === "custom_to")[0].value = "orbis:opus-review";
  panel.findAll(n => n.name === "subject")[0].value = "Followup";
  panel.findAll(n => n.name === "body")[0].value = "Checking status";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /Claude-bound recipient is disabled/);
  assert.equal(panel.calls.some(c => c.path === "/v1/messages" && c.method === "POST"), false);

  // Submitting to non-Claude recipient succeeds with ml_tainted: true
  panel.findAll(n => n.name === "custom_to")[0].value = "orbis:codex-main";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(panel.status(), "Sent msg-reply-ok");
});

test("resolves bare native IDs against recipientMap in view check and composer submit", async () => {
  const panel = await openMailbox((path, method) => {
    if (path.startsWith("/v1/threads?view=summary")) {
      return {
        schema_version: 1,
        threads: [
          {id: "codex-main", title: "Codex Main", provider: "codex", model: "gpt-6.3-astra"},
          {id: "opaque-42", title: "Reviewer 42", provider: "claude", model: "claude-opus-5-5"},
        ],
      };
    }
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {
        schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
        messages: [{
          id: "msg-bare", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to: "orbis:opaque-42",
          kind: "handoff", urgency: "steer", subject: "Secret Model Weights", body: "Hidden body",
          ml_tainted: true, state: "queued",
        }],
      };
    }
    throw new Error("Unexpected: " + method + " " + path);
  });
  await panel.refresh();

  // Filter using bare native ID (without orbis: prefix) -> withholds ml_tainted payload
  const toFilter = panel.findAll(n => n.name === "to")[0];
  toFilter.value = "opaque-42";
  panel.forms[0].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const viewText = panel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(viewText, /Secret Model Weights/);
  assert.match(viewText, /ML-tainted payload withheld/);

  // Compose ml_tainted message to bare native ID whose provider is claude -> blocked client-side
  panel.findAll(n => n.name === "custom_to")[0].value = "opaque-42";
  panel.findAll(n => n.name === "subject")[0].value = "ML report";
  panel.findAll(n => n.name === "body")[0].value = "Benchmark numbers";
  panel.findAll(n => n.name === "ml_tainted")[0].checked = true;
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /Claude-bound recipient is disabled/);
  assert.equal(panel.calls.some(c => c.path === "/v1/messages" && c.method === "POST"), false);
});

test("uses same-origin host.fetch without Authorization and never invokes window.fwPrivateFetch", async () => {
  const panel = await openMailbox((path, method) => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {
        schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
        messages: [{
          id: "msg-1", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to: "orbis:codex-main",
          kind: "note", urgency: "queue", subject: "Ping", body: "Hello", ml_tainted: false, state: "queued",
        }],
      };
    }
    if (path === "/v1/messages/msg-1/ack" && method === "POST") {
      return {schema_version: 1, message: {id: "msg-1", state: "acked"}};
    }
    if (path === "/v1/messages" && method === "POST") {
      return {schema_version: 1, message: {id: "msg-2", state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  });
  await panel.refresh();
  const ackBtn = panel.findAll(n => n.textContent === "Acknowledge")[0];
  await ackBtn.click();
  panel.findAll(n => n.name === "custom_to")[0].value = "orbis:codex-main";
  panel.findAll(n => n.name === "subject")[0].value = "Re: Ping";
  panel.findAll(n => n.name === "body")[0].value = "World";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));

  assert.equal(panel.privateFetchCalls(), 0);
  assert.ok(panel.calls.length >= 7);
  for (const call of panel.calls) {
    assert.equal(call.init.credentials, "same-origin");
    assert.equal(call.init.cache, "no-store");
    assert.equal(call.init.redirect, "error");
    assert.equal(call.init.headers?.Authorization, undefined);
  }
});

test("clicking Reply on sender A then sender B overwrites custom_to and updates recipient select cleanly", async () => {
  const sentTargets = [];
  const panel = await openMailbox((path, method, body) => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {
        schema_version: 1, latest_sequence: 3, discarded_through: 0, next_since: 3, has_more: false,
        messages: [
          {
            id: "msg-a", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:custom-sender-a", to: "orbis:main-console",
            kind: "note", urgency: "queue", subject: "From A", body: "Body A", ml_tainted: false, state: "queued",
          },
          {
            id: "msg-b", seq: 2, ts: "2026-12-20T00:01:00Z", from: "orbis:custom-sender-b", to: "orbis:main-console",
            kind: "note", urgency: "queue", subject: "From B", body: "Body B", ml_tainted: false, state: "queued",
          },
          {
            id: "msg-c", seq: 3, ts: "2026-12-20T00:02:00Z", from: "orbis:codex-main", to: "orbis:main-console",
            kind: "note", urgency: "queue", subject: "From C", body: "Body C", ml_tainted: false, state: "queued",
          },
        ],
      };
    }
    if (path === "/v1/messages" && method === "POST") {
      sentTargets.push({to: body.to, reply_to: body.reply_to});
      return {schema_version: 1, message: {id: "msg-sent", state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "codex-main"});
  await panel.refresh();

  const replyBtns = panel.findAll(n => n.textContent === "Reply");
  const customTo = panel.findAll(n => n.name === "custom_to")[0];
  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const replyTo = panel.findAll(n => n.name === "reply_to")[0];

  // Click Reply on custom sender A
  replyBtns[0].click();
  assert.equal(replyTo.value, "msg-a");
  assert.equal(customTo.value, "orbis:custom-sender-a");
  assert.equal(select.value, "");

  // Click Reply on custom sender B -> must overwrite custom_to (not keep sender A)
  replyBtns[1].click();
  assert.equal(replyTo.value, "msg-b");
  assert.equal(customTo.value, "orbis:custom-sender-b");
  assert.equal(select.value, "");

  // Click Reply on directory sender C -> clears custom_to and selects directory entry
  replyBtns[2].click();
  assert.equal(replyTo.value, "msg-c");
  assert.equal(customTo.value, "");
  assert.equal(select.value, "orbis:codex-main");

  panel.findAll(n => n.name === "subject")[0].value = "Re: From C";
  panel.findAll(n => n.name === "body")[0].value = "Replying to C";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.deepEqual(sentTargets, [{to: "orbis:codex-main", reply_to: "msg-c"}]);
});

test("matches daemon canonical_recipient and address_matches parity for bare delegates and colliding IDs", async () => {
  const sent = [];
  const panel = await openMailbox((path, method, body) => {
    if (path.startsWith("/v1/threads?view=summary")) {
      return {
        schema_version: 1,
        threads: [
          {id: "codex-main", title: "Codex Main", provider: "codex", model: "gpt-6.3-astra"},
          {id: "shared-a", title: "Orbis Worker A", provider: "codex", model: "gpt-6.3-astra"},
          {id: "shared-b", title: "Orbis Reviewer B", provider: "claude", model: "claude-opus-5-5"},
          {id: "shared-c", title: "Orbis Unknown C", provider: "", model: ""},
        ],
      };
    }
    if (path === "/v1/integrations/t3/threads") return {threads: []};
    if (path === "/v1/delegates") {
      return {
        delegates: [
          {id: "del-1", provider: "anthropic", model: "claude-sonnet-5-5"},
          {id: "shared-a", provider: "anthropic", model: "claude-sonnet-5-5"},
          {id: "shared-b", provider: "codex", model: "gpt-6.3-astra"},
          {id: "shared-c", provider: "codex", model: "gpt-6.3-astra"},
        ],
      };
    }
    if (path.endsWith("/profile")) return profRes(path);
    if (path.startsWith("/v1/messages?")) {
      const to = new URLSearchParams(path.split("?")[1]).get("to") || "orbis:codex-main";
      return {schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
        messages: [{id: "msg-ml", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to,
          kind: "handoff", urgency: "steer", subject: "Secret ML Weights", body: "Private Qwen evals", ml_tainted: true, state: "queued"}]};
    }
    if (path === "/v1/messages" && method === "POST") {
      sent.push({to: body.to, ml_tainted: body.ml_tainted});
      return {schema_version: 1, message: {id: "msg-ok", state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "codex-main"});
  await panel.refresh();

  const toFilter = panel.findAll(n => n.name === "to")[0];
  const customTo = panel.findAll(n => n.name === "custom_to")[0];
  const subject = panel.findAll(n => n.name === "subject")[0];
  const bodyInput = panel.findAll(n => n.name === "body")[0];
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  const applyFilter = async value => {
    toFilter.value = value;
    panel.forms[0].listeners.submit({preventDefault() {}});
    await new Promise(r => setImmediate(r));
    return panel.findAll(() => true).map(n => n.textContent).join("\n");
  };

  // 1) Bare Claude delegate ID ("del-1") withholds view AND blocks ml_tainted send
  const del1Text = await applyFilter("del-1");
  assert.doesNotMatch(del1Text, /Secret ML Weights/);
  assert.match(del1Text, /ML-tainted payload withheld/);
  customTo.value = "del-1";
  subject.value = "ML metrics";
  bodyInput.value = "Weights";
  mlToggle.checked = true;
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /Claude-bound recipient is disabled/);
  assert.equal(sent.length, 0);

  // 2) Colliding ID ("shared-a") where delegate is Claude and orbis is Codex:
  //    view withholds AND send blocks (delegate: wins over orbis:)
  const col1Text = await applyFilter("shared-a");
  assert.doesNotMatch(col1Text, /Secret ML Weights/);
  customTo.value = "shared-a";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /Claude-bound recipient is disabled/);
  assert.equal(sent.length, 0);

  // 3) Colliding ID ("shared-b") where delegate is Codex and orbis is Claude:
  //    view MUST still withhold fail-closed across both namespaces, while explicit delegate: is allowed
  const col2Text = await applyFilter("shared-b");
  assert.doesNotMatch(col2Text, /Secret ML Weights/);
  assert.match(col2Text, /ML-tainted payload withheld/);
  const explicitDelText = await applyFilter("delegate:shared-b");
  assert.match(explicitDelText, /Secret ML Weights/);
  //    send to bare ID resolves delegate: before orbis: (Codex delegate -> allowed)
  customTo.value = "shared-b";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.deepEqual(sent, [{to: "shared-b", ml_tainted: true}]);

  // 4) Colliding ID ("shared-c") where delegate is Codex and orbis is unverified -> view fails closed
  const col3Text = await applyFilter("shared-c");
  assert.doesNotMatch(col3Text, /Secret ML Weights/);
  assert.match(col3Text, /ML-tainted payload withheld/);
});

test("enforces exact daemon verified_binding allowlist (rejects missing model, unapproved pairs, and T3 without provider)", async () => {
  const panel = await openMailbox(path => {
    if (path.startsWith("/v1/threads?view=summary")) {
      return {
        schema_version: 1,
        has_more: false,
        next_cursor: null,
        threads: [
          {id: "codex-astra", title: "Codex Astra", provider: "codex", model: "gpt-6.3-astra"},
          {id: "codex2-astra", title: "Codex2 Astra", provider: "codex_2", model: "gpt-6.3-astra"},
          {id: "agy-neon", title: "Neon", provider: "antigravity", model: "gemini-4-neon"},
          {id: "agy-helium", title: "Helium", provider: "agy", model: "gemini-helium"},
          {id: "agy-carbon", title: "Carbon", provider: "agy", model: "gemini-4-carbon"},
          {id: "agy-claude", title: "Agy Claude", provider: "agy", model: "claude-opus-5-5"},
          {id: "missing-model", title: "Missing Model", provider: "codex", model: ""},
          {id: "unapproved-model", title: "Codex Sol", provider: "codex", model: "gpt-6.2-sol"},
          {id: "unknown-provider", title: "Unknown Prov", provider: "custom-llm", model: "gpt-6.3-astra"},
          {id: "cross-family", title: "Mismatch", provider: "codex", model: "gemini-4-neon"},
        ],
      };
    }
    if (path === "/v1/integrations/t3/threads") {
      return {
        threads: [
          {id: "mcp:launch:no-prov", title: "T3 No Provider", model: "gemini-4-neon"},
          {id: "mcp:launch:verified", title: "T3 Verified", provider: "gemini", model: "gemini-4-neon"},
          {id: "mcp:launch:helium", title: "T3 Helium", provider: "gemini", model: "gemini-helium"},
        ],
        next_offset: null,
      };
    }
    if (path === "/v1/delegates") return {delegates: []};
    if (path.endsWith("/profile")) return profRes(path);
    if (path.startsWith("/v1/messages?")) {
      const to = new URLSearchParams(path.split("?")[1]).get("to") || "orbis:codex-astra";
      return {schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
        messages: [{id: "msg-secret", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-astra", to,
          kind: "handoff", urgency: "steer", subject: "Approved ML Payload", body: "Verified vector dump", ml_tainted: true, state: "queued"}]};
    }
    throw new Error("Unexpected: " + path);
  }, {activeThreadId: "codex-astra"});
  await panel.refresh();

  const toFilter = panel.findAll(n => n.name === "to")[0];
  const checkFilter = async value => {
    toFilter.value = value;
    panel.forms[0].listeners.submit({preventDefault() {}});
    await new Promise(r => setImmediate(r));
    return panel.findAll(() => true).map(n => n.textContent).join("\n");
  };

  for (const unverified of [
    "orbis:missing-model", "orbis:unapproved-model", "orbis:unknown-provider",
    "orbis:cross-family", "orbis:agy-carbon", "orbis:agy-claude", "t3:mcp:launch:no-prov",
  ]) {
    const text = await checkFilter(unverified);
    assert.doesNotMatch(text, /Approved ML Payload/, unverified + " must withhold ml_tainted payload");
    assert.match(text, /ML-tainted payload withheld/, unverified + " must show withheld notice");
  }

  for (const approved of [
    "orbis:codex-astra", "orbis:codex2-astra", "orbis:agy-neon", "orbis:agy-helium",
    "t3:mcp:launch:verified", "t3:mcp:launch:helium",
  ]) {
    const text = await checkFilter(approved);
    assert.match(text, /Approved ML Payload/, approved + " should render approved ml_tainted payload");
    assert.doesNotMatch(text, /ML-tainted payload withheld/, approved + " should not withhold");
  }
});

test("fails closed when any directory source is paginated or truncated (has_more, next_cursor, next_offset, or cap hit)", async () => {
  const okT = {schema_version: 1, threads: [{id: "codex-main", provider: "codex", model: "gpt-6.3-astra"}], has_more: false, next_cursor: null};
  const okT3 = {threads: [], next_offset: null}, okD = {delegates: [{id: "worker-1", provider: "codex", model: "gpt-6.3-astra"}]};
  const cases = [
    {name: "threads has_more true", threads: {...okT, has_more: true, next_cursor: "0001"}, t3: okT3, delegates: okD},
    {name: "delegates has_more true", threads: okT, t3: okT3, delegates: {...okD, has_more: true}},
    {name: "t3 next_offset non-null", threads: okT, t3: {threads: [], next_offset: 100}, delegates: okD},
    {name: "delegates hits 200 cap", threads: okT, t3: okT3, delegates: {
      delegates: Array.from({length: 200}, (_, i) => ({id: i ? "d-" + i : "worker-1", provider: "codex", model: "gpt-6.3-astra"})),
    }},
  ];
  for (const tc of cases) {
    const panel = await openMailbox((path, method) => {
      if (path.startsWith("/v1/threads?view=summary")) return tc.threads;
      if (path === "/v1/integrations/t3/threads") return tc.t3;
      if (path === "/v1/delegates") return tc.delegates;
      if (path.endsWith("/profile")) return profRes(path);
      if (path.startsWith("/v1/messages?")) return mlMsgPage("msg-ml-page", "delegate:worker-1", "Hidden weights");
      throw new Error("Unexpected: " + method + " " + path);
    }, {activeThreadId: "delegate:worker-1"});
    await panel.refresh();
    const text = panel.findAll(() => true).map(n => n.textContent).join("\n");
    assert.doesNotMatch(text, /Hidden weights/, tc.name + ": must withhold ml_tainted payload");
    assert.match(text, /ML-tainted payload withheld/, tc.name + ": must show withheld notice");

    // Bare-ID ml_tainted send must also fail closed when directory is incomplete
    panel.findAll(n => n.name === "custom_to")[0].value = "worker-1";
    panel.findAll(n => n.name === "subject")[0].value = "ML note";
    panel.findAll(n => n.name === "body")[0].value = "Weights";
    panel.findAll(n => n.name === "ml_tainted")[0].checked = true;
    panel.forms[1].listeners.submit({preventDefault() {}});
    await new Promise(r => setImmediate(r));
    assert.match(panel.status(), /Directory incomplete/, tc.name + ": bare ID send must fail closed");
    assert.equal(panel.calls.some(c => c.path === "/v1/messages" && c.method === "POST"), false);
  }
});

test("pre-blocks camelCase Claude identifiers client-side in composer and view checks", async () => {
  const panel = await openMailbox((path, method) => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {schema_version: 1, messages: [], latest_sequence: 0, discarded_through: 0, next_since: 0, has_more: false};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "codex-main"});
  await panel.refresh();

  const customTo = panel.findAll(n => n.name === "custom_to")[0];
  panel.findAll(n => n.name === "subject")[0].value = "ML update";
  panel.findAll(n => n.name === "body")[0].value = "RAG metrics";
  panel.findAll(n => n.name === "ml_tainted")[0].checked = true;

  for (const id of ["orbis:ClaudeWorker", "orbis:myOpus", "orbis:AnthropicAgent", "orbis:MLClaudeWorker"]) {
    customTo.value = id;
    panel.forms[1].listeners.submit({preventDefault() {}});
    await new Promise(r => setImmediate(r));
    assert.match(panel.status(), /Claude-bound recipient is disabled/, id + " must be pre-blocked");
  }
  assert.equal(panel.calls.some(c => c.path === "/v1/messages" && c.method === "POST"), false);
});

const mlMsgPage = (id, to, body) => ({
  schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
  messages: [{id, seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to, kind: "note", urgency: "queue", subject: "ML Secret", body, ml_tainted: true, state: "queued"}],
});
const dirStub = (path, {threads = [], t3 = [], delegates = [], profile = null} = {}) =>
  path.endsWith("/profile") ? (profile || profRes(path)) : path.startsWith("/v1/threads") ? {threads, has_more: false}
    : path.startsWith("/v1/integrations/t3/threads") ? {threads: t3, has_more: false}
      : path.startsWith("/v1/delegates") ? {delegates, has_more: false} : null;

test("rejects non-string bindings, BOM-padded codex, and untrimmed codex_2 for ML-tainted view parity", async () => {
  for (const [provider, model] of [[["codex"], ["gpt-6.3-astra"]], [" codex_2 ", "gpt-6.3-astra"], ["\uFEFFcodex", "gpt-6.3-astra"], ["codex", ["gpt-6.3-astra"]]]) {
    const panel = await openMailbox((path) => dirStub(path, {threads: [{id: "malformed", provider, model}]})
      || (path.startsWith("/v1/messages?") ? mlMsgPage("m-mal", "orbis:malformed", "Secret ML body") : null), {activeThreadId: "malformed"});
    await panel.refresh(); assert.equal(panel.findAll(n => n.textContent && n.textContent.includes("Secret ML body")).length, 0);
  }
});

test("rejects conflicting duplicate addresses and invalidates directory trust on active-thread switch", async () => {
  const panel1 = await openMailbox((path) => dirStub(path, {threads: [
    {id: "dup-1", provider: "claude", model: "claude-opus-5-5"}, {id: "orbis:dup-1", provider: "codex", model: "gpt-6.3-astra"},
  ]}) || (path.startsWith("/v1/messages?") ? mlMsgPage("m-dup", "orbis:dup-1", "Duplicate secret body") : null), {activeThreadId: "orbis:dup-1"});
  await panel1.refresh();
  assert.equal(panel1.findAll(n => n.textContent && n.textContent.includes("Duplicate secret body")).length, 0);
  assert.equal(panel1.findAll(n => n.tag === "option" && n.value === "orbis:dup-1")[0]?.dataset?.claudeBound, "true");
  for (const emitEvent of [true, false]) {
    const panel2 = await openMailbox((path) => dirStub(path, {delegates: [{id: "shared-id", provider: "codex", model: "gpt-6.3-astra"}]})
      || (path.startsWith("/v1/messages?") ? mlMsgPage("m-sw", "orbis:shared-id", "Switch secret body") : null), {activeThreadId: emitEvent ? "shared-id" : "other-id"});
    await panel2.refresh(); panel2.window.__fwActiveChatThreadId = "shared-id";
    if (emitEvent) panel2.emit("fw:active-thread-changed", {detail: {threadKey: "shared-id"}});
    panel2.forms[0].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
    assert.equal(panel2.findAll(n => n.textContent && n.textContent.includes("Switch secret body")).length, 0);
  }
});

test("discards stale in-flight loadDirectory after active-thread switch and matches Rust OPUs/OPUSIsReady", async () => {
  let releaseProfile; const profileGate = new Promise(resolve => { releaseProfile = resolve; });
  const panel1 = await openMailbox(async (path) => {
    if (path.endsWith("/profile")) { await profileGate; return profRes(path); }
    if (path.startsWith("/v1/threads") || path.startsWith("/v1/integrations/t3/threads")) return {threads: [], has_more: false};
    if (path.startsWith("/v1/delegates")) return {delegates: [{id: "race-id", provider: "codex", model: "gpt-6.3-astra"}], has_more: false};
    if (path.startsWith("/v1/messages?")) return mlMsgPage("m-race", "orbis:race-id", "Race secret body");
    throw new Error("Unexpected: " + path);
  }, {activeThreadId: "orbis:old-thread"});
  const p = panel1.refresh(); await new Promise(r => setImmediate(r)); panel1.window.__fwActiveChatThreadId = "race-id";
  panel1.emit("fw:active-thread-changed", {detail: {threadKey: "race-id"}}); releaseProfile(); await p;
  assert.equal(panel1.findAll(n => n.textContent && n.textContent.includes("Race secret body")).length, 0);
  for (const id of ["OPUs", "OPUSIsReady"]) {
    const panel2 = await openMailbox((path) => dirStub(path, {threads: [{id, provider: "codex", model: "gpt-6.3-astra"}]})
      || (path.startsWith("/v1/messages?") ? mlMsgPage("m-opus", "orbis:" + id, "OPUs secret body") : null), {activeThreadId: "orbis:" + id});
    await panel2.refresh(); assert.equal(panel2.findAll(n => n.textContent && n.textContent.includes("OPUs secret body")).length, 0, id);
    assert.equal(panel2.findAll(n => n.tag === "option" && n.value === "orbis:" + id)[0]?.dataset?.claudeBound, "true", id);
  }
});
test("prepends t3: to raw T3 IDs starting with t3: and matches Rust oPus normalization", async () => {
  const panel = await openMailbox((path, method, body) => dirStub(path, {
    threads: [{id: "oPus", provider: "codex", model: "gpt-6.3-astra"}],
    t3: [{id: "t3:alpha", title: "Alpha", provider: "codex", model: "gpt-6.3-astra"}],
  }) || (path.startsWith("/v1/messages?") ? mlMsgPage("m-opus-fp", "orbis:oPus", "Approved oPus ML body") : null)
    || (path === "/v1/messages" && method === "POST" ? {message: {id: "m-sent"}, to: body.to} : null), {activeThreadId: "orbis:oPus"});
  await panel.refresh(); assert.equal(panel.findAll(n => n.textContent && n.textContent.includes("Approved oPus ML body")).length, 1);
  assert.ok(panel.findAll(n => n.tag === "option" && n.value === "t3:t3:alpha")[0], "Raw T3 ID t3:alpha -> t3:t3:alpha");
});
const cleanMsg = (s, st = "delivered") => ({
  id: "m-" + s, seq: s, ts: "2026-12-20T00:00:00Z", from: "orbis:claude-main", to: "orbis:codex-main",
  kind: "note", urgency: "queue", subject: "Clean " + s, body: "B " + s, state: st, ml_tainted: false,
});
const twoThreads = [{id: "codex-main", provider: "codex", model: "gpt-6.3-astra"},
  {id: "claude-main", provider: "claude", model: "claude-opus-5-5", claude_bound: true}];
test("keeps recipient inputs exclusive and reconciles ack/eviction/pagination on refresh", async () => {
  const sent = []; let acked = false, evicted = false;
  const panel = await openMailbox((path, method, body) => {
    const d = dirStub(path, {threads: twoThreads});
    if (d) return d;
    if (path === "/v1/messages/m-2/ack" && method === "POST") { acked = true; return {message: cleanMsg(2, "acked")}; }
    if (path.startsWith("/v1/messages?")) {
      const since = Number(new URLSearchParams(path.split("?")[1]).get("since") || "0");
      if (evicted) return {messages: [cleanMsg(2, "acked")], next_since: 2, has_more: false, discarded_through: 1};
      return since === 0 ? {messages: [cleanMsg(1)], next_since: 1, has_more: true, discarded_through: 0}
        : since === 1 ? {messages: [cleanMsg(2, acked ? "acked" : "delivered")], next_since: 2, has_more: false, discarded_through: 0}
        : {messages: [], next_since: since, has_more: false, discarded_through: 0};
    }
    if (path === "/v1/messages" && method === "POST") { sent.push(body.to); return {message: {id: "s-" + sent.length}}; }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:codex-main"});
  await panel.refresh(); await panel.findAll(n => n.textContent.startsWith("Load next"))[0].click();
  await panel.findAll(n => n.textContent === "Reply")[0].click();
  await panel.findAll(n => n.textContent === "Acknowledge")[1].click(); await new Promise(r => setImmediate(r));
  assert.ok(panel.findAll(n => n.textContent === "[acked]").length >= 1);
  const sel = panel.findAll(n => n.name === "recipient_select")[0], custom = panel.findAll(n => n.name === "custom_to")[0];
  const ml = panel.findAll(n => n.name === "ml_tainted")[0];
  await panel.refresh(); assert.equal(panel.findAll(n => n.tag === "li").length, 2);
  assert.equal(ml.checked, false); assert.equal(sel.value, "orbis:claude-main");
  evicted = true; await panel.refresh(); assert.equal(ml.checked, true); assert.equal(sel.value, "");
  ml.checked = false; panel.findAll(n => n.name === "reply_to")[0].value = "";
  custom.value = "delegate:abc"; custom.listeners.input(); assert.equal(sel.value, "");
  panel.findAll(n => n.name === "body")[0].value = "First"; panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r)); sel.value = "orbis:codex-main"; sel.listeners.change(); assert.equal(custom.value, "");
  panel.findAll(n => n.name === "body")[0].value = "Second"; panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r)); assert.deepEqual(sent, ["delegate:abc", "orbis:codex-main"]);
});
test("restarts refresh on eviction, reconciles unchanged watermark, fails closed on 503/empty/retry-cap", async () => {
  let page1Calls = 0, driftSeq = 10, phase = "init", failSince0 = false;
  const panel = await openMailbox((path) => {
    const d = dirStub(path, {threads: twoThreads}); if (d) return d;
    if (!path.startsWith("/v1/messages?")) throw new Error("Unexpected: " + path);
    const q = new URLSearchParams(path.split("?")[1]), since = Number(q.get("since") || "0"), lim = Number(q.get("limit") || "50");
    if (failSince0 && since === 0) return {__status: 503, data: {error: {code: "unavailable", message: "503"}}};
    if (phase === "empty_ml") return mlMsgPage("m-empty", "orbis:codex-main", "Hidden New Chat secret");
    if (phase === "drift_cap") return since === 0
      ? {messages: [cleanMsg(1)], next_since: 1, has_more: true, discarded_through: 0, latest_sequence: ++driftSeq}
      : {messages: [cleanMsg(3)], next_since: 3, has_more: false, discarded_through: 0, latest_sequence: ++driftSeq};
    if (phase === "init") {
      if (since === 0) return {messages: [cleanMsg(1), cleanMsg(2)], next_since: 2, has_more: true, discarded_through: 100, latest_sequence: 2};
      phase = "reconcile_retained"; return {messages: [cleanMsg(3)], next_since: 3, has_more: false, discarded_through: 100, latest_sequence: 3};
    }
    if (phase === "reconcile_retained") return {messages: [cleanMsg(1), cleanMsg(3)], next_since: 3, has_more: false, discarded_through: 100, latest_sequence: 3};
    if (phase === "mid_same_wm") {
      if (since === 0 && lim === 1) return {messages: [cleanMsg(2)], next_since: 2, has_more: true, discarded_through: 100, latest_sequence: 3};
      return since === 0 ? {messages: [cleanMsg(1)], next_since: 1, has_more: true, discarded_through: 100, latest_sequence: 3}
        : {messages: [cleanMsg(3)], next_since: 3, has_more: false, discarded_through: 100, latest_sequence: 3};
    }
    if (since === 0 && ++page1Calls === 1) return {messages: [cleanMsg(1)], next_since: 1, has_more: true, discarded_through: 100, latest_sequence: 3};
    return {messages: [cleanMsg(3)], next_since: 3, has_more: false, discarded_through: 101, latest_sequence: 4};
  }, {activeThreadId: "orbis:codex-main"});
  const ml = panel.findAll(n => n.name === "ml_tainted")[0], sel = panel.findAll(n => n.name === "recipient_select")[0];
  await panel.refresh(); await panel.findAll(n => n.textContent === "Reply")[0].click();
  await panel.findAll(n => n.textContent.startsWith("Load next"))[0].click(); assert.equal(ml.checked, false); assert.equal(sel.value, "orbis:claude-main");
  phase = "mid_same_wm"; await panel.refresh(); assert.equal(ml.checked, true); assert.equal(sel.value, "");
  ml.checked = false; phase = "reconcile_retained"; await panel.refresh(); await panel.findAll(n => n.textContent === "Reply")[0].click();
  assert.equal(ml.checked, false); assert.equal(sel.value, "orbis:claude-main");
  phase = "mid_evict"; await panel.refresh(); assert.equal(page1Calls, 2); assert.equal(ml.checked, true); assert.equal(sel.value, "");
  phase = "drift_cap"; await assert.rejects(() => panel.refresh(), /Mailbox changed during reconciliation/);
  ml.checked = false; phase = "init"; await panel.refresh(); await panel.findAll(n => n.textContent === "Reply")[0].click(); failSince0 = true;
  await panel.findAll(n => n.textContent.startsWith("Load next"))[0].click(); assert.equal(ml.checked, true); assert.equal(sel.value, "");
  failSince0 = false; phase = "empty_ml"; panel.window.__fwActiveChatThreadId = ""; await panel.refresh();
  assert.equal(panel.findAll(n => n.textContent && n.textContent.includes("Hidden New Chat secret")).length, 0);
});
test("enforces active namespace, fails closed on numeric directory ID, and retries reply-recheck drift", async () => {
  const p1 = await openMailbox((path) => dirStub(path, {delegates: [{id: "shared-id", provider: "codex", model: "gpt-6.3-astra"}]})
    || (path.startsWith("/v1/messages?") ? mlMsgPage("m-ns", "delegate:shared-id", "Delegate-only secret") : null), {activeThreadId: "shared-id"});
  await p1.refresh(); assert.equal(p1.findAll(n => n.textContent?.includes("Delegate-only secret")).length, 0);
  let badDir = false;
  const p2 = await openMailbox((path) => dirStub(path, {threads: badDir
    ? [{id: "codex-main", provider: "claude", model: "claude-opus-5-5", claude_bound: true}, {id: 123, provider: "codex", model: "gpt-6.3-astra"}]
    : [{id: "codex-main", provider: "codex", model: "gpt-6.3-astra"}]})
    || (path.startsWith("/v1/messages?") ? mlMsgPage("m-num", "orbis:codex-main", "Numeric-dir secret") : null), {activeThreadId: "orbis:codex-main"});
  await p2.refresh(); assert.equal(p2.findAll(n => n.textContent?.includes("Numeric-dir secret")).length, 1);
  badDir = true; await p2.refresh(); assert.equal(p2.findAll(n => n.textContent?.includes("Numeric-dir secret")).length, 0);
  p2.forms[0].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(p2.findAll(n => n.textContent?.includes("Numeric-dir secret")).length, 0);
  let msgs = Array.from({length: 64}, (_, i) => cleanMsg(i + 1)), disc = 0, latest = 64, mutated = false;
  const p3 = await openMailbox((path) => dirStub(path, {threads: twoThreads}) || (path.startsWith("/v1/messages?") ? (() => {
    const q = new URLSearchParams(path.split("?")[1]), since = Number(q.get("since") || "0"), lim = Number(q.get("limit") || "50");
    if (lim === 1 && !mutated) { mutated = true; msgs = msgs.slice(1).concat(cleanMsg(65)); disc = 1; latest = 65; }
    const slice = msgs.filter(m => m.seq > since).slice(0, lim), next = slice.length ? slice[slice.length - 1].seq : since;
    return {messages: slice, next_since: next, has_more: msgs.some(m => m.seq > next), discarded_through: disc, latest_sequence: latest};
  })() : null), {activeThreadId: "orbis:codex-main"});
  await p3.refresh(); await p3.findAll(n => n.textContent === "Reply")[0].click();
  await p3.findAll(n => n.textContent.startsWith("Load next"))[0].click(); assert.equal(p3.findAll(n => n.tag === "li").length, 64);
  assert.equal(p3.findAll(n => n.name === "ml_tainted")[0].checked, true); assert.ok(p3.findAll(n => n.textContent?.includes("#65 m-65")).length >= 1);
});
test("fails closed on malformed dir, re-verifies filter/next, detects seq reset, and recovers after 503", async () => {
  const ok = {id: "codex-main", provider: "codex", model: "gpt-6.3-astra"};
  for (const bad of [[ok, {id: null}], [ok, {}], [ok, {id: "   "}], [ok, {id: null, source: "t3"}], 123, {threads: [ok], has_more: "true"},
    {threads: [ok], has_more: 1}, {threads: [ok], has_more: null}, {threads: [ok], has_more: false, next_cursor: []}, {threads: [ok], has_more: false, next_cursor: " "},
    {prof: {thread_key: "orbis:codex-main", bindings: {ml_claude_excluded: true}}}, {prof: null}, {prof: {}}, {prof: []},
    {prof: {thread_key: "orbis:codex-main", bindings: {ml_claude_excluded: "true"}}}, {prof: {thread_key: "orbis:wrong", bindings: {ml_claude_excluded: false}}}]) {
    let broken = false; const isProf = Boolean(bad && typeof bad === "object" && "prof" in bad);
    const p = await openMailbox((path) => (broken && isProf && path.includes("codex-main/profile")
      ? (bad.prof || {__status: 500, data: {error: {code: "err"}}})
      : path.startsWith("/v1/threads") && !path.endsWith("/profile")
        ? (broken && !isProf ? (bad.threads ? bad : {threads: bad, has_more: false}) : {threads: [ok], has_more: false})
        : dirStub(path, {delegates: [{id: "peer-a:run-9", target_node: "peer-a", remote_id: "run-9", provider: "codex", model: "gpt-6.3-astra"}]})
          || (path.startsWith("/v1/messages?") ? mlMsgPage("m-b", "orbis:codex-main", "BadDir secret") : null)),
    {activeThreadId: "orbis:codex-main"});
    await p.refresh(); assert.equal(p.findAll(n => n.textContent?.includes("BadDir secret")).length, 1);
    assert.equal(p.findAll(n => n.tag === "option" && n.value?.includes("peer-a:run-9")).length, 0);
    broken = true; await p.refresh(); assert.equal(p.findAll(n => n.textContent?.includes("BadDir secret")).length, 0);
    if (bad.prof?.bindings?.ml_claude_excluded === true) {
      p.findAll(n => n.name === "custom_to")[0].value = "delegate:codex-ml"; p.findAll(n => n.name === "subject")[0].value = "あ".repeat(86);
      p.findAll(n => n.name === "body")[0].value = "ok"; p.forms[1].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
      assert.match(p.status(), /Subject exceeds 256 UTF-8 byte cap/);
    }
  }
  const pctId = "thread:delegated-task:command%3A1", longT3 = "x".repeat(126); let ackRes = {}, sendRes = {};
  const pPct = await openMailbox((path, method) => (path.includes("main-console/profile") ? {bindings: {ml_claude_excluded: "true"}}
    : method === "POST" ? (path.endsWith("/ack") ? ackRes : sendRes)
    : dirStub(path, {t3: [{id: pctId, provider: "codex", model: "gpt-6.3-astra"}, {id: longT3, provider: "codex", model: "gpt-6.3-astra"}]})
      || (path.startsWith("/v1/messages?") ? {schema_version: 1, latest_sequence: 2, discarded_through: 0, next_since: 2, has_more: false,
        messages: [cleanMsg(1), {...mlMsgPage("m-pct", "t3:" + pctId, "Pct secret").messages[0], seq: 2}]} : null)), {activeThreadId: "t3:" + pctId});
  await pPct.refresh(); assert.equal(pPct.findAll(n => n.tag === "li").length, 2);
  assert.equal(pPct.findAll(n => n.tag === "option" && (n.value?.includes("%") || n.value?.includes(longT3))).length, 0);
  assert.equal(pPct.findAll(n => n.textContent?.includes("Pct secret")).length, 0); assert.equal(pPct.findAll(n => n.textContent?.includes("Sender ML-Isolated"))[0].hidden, false);
  const ackBtn = pPct.findAll(n => n.textContent === "Acknowledge")[0];
  for (const a of [{}, {message: {id: "m-1", state: "queued"}}]) { ackRes = a; await ackBtn.click(); assert.equal(ackBtn.disabled, false); assert.match(pPct.status(), /Invalid daemon ack/); }
  pPct.findAll(n => n.name === "custom_to")[0].value = "delegate:codex-ml"; pPct.findAll(n => n.name === "subject")[0].value = "KeepDraft"; pPct.findAll(n => n.name === "body")[0].value = "KeepBody";
  for (const r of [{}, {message: {id: "m-wrong", to: "orbis:opus-review"}}]) { sendRes = r; pPct.forms[1].listeners.submit({preventDefault() {}}); await new Promise(x => setImmediate(x));
    assert.equal(pPct.findAll(n => n.name === "body")[0].value, "KeepBody"); assert.match(pPct.status(), /Invalid daemon send response/); }
  for (const viaFilter of [false, true]) { let flipped = false, hold = false, rel = null;
    const pf = await openMailbox((path) => ((flipped || hold) && path.includes("main-console/profile") ? new Promise(r => { rel = () => r(profRes(path)); })
      : dirStub(path, {threads: [flipped ? {id: "codex-main", provider: "claude", model: "claude-opus-5-5"} : ok]})
        || (path.startsWith("/v1/messages?") ? {...mlMsgPage("m-f", "orbis:codex-main", "Rebind secret"), has_more: true} : null)), {activeThreadId: "orbis:codex-main"});
    await pf.refresh(); assert.equal(pf.findAll(n => n.textContent?.includes("Rebind secret")).length, 1);
    if (!viaFilter) { hold = true; const staleRef = pf.refresh(); await Promise.resolve(); flipped = true;
      pf.emit("fw:active-thread-changed", {detail: {threadKey: "orbis:codex-main"}}); assert.equal(pf.findAll(n => n.textContent?.includes("Rebind secret")).length, 0);
      rel?.(); hold = false; await staleRef; assert.equal(pf.findAll(n => n.textContent?.includes("Rebind secret")).length, 0);
      flipped = false; await pf.refresh(); assert.equal(pf.findAll(n => n.textContent?.includes("Rebind secret")).length, 1); }
    flipped = true; const pend = viaFilter ? (pf.forms[0].listeners.submit({preventDefault() {}}), new Promise(r => setImmediate(r)))
      : pf.findAll(n => n.textContent.startsWith("Load next"))[0].click();
    await Promise.resolve(); assert.equal(pf.findAll(n => n.textContent?.includes("Rebind secret")).length, 0);
    rel?.(); await pend; assert.equal(pf.findAll(n => n.textContent?.includes("Rebind secret")).length, 0);
  }
  let reset = false, msgs = Array.from({length: 120}, (_, i) => cleanMsg(i + 1)), mode = "badHasMore", badChk = true, holdDir = null, holdMsg = null;
  const pr = await openMailbox((path) => (holdDir && path.includes("main-console/profile") ? new Promise(r => { holdDir = () => r(profRes(path)); })
    : dirStub(path, {threads: twoThreads}) || (path.startsWith("/v1/messages?") ? (() => {
    const q = new URLSearchParams(path.split("?")[1]), since = Number(q.get("since") || "0"), lim = Number(q.get("limit") || "50");
    if (lim === 1 && badChk) { badChk = false; return {messages: [{id: "m-1"}], next_since: 1, has_more: "true", discarded_through: 0, latest_sequence: 120}; }
    if (mode === "badHasMore") { mode = "nullMsg"; return {messages: [cleanMsg(1)], next_since: 1, has_more: "true", discarded_through: 0, latest_sequence: 1}; }
    if (mode === "nullMsg") { mode = "stall"; return {messages: [cleanMsg(1), null], next_since: 1, has_more: false, discarded_through: 0, latest_sequence: 1}; }
    if (mode === "stall") { mode = "seed10"; return {messages: [cleanMsg(1)], next_since: 0, has_more: true, discarded_through: 0, latest_sequence: 1}; }
    if (mode === "seed10") { mode = "badSeq"; return {messages: [{...cleanMsg(10), to: "orbis:codex-main"}], next_since: 10, has_more: true, discarded_through: 0, latest_sequence: 10}; }
    if (mode === "badSeq") { mode = "badTo"; return {messages: [{...cleanMsg(3), to: "orbis:codex-main"}], next_since: 10, has_more: false, discarded_through: 0, latest_sequence: 10}; }
    if (mode === "badTo") { mode = "fail503"; return {messages: [{...cleanMsg(1), to: "orbis:opus-review"}], next_since: 1, has_more: false, discarded_through: 0, latest_sequence: 1}; }
    if (since > 0 && mode === "fail503") { mode = "ok"; return {__status: 503, data: {error: {code: "unavailable", message: "503"}}}; }
    if (!reset && since > 0 && mode === "reset") { reset = true; msgs = []; return {messages: [], next_since: since, has_more: false, discarded_through: 0, latest_sequence: 0}; }
    const sl = msgs.filter(m => m.seq > since).slice(0, lim), nxt = sl.length ? sl[sl.length - 1].seq : since;
    const out = {messages: sl, next_since: nxt, has_more: msgs.some(m => m.seq > nxt), discarded_through: 0, latest_sequence: msgs.length};
    return holdMsg ? new Promise(r => { holdMsg = () => r(out); }) : out;
  })() : null)), {activeThreadId: "orbis:codex-main"});
  const sub = () => (pr.forms[0].listeners.submit({preventDefault() {}}), new Promise(r => setImmediate(r))), li = () => pr.findAll(n => n.tag === "li").length;
  const nxt = () => pr.findAll(n => n.textContent.startsWith("Load next"))[0], emitSame = () => pr.emit("fw:active-thread-changed", {detail: {threadKey: "orbis:codex-main"}});
  for (let i = 0; i < 3; i++) { await assert.rejects(() => pr.refresh(), /Invalid mailbox page/); assert.equal(li(), 0); }
  pr.findAll(n => n.name === "to")[0].value = "orbis:codex-main"; await sub(); assert.equal(li(), 1);
  await nxt().click(); assert.match(pr.status(), /Invalid mailbox page/); assert.equal(li(), 0); await sub(); assert.match(pr.status(), /Invalid mailbox page/); assert.equal(li(), 0);
  pr.findAll(n => n.name === "to")[0].value = ""; await sub(); await pr.refresh(); await nxt().click(); assert.equal(li(), 0);
  await pr.refresh(); await pr.findAll(n => n.textContent === "Reply")[0].click(); await nxt().click(); assert.match(pr.status(), /Invalid mailbox page/); assert.equal(li(), 0);
  pr.findAll(n => n.name === "reply_to")[0].value = ""; pr.findAll(n => n.name === "ml_tainted")[0].checked = false;
  await pr.refresh(); msgs.push(cleanMsg(121)); holdMsg = true; const p2 = nxt().click(); await new Promise(r => setImmediate(r)); emitSame(); const relM = holdMsg; holdMsg = null; relM(); await p2;
  assert.equal(li(), 100); holdDir = true; const stale = pr.refresh(); await new Promise(r => setImmediate(r)); emitSame(); holdDir(); holdDir = null; await stale; assert.equal(li(), 100);
  await nxt().click(); assert.equal(li(), 121); await pr.findAll(n => n.textContent === "Reply")[0].click(); assert.equal(pr.findAll(n => n.name === "ml_tainted")[0].checked, false);
  pr.findAll(n => n.name === "reply_to")[0].value = ""; await sub(); assert.equal(li(), 50); mode = "reset"; await nxt().click(); assert.equal(reset, true); assert.equal(li(), 0);
});

test("honors claude_ml_context_isolation toggle from /v1/toggles and fails closed when missing or malformed", async () => {
  let togglesRes = {schema_version: 1, toggles: {safety_guardrails: {claude_ml_context_isolation: false}}};
  let truncated = false;
  const sent = [];
  const panel = await openMailbox((path, method, body) => {
    if (path === "/v1/toggles") {
      if (togglesRes instanceof Error) throw togglesRes;
      return togglesRes;
    }
    if (path.startsWith("/v1/threads?view=summary")) {
      return {schema_version: 1, has_more: truncated, threads: [
        {id: "codex-main", title: "Codex", provider: "codex", model: "gpt-6.3-astra"},
        {id: "opus-review", title: "Opus", provider: "claude", model: "claude-opus-5-5"},
      ]};
    }
    if (path === "/v1/integrations/t3/threads") return {threads: [], next_offset: null};
    if (path === "/v1/delegates") return {delegates: [{id: "del-1", provider: "anthropic", model: "claude-sonnet-5-5"}]};
    if (path.endsWith("/profile")) return profRes(path);
    if (path.startsWith("/v1/messages?")) return mlMsgPage("m-tog", "orbis:opus-review", "Toggle ML Secret");
    if (path === "/v1/messages" && method === "POST") {
      sent.push({to: body.to, ml_tainted: body.ml_tainted});
      return {schema_version: 1, message: {id: "m-sent-" + sent.length, to: body.to, state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "opus-review"});

  // 1. Toggle OFF (false): Claude view renders ML payload, Claude option enabled, send succeeds with ml_tainted preserved.
  await panel.refresh();
  assert.match(panel.findAll(() => true).map(n => n.textContent).join("\n"), /Toggle ML Secret/);
  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  mlToggle.checked = true;
  mlToggle.listeners.change();
  const claudeOpts = select.children.filter(o => o.dataset?.claudeBound === "true");
  assert.equal(claudeOpts.length, 2);
  assert.ok(claudeOpts.every(o => o.disabled === false));

  truncated = true;
  await panel.refresh();
  panel.findAll(n => n.name === "custom_to")[0].value = "opus-review";
  panel.findAll(n => n.name === "subject")[0].value = "ML note";
  panel.findAll(n => n.name === "body")[0].value = "Weights";
  mlToggle.checked = true;
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.deepEqual(sent, [{to: "opus-review", ml_tainted: true}]);

  // 2. Toggle ON (true), missing field, non-boolean, and HTTP 503 all fail closed.
  truncated = false;
  for (const bad of [
    {schema_version: 1, toggles: {safety_guardrails: {claude_ml_context_isolation: true}}},
    {schema_version: 1, toggles: {safety_guardrails: {}}},
    {schema_version: 1, toggles: {safety_guardrails: {claude_ml_context_isolation: "false"}}},
    new Error("HTTP 503 · store_unavailable"),
  ]) {
    togglesRes = bad;
    await panel.refresh();
    const text = panel.findAll(() => true).map(n => n.textContent).join("\n");
    assert.doesNotMatch(text, /Toggle ML Secret/);
    assert.match(text, /ML-tainted payload withheld/);
    const opts = panel.findAll(n => n.name === "recipient_select")[0].children.filter(o => o.dataset?.claudeBound === "true");
    assert.ok(opts.every(o => o.disabled === true));
    panel.findAll(n => n.name === "custom_to")[0].value = "orbis:opus-review";
    panel.findAll(n => n.name === "subject")[0].value = "ML note";
    panel.findAll(n => n.name === "body")[0].value = "Weights";
    panel.forms[1].listeners.submit({preventDefault() {}});
    await new Promise(r => setImmediate(r));
    assert.match(panel.status(), /Claude-bound recipient is disabled/);
  }
  assert.equal(sent.length, 1);
});
