// node tools/bench_subthreads.cjs [full-base-sha]  (SAMPLES=3 for a smoke run)
// Offline, synthetic JSDOM tray work only. Excludes transcript rows, I/O, layout and paint.
"use strict";
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const { readFileSync } = require("node:fs");
const { createRequire } = require("node:module");
const { resolve } = require("node:path");
const { setImmediate } = require("node:timers/promises");
const { dashboardPage } = require("../tests/support/web_page.cjs");
const desktop = createRequire(require.resolve("../desktop/package.json"));
const { JSDOM } = desktop("jsdom");
const root = resolve(__dirname, "..");
const base = process.argv[2] ?? "4f7ac56c6ebb283f039f0564cddf2fdb49e44b8c";
const samples = Number(process.env.SAMPLES ?? 31);
if (!/^[a-f0-9]{40}$/.test(base) || process.argv.length > 3) throw Error("Expected one full base SHA");
if (!Number.isSafeInteger(samples) || samples < 1) throw Error("Expected a positive integer SAMPLES");
const warmups = samples <= 3 ? 0 : 3;

// Read each version once. Use its actual callback factory so callback identity,
// classification and navigation behavior match the callers in web/index.html.
function source(revision) {
  const read = path => revision === "working" ? readFileSync(resolve(root, path), "utf8")
    : execFileSync("git", ["show", revision + ":" + path],
      { cwd: root, encoding: "utf8", maxBuffer: 8 * 1024 * 1024 });
  const html = dashboardPage(path => read("web/" + path));
  function section(from, to) {
    const start = html.indexOf(from), end = html.indexOf(to, start);
    assert.ok(start >= 0 && end > start, "Missing caller section " + from);
    return html.slice(start, end);
  }
  const code = [
    read("web/assets/thread_transcript.js"),
    read("web/assets/subthreads_tray.js"),
    section("function classifySubStatus(", "function bareSubagentId(") +
      section("function subagentOpener(", "window.__fwLoadChatThread = loadThread;"),
  ];
  const sha256 = createHash("sha256").update(JSON.stringify(code)).digest("hex");
  return { revision, sha256, code };
}

function harness({ code }) {
  const { window: win } = new JSDOM("", { runScripts: "outside-only", url: "https://example.invalid/" });
  const doc = win.document;
  let created = 0, opened, error;
  const create = doc.createElement.bind(doc);
  doc.createElement = (...args) => { created++; return create(...args); };
  win.addEventListener("error", event => { error = event.error || Error(event.message); });
  win.loadThread = id => { opened = id; };
  win.openInspector = () => { opened = "inspector"; };
  for (const script of code) win.eval(script);
  return {
    win, count: () => created,
    checkError() { if (error) throw error; },
    checkClick(row, expected) {
      opened = undefined;
      row.click();
      assert.equal(opened, expected);
    },
  };
}

// Small list and the T3 SUBAGENT_ROWS limit in t3_chat/history.rs.
function fixture(n) {
  return Array.from({ length: n }, (_, i) => ({
    id: "s" + i, child_thread_id: "c" + i, title: "Task " + i, model: "example",
    status: i < 2 ? "running" : "completed", started_at: "2026-12-01T10:00:00Z",
    completed_at: i < 2 ? null : "2026-12-01T10:01:00Z",
  }));
}

function checkTray(h, stream, agents, expanded, isT3) {
  const el = stream.querySelector(".fw-subthreads-tray");
  assert.equal(stream.childElementCount, 1);
  assert.equal(el.hidden, false);
  const find = name => el.querySelector(".fw-subthreads-" + name);
  const running = agents.filter(a => a.status === "running");
  const done = agents.filter(a => a.status === "completed");
  assert.equal(find("count").textContent, String(agents.length));
  assert.equal(find("running").textContent, running.length + " running");
  assert.equal(find("running").hidden, false);
  assert.equal(find("toggle").getAttribute("aria-expanded"), String(expanded));
  assert.equal(find("body").hidden, !expanded);
  if (!expanded) return; // Hidden rows may be eager or deferred.
  assert.equal(find("filter").hidden, false);
  assert.equal(find("note").hidden, true);
  const groups = el.querySelectorAll(".fw-subthreads-group");
  assert.equal(groups.length, 2);
  for (const [group, expected, label] of [[groups[0], running, "Running"], [groups[1], done, "Completed"]]) {
    assert.equal(group.firstElementChild.textContent, label + " (" + expected.length + ")");
    const rows = group.querySelectorAll(".fw-subthreads-row");
    assert.deepEqual(Array.from(rows, row => row.dataset.subagentId), expected.map(a => a.id));
    const row = rows[0], agent = expected[0];
    assert.equal(row.querySelector(".fw-subthreads-title").textContent, agent.title);
    assert.equal(row.querySelector(".fw-chat-subagent-status").textContent, label);
    h.checkClick(row, isT3 ? "t3:" + agent.child_thread_id : "inspector");
  }
}

