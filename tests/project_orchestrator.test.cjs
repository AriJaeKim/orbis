const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const source = fs.readFileSync(require.resolve("../web/assets/project_orchestrator.js"), "utf8");

function element() {
  return {
    children: [],
    replaceChildren() { this.children = []; },
    append(...items) { this.children.push(...items); },
  };
}

test("project preview reads the saved conversation and ignores a late previous project", async () => {
  const window = { V1_ROUTES: { getThreads: "/v1/threads" } };
  const requests = new Map();
  vm.runInNewContext(source, { window, document: { createElement: element },
    fetch: url => new Promise(resolve => requests.set(url, resolve)) });
  const log = element();
  const first = window.fwProjectOrchestrator.preview(log, "proj_one");
  const second = window.fwProjectOrchestrator.preview(log, "proj_two");
  function finish(id) {
    requests.get("/v1/threads/" + id)({ ok: true, json: async () => ({ thread: {
      id, messages: [{ role: "user", content: "Hello" }, { role: "assistant", content: id }],
    } }) });
  }
  finish("proj_two");
  await second;
  finish("proj_one");
  await first;
  assert.deepEqual(log.children.map(row => row.children[1].textContent), ["Hello", "proj_two"]);
  assert.equal(log.children[1].children[0].textContent, "Orchestrator");
});
