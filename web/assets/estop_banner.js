/* Global ESTOP operator banner, controls, and fail-closed SSE status refresh.
 * Uses generated V1_ROUTES exclusively and renders all untrusted strings via DOM text. */
(function (root) {
  "use strict";

  const BANNER_ID = "fwEstopAlertBanner";
  const PANEL_ID = "fwEstopControlPanel";
  const MAX_REASON_CHARS = 240;
  const REQUEST_TIMEOUT_MS = 10_000;

  function cleanText(value) {
    if (typeof value !== "string") return null;
    const cleaned = value.replace(/[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]/g, "").trim();
    return cleaned ? cleaned.slice(0, MAX_REASON_CHARS) : null;
  }

  function resumable(stop) {
    return stop.active === true && !stop.corrupt && !stop.unconfirmed && !stop.stale &&
      stop.canControl === true && !!stop.activated_at?.trim() && !!stop.activated_by?.trim();
  }

  function errorLabel(data, status) {
    if (data && typeof data === "object") {
      if (typeof data.error === "string") return data.error;
      if (data.error && typeof data.error === "object") {
        const parts = [data.error.code, data.error.message].filter(Boolean);
        if (parts.length) return parts.join(": ");
      }
    }
    return status ? "HTTP " + status : "network_error";
  }

  async function requestJson(fetchFn, method, url, body, extra) {
    const options = { method, credentials: "same-origin", redirect: "error", cache: "no-store", ...extra };
    if (body !== undefined) {
      options.headers = { "Content-Type": "application/json" };
      options.body = JSON.stringify(body);
    }
    try {
      return await root.fwTimedRequest(REQUEST_TIMEOUT_MS, async signal => {
        const response = await fetchFn(url, { ...options, signal });
        let data = null;
        try { data = await response.json(); } catch (_) {}
        if (!response.ok || !data || typeof data !== "object") {
          return { ok: false, status: response.status, data, error: errorLabel(data, response.status) };
        }
        return { ok: true, status: response.status, data, error: null };
      });
    } catch (err) {
      return { ok: false, status: 0, data: null, error: (err && err.message) || "network_error" };
    }
  }

  function createController(options) {
    const cfg = options || {};
    const routes = cfg.routes || {};
    const fetchFn = cfg.fetch || (typeof root.fwPrivateFetch === "function"
      ? root.fwPrivateFetch.bind(root)
      : (typeof root.fetch === "function" ? root.fetch.bind(root) : null));
    const listeners = new Set();
    if (typeof cfg.onUpdate === "function") listeners.add(cfg.onUpdate);

    const state = {
      active: null,
      corrupt: false,
      reason: null,
      activated_at: null,
      activated_by: null,
      scope: "global",
      unconfirmed: false,
      canControl: null,
      busy: false,
      stale: false,
      error: null,
    };

    let inFlight = null;
    let refetchQueued = false;
    let retryAt = 0;
    let retryDelay = 0;
    // A clear reading can arrive while the banner stays paused pending confirmation.
    let lastReportedActive = null;
    // Monotonic sequence incremented on every SSE ESTOP transition or operator
    // mutation so an older in-flight GET can never overwrite newer state.
    let stateSeq = 0;
    // A rejected mutation stays visible across its own reconciliation GET.
    let mutationError = null;

    const snapshot = () => Object.assign({}, state);
    const emit = () => {
      const snap = snapshot();
      for (const fn of listeners) {
        try { fn(snap); } catch (_) {}
      }
    };

    function applyEstopStatus(data, confirmed) {
      state.active = data.active === true;
      lastReportedActive = state.active;
      state.corrupt = data.corrupt === true;
      state.reason = cleanText(data.reason);
      state.activated_at = typeof data.activated_at === "string" ? data.activated_at : null;
      state.activated_by = typeof data.activated_by === "string" ? data.activated_by : null;
      state.scope = typeof data.scope === "string" ? data.scope : "global";
      state.stale = false;
      retryAt = retryDelay = 0;
      state.error = mutationError;
      if (confirmed) state.unconfirmed = false;
    }

    function markStale(error, status) {
      state.stale = true;
      if (status === 0) state.unconfirmed = true;
      state.error = mutationError || error || "invalid_status_response";
      // Allow the first heartbeat immediately. Only repeated failures back off.
      retryAt = Date.now() + retryDelay;
      retryDelay = Math.min(30_000, retryDelay ? retryDelay * 2 : 1000);
      emit();
    }

    async function fetchOnce() {
      const reqSeq = stateSeq;
      if (!fetchFn || !routes.getStatus) return markStale("routes_unavailable");
      let unauthorized = false;
      if (routes.getEstop) {
        const res = await requestJson(fetchFn, "GET", routes.getEstop);
        if (reqSeq !== stateSeq) return;
        if (res.ok && typeof res.data.active === "boolean") {
          state.canControl = true;
          applyEstopStatus(res.data, !refetchQueued);
          return emit();
        }
        unauthorized = res.status === 401 || res.status === 403;
        if (!unauthorized) return markStale(res.error, res.status);
      }
      // A rejected bearer must not shadow a valid session cookie.
      const statusRes = await requestJson(fetchFn, "GET", routes.getStatus, undefined, { omitBearer: unauthorized });
      if (reqSeq !== stateSeq) return;
      state.canControl = false;
      state.reason = state.activated_at = state.activated_by = null;
      if (!statusRes.ok || typeof statusRes.data?.estop?.active !== "boolean") {
        return markStale(statusRes.error, statusRes.status);
      }
      applyEstopStatus({ active: statusRes.data.estop.active }, !refetchQueued);
      emit();
    }

    function refresh(opts) {
      if (!opts?.preserveError) mutationError = null;
      if (inFlight) {
        refetchQueued = true;
        return inFlight;
      }
      inFlight = (async () => {
        try {
          do {
            refetchQueued = false;
            await fetchOnce();
          } while (refetchQueued);
        } finally {
          inFlight = null;
        }
        return snapshot();
      })();
      return inFlight;
    }

    function handleSseEvent(payload) {
      const snap = payload && typeof payload === "object" ? payload.snapshot : null;
      if (!snap || typeof snap !== "object") return false;
      const isMarker = snap.reason === "estop_changed";
      const hasFlag = typeof snap.estop?.active === "boolean";
      if (!isMarker && !hasFlag) return false;
      // A busy stream may never emit an idle heartbeat. Repeats share its retry guard.
      if (!isMarker && snap.estop.active === lastReportedActive) return handleHeartbeat();
      if (hasFlag) lastReportedActive = snap.estop.active;

      // Transitions and markers supersede earlier GETs. Only confirmation can release a pause.
      stateSeq += 1;
      if (snap.estop?.active === true) state.active = true;
      state.unconfirmed = true;
      emit();
      void refresh({ preserveError: true });
      return true;
    }

    function handleHeartbeat() {
      if ((state.stale || state.unconfirmed) && !inFlight && !state.busy && Date.now() >= retryAt) {
        void refresh({ preserveError: true });
        return true;
      }
      return false;
    }

    async function mutate(method, url, body) {
      if (!fetchFn || !url || state.busy) return snapshot();
      const opSeq = ++stateSeq;
      state.busy = true;
      state.error = mutationError = null;
      emit();
      let needRefresh = false;
      try {
        const res = await requestJson(fetchFn, method, url, body);
        if (res.ok && typeof res.data.active === "boolean") {
          state.canControl = true;
          if (stateSeq === opSeq) {
            stateSeq += 1;
            applyEstopStatus(res.data, true);
          }
          else needRefresh = true;
        } else {
          needRefresh = true;
          // A GET issued before this failure settled describes pre-mutation state.
          stateSeq += 1;
          const estopChanged = res.status === 409 && (res.data?.error?.code || res.data?.error) === "estop_changed";
          if (res.status === 0 || estopChanged || res.status >= 500 || (res.status >= 200 && res.status < 300)) {
            state.unconfirmed = true;
          }
          if (res.status === 401 || res.status === 403) state.canControl = false;
          state.error = mutationError = estopChanged
            ? "Stop changed. Review the latest stop before resuming."
            : (res.error || "invalid_status_response");
        }
      } finally {
        state.busy = false;
        emit();
        if (needRefresh) void refresh({ preserveError: true });
      }
      return snapshot();
    }

    function engage(reason) {
      const cleaned = cleanText(reason);
      return mutate("POST", routes.postEstop, cleaned ? { reason: cleaned } : {});
    }

    function clear(expected = snapshot()) {
      if (!resumable(expected) || !resumable(state) || expected.activated_at !== state.activated_at ||
          expected.activated_by !== state.activated_by) {
        state.error = mutationError = "Stop changed or unavailable. Refresh and review before resuming.";
        emit();
        return Promise.resolve(snapshot());
      }
      const { activated_at, activated_by } = expected;
      const sep = routes.deleteEstop.includes("?") ? "&" : "?";
      const url = `${routes.deleteEstop}${sep}activated_at=${encodeURIComponent(activated_at)}&activated_by=${encodeURIComponent(activated_by)}`;
      return mutate("DELETE", url);
    }

    return {
      refresh, handleSseEvent, handleHeartbeat, engage, clear, getState: snapshot,
      subscribe(fn) { listeners.add(fn); return () => listeners.delete(fn); },
    };
  }

  function makeEl(doc) {
    const shared = (root && root.fwDocElProps) || (typeof window !== "undefined" && window.fwDocElProps);
    if (typeof shared === "function") return (tag, props, children) => shared(doc, tag, props, children);
    return function el(tag, props, children) {
      const node = doc.createElement(tag);
      for (const [key, value] of Object.entries(props || {})) {
        if (key === "style" && typeof value === "string") {
          if (node.style && typeof node.style === "object") node.style.cssText = value;
          else node.setAttribute?.("style", value);
        } else if (value !== undefined) node[key] = value;
      }
      for (const child of children || []) if (child != null) node.append(child);
      return node;
    };
  }

  function mount(options) {
    const cfg = options || {};
    const doc = cfg.document || (typeof document !== "undefined" ? document : null);
    if (!doc) return null;
    const el = makeEl(doc);
    const confirmFn = cfg.confirm || (msg => (typeof root.confirm === "function" ? root.confirm(msg) : false));
    const ctrl = cfg.controller || createController(cfg);

    doc.getElementById?.(BANNER_ID)?.remove?.();
    doc.getElementById?.(PANEL_ID)?.remove?.();

    const bannerText = el("button", {
      type: "button", id: "fwEstopBannerText", textContent: "",
      style: "flex:1 1 0;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;text-align:start;",
    });
    const slotButton = (id, label) => el("button", {
      id, type: "button", className: "mini-btn", hidden: true, textContent: label,
      style: "display:none;min-height:32px;padding:0 6px;white-space:nowrap;",
    });
    const bannerResumeBtn = slotButton("fwEstopBannerResumeBtn", "Resume work");
    const action = slotButton("fwStatusAction", "");
    const more = slotButton("fwStatusMore", "");
    more.setAttribute("aria-controls", "fwActiveAlerts");
    const banner = el("div", {
      id: BANNER_ID, hidden: true,
      style: "display:none;position:sticky;top:0;z-index:9999;flex-wrap:wrap;align-items:center;gap:4px;" +
        "box-sizing:border-box;height:36px;padding:0 8px;background:var(--fw-neutral-bg);color:var(--fw-neutral-text);" +
        "border-left:3px solid;",
    }, [bannerText, bannerResumeBtn, action, more]);
    banner.setAttribute("role", "alert");
    let slot;
    // Keep ESTOP independent of the optional pressure poller and script order.
    api.connectStatus = () => {
      if (!root.fwPressureBanner || slot) return;
      try {
        slot = root.fwPressureBanner.connect(doc, el, banner, bannerText, action, more);
      } catch (_) { /* Keep the standalone stop controls available. */ }
    };
    api.connectStatus();
    const hostLabel = cleanText(cfg.hostLabel) || cleanText(root.location?.host) || "this daemon";

    const statusTag = el("span", { id: "fwEstopStatusTag", className: "tag mono", textContent: "Checking…" });
    const detailEl = el("div", { id: "fwEstopDetail", className: "setting-desc", textContent: "Loading daemon ESTOP status…" });
    detailEl.setAttribute("role", "status");
    const reasonInput = el("input", {
      type: "text",
      id: "fwEstopReasonInput",
      className: "settings-input",
      placeholder: "Optional pause reason (e.g. maintenance)",
      maxLength: MAX_REASON_CHARS,
      style: "min-height:42px;flex:1;min-width:180px;",
    });
    const engageBtn = el("button", {
      type: "button",
      id: "fwEstopEngageBtn",
      className: "mini-btn sh-danger",
      textContent: "Engage ESTOP",
      style: "min-height:42px;padding:0 14px;",
    });
    const resumeBtn = el("button", {
      type: "button",
      id: "fwEstopResumeBtn",
      className: "mini-btn is-accent",
      textContent: "Resume work",
      style: "min-height:42px;padding:0 14px;",
    });
    const refreshBtn = el("button", {
      type: "button",
      id: "fwEstopRefreshBtn",
      className: "mini-btn",
      textContent: "Refresh",
      style: "min-height:42px;padding:0 12px;",
    });

    const panel = el("section", {
      id: PANEL_ID,
      className: "card",
      style: "margin-bottom:12px;padding:12px;",
    }, [
      el("div", { style: "display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;" }, [
        el("strong", { textContent: "Emergency stop (this daemon)" }),
        statusTag,
      ]),
      detailEl,
      el("div", { style: "display:flex;gap:8px;flex-wrap:wrap;margin-top:8px;" }, [
        reasonInput,
        engageBtn,
        resumeBtn,
        refreshBtn,
      ]),
    ]);

    let rendered;
    function render(s) {
      const key = JSON.stringify(s);
      if (key === rendered) return;
      const isPaused = s.active === true;
      let message = "";
      if (isPaused) {
        const parts = [s.corrupt
          ? "ESTOP active on " + hostLabel + " (sentinel corrupt or unreadable — fail-closed)."
          : "ESTOP active on " + hostLabel + " — new daemon work is paused. Other computers are unaffected."];
        if (s.reason && !s.corrupt) parts.push("Reason: " + s.reason);
        if (s.unconfirmed) parts.push("(Confirming status…)");
        message = parts.join(" ");
      }
      if (slot) slot.setEstop(message);
      else {
        bannerText.textContent = message;
        banner.hidden = !isPaused;
        banner.style.display = isPaused ? "flex" : "none";
      }
      bannerResumeBtn.hidden = !isPaused || s.canControl === false;
      bannerResumeBtn.style.display = bannerResumeBtn.hidden ? "none" : "inline-flex";
      bannerResumeBtn.disabled = s.busy || !resumable(s);

      if (s.active === true) {
        statusTag.textContent = s.corrupt ? "Active (Corrupt)" : (s.unconfirmed ? "Active (Confirming…)" : "Active");
      } else if (s.active === false) {
        statusTag.textContent = s.unconfirmed ? "Confirming…" : s.stale ? "Inactive (Stale)" : "Inactive";
      } else {
        statusTag.textContent = "Unavailable (?)";
      }

      if (s.error) {
        detailEl.textContent = "ESTOP status error: " + s.error;
      } else if (s.active === true) {
        const meta = [];
        if (s.reason) meta.push("Reason: " + s.reason);
        if (s.activated_by) meta.push("By: " + cleanText(s.activated_by));
        if (s.activated_at) meta.push("Since: " + s.activated_at);
        if (s.canControl === false) meta.push("Local API bearer required to resume.");
        detailEl.textContent = meta.length ? meta.join(" · ") : "New daemon work is paused.";
      } else if (s.active === false) {
        detailEl.textContent = s.canControl === false
          ? "Admission open. Local API bearer required to toggle ESTOP."
          : "Admission open. Engage ESTOP to pause new daemon work without stopping active runs.";
      } else {
        detailEl.textContent = "ESTOP status unavailable.";
      }

      const controlsLocked = s.busy || s.canControl === false;
      engageBtn.disabled = controlsLocked;
      resumeBtn.disabled = controlsLocked || !resumable(s);
      reasonInput.disabled = controlsLocked;
      refreshBtn.disabled = s.busy;
      rendered = key;
    }

    const doEngage = async () => {
      if (!(await confirmFn("Stop new work on the connected computer? Other computers are unaffected."))) return;
      await ctrl.engage(reasonInput.value);
    };
    const doClear = async () => {
      const stop = ctrl.getState();
      if (!resumable(stop) || !(await confirmFn("Resume new work on the connected computer?\nStopped by " +
          cleanText(stop.activated_by) + " at " + cleanText(stop.activated_at)))) return;
      await ctrl.clear(stop);
    };
    engageBtn.addEventListener("click", () => { void doEngage(); });
    resumeBtn.addEventListener("click", () => { void doClear(); });
    bannerResumeBtn.addEventListener("click", () => { void doClear(); });
    refreshBtn.addEventListener("click", () => { void ctrl.refresh(); });

    const bannerHost = cfg.bannerHost || doc.body;
    if (bannerHost && bannerHost.prepend) bannerHost.prepend(banner);
    else if (bannerHost && bannerHost.append) bannerHost.append(banner);

    const panelHost = cfg.container
      || (doc.getElementById && (doc.getElementById("fleetSafetyProSection") || doc.getElementById("fleet-safety")))
      || doc.body;
    if (panelHost && panelHost.prepend) panelHost.prepend(panel);
    else if (panelHost && panelHost.append) panelHost.append(panel);

    ctrl.subscribe(render);
    render(ctrl.getState());
    if (cfg.autoRefresh !== false) void ctrl.refresh();
    return { controller: ctrl, banner, panel, render };
  }

  const api = {
    BANNER_ID,
    PANEL_ID,
    createController,
    mount,
    activeController: null,
    handleSseEvent: payload => api.activeController?.handleSseEvent(payload) ?? false,
    handleHeartbeat: () => api.activeController?.handleHeartbeat() ?? false,
    refresh: opts => api.activeController?.refresh(opts) ?? Promise.resolve(null),
  };
  root.fwEstopBanner = api;

  async function autoInit() {
    if (root.fwDemoActive?.() || root.FW_DEMO || typeof document === "undefined" || typeof fetch !== "function") return;
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const mounted = mount({ routes: V1_ROUTES });
      if (mounted) {
        api.activeController = mounted.controller;
        if (root.__fwLastEstopEvent) {
          const pending = root.__fwLastEstopEvent;
          root.__fwLastEstopEvent = null;
          mounted.controller.handleSseEvent(pending);
        }
      }
    } catch (_) {}
  }

  if (typeof document !== "undefined" && !root.__fwEstopNoAutoInit) {
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", () => { void autoInit(); }, { once: true });
    } else {
      void autoInit();
    }
  }
})(globalThis);
