/* Live UI theme & sidebar thread-row sync bridge backed by GET/PATCH /v1/ui/theme.
   Applies daemon-persisted theme preset, interface style, and sidebar thread row
   density/metadata preferences live (including updates issued by agents via the
   theme_set MCP tool) and mirrors manual Settings clicks back to the daemon. */
(function (root) {
  "use strict";

  const LOCAL_STORAGE_KEY = "fw.uiTheme.v1";
  const STYLE_ELEMENT_ID = "fwUiThemeSidebarStyle";
  const PATCH_TIMEOUT_MS = 15000;
  const POLL_INTERVAL_MS = 3000;
  const IDLE_POLL_INTERVAL_MS = 60000;

  let v1RoutesPromise = null;
  function loadV1Routes() {
    if (!v1RoutesPromise) {
      v1RoutesPromise = import("./generated/v1-routes.js").then((mod) => mod.V1_ROUTES);
    }
    return v1RoutesPromise;
  }

  const THEME_PRESETS = Object.freeze([
    "obsidian",
    "alabaster",
    "midnight-neon",
    "forest-calm",
    "amber-terminal",
    "sakura-anime",
    "high-contrast",
    "xreal-hud"
  ]);
  const INTERFACE_STYLES = Object.freeze(["gallery", "instrument", "glass", "material"]);
  const SIDEBAR_DENSITIES = Object.freeze(["compact", "comfortable", "spacious"]);

  const DEFAULT_SIDEBAR_ROWS = Object.freeze({
    density: "comfortable",
    show_snippet: true,
    show_meta: true,
    show_badges: true,
    show_status_dot: true
  });

  const DEFAULT_STATE = Object.freeze({
    revision: 0,
    theme_preset: "obsidian",
    interface_style: "glass",
    sidebar_rows: DEFAULT_SIDEBAR_ROWS
  });

  const SIDEBAR_STYLE_CSS = [
    '[data-sidebar-density="compact"] .fw-chats-thread-item { padding: 5px 8px; gap: 2px; border-radius: 7px; }',
    '[data-sidebar-density="compact"] .fw-chats-thread-title { font-size: 12px; }',
    '[data-sidebar-density="compact"] .fw-chats-thread-snippet { font-size: 11px; }',
    '[data-sidebar-density="compact"] .fw-chats-thread-meta { font-size: 10px; }',
    '[data-sidebar-density="spacious"] .fw-chats-thread-item { padding: 12px 12px; gap: 6px; border-radius: 12px; }',
    '[data-sidebar-density="spacious"] .fw-chats-thread-title { font-size: 13.5px; }',
    '[data-sidebar-show-snippet="false"] .fw-chats-thread-snippet { display: none !important; }',
    '[data-sidebar-show-meta="false"] .fw-chats-thread-meta { display: none !important; }',
    '[data-sidebar-show-badges="false"] .fw-chats-thread-item .fw-chats-thread-row1 .tag { display: none !important; }',
    '[data-sidebar-show-status-dot="false"] .fw-chats-thread-item .fw-chats-thread-row1 .led { display: none !important; }'
  ].join("\n");

  function normalizeSidebarRows(raw) {
    const src = raw && typeof raw === "object" ? raw : {};
    return {
      density: SIDEBAR_DENSITIES.includes(src.density)
        ? src.density
        : DEFAULT_SIDEBAR_ROWS.density,
      show_snippet: typeof src.show_snippet === "boolean"
        ? src.show_snippet
        : DEFAULT_SIDEBAR_ROWS.show_snippet,
      show_meta: typeof src.show_meta === "boolean"
        ? src.show_meta
        : DEFAULT_SIDEBAR_ROWS.show_meta,
      show_badges: typeof src.show_badges === "boolean"
        ? src.show_badges
        : DEFAULT_SIDEBAR_ROWS.show_badges,
      show_status_dot: typeof src.show_status_dot === "boolean"
        ? src.show_status_dot
        : DEFAULT_SIDEBAR_ROWS.show_status_dot
    };
  }

  function themeRevision(raw) {
    return Number.isFinite(raw?.revision) ? raw.revision : 0;
  }

  function normalizeThemeState(raw) {
    const src = raw && typeof raw === "object" ? raw : {};
    return {
      revision: themeRevision(src),
      updated_at: typeof src.updated_at === "string" ? src.updated_at : null,
      theme_preset: THEME_PRESETS.includes(src.theme_preset)
        ? src.theme_preset
        : DEFAULT_STATE.theme_preset,
      interface_style: INTERFACE_STYLES.includes(src.interface_style)
        ? src.interface_style
        : DEFAULT_STATE.interface_style,
      sidebar_rows: normalizeSidebarRows(src.sidebar_rows)
    };
  }

  function stateSignature(state) {
    return JSON.stringify({
      theme_preset: state.theme_preset,
      interface_style: state.interface_style,
      sidebar_rows: state.sidebar_rows
    });
  }

  function ensureSidebarStyle(doc) {
    if (!doc || typeof doc.getElementById !== "function" || !doc.head) return;
    if (doc.getElementById(STYLE_ELEMENT_ID)) return;
    const style = doc.createElement("style");
    style.id = STYLE_ELEMENT_ID;
    style.textContent = SIDEBAR_STYLE_CSS;
    doc.head.appendChild(style);
  }

  function applySidebarRows(rows, doc) {
    const el = doc && doc.documentElement;
    if (!el || typeof el.setAttribute !== "function") return;
    const norm = normalizeSidebarRows(rows);
    el.setAttribute("data-sidebar-density", norm.density);
    el.setAttribute("data-sidebar-show-snippet", String(norm.show_snippet));
    el.setAttribute("data-sidebar-show-meta", String(norm.show_meta));
    el.setAttribute("data-sidebar-show-badges", String(norm.show_badges));
    el.setAttribute("data-sidebar-show-status-dot", String(norm.show_status_dot));
  }

  function applyThemeState(raw, opts) {
    const o = opts || {};
    const win = o.window || (typeof window !== "undefined" ? window : null);
    const doc = o.document || (win && win.document) || null;
    const storage = o.storage !== undefined ? o.storage : (win && win.localStorage) || null;
    const state = normalizeThemeState(raw);

    ensureSidebarStyle(doc);

    if (win && typeof win.__fwApplyTheme === "function") {
      const applyOpts = { skipUndo: true, skipSave: false };
      if (raw && typeof raw === "object" && raw.tokens && typeof raw.tokens === "object") {
        applyOpts.daemonTokens = raw.tokens;
      }
      win.__fwApplyTheme(state.theme_preset, applyOpts);
    } else if (doc && doc.documentElement) {
      const baseMode = state.theme_preset === "alabaster"
        ? "light"
        : (state.theme_preset === "high-contrast" || state.theme_preset === "xreal-hud")
          ? "high-contrast"
          : "dark";
      doc.documentElement.setAttribute("data-theme", baseMode);
      doc.documentElement.setAttribute("data-theme-id", state.theme_preset);
    }

    if (win && typeof win.__fwApplyDesignTheme === "function") {
      win.__fwApplyDesignTheme(state.interface_style, true);
    }
    // Older picker hooks may only set one attribute.
    const root = doc && doc.documentElement;
    if (root) {
      for (const attr of ["data-design-theme", "data-interface-style"]) {
        if (root.getAttribute?.(attr) !== state.interface_style) {
          root.setAttribute(attr, state.interface_style);
        }
      }
    }

    applySidebarRows(state.sidebar_rows, doc);

    if (storage && typeof storage.setItem === "function") {
      try {
        storage.setItem(LOCAL_STORAGE_KEY, JSON.stringify(state));
      } catch (_) {}
    }
    return state;
  }

  function createUiThemeController(opts) {
    const o = opts || {};
    const win = o.window || (typeof window !== "undefined" ? window : null);
    const doc = o.document || (win && win.document) || null;
    const storage = o.storage !== undefined ? o.storage : (win && win.localStorage) || null;
    const fetchFn = o.fetch || (win && typeof win.fetch === "function" ? win.fetch.bind(win) : null);
    const endpoint = o.endpoint || null;
    const pollMs = typeof o.pollIntervalMs === "number" ? o.pollIntervalMs : POLL_INTERVAL_MS;

    let initialized = false;
    let lastRevision = -1;
    let lastSig = "";
    let timerHandle = null;
    let inFlight = false;
    // Each choice supersedes earlier reads and writes, even while their JSON is still loading.
    let writeGeneration = 0;

    function superseded(generation, data) {
      return generation !== writeGeneration || themeRevision(data) < lastRevision;
    }

    function hydrateLocalSidebar() {
      ensureSidebarStyle(doc);
      if (!storage || typeof storage.getItem !== "function") return null;
      try {
        const raw = storage.getItem(LOCAL_STORAGE_KEY);
        if (!raw) return null;
        const parsed = normalizeThemeState(JSON.parse(raw));
        applySidebarRows(parsed.sidebar_rows, doc);
        return parsed;
      } catch (_) {
        return null;
      }
    }

    const demoActive = () => Boolean(win && (win.fwDemoActive?.() || win.FW_DEMO));

    async function syncFromDaemon(syncOpts) {
      if (!fetchFn || inFlight || demoActive()) return { ok: false, skipped: true };
      const force = Boolean(syncOpts && syncOpts.force);
      const generation = writeGeneration;
      inFlight = true;
      try {
        const url = endpoint || (await loadV1Routes()).getUiTheme;
        const res = await fetchFn(url, {
          method: "GET",
          cache: "no-store",
          credentials: "same-origin"
        });
        if (!res || !res.ok) return { ok: false, status: res ? res.status : 0 };
        const data = await res.json();
        if (superseded(generation, data)) return { ok: true, applied: false };
        const state = normalizeThemeState(data);
        const sig = stateSignature(state);
        // A slow reply must not revert a newer state that was applied while it was in flight.
        if (state.revision < lastRevision) return { ok: true, applied: false, state };
        const shouldApply = force
          || (state.revision > 0 && (!initialized || state.revision > lastRevision || sig !== lastSig));
        initialized = true;
        lastRevision = Math.max(lastRevision, state.revision);
        if (shouldApply) {
          applyThemeState(state, { window: win, document: doc, storage });
          lastSig = sig;
          return { ok: true, applied: true, state };
        }
        if (!lastSig) lastSig = sig;
        return { ok: true, applied: false, state };
      } catch (_) {
        return { ok: false, error: "fetch_failed" };
      } finally {
        inFlight = false;
      }
    }

    // PATCHes run one at a time so the daemon receives them in click order.
    let patchQueue = Promise.resolve();

    function patchDaemon(patch) {
      if (demoActive()) return Promise.resolve({ ok: false, skipped: true });
      if (!fetchFn || !patch || typeof patch !== "object") {
        return Promise.resolve({ ok: false, error: "invalid_patch" });
      }
      const generation = ++writeGeneration;
      // sendPatch never rejects, so one failed write cannot block the next.
      patchQueue = patchQueue.then(() => sendPatch(patch, generation));
      return patchQueue;
    }

    async function sendPatch(patch, generation) {
      let timer;
      try {
        const controller = new AbortController();
        const deadline = new Promise((_, reject) => {
          timer = setTimeout(() => {
            controller.abort();
            reject(new Error("patch_timeout"));
          }, PATCH_TIMEOUT_MS);
        });
        const url = endpoint || (await Promise.race([(o.loadRoutes || loadV1Routes)(), deadline])).patchUiTheme;
        const res = await Promise.race([fetchFn(url, {
          method: "PATCH",
          cache: "no-store",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(patch),
          signal: controller.signal
        }), deadline]);
        if (!res || !res.ok) return { ok: false, status: res ? res.status : 0 };
        const data = await Promise.race([res.json(), deadline]);
        if (superseded(generation, data)) return { ok: true, applied: false };
        const state = applyThemeState(data, { window: win, document: doc, storage });
        initialized = true;
        lastRevision = Math.max(lastRevision, state.revision);
        lastSig = stateSignature(state);
        return { ok: true, state };
      } catch (_) {
        return { ok: false, error: "patch_failed" };
      } finally {
        clearTimeout(timer);
      }
    }

    function bindUiControls() {
      if (!doc || typeof doc.addEventListener !== "function") return;
      doc.addEventListener("click", (event) => {
        if (demoActive()) return;
        const target = event && event.target;
        if (!target || typeof target.closest !== "function") return;
        const themeBtn = target.closest("[data-set-theme]");
        if (themeBtn) {
          const preset = themeBtn.getAttribute("data-set-theme");
          if (THEME_PRESETS.includes(preset)) {
            patchDaemon({ theme_preset: preset });
          }
          return;
        }
        const styleBtn = target.closest("[data-design-theme-pick]");
        if (styleBtn) {
          const style = styleBtn.getAttribute("data-design-theme-pick");
          if (INTERFACE_STYLES.includes(style)) {
            patchDaemon({ interface_style: style });
          }
        }
        // Capture phase: the design-style buttons stop propagation in their own handler.
      }, true);
    }

    function start() {
      hydrateLocalSidebar();
      if (demoActive()) return;
      bindUiControls();
      syncFromDaemon();
      // The page declares the scheduler as a script-scope const, not a window property.
      const schedule = win?.fwVisibleInterval
        || (win && typeof fwVisibleInterval === "function" ? fwVisibleInterval : null); // eslint-disable-line no-undef
      if (schedule) {
        timerHandle = schedule(() => { syncFromDaemon(); }, pollMs, IDLE_POLL_INTERVAL_MS);
      } else if (typeof setInterval === "function") {
        timerHandle = setInterval(() => { syncFromDaemon(); }, pollMs);
      }
    }

    function stop() {
      if (!timerHandle) return;
      const cancel = win?.fwStopInterval
        || (win && typeof fwStopInterval === "function" ? fwStopInterval : null); // eslint-disable-line no-undef
      if (cancel) {
        cancel(timerHandle);
      } else if (typeof clearInterval === "function") {
        clearInterval(timerHandle);
      }
      timerHandle = null;
    }

    return {
      hydrateLocalSidebar,
      syncFromDaemon,
      patchDaemon,
      start,
      stop,
      getLastRevision: () => lastRevision
    };
  }

  const api = {
    LOCAL_STORAGE_KEY,
    STYLE_ELEMENT_ID,
    THEME_PRESETS,
    INTERFACE_STYLES,
    SIDEBAR_DENSITIES,
    DEFAULT_SIDEBAR_ROWS,
    DEFAULT_STATE,
    normalizeSidebarRows,
    normalizeThemeState,
    ensureSidebarStyle,
    applySidebarRows,
    applyThemeState,
    createUiThemeController
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
  if (root && typeof root === "object") {
    root.__fwUiThemeSync = api;
  }
  if (typeof window !== "undefined" && typeof document !== "undefined" && !window.__fwUiThemeSyncStarted) {
    window.__fwUiThemeSyncStarted = true;
    const controller = createUiThemeController({ window, document });
    window.__fwUiThemeController = controller;
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", () => controller.start(), { once: true });
    } else {
      controller.start();
    }
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
