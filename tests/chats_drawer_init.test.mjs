import assert from "node:assert/strict";
import fs from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import vm from "node:vm";

// Reuse the pinned desktop dependency (npm ci in desktop/).
const { JSDOM, VirtualConsole } = createRequire(new URL("../desktop/package.json", import.meta.url))("jsdom");
const html = fs.readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
// Parse the real markup without running unrelated scripts or loading external resources.
const page = new JSDOM(html, { virtualConsole: new VirtualConsole() });
const { document } = page.window;
const scripts = [...document.scripts]
  .filter(s => ["fwNetwork", "fwVisibleTimers", "fwPressHold", "chatContextScript"].includes(s.id)
    || s.textContent.includes("function initFwChatsWorkspace("))
  .map(s => new vm.Script(s.textContent, { filename: s.id || "initFwChatsWorkspace" }));
assert.equal(scripts.length, 5);
document.querySelectorAll("script, style").forEach(s => s.remove());
const markup = page.serialize();
page.window.close();

const tick = () => new Promise(resolve => setImmediate(resolve));
const response = (status, data) => ({ status, ok: status === 200, json: async () => data });

for (const width of [390, 1440]) {
  for (const first of [200, 401, 503, "timeout"]) {
    test(`Chats startup at ${width}px with initial ${first}`, async t => {
      const dom = new JSDOM(markup, {
        url: "https://example.test/", runScripts: "outside-only", pretendToBeVisual: true,
      });
      const { window } = dom;
      const { document } = window;
      t.after(() => window.close());
      // Let jsdom's initial pageshow finish so reconnect cannot mask a missing startup fetch.
      await tick();
      window.innerWidth = width;
      t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
      Object.assign(window, { setTimeout, clearTimeout, setInterval, clearInterval });
      const errors = [];
      window.addEventListener("error", event => errors.push(event.error));
      const calls = [];
      let initialSignal;
      window.fetch = async (input, init) => {
        const { pathname } = new URL(input, window.location.href);
        if (pathname === "/") {
          calls.push(init.method + " /");
          return response(200);
        }
        if (pathname === "/v1/threads") {
          calls.push((init.method || "GET") + " " + pathname);
          if (calls.length === 1) {
            initialSignal = init.signal;
            if (first === "timeout") return new Promise(() => {});
            if (first !== 200) return response(first);
          }
          return response(200, { threads: [{ id: "abc", title: "Drawer test thread" }] });
        }
        return response(200, { threads: [], delegates: [], schedules: [] });
      };

      const list = document.getElementById("chatsThreadList");
      const banner = document.getElementById("chatsThreadError");
      assert.match(list.textContent, /Loading threads/);
      assert.ok(document.getElementById("chatsScheduledSortBar"));
      // Execute whole classic scripts in their shared global scope and original declaration order.
      for (const script of scripts) script.runInContext(dom.getInternalVMContext());
      const get = "GET /v1/threads";
      assert.deepEqual(calls, [get]);
      await tick();
      document.getElementById("chatsToggleSidebarBtn").click();
      assert.equal(document.getElementById("fwChatsSidebar").classList.contains("is-open"), width === 390);

      if (first === "timeout") {
        t.mock.timers.tick(11_999);
        await tick();
        assert.equal(initialSignal.aborted, false);
        assert.equal(banner.hidden, true);
        t.mock.timers.tick(1);
        await tick();
        assert.equal(initialSignal.aborted, true);
      }
      if (first === 503 || first === "timeout") {
        assert.deepEqual(calls, [get]);
        assert.equal(banner.hidden, false);
        assert.doesNotMatch(list.textContent, /Loading threads/);
        const retry = banner.querySelector("button");
        assert.equal(retry.textContent, "Retry");
        retry.click();
        await tick();
      }
      const expected = first === 401 ? [get, "HEAD /", get] : first === 200 ? [get] : [get, get];
      assert.deepEqual(calls, expected);
      assert.equal(banner.hidden, true);
      assert.equal(list.hidden, false);
      assert.doesNotMatch(list.textContent, /Loading threads/);
      const row = list.querySelector('[data-chat-tid="abc"]');
      assert.ok(row, "The fetched thread was rendered");
      assert.match(row.textContent, /Drawer test thread/);
      assert.deepEqual(errors, []);
    });
  }
}

