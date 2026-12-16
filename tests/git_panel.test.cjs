const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const start = html.indexOf("async function loadGitPanel()");
const end = html.indexOf("// Mount Files & Git panels", start);
assert.ok(start >= 0 && end > start);
const reads = html.slice(html.indexOf("async function fwTimedRequest"), html.indexOf("function fwOnReconnect"));
const panel = new vm.Script(reads + "let gitRequest = 0, gitVersion, gitRoot;\n" + html.slice(start, end) + "\nloadGitPanel()");

function element() {
  const children = [];
  let text = "";
  return {
    append(...nodes) { children.push(...nodes); },
    appendChild(node) { children.push(node); },
    set textContent(value) { text = value; children.length = 0; },
    get textContent() { return text + children.map(node => node.textContent).join("\n"); },
  };
}

async function render(snapshot, response, gitResponse) {
  const gBody = element();
  const requests = [];
  await panel.runInNewContext({
    AbortController, setTimeout, clearTimeout, document: { createElement: element }, gBody, isDemo: false, curRoot: "", liveData: snapshot,
    async fetch(url, options) {
      if (url === "/v1/live") {
        assert.ok(options.signal instanceof AbortSignal);
        requests.push({ credentials: options.credentials, cache: options.cache });
        if (!response) throw new Error("offline");
        return response;
      }
      if (!gitResponse) throw new Error("offline");
      return gitResponse;
    },
  });
  if (!snapshot) assert.deepEqual(requests, [{ credentials: "same-origin", cache: "no-store" }]);
  return gBody.textContent;
}

test("live drawer uses the total, repo and path, and PR head branch", async () => {
  const text = await render(null, { ok: true, json: async () => ({
    open_prs: { ok: true, items: [{ number: 7, title: "Fix", headRefName: "fix/drawer" }] },
    worktrees: { ok: true, total_count: 19, shown_count: 1, items: [{ name: "drawer", repo: "orbis", path: "/wt/drawer" }] },
  }) });
  for (const label of ["Open PRs (1)", "#7 Fix", "fix/drawer", "Active Worktrees (19)", "orbis \u00b7 /wt/drawer"]) {
    assert.ok(text.includes(label), text);
  }
});

test("failed PR status and missing worktrees never imply empty lists", async () => {
  const text = await render({ open_prs: { ok: false, items: [] } });
  assert.match(text, /Open PRs \(\?\)\nPull request status unavailable\./);
  assert.match(text, /Active Worktrees \(\?\)\nWorktree status unavailable\./);
  assert.doesNotMatch(text, /\(0\)|No open|No active/);
});

test("network and HTTP failures ignore even an empty-looking error body", async () => {
  for (const response of [undefined, { ok: false, json: async () => ({ open_prs: [], worktrees: [] }) }]) {
    const text = await render(null, response);
    assert.match(text, /Open PRs \(\?\)/);
    assert.match(text, /Active Worktrees \(\?\)/);
  }
});

test("known empty arrays stay zero and missing PRs leave worktrees visible", async () => {
  const empty = await render({ open_prs: [], worktrees: [] });
  assert.match(empty, /Open PRs \(0\)\nNo open pull requests/);
  assert.match(empty, /Active Worktrees \(0\)\nNo active worktrees/);
  const partial = await render({ worktrees: { items: [{ branch: "feature" }] } });
  assert.match(partial, /Open PRs \(\?\)/);
  assert.match(partial, /Active Worktrees \(1\)/);
  assert.match(partial, /feature/);
});

test("failed worktree scans preserve partial items with warning and keep empty scans unavailable", async () => {
  const emptyFail = await render({ worktrees: { ok: false, items: [], total_count: 0 } });
  assert.match(emptyFail, /Active Worktrees \(\?\)\nWorktree status unavailable\./);
  assert.doesNotMatch(emptyFail, /No active/);
  const partialFail = await render({ worktrees: { ok: false, items: [{ name: "partial", repo: "orbis", path: "/wt/partial" }], total_count: 1 } });
  assert.match(partialFail, /Active Worktrees \(1\+ · partial\)/);
  assert.match(partialFail, /Warning: partial worktree scan/);
  assert.match(partialFail, /partial/);
  assert.match(partialFail, /orbis · \/wt\/partial/);
});

test("Git failures cannot claim a clean checkout or zero divergence", async () => {
  const clean = { ok: true, root: "orbis", branch: "dev", dirty: 0, ahead: 0, behind: 0 };
  for (const response of [undefined, { ok: false, json: async () => clean },
    { ok: true, json: async () => ({ ...clean, ok: false }) }]) {
    const text = await render({}, null, response);
    assert.match(text, /Unavailable\nUNKNOWN\nAhead \? \u00b7 Behind \?/);
    assert.doesNotMatch(text, /fleet-watch|CLEAN|orbis/);
  }
  const text = await render({}, null, { ok: true, json: async () => clean });
  assert.match(text, /orbis \u00b7 dev\nCLEAN\nAhead 0 \u00b7 Behind 0/);
});
