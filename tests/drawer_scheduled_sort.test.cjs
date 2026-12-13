const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8").replace(/\r\n/g, "\n");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i + start.length);
  assert.ok(i >= 0 && j > i, `section not found: ${start} .. ${end}`);
  return html.slice(i, j);
}

function createHarness(opts = {}) {
  const storageMap = new Map(Object.entries(opts.storage || {}));
  const localStorage = {
    getItem: (k) => (storageMap.has(k) ? storageMap.get(k) : null),
    setItem: (k, v) => { storageMap.set(k, String(v)); },
    removeItem: (k) => { storageMap.delete(k); }
  };

  const listeners = new Map();
  const schedSortSelect = {
    value: "next_run",
    addEventListener(ev, fn) {
      listeners.set(ev, fn);
    },
    dispatchChange(val) {
      this.value = val;
      const fn = listeners.get("change");
      if (fn) fn();
    }
  };
  const schedSortBar = { hidden: true };
  const searchInput = { value: opts.searchValue || "" };
  const renderCalls = [];

  const helperSrc = section(
    '  const SCHEDULED_SORT_STORAGE_KEY = "fw.drawerScheduledSort";',
    '  const T3_ROOT = "/v1/integrations/t3";'
  );
  const isSchedSrc = section(
    "  function isScheduledThreadRecord(t) {",
    '  const SCHEDULED_SORT_STORAGE_KEY = "fw.drawerScheduledSort";'
  );

  const windowObj = {
    liveData: opts.liveData || {}
  };

  const ctx = vm.createContext({
    window: windowObj,
    localStorage,
    schedSortBar,
    schedSortSelect,
    searchInput,
    activeFilter: opts.activeFilter || "all",
    activeSidebarTab: opts.activeSidebarTab || "threads",
    allThreads: opts.allThreads || [],
    allSchedules: opts.allSchedules || [],
    renderThreadList: (items, isSearch) => {
      renderCalls.push({ items, isSearch });
      ctx.syncScheduledSortBarVisibility(Boolean(isSearch));
    },
    console
  });

  vm.runInContext(
    isSchedSrc + "\n" + helperSrc + "\n"
      + "this.collectScheduledItems = collectScheduledItems;\n"
      + "this.compareScheduledItems = compareScheduledItems;\n"
      + "this.sortScheduledItems = sortScheduledItems;\n"
      + "this.syncScheduledSortBarVisibility = syncScheduledSortBarVisibility;\n"
      + "this.parseScheduledTimestampMs = parseScheduledTimestampMs;\n"
      + "this.parseScheduledRunCount = parseScheduledRunCount;\n",
    ctx
  );

  return {
    ctx,
    window: windowObj,
    storageMap,
    schedSortBar,
    schedSortSelect,
    searchInput,
    renderCalls
  };
}