test("Scheduled drawer wraps full tagged, native and live task text while ordinary rows stay compact", t => {
  const section = (start,end) => html.slice(html.indexOf(start),html.indexOf(end,html.indexOf(start)));
  const css = section(".fw-chats-thread-title {",".fw-chats-main {") + section(".fws-compact-row {",".fws-actions {");
  const dom = new JSDOM('<style>' + css + '</style><div class="fws-compact-row"><div class="list-row-title"></div><div class="list-row-sub"></div></div><main></main>');
  t.after(() => dom.window.close());
  const { document, getComputedStyle } = dom.window;
  const listEl = document.querySelector("main");
  const title = "????".repeat(60), detail = "long".repeat(200) + "?";
  const ctx = { window:{liveData:{scheduled_tasks:[{id:"live",title,prompt:detail}]}}, listEl,
    allThreads:[{id:"tagged",scheduled:true,title,snippet:detail}], archivedThreads:[],
    allSchedules:[{id:"native",name:title,run_history:[{summary:detail}]},{id:"prompt",name:title,prompt:detail}],
    activeFilter:"scheduled", activeSidebarTab:"threads", activeThreadId:"", pendingThreadPress:null,
    renderedThreads:new Map(), collectRunningIdSet:()=>new Set(), schedSortBar:null, schedSortSelect:null,
    isRunningStatus:()=>false, isFailedStatus:()=>false, normStatus:t=>t.status, isMainConsoleThread:()=>false,
    THREAD_LIST_LIMIT:10, esc:String, t3Recent(){}, formatThreadSource:()=>"daily" };
  const render = vm.runInNewContext(section("function isScheduledThreadRecord(", "const T3_ROOT =") +
    section("let lastThreadMarkup =", "function openScheduleAsThread") + "renderThreadList",ctx);
  render();
  assert.equal(listEl.children.length,4);
  for (const row of listEl.children) {
    assert.equal(row.querySelector(".fw-chats-thread-title").textContent,title);
    assert.equal(row.querySelector(".fw-chats-thread-snippet").textContent,detail);
  }
  for (const node of document.querySelectorAll(".list-row-title,.list-row-sub,.fw-chats-thread-title,.fw-chats-thread-snippet")) {
    const style = getComputedStyle(node);
    assert.equal(style.whiteSpace,"normal");
    assert.equal(style.overflowWrap,"anywhere");
    assert.equal(style.overflow,"visible");
    assert.notEqual(style.textOverflow,"ellipsis");
  }
  ctx.activeFilter = "archived";
  ctx.archivedThreads = [{id:"chat",archived:true,title,snippet:detail}];
  render();
  assert.equal(getComputedStyle(listEl.querySelector(".fw-chats-thread-title")).whiteSpace,"nowrap");
});

