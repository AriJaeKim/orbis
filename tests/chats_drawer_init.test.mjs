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