test("HTML & CSS: sort bar is directly below #chatsFilterChips, starts hidden, and uses theme tokens only", () => {
  const drawerMarkup = section('<div class="fw-chats-sb-filters" id="chatsFilterChips"', '<div class="fw-chats-thread-list" id="chatsThreadList"');
  assert.match(drawerMarkup, /<div class="fw-chats-sched-sort" id="chatsScheduledSortBar" hidden>/);
  assert.match(drawerMarkup, /<select class="fw-chats-sched-sort-select" id="chatsScheduledSortSelect" aria-label="Sort scheduled tasks">/);
  for (const val of ["next_run", "last_run", "status", "name_asc", "runs_desc"]) {
    assert.match(drawerMarkup, new RegExp(`<option value="${val}">`));
  }

  const cssBlock = section(".fw-chats-sched-sort {", ".fw-chats-sb-filters {");
  assert.doesNotMatch(cssBlock, /#[0-9a-fA-F]{3,8}\b/, "no hardcoded hex colors");
  assert.doesNotMatch(cssBlock, /\brgba?\s*\(/i, "no hardcoded rgb/rgba colors");
  assert.match(cssBlock, /var\(--u-ink/);
  assert.match(cssBlock, /var\(--u-card/);
  assert.match(cssBlock, /var\(--u-line-strong/);
});

test("collectScheduledItems attaches normalized _nextRunMs, _lastRunMs, _runCount across all 3 sources without 0-for-unknown", () => {
  const h = createHarness({
    allThreads: [
      {
        id: "thr-sched-1",
        title: "Morning Review",
        status: "scheduled",
        next_run_at: "2026-12-15T09:00:00Z",
        last_run_ms: 1765700000000,
        run_count: 7
      },
      {
        id: "thr-sched-unknown",
        title: "Cron Unknown",
        status: "scheduled",
        next_run_at: "",
        next_run_ms: 0,
        last_run_at: "invalid-date"
      }
    ],
    allSchedules: [
      {
        id: "sch-1",
        name: "Nightly Sync",
        next_fire_at: "2026-12-14T08:00:00Z",
        run_history: [
          { status: "ok", started_at: "2026-12-13T08:00:00Z", finished_at: "2026-12-13T08:01:00Z" }
        ]
      },
      {
        id: "sch-2",
        name: "No Meta Schedule",
        status: "paused"
      }
    ],
    liveData: {
      scheduled_tasks: {
        items: [
          {
            id: "live-1",
            name: "Live Heartbeat",
            next_at: "2026-12-14T07:00:00Z",
            updated_at: "2026-12-13T07:00:00Z",
            run_count: 0
          },
          {
            id: "live-2",
            name: "Live Missing",
            next_at: null
          }
        ]
      }
    }
  });

  const items = h.ctx.collectScheduledItems();
  const byTitle = Object.fromEntries(items.map((x) => [x.title, x]));

  assert.equal(byTitle["Morning Review"]._nextRunMs, Date.parse("2026-12-15T09:00:00Z"));
  assert.equal(byTitle["Morning Review"]._lastRunMs, 1765700000000);
  assert.equal(byTitle["Morning Review"]._runCount, 7);

  assert.equal(byTitle["Cron Unknown"]._nextRunMs, null);
  assert.equal(byTitle["Cron Unknown"]._lastRunMs, null);
  assert.equal(byTitle["Cron Unknown"]._runCount, null);

  assert.equal(byTitle["Nightly Sync"]._nextRunMs, Date.parse("2026-12-14T08:00:00Z"));
  assert.equal(byTitle["Nightly Sync"]._lastRunMs, Date.parse("2026-12-13T08:01:00Z"));
  assert.equal(byTitle["Nightly Sync"]._runCount, 1);

  assert.equal(byTitle["No Meta Schedule"]._nextRunMs, null);
  assert.equal(byTitle["No Meta Schedule"]._lastRunMs, null);
  assert.equal(byTitle["No Meta Schedule"]._runCount, null);

  assert.equal(byTitle["Live Heartbeat"]._nextRunMs, Date.parse("2026-12-14T07:00:00Z"));
  assert.equal(byTitle["Live Heartbeat"]._lastRunMs, Date.parse("2026-12-13T07:00:00Z"));
  assert.equal(byTitle["Live Heartbeat"]._runCount, 0);

  assert.equal(byTitle["Live Missing"]._nextRunMs, null);
  assert.equal(byTitle["Live Missing"]._lastRunMs, null);
  assert.equal(byTitle["Live Missing"]._runCount, null);
});

test("All 5 sort modes work correctly and unknown/missing timestamps sort last (never as 0)", () => {
  const h = createHarness();
  const api = h.window.__fwDrawerScheduledSort;
  assert.deepEqual([...api.MODES], ["next_run", "last_run", "status", "name_asc", "runs_desc"]);

  const items = [
    { id: "paused-soon", title: "Paused Soon", status: "paused", _nextRunMs: 1700000001000, _lastRunMs: 1700000005000, _runCount: 20 },
    { id: "active-unknown", title: "Alpha Unknown", status: "scheduled", _nextRunMs: null, _lastRunMs: null, _runCount: null },
    { id: "active-zero-raw", title: "Zero Raw", status: "scheduled", next_run_ms: 0, last_run_ms: 0, _runCount: 0 },
    { id: "active-later", title: "Zulu Later", status: "running", _nextRunMs: 1700000090000, _lastRunMs: 1700000010000, _runCount: 5 },
    { id: "active-soon", title: "Beta Soon", status: "failed", _nextRunMs: 1700000020000, _lastRunMs: 1700000099000, _runCount: 12 },
    { id: "other-status", title: "Charlie Other", status: "custom", _nextRunMs: 1700000050000, _lastRunMs: 1700000001000, _runCount: 5 }
  ];

  // 1. next_run: active before paused; soonest first; missing/0 last
  assert.deepEqual(
    api.sortItems(items, "next_run").map((x) => x.id),
    ["active-soon", "other-status", "active-later", "active-unknown", "active-zero-raw", "paused-soon"]
  );

  // 2. last_run: newest first; missing/0 last
  assert.deepEqual(
    api.sortItems(items, "last_run").map((x) => x.id),
    ["active-soon", "active-later", "paused-soon", "other-status", "active-unknown", "active-zero-raw"]
  );

  // 3. status: running -> failed -> scheduled -> paused -> other, tie-break title A-Z
  assert.deepEqual(
    api.sortItems(items, "status").map((x) => x.id),
    ["active-later", "active-soon", "active-unknown", "active-zero-raw", "paused-soon", "other-status"]
  );

  // 4. name_asc: case-insensitive A-Z
  assert.deepEqual(
    api.sortItems([
      { id: "1", title: "zebra" },
      { id: "2", title: "Alpha" },
      { id: "3", title: "beta" }
    ], "name_asc").map((x) => x.id),
    ["2", "3", "1"]
  );

  // 5. runs_desc: descending numeric (0 before null unknown), tie-break title A-Z
  assert.deepEqual(
    api.sortItems(items, "runs_desc").map((x) => x.id),
    ["paused-soon", "active-soon", "other-status", "active-later", "active-zero-raw", "active-unknown"]
  );
});

test("Pinned items stay above unpinned items regardless of sort mode", () => {
  const h = createHarness();
  const api = h.window.__fwDrawerScheduledSort;
  const items = [
    { id: "unpinned-best", title: "AAA Fast", status: "running", _nextRunMs: 1700000001000, _lastRunMs: 1700000099000, _runCount: 999, pinned: false },
    { id: "pinned-worst", title: "ZZZ Pinned", status: "paused", _nextRunMs: null, _lastRunMs: null, _runCount: null, pinned: true },
    { id: "pinned-mid", title: "MMM Pinned", status: "scheduled", _nextRunMs: 1700000050000, _lastRunMs: 1700000050000, _runCount: 2, pinned: true }
  ];

  for (const mode of api.MODES) {
    const sorted = api.sortItems(items, mode);
    assert.equal(sorted[0].pinned, true, `${mode}: index 0 pinned`);
    assert.equal(sorted[1].pinned, true, `${mode}: index 1 pinned`);
    assert.equal(sorted[2].id, "unpinned-best", `${mode}: unpinned sorts after pinned`);
  }

  // Verify renderThreadList uses pinned comparator as primary and compareScheduledItems as tie-breaker
  const renderSrc = section("  function renderThreadList(items, isSearch) {", "    const EPHEMERAL_THREAD_WINDOW_MS");
  assert.match(renderSrc, /const useScheduledSort = !isSearch && activeFilter === "scheduled";/);
  assert.match(renderSrc, /const rankDiff = rank\(b\) - rank\(a\);[\s\S]*if \(rankDiff !== 0\) return rankDiff;[\s\S]*if \(useScheduledSort && typeof compareScheduledItems === "function"\) return compareScheduledItems\(a, b, scheduledSortMode\);/);
});

test("localStorage persistence, invalid value fallback to next_run, and select change re-render", () => {
  // Invalid stored value falls back to next_run
  const hInvalid = createHarness({ storage: { "fw.drawerScheduledSort": "bogus_mode" }, activeFilter: "scheduled" });
  assert.equal(hInvalid.window.__fwDrawerScheduledSort.get(), "next_run");
  assert.equal(hInvalid.schedSortSelect.value, "next_run");

  // Valid stored value is restored
  const hSaved = createHarness({ storage: { "fw.drawerScheduledSort": "runs_desc" }, activeFilter: "scheduled" });
  assert.equal(hSaved.window.__fwDrawerScheduledSort.get(), "runs_desc");
  assert.equal(hSaved.schedSortSelect.value, "runs_desc");

  // Changing select persists and immediately re-renders drawer list
  hSaved.schedSortSelect.dispatchChange("status");
  assert.equal(hSaved.window.__fwDrawerScheduledSort.get(), "status");
  assert.equal(hSaved.storageMap.get("fw.drawerScheduledSort"), "status");
  assert.equal(hSaved.renderCalls.length, 1);
  assert.equal(hSaved.renderCalls[0].isSearch, false);

  // Calling set() with invalid value falls back to next_run
  assert.equal(hSaved.window.__fwDrawerScheduledSort.set("invalid"), "next_run");
  assert.equal(hSaved.storageMap.get("fw.drawerScheduledSort"), "next_run");
  assert.equal(hSaved.schedSortSelect.value, "next_run");
});

test("Sort bar visibility: hidden === false only on scheduled filter when not searching", () => {
  const h = createHarness({ activeFilter: "all" });
  assert.equal(h.schedSortBar.hidden, true, "hidden on initial all tab");

  for (const tab of ["all", "t3", "running", "completed", "archived"]) {
    h.ctx.activeFilter = tab;
    h.ctx.syncScheduledSortBarVisibility(false);
    assert.equal(h.schedSortBar.hidden, true, `hidden on ${tab}`);
  }

  h.ctx.activeFilter = "scheduled";
  h.ctx.syncScheduledSortBarVisibility(false);
  assert.equal(h.schedSortBar.hidden, false, "visible on scheduled tab when not searching");

  h.ctx.syncScheduledSortBarVisibility(true);
  assert.equal(h.schedSortBar.hidden, true, "hidden on scheduled tab while searching");

  h.searchInput.value = "morning";
  h.ctx.syncScheduledSortBarVisibility();
  assert.equal(h.schedSortBar.hidden, true, "hidden when searchInput has query");

  h.searchInput.value = "";
  h.ctx.activeSidebarTab = "workers";
  h.ctx.syncScheduledSortBarVisibility(false);
  assert.equal(h.schedSortBar.hidden, true, "hidden on Workers sidebar tab");

  h.ctx.activeSidebarTab = "threads";
  h.ctx.syncScheduledSortBarVisibility(false);
  assert.equal(h.schedSortBar.hidden, false, "visible again on Threads + scheduled");
});
