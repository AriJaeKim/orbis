"use strict";

const { describe, it } = require("node:test");
const assert = require("node:assert/strict");

const syncMod = require("../web/assets/ui_theme_sync.js");

function makeFakeDom() {
  const attrs = new Map();
  const styles = new Map();
  const listeners = new Map();
  const documentElement = {
    setAttribute(k, v) { attrs.set(k, String(v)); },
    getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; }
  };
  const head = {
    appendChild(node) {
      if (node && node.id) styles.set(node.id, node);
    }
  };
  const document = {
    documentElement,
    head,
    getElementById(id) { return styles.get(id) || null; },
    createElement(tag) { return { tagName: tag.toUpperCase(), id: "", textContent: "" }; },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    dispatchClick(target) {
      for (const fn of listeners.get("click") || []) fn({ target });
    }
  };
  const store = new Map();
  const storage = {
    getItem(k) { return store.has(k) ? store.get(k) : null; },
    setItem(k, v) { store.set(k, String(v)); }
  };
  return { document, attrs, styles, storage, store };
}

describe("ui_theme_sync live web bridge", () => {
  it("normalizes invalid or partial payloads safely", () => {
    const state = syncMod.normalizeThemeState({
      revision: 4,
      theme_preset: "not-a-preset",
      interface_style: "instrument",
      sidebar_rows: { density: "compact", show_snippet: false, show_meta: "nope" }
    });
    assert.equal(state.revision, 4);
    assert.equal(state.theme_preset, "obsidian");
    assert.equal(state.interface_style, "instrument");
    assert.deepEqual(state.sidebar_rows, {
      density: "compact",
      show_snippet: false,
      show_meta: true,
      show_badges: true,
      show_status_dot: true
    });
  });

  it("applies theme preset, interface style, and sidebar row attributes via window hooks", () => {
    const { document, attrs, styles, storage, store } = makeFakeDom();
    const appliedThemes = [];
    const appliedStyles = [];
    const win = {
      document,
      localStorage: storage,
      __fwApplyTheme(preset, opts) { appliedThemes.push({ preset, opts }); },
      __fwApplyDesignTheme(style, persist) { appliedStyles.push({ style, persist }); }
    };

    syncMod.applyThemeState({
      revision: 2,
      theme_preset: "midnight-neon",
      interface_style: "gallery",
      sidebar_rows: {
        density: "compact",
        show_snippet: false,
        show_meta: false,
        show_badges: true,
        show_status_dot: false
      }
    }, { window: win, document, storage });

    assert.equal(appliedThemes.length, 1);
    assert.equal(appliedThemes[0].preset, "midnight-neon");
    assert.equal(appliedStyles.length, 1);
    assert.deepEqual(appliedStyles[0], { style: "gallery", persist: true });
    assert.ok(styles.has(syncMod.STYLE_ELEMENT_ID));
    assert.equal(attrs.get("data-sidebar-density"), "compact");
    assert.equal(attrs.get("data-sidebar-show-snippet"), "false");
    assert.equal(attrs.get("data-sidebar-show-meta"), "false");
    assert.equal(attrs.get("data-sidebar-show-badges"), "true");
    assert.equal(attrs.get("data-sidebar-show-status-dot"), "false");
    assert.ok(store.has(syncMod.LOCAL_STORAGE_KEY));
  });

  it("applies live updates when /v1/ui/theme revision advances and skips unchanged polls", async () => {
    const { document, attrs, storage } = makeFakeDom();
    const applied = [];
    const win = {
      document,
      localStorage: storage,
      __fwApplyTheme(preset) { applied.push(["theme", preset]); },
      __fwApplyDesignTheme(style) { applied.push(["style", style]); }
    };
    let current = {
      revision: 0,
      theme_preset: "obsidian",
      interface_style: "glass",
      sidebar_rows: { density: "comfortable", show_snippet: true, show_meta: true, show_badges: true, show_status_dot: true }
    };
    const fetchFn = async () => ({ ok: true, status: 200, async json() { return current; } });

    const ctrl = syncMod.createUiThemeController({ window: win, document, storage, fetch: fetchFn });

    const r0 = await ctrl.syncFromDaemon();
    assert.equal(r0.ok, true);
    assert.equal(r0.applied, false);
    assert.equal(applied.length, 0);

    current = {
      revision: 1,
      theme_preset: "forest-calm",
      interface_style: "instrument",
      sidebar_rows: { density: "spacious", show_snippet: false, show_meta: true, show_badges: false, show_status_dot: true }
    };
    const r1 = await ctrl.syncFromDaemon();
    assert.equal(r1.ok, true);
    assert.equal(r1.applied, true);
    assert.deepEqual(applied, [["theme", "forest-calm"], ["style", "instrument"]]);
    assert.equal(attrs.get("data-sidebar-density"), "spacious");
    assert.equal(attrs.get("data-sidebar-show-snippet"), "false");
    assert.equal(attrs.get("data-sidebar-show-badges"), "false");

    const r2 = await ctrl.syncFromDaemon();
    assert.equal(r2.ok, true);
    assert.equal(r2.applied, false);
    assert.equal(applied.length, 2);
  });

  for (const method of ["GET", "PATCH"]) {
    it("ignores a delayed " + method + " body superseded by a newer theme choice", async () => {
      const { document, storage, attrs } = makeFakeDom();
      const reading = Promise.withResolvers();
      const delayed = Promise.withResolvers();
      const first = { revision: 1, theme_preset: "alabaster" };
      const latest = { revision: 2, theme_preset: "forest-calm", sidebar_rows: { density: "compact" } };
      const replies = [
        () => { reading.resolve(); return delayed.promise; },
        () => latest,
        () => first,
        () => latest,
        () => ({ ...first, revision: 3 }),
      ];
      const ctrl = syncMod.createUiThemeController({
        document, storage, endpoint: "/theme",
        fetch: async () => ({ ok: true, json: replies.shift() }),
      });
      const earlier = method === "GET" ? ctrl.syncFromDaemon({ force: true })
        : ctrl.patchDaemon({ theme_preset: first.theme_preset });
      await reading.promise;
      const next = ctrl.patchDaemon({ theme_preset: latest.theme_preset });
      if (method === "GET") {
        await next;
        // Equal revisions still require request ordering. A later poll may also return an older revision.
        delayed.resolve(first);
        assert.equal((await earlier).applied, false);
      } else {
        delayed.resolve({ ...first, revision: 2 });
        assert.equal((await earlier).applied, false);
        assert.equal(attrs.get("data-theme-id"), undefined);
        await next;
      }
      const saved = storage.getItem(syncMod.LOCAL_STORAGE_KEY);
      assert.equal(JSON.parse(saved).revision, 2);
      assert.equal((await ctrl.syncFromDaemon()).applied, false);
      assert.equal(attrs.get("data-theme-id"), "forest-calm");
      assert.equal(attrs.get("data-sidebar-density"), "compact");
      assert.equal(storage.getItem(syncMod.LOCAL_STORAGE_KEY), saved);
      assert.equal(ctrl.getLastRevision(), 2);
      assert.equal((await ctrl.syncFromDaemon()).applied, false);
      assert.equal((await ctrl.syncFromDaemon()).applied, true);
      assert.equal(attrs.get("data-theme-id"), "alabaster");
    });
  }

  it("captures Gallery clicks before the dashboard button stops propagation", async t => {
    const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
    const html = require("./support/web_page.cjs").dashboardPage();
    const start = html.indexOf("const DESIGN_THEMES =");
    const end = html.indexOf('document.addEventListener("keydown"', start);
    assert.ok(start > 0 && end > start);
    const { window: win } = new JSDOM(
      '<button data-design-theme-pick="gallery"><span>Gallery</span></button>',
      { url: "https://example.test/", runScripts: "outside-only" },
    );
    t.after(() => win.close());
    win.$ = id => win.document.getElementById(id);
    win.showToast = () => {};
    win.fwVisibleInterval = () => {};
    win.eval(html.slice(start, end));
    const read = Promise.withResolvers();
    const write = Promise.withResolvers();
    const patches = [];
    const ctrl = syncMod.createUiThemeController({
      window: win, endpoint: "/theme",
      fetch: async (_, init) => {
        if (init.method === "GET") return { ok: true, json: () => read.promise };
        const patch = JSON.parse(init.body);
        patches.push(patch);
        if (patch.theme_preset) return { ok: true, json: () => write.promise };
        return { ok: true, json: async () => ({ revision: 3, ...patch }) };
      },
    });
    ctrl.start();
    const prior = ctrl.patchDaemon({ theme_preset: "alabaster" });
    win.document.querySelector("button span").click();
    assert.equal(win.localStorage.getItem("fw.designTheme"), "gallery");
    await new Promise(resolve => setImmediate(resolve));
    read.resolve({ revision: 1, interface_style: "glass" });
    write.resolve({ revision: 2, interface_style: "glass" });
    await prior;
    await new Promise(resolve => setImmediate(resolve));
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(patches, [{ theme_preset: "alabaster" }, { interface_style: "gallery" }]);
    assert.equal(win.document.documentElement.dataset.designTheme, "gallery");
    assert.equal(win.localStorage.getItem("fw.designTheme"), "gallery");
    assert.equal(JSON.parse(win.localStorage.getItem(syncMod.LOCAL_STORAGE_KEY)).interface_style, "gallery");
    assert.equal(ctrl.getLastRevision(), 3);
  });

  it("defers polls until the latest PATCH settles, including failure and out-of-order replies", async () => {
    const { document, attrs, storage } = makeFakeDom();
    const first = Promise.withResolvers();
    const latest = Promise.withResolvers();
    const writes = [first, latest];
    let polls = 0;
    const ctrl = syncMod.createUiThemeController({
      document, storage, endpoint: "/theme",
      fetch: async (_, init) => {
        if (init.method === "PATCH") return writes.shift().promise;
        polls++;
        return { ok: true, json: async () => ({ revision: 4, theme_preset: "alabaster" }) };
      },
    });
    const prior = ctrl.patchDaemon({ theme_preset: "obsidian" });
    const current = ctrl.patchDaemon({ theme_preset: "forest-calm" });
    document.documentElement.setAttribute("data-theme-id", "forest-calm");
    first.resolve({ ok: true, json: async () => ({ revision: 3, theme_preset: "obsidian" }) });
    await prior;
    assert.equal((await ctrl.syncFromDaemon()).skipped, true);
    assert.equal(polls, 0);
    assert.equal(attrs.get("data-theme-id"), "forest-calm");
    latest.reject(new Error("offline"));
    assert.equal((await current).ok, false);
    assert.equal((await ctrl.syncFromDaemon()).applied, true);
    assert.equal(polls, 1);
    assert.equal(attrs.get("data-theme-id"), "alabaster");
  });

  it("accepts the latest save after the daemon revision counter restarts", async () => {
    const { document, storage, attrs } = makeFakeDom();
    const replies = [40, 1, 2, 3];
    const ctrl = syncMod.createUiThemeController({
      document, storage, endpoint: "/theme",
      fetch: async (_, init) => ({
        ok: true,
        json: async () => ({ revision: replies.shift(), theme_preset: init.body ? "forest-calm" : "alabaster" }),
      }),
    });
    await ctrl.syncFromDaemon();
    assert.equal((await ctrl.syncFromDaemon()).applied, false);
    assert.equal(ctrl.getLastRevision(), 40);
    await ctrl.patchDaemon({ theme_preset: "forest-calm" });
    assert.equal(ctrl.getLastRevision(), 2);
    assert.equal(attrs.get("data-theme-id"), "forest-calm");
    assert.equal(JSON.parse(storage.getItem(syncMod.LOCAL_STORAGE_KEY)).revision, 2);
    assert.equal((await ctrl.syncFromDaemon()).applied, true);
    assert.equal(ctrl.getLastRevision(), 3);
  });

  it("tracks revision from a superseded PATCH after theme restore so later polls apply if the latest PATCH fails", async () => {
    const { document, storage, attrs } = makeFakeDom();
    const firstPatch = Promise.withResolvers();
    const secondPatch = Promise.withResolvers();
    const patches = [firstPatch, secondPatch];
    const getReplies = [
      { revision: 40, theme_preset: "obsidian" },
      { revision: 3, theme_preset: "alabaster" },
    ];
    const ctrl = syncMod.createUiThemeController({
      document, storage, endpoint: "/theme",
      fetch: async (_, init) => {
        if (init.method === "PATCH") return patches.shift().promise;
        return { ok: true, json: async () => getReplies.shift() };
      },
    });
    await ctrl.syncFromDaemon();
    assert.equal(ctrl.getLastRevision(), 40);
    assert.equal(attrs.get("data-theme-id"), "obsidian");

    const prior = ctrl.patchDaemon({ theme_preset: "forest-calm" });
    const latest = ctrl.patchDaemon({ theme_preset: "amber-terminal" });
    firstPatch.resolve({ ok: true, json: async () => ({ revision: 2, theme_preset: "forest-calm" }) });
    const priorResult = await prior;
    assert.equal(priorResult.ok, true);
    assert.equal(priorResult.applied, false);
    assert.equal(attrs.get("data-theme-id"), "obsidian", "superseded choice must not be applied");
    assert.equal(ctrl.getLastRevision(), 2, "superseded successful write must update lastRevision");

    secondPatch.resolve({ ok: false, status: 503 });
    assert.equal((await latest).ok, false);
    assert.equal(ctrl.getLastRevision(), 2);

    const poll = await ctrl.syncFromDaemon();
    assert.equal(poll.ok, true);
    assert.equal(poll.applied, true);
    assert.equal(ctrl.getLastRevision(), 3);
    assert.equal(attrs.get("data-theme-id"), "alabaster");
  });

  it("patches /v1/ui/theme when user clicks theme or interface style controls", async () => {
    const { document, storage } = makeFakeDom();
    const calls = [];
    const win = {
      document,
      localStorage: storage,
      fwVisibleInterval() { return 1; },
      fwStopInterval() {},
      __fwApplyTheme() {},
      __fwApplyDesignTheme() {}
    };
    const fetchFn = async (url, init) => {
      calls.push({ url, method: init.method, body: init.body ? JSON.parse(init.body) : null });
      return {
        ok: true,
        status: 200,
        async json() {
          return {
            revision: calls.length,
            theme_preset: (init.body && JSON.parse(init.body).theme_preset) || "obsidian",
            interface_style: (init.body && JSON.parse(init.body).interface_style) || "glass",
            sidebar_rows: syncMod.DEFAULT_SIDEBAR_ROWS
          };
        }
      };
    };

    const ctrl = syncMod.createUiThemeController({ window: win, document, storage, fetch: fetchFn });
    ctrl.start();
    document.dispatchClick({
      closest(sel) {
        return sel === "[data-set-theme]" ? { getAttribute: () => "amber-terminal" } : null;
      }
    });
    document.dispatchClick({
      closest(sel) {
        return sel === "[data-design-theme-pick]" ? { getAttribute: () => "gallery" } : null;
      }
    });
    await new Promise((r) => setTimeout(r, 10));
    ctrl.stop();

    const patches = calls.filter((c) => c.method === "PATCH");
    assert.equal(patches.length, 2);
    assert.deepEqual(patches[0], { url: "/v1/ui/theme", method: "PATCH", body: { theme_preset: "amber-terminal" } });
    assert.deepEqual(patches[1], { url: "/v1/ui/theme", method: "PATCH", body: { interface_style: "gallery" } });
  });

  it("is wired into web/index.html with __fwApplyTheme and __fwApplyDesignTheme hooks", () => {
    const html = require("./support/web_page.cjs").dashboardPage();
    assert.ok(html.includes('src="assets/ui_theme_sync.js"'));
    assert.ok(html.includes("window.__fwApplyTheme = applyTheme;"));
    assert.ok(html.includes("window.__fwApplyDesignTheme = applyDesignTheme;"));
  });
});

it("releases queued writes after stalled routes or PATCH without AbortSignal.timeout", async (t) => {
  t.mock.method(AbortSignal, "timeout", () => { throw new Error("unavailable"); });
  let expire;
  t.mock.method(global, "setTimeout", (callback, ms) => {
    assert.equal(ms, 15000);
    expire = callback;
    return 1;
  });
  let calls = 0;
  let signal;
  const never = new Promise(() => {});
  const ctrl = syncMod.createUiThemeController({
    loadRoutes: () => ++calls === 1 ? never : Promise.resolve({ patchUiTheme: "/v1/ui/theme" }),
    fetch: (_, init) => {
      if (calls === 2) { signal = init.signal; return never; }
      return Promise.resolve({ ok: false, status: 409 });
    }
  });
  const writes = [1, 2, 3].map(revision => ctrl.patchDaemon({ revision }));
  for (const write of writes.slice(0, 2)) {
    await new Promise(setImmediate);
    expire();
    assert.equal((await write).error, "patch_failed");
  }
  assert.equal(signal.aborted, true);
  assert.equal((await writes[2]).status, 409);
});
