// node --expose-gc tools/bench_webview.cjs <base-sha>
// Offline JSDOM measurements. No live requests or browser paint estimates.
// indexBytes: web/index.html with its partials joined. bytes: that page, its bundles as served (including the ones
// loaded on demand) and the two other files below. The gzip sizes compress each file separately.
const { execFileSync } = require("node:child_process");
const { readFileSync } = require("node:fs");
const { gzipSync } = require("node:zlib");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const { bundle, dashboardPage, rawPage } = require("../tests/support/web_page.cjs");
const paths = ["assets/orch_thinking_pipeline.js",
  "assets/styles/theme-surface-parity-20261211-b.css"];
const base = process.argv[2];
if (!/^[0-9a-f]{40}$/.test(base) || !global.gc) throw Error("Use --expose-gc and a full base SHA");

function section(html, from, to) {
  const i = html.indexOf(from), j = html.indexOf(to, i);
  if (i < 0 || j < 0) throw Error(from);
  return html.slice(i, j);
}

async function hiddenLanes(html) {
  const page = new JSDOM(section(html, '<div class="panel" id="overviewParallelLanesPanel"', 'id="parallelLanesList"') +
    'id="parallelLanesList"></div></div>', { pretendToBeVisual: true });
  const script = html.match(/<script id="fwParallelLanesScript">([\s\S]*?)<\/script>/)[1];
  const ticks = new Set();
  let requests = 0, bodyBytes = 0;
  const payload = {
    "/v1/delegates": { delegates: Array.from({length: 100}, (_, i) =>
      ({ id: "id-" + i, state: "done", provider: "test", model: "test", worktree: "bench/topic-" + i })) },
    "/v1/worktrees": { worktrees: [{}, {}] },
    "/v1/delegation/balance": { nodes: [{ reachable: true }] }
  };
  const routes = { V1_ROUTES: { getDelegates: "/v1/delegates" } };
  const ctx = {
    document: page.window.document, window: {}, routes,
    fwVisibleInterval(fn) { ticks.add(fn); return fn; }, fwStopInterval(fn) { ticks.delete(fn); },
    IntersectionObserver: class { constructor(fn) { this.fn = fn; } observe() { this.fn([{ isIntersecting: false }]); } },
    async fetch(url) {
      const body = JSON.stringify(payload[url]);
      bodyBytes += Buffer.byteLength(body);
      requests++;
      return { ok: true, json: async () => JSON.parse(body) };
    }
  };
  await vm.runInNewContext(script.replace(/import\("[^"]+"\)/, "Promise.resolve(routes)"), ctx);
  for (let ms = 15000; ms < 60000; ms += 15000) await Promise.all([...ticks].map(fn => fn()));
  page.window.close();
  return { requests, bodyBytes };
}

async function measure(revision) {
  const read = path => revision ? execFileSync("git", ["show", revision + ":web/" + path],
    { encoding: "utf8", maxBuffer: 8 * 1024 * 1024 }) : readFileSync("web/" + path, "utf8");
  const index = rawPage(read);
  const bundles = [...index.matchAll(/ (?:src|href)="\/assets\/bundles\/([^"]+)"/g)].map(m => m[1]);
  const files = [index, ...paths.map(read), ...bundles.map(name => bundle(name, read))];
  const html = dashboardPage(read);
  const dom = new JSDOM('<div id="fwSidebarWorkersPane" hidden><div id="list"></div></div><div id="timeline"></div>');
  const { document } = dom.window;
  const list = document.getElementById("list"), timeline = document.getElementById("timeline");
  const items = Array.from({ length: 100 }, (_, i) => ({
    key: "key-" + i, title: "Worker " + i, status: "running", kind: "Subagent", snippet: "Doing work " + i
  }));
  const snap = { events: items.slice(0, 40).map(it =>
    ({ id: it.key, kind: "tool_call", title: "Read " + it.title, detail: it.snippet })) };
  const ctx = vm.createContext({ document, window: {}, sbWorkersList: list, sbWorkersBadge: null,
    sbWorkerDetail: null, activeWorkerFilter: "all", selectedWorkerKey: null, adhocLoadError: "",
    esc: String, classifySubStatus: () => ({ tone: "warn", bucket: "in_progress" }) });
  const code = section(html, "function isOpenWorker(item)", "async function fetchAdhocWorkers") +
    section(html, 'const SVG_NS = "http://www.w3.org/2000/svg";\r\n  const ICON_PATHS', "  const subscribers =") +
    section(html, "function renderInlineTimelineInto(", "function mountStageInBubble(") +
    section(html, "/* ── Standalone Delegate Finished", "/* ── Offline Pending-Send");
  vm.runInContext(code, ctx);
  ctx.collectWorkersAndSubagents = () => items;
  ctx.renderWorkersTab();
  const hiddenWorkerElements = list.querySelectorAll("*").length;
  list.parentElement.hidden = false;
  function tick() {
    ctx.renderWorkersTab();
    ctx.renderInlineTimelineInto(timeline, snap, null);
  }
  for (let i = 0; i < 3; i++) tick();
  const samples = [];
  let replaced = 0;
  for (let i = 0; i < 25; i++) {
    const before = [...list.children, ...timeline.children];
    const start = performance.now();
    tick();
    samples.push(performance.now() - start);
    replaced += before.filter(n => !n.isConnected).length;
  }
  samples.sort((a, b) => a - b);
  // Track retained state after completed delegates leave the feed, with no chat mounted.
  function churn(includeTerminal) {
    for (let i = 0; i < 1000; i++) {
      const subs = items.map(it => ({ id: i + "-" + it.key, status: "running" }));
      ctx.processDelegateTransitions({ loaded: true, subs });
      if (!includeTerminal) continue;
      for (const sub of subs) sub.status = "done";
      ctx.processDelegateTransitions({ subs });
    }
  }
  // Drain JSDOM jobs and collect detached nodes before measuring delegate state.
  await new Promise(resolve => setImmediate(resolve));
  global.gc();
  const startHeap = process.memoryUsage().heapUsed;
  churn(true);
  global.gc();
  const heapDelta = process.memoryUsage().heapUsed - startHeap;
  const tracked = vm.runInContext("typeof runningDelegates === 'undefined' ? seenDelegateStatus : runningDelegates", ctx);
  const retainedIds = tracked.size;
  // Isolate a second 100k-ID run where completed rows vanish before the next read.
  tracked.clear();
  churn(false);
  const missingTerminalIds = tracked.size;
  ctx.processDelegateTransitions({ loaded: true, subs: [{ id: "ongoing", status: "running" }] });
  ctx.processDelegateTransitions({ loaded: false, subs: [] });
  const keptAcrossPartial = tracked.has("ongoing");
  dom.window.close();
  const gzipSize = text => gzipSync(text, { level: 6 }).length;
  const bytes = files.reduce((n, f) => n + Buffer.byteLength(f), 0);
  const gzipBytes = files.reduce((n, f) => n + gzipSize(f), 0);
  return { revision: revision || "working tree", indexBytes: Buffer.byteLength(index),
    indexGzipBytes: gzipSize(index), bytes, gzipBytes, hiddenWorkerElements, replaced,
    medianMs: +samples[12].toFixed(3), retainedIds, heapDelta, missingTerminalIds, keptAcrossPartial,
    hiddenLanes: await hiddenLanes(html) };
}

(async () => {
  for (const revision of [base, null]) console.log(JSON.stringify(await measure(revision)));
})();
