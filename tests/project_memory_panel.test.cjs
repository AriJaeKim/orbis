"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const script = fs.readFileSync("web/assets/project_memory_panel.js", "utf8");

class Element {
  constructor(tag) {
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.events = {};
    this.style = {};
    this.value = "";
  }
  set innerHTML(_) { assert.fail("markup must be rendered as text"); }
  setAttribute(key, value) { this[key] = value; }
  addEventListener(name, fn) { this.events[name] = fn; }
  fire(name) { return this.events[name]({ preventDefault() {} }); }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  focus() {}
  all() { return [this, ...this.children.flatMap(child => child.all())]; }
}

function harness(fetch) {
  const root = new Element("section");
  const window = { confirm: () => true, fwPrivateFetch: fetch };
  const routes = import("../web/assets/generated/v1-routes.js");
  vm.runInNewContext(script.replace('import("./generated/v1-routes.js")', "routes"),
    { window, routes, document: { createElement: tag => new Element(tag) } });
  const find = key => {
    const node = root.all().find(el => [el["aria-label"], el.textContent, el.tagName].includes(key));
    assert.ok(node, "missing " + key);
    return node;
  };
  return { root, find, click: name => find(name).fire("click"),
    mount: project => window.fwProjectMemory.mount(root, project) };
}
const success = data => ({ ok: true, json: async () => data });

test("the project detail view loads the embedded controller before mounting it", () => {
  const html = require("./support/web_page.cjs").dashboardPage();
  const src = html.indexOf('src="/assets/project_memory_panel.js"');
  assert.ok(src > 0 && src < html.indexOf('window.fwProjectMemory.mount(byId("fwProjectMemory"), p.id)'));
  assert.match(html, /data-proj-card="memory" id="fwProjectMemory"/);
  assert.match(fs.readFileSync("rust/crates/fw-daemon/src/web_host_routes/web_ui/embedded_assets.rs", "utf8"),
    /include_bytes!\(".*\/project_memory_panel\.js"\)/);
});

test("create, search, edit, pin, unpin and delete use the authenticated scoped routes", async () => {
  const requests = [];
  const base = "/v1/projects/app/memory";
  let row;
  const { mount, find, click } = harness(async (url, options) => {
    assert.equal(options.credentials, "same-origin");
    assert.equal(options.cache, "no-store");
    requests.push([options.method, url]);
    const data = options.body && JSON.parse(options.body);
    if (options.method === "GET") return success({ memories: row ? [row] : [] });
    if (options.method === "POST") row = { ...data, id: "mem_1", updated_at_ms: 1 };
    if (options.method === "PATCH") {
      assert.equal(data.expected_updated_at_ms, row.updated_at_ms);
      Object.assign(row, data, {updated_at_ms: row.updated_at_ms + 1});
    }
    if (options.method === "DELETE") row = null;
    return success({ memory: row });
  });
  await mount("app");
  await click("New memory");
  find("Key").value = "compile";
  find("Category").value = "build";
  const unsafe = "<img src=x onerror=alert(1)>";
  find("Content").value = unsafe;
  find("Evidence (file:line or document)").value = "lib.rs:6";
  find("Full commit SHA (optional)").value = "a".repeat(40);
  await find("FORM").fire("submit");
  assert.equal(find(unsafe).tagName, "P");
  assert.equal(row.category, "build");
  assert.equal(row.commit_sha, "a".repeat(40));
  find("Search project memory").value = "compile & test";
  await click("Search");
  assert.deepEqual(requests.at(-1), ["GET", base + "?q=compile%20%26%20test"]);
  await click("Edit");
  assert.equal(find("Content").value, unsafe);
  find("Content").value = "cargo test";
  find("Full commit SHA (optional)").value = "";
  await find("FORM").fire("submit");
  assert.equal(row.content, "cargo test");
  assert.equal(row.evidence_ref, "lib.rs:6");
  assert.equal(row.commit_sha, null);
  await click("Pin");
  assert.equal(row.pinned, true);
  await click("Unpin");
  assert.equal(row.pinned, false);
  await click("Delete");
  assert.ok(find("No memories yet."));
  assert.deepEqual(requests.filter(([method]) => method !== "GET"), [
    ["POST", base], ["PATCH", base + "/mem_1"], ["PATCH", base + "/mem_1"],
    ["PATCH", base + "/mem_1"], ["DELETE", base + "/mem_1"]
  ]);
});

test("late responses and detached controls cannot cross project boundaries", async () => {
  let release;
  const pending = new Promise(resolve => { release = resolve; });
  const calls = [];
  const { mount, root, find } = harness(async url => {
    calls.push(url);
    if (url.includes("/old/")) await pending;
    return success({ memories: [{ key: "k", category: "lesson", content: url, id: "m" }] });
  });
  const first = mount("old");
  const oldForm = find("FORM");
  await mount("new");
  release();
  await first;
  await oldForm.fire("submit");
  assert.ok(find("/v1/projects/new/memory"));
  assert.ok(!root.all().some(el => el.textContent === "/v1/projects/old/memory"));
  await mount("../bad");
  assert.equal(calls.length, 2);
});

test("a rejected write keeps the draft and shows the error", async () => {
  const { mount, find, click } = harness(async (_, opts) =>
    opts.method === "GET" ? success({ memories: [] }) : { ok: false, status: 409 });
  await mount("app");
  await click("New memory");
  find("Content").value = "draft";
  await find("FORM").fire("submit");
  assert.equal(find("Content").value, "draft");
  assert.equal(find("FORM").hidden, false);
  assert.ok(find("Project memory is full. Delete an entry before adding another."));
});

test("two tabs send only changed fields and keep the stale draft on conflict", async () => {
  const row = { id: "m", key: " build ", content: "old", category: "build", updated_at_ms: 12 };
  const patches = [];
  const fetch = async (_, options) => {
    if (options.method === "GET") return success({ memories: [{ ...row }] });
    const patch = JSON.parse(options.body);
    patches.push(patch);
    if (patch.expected_updated_at_ms !== row.updated_at_ms) return { ok: false, status: 409 };
    Object.assign(row, patch, { updated_at_ms: row.updated_at_ms + 1 });
    return success({ memory: row });
  };
  const first = harness(fetch), second = harness(fetch);
  for (const tab of [first, second]) {
    await tab.mount("app");
    await tab.click("Edit");
  }
  first.find("Content").value = "new";
  await first.find("FORM").fire("submit");
  const evidence = second.find("Evidence (file:line or document)");
  evidence.value = "test.rs:4";
  await second.find("FORM").fire("submit");
  assert.deepEqual(patches, [{ content: "new", expected_updated_at_ms: 12 },
    { evidence_ref: "test.rs:4", expected_updated_at_ms: 12 }]);
  assert.equal(row.content, "new");
  assert.equal(second.find("FORM").hidden, false);
  assert.equal(evidence.value, "test.rs:4");
  assert.ok(second.find("This memory changed in another tab. Copy your edits, then Show all and reopen it."));
});