// Run the real drawer and its delegated handlers with delayed, synthetic API responses.
async function navigation(t) {
  const dom = new JSDOM(markup, { url: "https://example.test/", runScripts: "outside-only", pretendToBeVisual: true });
  const { window: w } = dom, doc = w.document;
  t.after(() => w.close());
  await tick();
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  Object.assign(w, { setTimeout, clearTimeout, setInterval, clearInterval, innerWidth: 390 });
  const calls = [], notices = [], tabs = [], errors = [];
  const schedule = { id: "night/1", name: "Nightly", target_thread_id: "shared", status: "active",
    run_history: [{ status: "pending", fired_at_ms: Date.now() - 65000 }] };
  const thread = { id: "test/a", title: "Live T3", status: "running", preview: "Draft" };
  const pending = new Map();
  w.localStorage.setItem("fw.t3Console.v1", "1");
  w.addEventListener("error", e => errors.push(e.error));
  w.showToast = message => notices.push(message);
  w.switchTab = tab => tabs.push(tab);
  w.fetch = async (url, init = {}) => {
    const { pathname } = new URL(url, w.location.href);
    calls.push({ pathname, ...init });
    if (pathname === "/v1/threads") return response(200, { threads: [{ id: "a", status: "streaming" }] });
    if (pathname === "/v1/schedules") return response(200, { items: [schedule] });
    if (pathname === "/v1/integrations/t3/threads") return response(200, { threads: [thread] });
    if (pathname.endsWith("/run")) return response(200, { queued: true });
    if (/\/(threads|schedules)\//.test(pathname)) return new Promise(resolve => pending.set(pathname, resolve));
    return response(200, { delegates: [], t3_leases: [] });
  };
  for (const script of scripts) script.runInContext(dom.getInternalVMContext());
  await tick();
  const get = selector => doc.querySelector(selector);
  get("#tab-overview").classList.remove("is-active");
  get("#chatsToggleSidebarBtn").click();
  assert.ok(get("#fwChatsSidebar.is-open"));
  t.after(() => assert.deepEqual(errors, []));
  return { get, w, notices, calls, schedule, pending, tabs };
}

test("pending schedule opens in Chats before detail arrives, then reconciles the completed run", async t => {
  const { get, w, schedule, pending, tabs } = await navigation(t);
  get('[data-chat-filter="scheduled"]').click();
  await tick();
  get('[data-chat-is-sched="1"]').click();
  assert.equal(w.__fwActiveChatThreadId, "schedule:night/1");
  assert.equal(tabs.at(-1), "chats");
  assert.equal(get("#fwChatsSidebar.is-open"), null);
  assert.match(get(".fw-remote-work").textContent, /Working.*1m/);
  pending.get("/v1/schedules/night%2F1")(response(200, { schedule: { ...schedule, run_history: [{ status: "succeeded", output: "Done" }] } }));
  await tick();
  assert.equal(get(".fw-remote-work"), null);
  assert.match(get(".orch-schedule-run").textContent, /Done/);
});

test("schedule polls refresh completed runs by occurrence and status only when changed", async t => {
  const { get, schedule, pending, calls } = await navigation(t);
  const path = "/v1/schedules/night%2F1";
  const poll = async () => { get('[data-chat-filter="scheduled"]').click(); await tick(); };
  const finish = async () => {
    pending.get(path)(response(200, { schedule }));
    pending.delete(path);
    await tick();
  };
  schedule.run_history = [{ occurrence_id: "1", status: "succeeded", output: "First" }];
  await poll();
  get('[data-chat-is-sched="1"]').click();
  await finish();
  for (const [occurrence_id, status, output] of [["2", "succeeded", "Second"], ["2", "failed", "Error"]]) {
    schedule.run_history = [{ occurrence_id, status, output }];
    await poll();
    assert.ok(pending.has(path));
    await finish();
    assert.ok(get(".orch-schedule-run").textContent.includes(output));
    await poll();
    assert.equal(pending.has(path), false);
  }
  assert.equal(calls.filter(c => c.pathname === path).length, 3);
});

test("hold queues the schedule once, consumes release, and leaves the next tap usable", async t => {
  const { get, w, calls, notices, pending } = await navigation(t);
  get('[data-chat-filter="scheduled"]').click();
  await tick();
  const button = () => get('[data-chat-is-sched="1"] .fw-chats-thread-title');
  const send = (type, x = 0) => button().dispatchEvent(Object.assign(new w.MouseEvent(type, {
    bubbles: true, cancelable: true, detail: 1, clientX: x
  }), { pointerId: 1, pointerType: "touch" }));
  send("pointerdown"); send("pointermove", 30); t.mock.timers.tick(500); send("pointerup");
  assert.ok(!calls.some(c => c.method === "POST"));
  send("pointerdown"); t.mock.timers.tick(500); send("pointerup");
  assert.equal(send("click"), false);
  await tick();
  assert.ok(get("#fwChatsSidebar.is-open"));
  assert.equal(pending.size, 0);
  const posts = calls.filter(c => c.method === "POST");
  assert.equal(posts.length, 1);
  assert.equal(posts[0].pathname, "/v1/schedules/night%2F1/run");
  assert.equal(posts[0].credentials, "same-origin");
  assert.deepEqual(JSON.parse(posts[0].body), {});
  assert.match(notices.at(-1), /queued/);
  send("pointerdown"); send("pointerup"); send("click");
  assert.ok(pending.has("/v1/schedules/night%2F1"));
});

for (const selector of ["[data-t3-recent]", ".orch-feed-output button"]) {
  test("T3 opens a live conversation directly from " + selector, async t => {
    const { get, w, pending } = await navigation(t);
    get(selector).click();
    assert.equal(w.__fwActiveChatThreadId, "t3:test/a");
    assert.equal(get("#fwChatsSidebar.is-open"), null);
    assert.match(get(".fw-remote-work").textContent, /Working/);
    pending.get("/v1/integrations/t3/threads/test%2Fa")(response(200, { messages: [{ content: "Live response" }] }));
    await tick();
    assert.match(get("#orchStream").textContent, /Live response/);
    assert.ok(get(".fw-remote-work"));
    get('[data-chat-tid="a"]').click();
    assert.equal(w.__fwCurrentT3(), null);
    assert.ok(get(".fw-remote-work"));
    pending.get("/v1/threads/a")(response(200, { thread: { id: "a", status: "done" }, messages: [] }));
    await tick();
    assert.equal(get(".fw-remote-work"), null);
  });
}

test("bold text renders inline code and file labels remain non-navigable", t => {
  const dom = new JSDOM("<div></div>");
  t.after(() => dom.window.close());
  const doc = dom.window.document, root = doc.querySelector("div");
  const inline = html.slice(html.indexOf("function appendInlineRich("), html.indexOf("// 1. Compact Auto pill:"));
  vm.runInNewContext(inline + "window.fwRenderRichText(root, text)", {
    root, document: doc, window: {}, text: "**foo `bar`** [source](file:///C:/some folder/app.js)"
  });
  assert.equal(root.querySelector("strong code").textContent, "bar");
  assert.equal(root.textContent, "foo bar source");
  assert.equal(root.querySelector("a"), null);
  assert.equal(root.querySelector("p > code").title, "file:///C:/some folder/app.js");
});
