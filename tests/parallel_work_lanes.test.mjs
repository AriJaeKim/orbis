import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
const script = html.match(/<script id="fwParallelLanesScript">([\s\S]*?)<\/script>/)[1];
const [loader, routesPath] = script.match(/import\("([^"]+)"\)/);
const routes = await import(new URL(routesPath.replace(/^\//, ""), new URL("../web/", import.meta.url)));

test("panel markup exposes the elements the lanes script binds to", () => {
  for (const id of ["overviewParallelLanesPanel", "parallelLanesList", "parallelLanesSummary", "parallelLanesWtTag", "parallelLanesHeadroom", "parallelLanesRefreshBtn", "parallelLanesLed"]) {
    assert.ok(html.includes(`id="${id}"`), `missing #${id}`);
  }
});

function element(tag = "div") {
  return {
    tag, className: "", textContent: "", children: [], disabled: false, hidden: false, handlers: {},
    append(...kids) { this.children.push(...kids); },
    replaceChildren(...kids) { this.children = [...kids]; },
    addEventListener(type, fn) { this.handlers[type] = fn; },
    click() { return this.handlers.click?.(); },
  };
}
const walk = (node, fn) => { fn(node); node.children?.forEach(c => walk(c, fn)); };
const idle = () => new Promise(resolve => setImmediate(resolve));

function mount(fetchImpl) {
  const ids = Object.fromEntries(
    ["overviewParallelLanesPanel", "parallelLanesList", "parallelLanesSummary", "parallelLanesWtTag", "parallelLanesHeadroom", "parallelLanesRefreshBtn", "parallelLanesLed"]
      .map(id => [id, element()])
  );
  const window = {};
  vm.runInNewContext(script.replace(loader, "Promise.resolve(routes)"), {
    document: { getElementById: id => ids[id] ?? null, createElement: element, hidden: false },
    fetch: fetchImpl, window, routes, fwVisibleInterval: () => 0, encodeURIComponent, String, Array, Promise,
  });
  return { ids, window };
}

const json = body => ({ ok: true, json: async () => body });

test("renders active lanes, worktree count and headroom, and cancels running lanes", async () => {
  const calls = [];
  const { ids } = mount(async (url, init) => {
    calls.push([url, init?.method]);
    if (url.endsWith("/cancel") && init?.method === "POST") return json({});
    if (url === "/v1/delegates?limit=200") {
      return json({ delegates: [
        { id: "lane-1", provider: "claude", model: "claude-sonnet-5-5", state: "running", worktree: "C:/wt/feat-a" },
        { id: "lane-2", provider: "codex", model: "gpt-6.2-sol", state: "completed", worktree: "C:/wt/feat-b" },
      ] });
    }
    if (url === "/v1/worktrees") return json({ worktrees: [{}, {}, {}] });
    if (url === "/v1/delegation/balance") {
      return json({ policy: { max_ram_pct: 90, max_cpu_pct: 85, max_heavy_jobs: 2 }, nodes: [{ reachable: true }] });
    }
    return { ok: false };
  });
  await idle();
  const cards = ids.parallelLanesList.children.filter(c => c.className === "lane-card");
  assert.equal(cards.length, 2);
  assert.equal(ids.parallelLanesSummary.textContent, "1 active · 2 recent");
  assert.equal(ids.parallelLanesWtTag.textContent, "Worktrees: 3");
  assert.ok(ids.parallelLanesHeadroom.children.some(c => c.textContent === "RAM cap 90%"));

  const buttons = [];
  walk(cards[0], n => { if (n.tag === "button") buttons.push(n); });
  assert.equal(buttons.length, 1, "only the running lane has a Cancel button");
  const cardsWithButtons = cards.filter(card => { let has = false; walk(card, n => { if (n.tag === "button") has = true; }); return has; });
  assert.equal(cardsWithButtons.length, 1);
  buttons[0].click();
  await idle();
  assert.ok(calls.some(([url, method]) => url === "/v1/delegates/lane-1/cancel" && method === "POST"));
});

test("reports daemon offline honestly without fake lanes", async () => {
  const { ids } = mount(async () => ({ ok: false, status: 503 }));
  await idle();
  assert.equal(ids.parallelLanesSummary.textContent, "Daemon unavailable");
  assert.equal(ids.parallelLanesWtTag.textContent, "Worktrees: off");
  assert.equal(ids.parallelLanesList.children.filter(c => c.className === "lane-card").length, 0);
});

test("surfaces registered vs active worktree counts and never turns unknown into 0", async () => {
  const mk = (liveWt, wtReply) => {
    const ids = Object.fromEntries(
      ["overviewParallelLanesPanel", "parallelLanesList", "parallelLanesSummary", "parallelLanesWtTag", "parallelLanesHeadroom", "parallelLanesRefreshBtn", "parallelLanesLed"]
        .map(id => [id, element()])
    );
    const norm = raw => {
      if (Array.isArray(raw)) return { items: raw, total: raw.length, partial: false, unavailable: false };
      if (raw && typeof raw === "object" && Array.isArray(raw.items)) {
        const partial = raw.ok === false && raw.items.length > 0;
        const unavailable = raw.ok === false && raw.items.length === 0;
        return { items: unavailable ? null : raw.items, total: unavailable ? null : (raw.total_count ?? raw.items.length), partial, unavailable };
      }
      return { items: null, total: null, partial: false, unavailable: true };
    };
    const window = { liveData: { worktrees: liveWt }, fwNormalizeWorktrees: norm };
    vm.runInNewContext(script.replace(loader, "Promise.resolve(routes)"), {
      document: { getElementById: id => ids[id] ?? null, createElement: element, hidden: false },
      fetch: async url => url === "/v1/worktrees" ? wtReply : url === "/v1/delegates?limit=200" ? json({ delegates: [] }) : { ok: false, status: 503 },
      window, routes, fwVisibleInterval: () => 0, encodeURIComponent, String, Array, Promise,
    });
    return ids;
  };
  const both = mk({ ok: true, total_count: 5, items: [{}] }, json({ worktrees: [{}, {}] }));
  await idle();
  assert.equal(both.parallelLanesWtTag.textContent, "Worktrees: 2 reg · 5 active");

  const partialOff = mk({ ok: false, total_count: 3, items: [{}] }, { ok: false, status: 503 });
  await idle();
  assert.equal(partialOff.parallelLanesWtTag.textContent, "Worktrees: 3+ active · mgr off");

  const unknownShape = mk({ ok: false, total_count: 0, items: [] }, json({ unexpected: true }));
  await idle();
  assert.equal(unknownShape.parallelLanesWtTag.textContent, "Worktrees: ?");
});

test("obsolete no-checkout refill failures never displace active or useful recent lanes", async () => {
  const delegates = [
    ...Array.from({ length: 8 }, (_, i) => ({ id: "refill-BL-0001-" + i, state: "failed", worktree: null })),
    { id: "refill-BL-0002", state: "failed", worktree: " " },
    { id: "refill-BL-0003", state: "running" },
    { id: "refill-BL-0004", state: "failed", worktree: "/wt/docs" },
    { id: "manual", state: "failed" },
  ];
  const { ids } = mount(async url => json(url === "/v1/delegates?limit=200" ? { delegates } : {}));
  await idle();
  assert.equal(ids.parallelLanesSummary.textContent, "1 active \u00b7 3 recent");
  const titles = [];
  walk(ids.parallelLanesList, node => {
    if (node.className.includes("lane-title")) titles.push(node.textContent.split(" ")[0]);
  });
  assert.deepEqual(titles, ["refill-BL-0003", "refill-BL-0004", "manual"]);
});

test("renders dynamic effective_max_heavy_jobs alongside configured base", async () => {
  const { ids } = mount(async url => {
    if (url === "/v1/delegates?limit=200") return json({ delegates: [] });
    if (url === "/v1/worktrees") return json({ worktrees: [] });
    if (url === "/v1/delegation/balance") {
      return json({
        policy: { max_ram_pct: 90, max_cpu_pct: 85, max_heavy_jobs: 3 },
        effective_max_heavy_jobs: 4,
        resource_headroom_slots: 1,
        nodes: [{ node_id: "local", reachable: true, effective_max_heavy_jobs: 4 }],
      });
    }
    return { ok: false };
  });
  await idle();
  assert.ok(
    ids.parallelLanesHeadroom.children.some(c => c.textContent === "Heavy jobs ≤4 (base 3)"),
    "expected dynamic effective and base heavy jobs tag"
  );
});
