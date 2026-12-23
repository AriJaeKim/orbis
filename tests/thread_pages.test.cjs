const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const source = readFileSync(join(__dirname, "../web/assets/thread_pages.js"), "utf8");

function load() {
  const ctx = vm.createContext({});
  vm.runInContext(source, ctx);
  return ctx.fwThreadPages;
}
const row = (id, updated = "2026-12-23T10:00:00Z", count = 2) => ({ id, updated_at: updated, message_count: count });
const page = text => ({ thread: {}, messages: [{ id: "m", content: text }] });

test("slim rows gain a small tail, and unchanged threads are not read again", async () => {
  const pages = load(), urls = [];
  const read = async url => { urls.push(url); return page("one"); };
  assert.equal(await pages.hydrate([row("a")], read), true);
  assert.deepEqual(urls, ["/a?max_bytes=32768&subthreads_limit=1"]);
  const rows = pages.attach([row("a"), row("b")]);
  assert.equal(rows[0].messages[0].content, "one");
  assert.equal("messages" in rows[1], false);
  assert.equal(await pages.hydrate(rows.slice(0, 1), read), false);
  assert.equal(urls.length, 1);
});

test("a changed thread replaces the tail attached by an earlier poll", async () => {
  const pages = load();
  await pages.hydrate([row("a")], async () => page("one"));
  const [next] = pages.attach([{ ...pages.attach([row("a")])[0], updated_at: "2026-12-23T10:01:00Z" }]);
  assert.equal(next.messages[0].content, "one");
  assert.equal(await pages.hydrate([next], async () => page("two")), true);
  assert.equal(pages.attach([next])[0].messages[0].content, "two");
});

test("rows that bring their own messages are never replaced or read", async () => {
  const pages = load();
  await pages.hydrate([row("a")], async () => page("cached"));
  const own = { ...row("a"), messages: [{ id: "local" }] };
  assert.equal(pages.attach([own])[0], own);
  assert.equal(await pages.hydrate([{ ...own, id: "b" }], () => assert.fail("read")), false);
});

test("only the newest native threads are followed, a few at a time", async () => {
  const pages = load(), seen = [];
  let active = 0, peak = 0;
  const rows = Array.from({ length: 40 }, (_, i) => row("n" + i, "2026-12-23T10:" + String(i).padStart(2, "0") + ":00Z"));
  rows.push({ ...row("t3:x", "2027"), source: "t3" }, { ...row("delegate:d", "2027"), parent_thread_id: "n1" },
    { ...row("old", "2027"), archived: true });
  await pages.hydrate(rows, async url => {
    seen.push(url);
    peak = Math.max(peak, ++active);
    await new Promise(setImmediate);
    active--;
    return page("x");
  });
  assert.equal(seen.length, pages.FOLLOW_ROWS);
  assert.ok(seen[0].startsWith("/n39?"));
  assert.ok(peak <= 4);
});

test("an empty thread needs no read; a failed read retries on the next poll", async () => {
  const pages = load();
  assert.equal(await pages.hydrate([row("empty", "2026", 0)], () => assert.fail("read")), true);
  assert.equal(pages.attach([row("empty", "2026", 0)])[0].messages.length, 0);
  assert.equal(await pages.hydrate([row("a")], async () => { throw new Error("offline"); }), false);
  assert.equal(await pages.hydrate([row("a")], async () => page("back")), true);
});

test("a message larger than the page falls back to its preview", async () => {
  const pages = load(), urls = [];
  await pages.hydrate([row("a")], async url => {
    urls.push(url);
    if (url.includes("max_bytes")) throw new Error("HTTP 413");
    return page("preview");
  });
  assert.equal(urls[1], "/a?preview=1");
  assert.equal(pages.attach([row("a")])[0].messages[0].content, "preview");
});
