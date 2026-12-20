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
    append(...items) {
      for (const item of items) {
        if (typeof item === "string") continue;
        item.parent = self;
        self.children.push(item);
      }
    },
    replaceChildren(...items) {
      self.children.length = 0;
      self.append(...items);
    },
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

async function loadRoutesModule() {
  const b64 = Buffer.from(generatedRoutes, "utf8").toString("base64");
  return import("data:text/javascript;base64," + b64);
}

async function openMailbox(respond, opts = {}) {
  const routesMod = await loadRoutesModule();
  const calls = [], content = makeNode("div");
  let setup, status = "";
  const run = async action => {
    try { status = await action(); } catch (err) { status = "failed: " + err.message; }
  };
  const button = (label, action) => {
    const btn = makeNode("button", label);
    btn.click = action;
    return btn;
  };
  const request = async (path, method = "GET", body) => {
    calls.push({path, method, body});
    return respond(path, method, body);
  };
  const fetch = async (path, init = {}) => {
    const method = init.method || "GET";
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({path, method, body});
    const res = await respond(path, method, body);
    if (res && typeof res.__status === "number") {
      return {status: res.__status, ok: res.__status >= 200 && res.__status < 300, json: async () => res.data};
    }
    return {status: 201, ok: true, json: async () => res};
  };
  const winListeners = {};
  const window = {
    __fwActiveChatThreadId: opts.activeThreadId ?? "",
    addEventListener(type, fn) { (winListeners[type] ||= []).push(fn); },
    fetch,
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
    emit(type, ev = {}) { for (const fn of winListeners[type] || []) fn(ev); },
    status: () => status,
    findAll: pred => findAll(content, pred),
  };
}

function defaultDirectory(path, opts = {}) {
  if (path.startsWith("/v1/threads?view=summary")) {
    return {
      schema_version: 1,
      threads: [
        {id: "codex-main", title: "Codex Main", provider: "codex", model: "gpt-6.3-astra"},
        {id: "opus-review", title: "Opus Review", provider: "claude", model: "claude-opus-5-5"},
      ],
    };
  }
  if (path === "/v1/integrations/t3/threads") {
    return {threads: [{id: "mcp:launch:1", title: "Neon T3", model: "gemini-4-neon"}]};
  }
  if (path === "/v1/delegates") {
    return {delegates: [{id: "del-1", provider: "anthropic", model: "claude-sonnet-5-5"}]};
  }
  if (path.endsWith("/profile")) {
    return {bindings: {ml_claude_excluded: opts.senderMlExcluded ?? false}};
  }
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

test("ml_claude_excluded non-Claude recipient is not mislabeled Claude-bound and can receive ml_tainted messages", async () => {
  const panel = await openMailbox((path, method, body) => {
    if (path.startsWith("/v1/threads?view=summary")) {
      return {
        schema_version: 1,
        threads: [
          {id: "codex-ml", title: "Codex ML", provider: "codex", model: "gpt-6.3-astra", ml_claude_excluded: true},
          {id: "opus-review", title: "Opus Review", provider: "claude", model: "claude-opus-5-5"},
        ],
      };
    }
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) {
      return {schema_version: 1, messages: [], latest_sequence: 0, discarded_through: 0, next_since: 0, has_more: false};
    }
    if (path === "/v1/messages" && method === "POST") {
      assert.equal(body.to, "orbis:codex-ml");
      assert.equal(body.ml_tainted, true);
      return {schema_version: 1, message: {id: "msg-ml-ok", state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  });
  await panel.refresh();

  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const mlOpt = select.children.find(o => o.value === "orbis:codex-ml");
  assert.ok(mlOpt);
  assert.equal(mlOpt.dataset.claudeBound, "false");
  assert.doesNotMatch(mlOpt.textContent, /Claude-bound/);

  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  mlToggle.checked = true;
  mlToggle.listeners.change();
  assert.equal(mlOpt.disabled, false);

  select.value = "orbis:codex-ml";
  panel.findAll(n => n.name === "subject")[0].value = "ML metrics";
  panel.findAll(n => n.name === "body")[0].value = "Eval loss dropped";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(panel.status(), "Sent msg-ml-ok");
});

test("withholds ml_tainted payloads fail-closed when directory lookup fails or active binding is unverified", async () => {
  const taintedPage = () => ({
    schema_version: 1, latest_sequence: 1, discarded_through: 0, next_since: 1, has_more: false,
    messages: [{
      id: "msg-secret", seq: 1, ts: "2026-12-20T00:00:00Z", from: "orbis:codex-main", to: "orbis:codex-main",
      kind: "handoff", urgency: "steer", subject: "Secret RAG Corpus", body: "Private weights payload",
      ml_tainted: true, state: "queued",
    }],
  });
  // 1) Directory lookup fails
  const failedDirPanel = await openMailbox(path => {
    if (path.startsWith("/v1/threads?view=summary")) throw new Error("HTTP 503 · unavailable");
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) return taintedPage();
    throw new Error("Unexpected: " + path);
  }, {activeThreadId: "codex-main"});
  await failedDirPanel.refresh();
  const failedText = failedDirPanel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(failedText, /Secret RAG Corpus/);
  assert.doesNotMatch(failedText, /Private weights payload/);
  assert.match(failedText, /ML-tainted payload withheld/);

  // 2) Active thread is unverified (not in directory)
  const unverifiedPanel = await openMailbox(path => {
    const dir = defaultDirectory(path);
    if (dir) return dir;
    if (path.startsWith("/v1/messages?")) return taintedPage();
    throw new Error("Unexpected: " + path);
  }, {activeThreadId: "mystery-thread"});
  await unverifiedPanel.refresh();
  const unverifiedText = unverifiedPanel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(unverifiedText, /Secret RAG Corpus/);
  assert.match(unverifiedText, /ML-tainted payload withheld/);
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
      return {schema_version: 1, message: {id: "msg-reply-ok", state: "queued"}};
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
