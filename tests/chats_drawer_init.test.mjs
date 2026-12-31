import assert from "node:assert/strict";
import fs from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import vm from "node:vm";
import { dashboardPage } from "./support/web_page.cjs";

// Reuse the pinned desktop dependency (npm ci in desktop/).
const { JSDOM, VirtualConsole } = createRequire(new URL("../desktop/package.json", import.meta.url))("jsdom");
const html = dashboardPage();
// Parse the real markup without running unrelated scripts or loading external resources.
const page = new JSDOM(html, { virtualConsole: new VirtualConsole() });
const { document } = page.window;
const scripts = [...document.scripts]
  .filter(s => ["fwNetwork", "fwVisibleTimers", "fwPressHold", "chatContextScript", "fwSubThreadStatus"].includes(s.id)
    || s.textContent.includes("function initFwChatsWorkspace("))
  .map(s => new vm.Script(s.textContent, { filename: s.id || "initFwChatsWorkspace" }));
assert.equal(scripts.length, 6);
// The drawer and long-press action share the same controllers as the desktop rail and Run Now.
const slice = (start, end) => {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
};
scripts.push(
  new vm.Script(createRequire(import.meta.url)("./chat_thread_rows.cjs")(html) +
    slice("const FW_PROVIDER_LABELS =", "function getLiveRoutingTelemetry(") +
    slice("function getTraceIconMeta(", "function syncOrchWorkingBubble(")),
  new vm.Script(slice("(function initMobileChromeAndSwipeThreads()", "// 1. Drawer header actions") + "})();"),
  new vm.Script(fs.readFileSync(new URL("../web/assets/schedule-run.js", import.meta.url), "utf8")),
  new vm.Script("(() => {" + slice("const FWS = {", "function fwsWhenAbs(") +
    slice("async function fwsCall(", "function fwsToast(") +
    "const fwsRefresh = async () => {}, fwsToast = () => {};" +
    slice("async function fwsRun(", "function fwsOutputLabel(") + "})();")
);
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
      const childQueries = [];
      let initialSignal;
      window.fetch = async (input, init) => {
        const { pathname, searchParams } = new URL(input, window.location.href);
        if (pathname === "/") {
          calls.push(init.method + " /");
          return response(200);
        }
        if (pathname === "/v1/threads") {
          if (searchParams.get("view") === "summary") {
            childQueries.push([init.method || "GET", searchParams.get("include_children"), searchParams.get("archived")]);
            return response(200, { threads: [] });
          }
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
      assert.ok(document.querySelector('#fwChatsSidebar [data-chat-tid="main-console"]'));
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
      const childQuery = ["GET", "1", "false"];
      assert.deepEqual(childQueries, first === 503 || first === "timeout" ? [childQuery, childQuery] : [childQuery]);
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
async function navigation(t, { delegates = [], adhoc = [], threads = [{ id: "a", status: "streaming" }] } = {}) {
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
  w.addEventListener("error", e => errors.push(e.error));
  w.showToast = message => notices.push(message);
  w.switchTab = tab => tabs.push(tab);
  w.fetch = async (url, init = {}) => {
    const { pathname } = new URL(url, w.location.href);
    calls.push({ pathname, ...init });
    if (pathname === "/v1/threads") return response(200, { threads });
    if (pathname === "/v1/threads/main-console") {
      return response(200, { thread: { id: "main-console", messages: [] } });
    }
    if (pathname === "/v1/schedules") return response(200, { items: [schedule] });
    if (pathname === "/v1/adhoc") return response(200, { ok: true, threads: adhoc });
    if (pathname.startsWith("/v1/adhoc/")) return response(200, { ok: true, thread: adhoc[0] });
    if (pathname === "/v1/rag/threads/search") return response(200, { hits: [] });
    if (pathname === "/v1/integrations/t3/threads") return response(200, { threads: [thread] });
    if (pathname.endsWith("/run")) return response(200, { queued: true });
    if (/\/(threads|schedules)\//.test(pathname)) return new Promise(resolve => pending.set(pathname, resolve));
    return response(200, { delegates, t3_leases: [] });
  };
  for (const script of scripts) script.runInContext(dom.getInternalVMContext());
  await tick();
  const get = selector => doc.querySelector(selector);
  get("#tab-overview").classList.remove("is-active");
  get("#chatsToggleSidebarBtn").click();
  assert.ok(get("#fwChatsSidebar.is-open"));
  t.after(() => assert.deepEqual(errors, []));
  return { get, w, notices, calls, schedule, pending, tabs, thread };
}

const findCard = (w, selector, text) =>
  [...w.document.querySelectorAll(selector)].find(row => row.textContent.includes(text));

test("Main Console stays in the drawer while changing categories, searching and opening threads", async t => {
  const { w, get, tabs, pending } = await navigation(t);
  const mainSelector = '[data-chat-tid="main-console"]';
  const main = get(mainSelector);
  const list = get("#chatsThreadList");
  assert.ok(main);
  assert.equal(main.getAttribute("aria-current"), "page");

  for (const filter of ["t3", "running", "completed", "scheduled", "archived", "all"]) {
    get(`[data-chat-filter="${filter}"]`).click();
    await tick();
    assert.equal(get(mainSelector), main, filter);
    assert.equal(w.document.querySelectorAll(mainSelector).length, 1, filter);
    assert.equal(list.contains(main), false, filter);
  }

  const search = get("#chatsRagSearchInput");
  search.value = "no matches";
  search.dispatchEvent(new w.Event("input"));
  t.mock.timers.tick(180);
  await tick();
  assert.match(list.textContent, /No matching threads/);
  assert.equal(get(mainSelector), main);

  get('[data-chat-filter="scheduled"]').click();
  get('#chatsThreadList [data-run-schedule="night/1"]').click();
  assert.equal(w.__fwActiveChatThreadId, "schedule:night/1");
  assert.equal(main.hasAttribute("aria-current"), false);
  pending.get("/v1/schedules/night%2F1")(response(200, {}));
  await tick();

  get('[data-sb-tab="workers"]').click();
  assert.equal(list.hidden, true);
  assert.equal(main.closest("[hidden]"), null);
  const menu = get(".fw-thread-actions-dialog");
  menu.showModal = () => menu.setAttribute("open", "");
  main.dispatchEvent(new w.KeyboardEvent("keydown", { key: "ContextMenu", bubbles: true }));
  assert.equal(menu.open, true);
  assert.equal(menu.querySelector("h3").textContent, "Main Console");
  assert.match(menu.textContent, /Notifications & Bubbles/);
  assert.doesNotMatch(menu.textContent, /Archive|Delete/);
  menu.removeAttribute("open");
  main.click();
  assert.equal(w.__fwActiveChatThreadId, "main-console");
  assert.equal(main.getAttribute("aria-current"), "page");
  assert.equal(tabs.at(-1), "chats");
  assert.equal(get("#fwChatsSidebar").classList.contains("is-open"), false);
  await tick();
});

test("schedule moves from a ticking running row to its own outcome and opens its history", async t => {
  const { w, get, schedule, pending } = await navigation(t);
  const running = () => findCard(w, ".orch-feed-run", "Nightly");
  const clock = running().querySelector(".fw-work-timer");
  assert.match(clock.textContent, /1m \d+s/);
  const before = clock.textContent;
  const now = w.Date.now();
  t.mock.method(w.Date, "now", () => now + 2000);
  t.mock.timers.tick(1000);
  assert.notEqual(clock.textContent, before);
  assert.ok(!findCard(w, ".orch-feed-output", "Nightly"));
  schedule.model = "schedule-model";
  schedule.run_history = [{ status: "succeeded", summary: "Latest <img> result", finished_at_ms: now }];
  get('[data-chat-filter="scheduled"]').click();
  await tick();
  assert.equal(running(), undefined);
  const card = findCard(w, ".orch-feed-output button", "Nightly");
  assert.match(card.textContent, /schedule-model · succeeded.*Latest <img> result/);
  // The card carries its own finish time (regression: the formatter was out of scope and blanked the feed).
  assert.match(card.querySelector(".orch-feed-meta").textContent, /^schedule-model · succeeded · \S/);
  assert.equal(card.querySelector("img"), null);
  card.click();
  assert.equal(w.__fwActiveChatThreadId, "schedule:night/1");
  assert.ok(pending.has("/v1/schedules/night%2F1"));
});

test("running schedules open live work from Main Console and refresh without a status change", async t => {
  const { w, get, schedule, pending } = await navigation(t);
  schedule.run_history[0].work_items = ["fetch", "parse", "verify"];
  findCard(w, ".orch-feed-run", "Nightly").click();
  pending.get("/v1/schedules/night%2F1")(response(200, { schedule }));
  await tick();
  assert.match(get(".fw-recent-work").textContent, /fetch\nStep · parse\nStep · verify/);
  schedule.run_history[0].work_items.push("<script>test");
  get('[data-chat-filter="scheduled"]').click();
  await tick();
  assert.match(get(".fw-recent-work").textContent, /<script>test/);
  assert.equal(get(".fw-recent-work script"), null);
});

test("T3 completion replaces running status by default and opens the actual thread", async t => {
  const { w, get, thread, pending } = await navigation(t);
  Object.assign(thread, { status: "completed", model: "Astra", preview: "Resolved <b>issue</b>" });
  get("#t3Refresh").click();
  await tick();
  assert.equal(get("#fwMainConsoleLiveFeed").dataset.collapsed, "0");
  assert.equal(get("#fwOrchOutputs").hidden, false);
  assert.ok(!findCard(w, ".orch-feed-run", "Live T3"));
  const card = findCard(w, ".orch-feed-output button", "Live T3");
  assert.match(card.textContent, /completed · Astra.*Resolved <b>issue/);
  assert.equal(card.querySelector("b"), null);
  card.click();
  assert.ok(pending.has("/v1/integrations/t3/threads/test%2Fa"));
  assert.equal(get(".fw-remote-work"), null);
});

test("T3 work keeps the latest five nonempty messages, safely and in order on repoll", async t => {
  const { get, pending } = await navigation(t);
  get("[data-t3-recent]").click();
  const messages = ["drop", "two", "three", "four", "<img src=x>", "x".repeat(500), ""]
    .map(content => ({ role: "assistant", content }));
  const deliver = async () => {
    pending.get("/v1/integrations/t3/threads/test%2Fa")(response(200, { messages }));
    await tick();
  };
  await deliver();
  const recent = get(".fw-remote-work details");
  assert.equal(recent.open, false);
  recent.open = true;
  const lines = () => get(".fw-remote-work .fw-recent-work").textContent.split("\n");
  assert.deepEqual(lines().slice(0, 4), ["two", "three", "four", "<img src=x>"].map(s => "assistant · " + s));
  assert.equal(lines().length, 5);
  assert.equal(lines()[4].length, "assistant · ".length + 180);
  assert.equal(get(".fw-recent-work img"), null);
  t.mock.timers.tick(15000);
  await tick();
  messages.push({ role: "tool", content: "next" });
  await deliver();
  assert.ok(get(".fw-remote-work details").open);
  assert.equal(lines()[0], "assistant · three");
  assert.equal(lines().at(-1), "tool · next");
});

test("native delegate state drives running, live updates, and completion without opening the inspector", async t => {
  const sub = { id: "del_1", state: "working", model: "Worker", summary: "Planning" };
  const { w, get } = await navigation(t, { delegates: [sub] });
  assert.ok(!findCard(w, ".orch-feed-output", "del_1"));
  findCard(w, ".orch-feed-run", "del_1").click();
  assert.equal(w.__fwActiveChatThreadId, "delegate:del_1");
  assert.match(get(".fw-recent-work").textContent, /Planning/);
  sub.messages = ["plan", "edit", "test"];
  w.__fwRefreshSubsConsole();
  assert.match(get(".fw-recent-work").textContent, /plan\nStep · edit\nStep · test/);
  Object.assign(sub, { state: "completed", summary: '{"result":"verified"}' });
  w.__fwRefreshSubsConsole();
  assert.equal(get(".fw-remote-work"), null);
  assert.match(get("#orchStream").textContent, /verified/);
  get('[data-chat-tid="main-console"]').click();
  const card = findCard(w, ".orch-feed-output button", "del_1");
  assert.match(card.textContent, /Worker · completed.*verified/);
  card.click();
  assert.equal(w.__fwActiveChatThreadId, "delegate:del_1");
});

test("ad-hoc work and outcome track the same thread through polls", async t => {
  const a = { id: "adhoc_1", prompt_preview: "Ad-hoc job", status: "running", messages: ["one", "two", "three"] };
  const { w, get } = await navigation(t, { adhoc: [a] });
  findCard(w, ".orch-feed-run", "Ad-hoc job").click();
  await tick();
  assert.match(get(".fw-recent-work").textContent, /three/);
  w.__fwSyncAdhocThreads([{ ...a, messages: ["one", "two", "three", "four"] }]);
  assert.match(get(".fw-recent-work").textContent, /four/);
  Object.assign(a, { status: "completed", model: "Astra", reply: "Finished cleanly" });
  w.__fwSyncAdhocThreads([a]);
  assert.equal(get(".fw-remote-work"), null);
  get('[data-chat-tid="main-console"]').click();
  const card = findCard(w, ".orch-feed-output button", "Ad-hoc job");
  assert.match(card.textContent, /Astra · completed.*Finished cleanly/);
  card.click();
  await tick();
  assert.equal(w.__fwActiveChatThreadId, "adhoc_1");
  assert.match(get("#orchStream").textContent, /Finished cleanly/);
});

test("a pending occurrence remains visible alongside a later completed occurrence", async t => {
  const { w, schedule, get } = await navigation(t);
  schedule.run_history.push({ status: "succeeded", summary: "Separate occurrence", finished_at_ms: Date.now() });
  get('[data-chat-filter="scheduled"]').click();
  await tick();
  assert.ok(findCard(w, ".orch-feed-run", "Nightly"));
  assert.ok(findCard(w, ".orch-feed-output", "Separate occurrence"));
});

test("streaming trace updates patch the same bounded text with the latest delta", async t => {
  const { w } = await navigation(t);
  const host = w.document.createElement("div");
  const traceEvents = [{ kind: "tool", title: "Read" }, { kind: "delta", detail: "x".repeat(250) }];
  w.fwRecentWork(host, { traceEvents });
  const log = host.firstChild;
  traceEvents.at(-1).detail += "latest <img>";
  w.fwRecentWork(host, { traceEvents });
  assert.equal(host.firstChild, log);
  assert.match(log.textContent, /^tool · Read\ndelta · ….*latest <img>$/);
  assert.equal(log.children.length, 0);
});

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

test("All opens a nested delegate run and returns to its native parent", async t => {
  const sub = { id: "del_2", parent_thread_id: "a", state: "completed", summary: "Verified child result" };
  const { w, get, pending } = await navigation(t, { delegates: [sub] });
  get('[data-chat-filter="all"]').click();
  await tick();
  const child = get('#chatsThreadList [data-chat-tid="delegate:del_2"]');
  const parent = child.previousElementSibling;
  assert.equal(parent.querySelector("[data-chat-tid]").dataset.chatTid, "a");
  assert.equal(parent.querySelector("[data-chat-toggle-children]").getAttribute("aria-expanded"), "true");
  child.click();
  await tick();
  assert.equal(w.__fwActiveChatThreadId, "delegate:del_2");
  assert.match(get("#orchStream").textContent, /Verified child result/);
  findCard(w, "#orchStream button", "Open parent thread").click();
  await tick();
  assert.ok(pending.has("/v1/threads/a"));
});

test("a T3 trace opens an encoded child transcript and links back", async t => {
  const { w, get, pending } = await navigation(t);
  const child = "thread:delegated-task:command%3A1";
  get("[data-t3-recent]").click();
  pending.get("/v1/integrations/t3/threads/test%2Fa")(response(200, {
    messages: [], traces: [{ id: "step", type: "dynamic_tool", task_title: "Review",
      child_thread_id: child, provider: "codex", model: "astra" }],
  }));
  await tick();
  const row = get("#orchStream .fw-trace-row");
  row.querySelector("summary").click();
  row.querySelector(".orch-starter-chip").click();
  await tick();
  assert.equal(w.__fwActiveChatThreadId, "t3:" + child);
  pending.get("/v1/integrations/t3/threads/thread%3Adelegated-task%3Acommand%253A1")(response(200, {
    parent_thread_id: "test/a", messages: [{ role: "assistant", content: "Child finished" }],
  }));
  await tick();
  assert.match(get("#orchStream").textContent, /Child finished/);
  findCard(w, "#orchStream button", "Open parent thread").click();
  await tick();
  assert.equal(w.__fwActiveChatThreadId, "t3:test/a");
});

test("cached T3 child retains its title and parent link before and after an identical refresh", async t => {
  const { w, get, pending } = await navigation(t);
  const child = { id: "child", title: "Review results", model: "test" };
  const data = { parent_thread_id: "test/a", messages: [{ role: "assistant", content: "Done" }] };
  const path = "/v1/integrations/t3/threads/child";
  const first = w.__fwLoadChatThread("t3:child", null, child);
  pending.get(path)(response(200, data));
  await first;
  findCard(w, "#orchStream button", "Open parent thread").click();
  const reopen = w.__fwLoadChatThread("t3:child");
  const link = findCard(w, "#orchStream button", "Open parent thread");
  assert.ok(link);
  assert.equal(get("#orchPageTitle").textContent, child.title);
  pending.get(path)(response(200, data));
  await reopen;
  assert.equal(findCard(w, "#orchStream button", "Open parent thread"), link);
  assert.equal(get("#orchPageTitle").textContent, child.title);
  link.click();
  assert.equal(w.__fwActiveChatThreadId, "t3:test/a");
});

test("All keeps running roots accessible while browsing 100 children of a pinned thread", async t => {
  const threads = [{ id: "parent", pinned: true }, { id: "active", status: "running" }];
  const delegates = Array.from({ length: 100 }, (_, i) => ({
    id: "d" + i, parent_thread_id: "parent", state: "completed", updated_at_ms: 1700000000000 + i,
  }));
  delegates.push({ ...delegates[99] }, { id: "live", parent_thread_id: "parent", state: "running" });
  const { w, get, pending } = await navigation(t, { threads, delegates });
  get('[data-chat-filter="all"]').click();
  await tick();
  const list = get("#chatsThreadList");
  const ids = () => [...list.querySelectorAll("[data-chat-tid]")].map(row => row.dataset.chatTid);
  const check = () => {
    const rows = ids();
    assert.ok(rows.includes("active"));
    assert.ok(rows.includes("delegate:live"));
    assert.ok(rows.length <= 60);
    assert.equal(new Set(rows).size, rows.length);
    return rows.filter(id => id.startsWith("delegate:d"));
  };
  const recent = check();
  assert.equal(recent[0], "delegate:d99");
  assert.ok(recent.length < 10);
  const firstChild = get('[data-chat-tid="delegate:d99"]');
  delegates.reverse();
  get('[data-chat-filter="all"]').click();
  await tick();
  assert.deepEqual(check(), recent);
  assert.equal(get('[data-chat-tid="delegate:d99"]'), firstChild);
  get("[data-chat-children-more]").click();
  const seen = new Set(check());
  assert.ok(seen.size > recent.length);
  while (get("[data-chat-children-more]")) {
    const before = seen.size;
    get("[data-chat-children-more]").click();
    check().forEach(id => seen.add(id));
    assert.ok(seen.size > before);
  }
  assert.equal(seen.size, 100);
  get("[data-chat-children-less]").click();
  assert.deepEqual(check(), recent);
  get('[data-chat-tid="active"]').click();
  assert.equal(w.__fwActiveChatThreadId, "active");
  assert.ok(pending.has("/v1/threads/active"));
});

test("All pages tied children with two free rows and deduplicates persisted T3 threads", async t => {
  const threads = Array.from({ length: 57 }, (_, i) => ({ id: "root" + i, status: "running" }));
  threads[1].id = "t3:test/a";
  const delegates = ["c", "a", "b"].map(id => ({ id, parent_thread_id: "root0", state: "completed" }));
  delegates.push({ id: "copy", thread_id: "test/a", parent_thread_id: "root0", state: "running" });
  const { get } = await navigation(t, { threads, delegates });
  get('[data-chat-filter="all"]').click();
  await tick();
  const rows = () => [...get("#chatsThreadList").querySelectorAll(".fw-chats-thread-item")];
  const children = () => rows().map(row => row.dataset.chatTid).filter(id => id?.startsWith("delegate:"));
  assert.equal(rows().length, 60);
  assert.equal(get("[data-t3-recent]"), null);
  assert.deepEqual(children(), ["delegate:a", "delegate:b"]);
  get("[data-chat-children-more]").click();
  assert.deepEqual(children(), ["delegate:c"]);
  assert.equal(get("[data-t3-recent]"), null);
  assert.equal(get("[data-chat-children-more]"), null);
  get("[data-chat-children-prev]").click();
  assert.deepEqual(children(), ["delegate:a", "delegate:b"]);
});