function lifecycle(h, n, isT3) {
  const { document, fwSubthreadsTray: tray, subthreadTrayOptions: options } = h.win;
  h.win.localStorage.clear();
  const stream = document.createElement("main");
  document.body.replaceChildren(stream);
  const tid = isT3 ? "t3:parent" : "parent";
  const meta = isT3 ? { total: n, truncated: false } : {};
  let agents = fixture(n);
  const result = {};
  const total = { ms: 0, elements: 0 };
  function phase(name, expanded, run) {
    const before = h.count(), start = performance.now();
    const accepted = run();
    const ms = performance.now() - start, elements = h.count() - before;
    result[name] = { ms, elements };
    total.ms += ms;
    total.elements += elements;
    assert.notEqual(accepted, false, name + " rejected");
    checkTray(h, stream, agents, expanded, isT3);
    h.checkError();
  }
  function render() {
    const el = tray.render(stream, tid, agents, options(isT3, meta));
    stream.replaceChildren();
    tray.mount(stream, el);
  }
  function refresh(name, expanded) {
    agents = agents.map(a => ({ ...a }));
    phase(name, expanded, render);
  }
  function update(name, expanded, changes) {
    const child = { ...agents[0], ...changes };
    agents = agents.map((a, i) => i ? { ...a } : child);
    // T3 refreshes the snapshot. Native delegate events call upsert.
    phase(name, expanded, isT3 ? render : () => tray.upsert(stream, tid, child, options(false)));
  }
  function toggle(name, expanded) {
    const button = stream.querySelector(".fw-subthreads-toggle");
    phase(name, expanded, () => button.click());
  }
  phase("firstRender", false, render);
  refresh("collapsedRefresh", false);
  update("collapsedUpdate", false, { title: "Started", child_thread_id: "started" });
  toggle("open", true);
  refresh("expandedRefresh", true);
  update("expandedUpdate", true, { title: "Progress", child_thread_id: "progress" });
  update("complete", true, { status: "completed", completed_at: "2026-12-01T10:02:00Z" });
  toggle("collapse", false);
  toggle("reopen", true);
  stream.remove();
  return { ...result, lifecycle: total };
}

function summary(runs, name) {
  const sorted = key => runs.map(run => run[name][key]).sort((a, b) => a - b);
  const ms = sorted("ms"), elements = sorted("elements");
  const pct = (values, p) => values[Math.ceil(values.length * p) - 1];
  return { p50Ms: pct(ms, 0.5), p95Ms: pct(ms, 0.95),
    p50Elements: pct(elements, 0.5), p95Elements: pct(elements, 0.95) };
}

async function main() {
  const sources = [source(base), source("working")];
  console.log(JSON.stringify({
    sources: sources.map(({ revision, sha256 }) => ({ revision, sha256 })),
    node: process.version, jsdom: desktop("jsdom/package.json").version, samples, warmups,
    fixture: "offline synthetic tray only, two running children, no browser layout or paint",
    timing: "performance.now, nearest rank, alternating revision order, checks excluded",
    elements: "document.createElement calls",
    lifecycle: "sum within each run before percentiles, one of each phase",
  }));
  const pair = sources.map(harness);
  try {
    for (const n of [10, 100]) for (const mode of ["t3", "native"]) {
      const data = [[], []];
      for (let i = -warmups; i < samples; i++) {
        for (const k of i % 2 ? [1, 0] : [0, 1]) {
          const run = lifecycle(pair[k], n, mode === "t3");
          if (i >= 0) data[k].push(run);
        }
        await setImmediate();
      }
      for (const name of Object.keys(data[0][0])) {
        const [base, working] = data.map(runs => summary(runs, name));
        console.log(JSON.stringify({ n, mode, name, base, working }));
      }
    }
  } finally {
    for (const h of pair) h.win.close();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
