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
  .filter(s => ["fwNetwork", "fwVisibleTimers", "chatContextScript"].includes(s.id)
    || s.textContent.includes("function initFwChatsWorkspace("))
  .map(s => new vm.Script(s.textContent, { filename: s.id || "initFwChatsWorkspace" }));
assert.equal(scripts.length, 4);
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
