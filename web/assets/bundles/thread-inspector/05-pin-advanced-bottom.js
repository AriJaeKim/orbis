  // Dedicated Coach Loop sub-tab & lessons list in Fleet
  (function initFleetCoachLoopCard() {
    const COACH_MS_PER_SECOND = 1000;
    const COACH_POLL_INITIAL_DELAY_MS = 700;
    const COACH_POLL_INTERVAL_MS = 15000;
    const COACH_LESSONS_ROUTE = "/v1/coach/lessons";
    const isCount = (v) => Number.isSafeInteger(v) && v >= 0;
    const tag = document.getElementById("fwCoachModeTag");
    const led = document.getElementById("fwCoachLed");
    const run = document.getElementById("fwCoachRunTick");
    const result = document.getElementById("fwCoachTickResult");
    const summary = document.getElementById("fwCoachSummary");
    let hasCounts = false;
    let generation = 0, lastManualMs = null;
    function renderCoachGates(cl) {
      const gatesRow = document.getElementById("fwCoachGatesRow");
      if (!gatesRow) return;
      const pills = [];
      const addPill = (label, tone) => {
        const span = document.createElement("span");
        span.className = tone ? ("tag " + tone + " mono") : "tag mono";
        span.textContent = label;
        pills.push(span);
      };
      if (!cl || typeof cl !== "object") {
        addPill("mode: unknown", "");
        addPill("auto_tick: unknown", "");
        addPill("auto_refresh: unknown", "");
        addPill("lessons_store: unknown", "");
      } else {
        const modeVal = typeof cl.mode === "string" && cl.mode.trim() ? cl.mode.trim() : "unknown";
        addPill("mode: " + modeVal, cl.enabled === true && modeVal !== "off" && modeVal !== "unknown" ? "ok" : "");
        addPill(
          "auto_tick: " + (cl.tick_enabled === true ? "on" : cl.tick_enabled === false ? "off" : "unknown"),
          cl.tick_enabled === true ? "ok" : ""
        );
        addPill(
          "auto_refresh: " + (cl.refresh_enabled === true ? "on" : cl.refresh_enabled === false ? "off" : "unknown"),
          cl.refresh_enabled === true ? "ok" : ""
        );
        addPill(
          "lessons_store: " + (cl.lessons_available === true ? "ready" : cl.lessons_available === false ? "unavailable" : "unknown"),
          cl.lessons_available === true ? "ok" : cl.lessons_available === false ? "amber" : ""
        );
        if (cl.gates && typeof cl.gates === "object" && !Array.isArray(cl.gates)) {
          for (const [k, v] of Object.entries(cl.gates)) {
            if (v === true) addPill(k + ": ok", "ok");
            else if (v === false) addPill(k + ": off", "amber");
            else if (typeof v === "string" && v.trim()) addPill(k + ": " + v.trim(), v.trim() === "ok" ? "ok" : "");
            else addPill(k + ": unknown", "");
          }
        }
      }
      gatesRow.replaceChildren();
      pills.forEach((pill) => gatesRow.appendChild(pill));
    }
    function reconnecting() {
      if (summary) summary.textContent = "Ticker status unavailable. Reconnecting…";
      if (led) led.className = "led amber";
      if (tag) {
        tag.className = "tag mono amber";
        tag.textContent = hasCounts ? "Stale / Reconnecting" : "Reconnecting…";
      }
      renderCoachGates(null);
    }
    function makeEmptyNote(text) {
      const note = document.createElement("div");
      note.className = "live-empty-note";
      note.textContent = text;
      return note;
    }
    if (run) run.addEventListener("click", async () => {
      if (run.disabled) return;
      run.disabled = true;
      generation++;
      result.textContent = "Checking lessons…";
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 100_000); // Intake can run for 90 seconds.
      try {
        const r = await fetch("/v1/coach/tick", {
          method: "POST", credentials: "same-origin", headers: { "Content-Type": "application/json" },
          body: "{}", signal: controller.signal, redirect: "error"
        });
        void fetch(COACH_LESSONS_ROUTE, { credentials: "same-origin", cache: "no-store" }).catch(() => null);
        void fetch("/v1/prompt/history", { credentials: "same-origin", cache: "no-store" }).catch(() => null);
        const tick = await r.json().catch(() => null), err = tick?.error;
        const reason = err?.message || err?.code || (typeof err === "string" && err) || tick?.outcome || "Invalid response";
        result.textContent = r.ok && tick?.outcome === "success" && isCount(tick.pending_l2_count)
          ? "Refreshed · " + tick.pending_l2_count + " pending L2 approvals"
          : "Refresh failed (HTTP " + r.status + "): " + String(reason).slice(0, 512);
      } catch (err) {
        result.textContent = "Couldn’t confirm refresh: " + (controller.signal.aborted ? "request timed out" : err.message);
      } finally {
        if (timer && typeof clearTimeout === "function") clearTimeout(timer);
        try { await pollCoach(true); } finally { run.disabled = false; }
      }
    });
    // /live?refresh=1 rebuilds the lesson projection from the canonical store.
    // Keep the tick and lesson views together and never count a denied write.
    let refreshing = false;
    function refreshCoach() {
      fwPanelReadsInvalidate(COACH_LESSONS_ROUTE);
      return pollCoach(true);
    }
    async function afterWrite(request) {
      const response = await request;
      if (response.ok) await refreshCoach();
      return response;
    }
    const postLesson = (payload) => ({
      method: "POST", credentials: "same-origin", redirect: "error",
      headers: { "Content-Type": "application/json" }, body: JSON.stringify(payload || {})
    });
    window.fwCoachProposeLesson = payload => afterWrite(fetch("/v1/coach/lessons/propose", postLesson(payload)));
    window.fwCoachVerifyLesson = payload => afterWrite(fetch("/v1/coach/lessons/verify", postLesson(payload)));
    window.fwCoachRefreshLessons = refreshCoach;
    function refreshVisibleCoach() {
      if (document.hidden || refreshing) return;
      if (document.getElementById("tab-fleet")?.classList?.contains("is-active")
        && document.getElementById("fleet-coach")?.classList?.contains("is-active")) void refreshCoach();
    }
    window.fwOnReconnect?.(refreshVisibleCoach);
    window.addEventListener?.("focus", refreshVisibleCoach);
    window.addEventListener?.("fw-tab-change", refreshVisibleCoach);
    window.addEventListener?.("fw:live-connected", (event) => {
      const data = event.detail;
      if (data?.coach_loop && document.getElementById("fleet-coach")?.classList?.contains("is-active")) {
        void pollCoach(false, data);
      }
    });
    window.addEventListener?.("fw-coach-lessons-changed", refreshCoach);
    document.getElementById("fwCoachReload")?.addEventListener("click", refreshCoach);
    async function pollCoach(refresh = false, cached = window.liveData) {
      if (!refresh && (refreshing || run?.disabled)) return;
      refreshing = refresh;
      const request = ++generation;
      try {
        const generated = Date.parse(cached?.generated_at);
        const age = Date.now() - generated;
        const fresh = !refresh && cached?.coach_loop && generated >= lastManualMs && age >= 0 && age < COACH_POLL_INTERVAL_MS;
        if (refresh) fwPanelReadsInvalidate("/v1/live");
        const d = fresh ? cached : (await fwPanelRead(refresh ? "/v1/live?refresh=1" : "/v1/live")).data;
        const measured = Date.parse(d?.generated_at);
        if (request !== generation || (!refresh && lastManualMs !== null && !(measured >= lastManualMs))) return;
        const cl = d?.coach_loop;
        if (!cl) return reconnecting();
        window.__fwLastCoachLoop = cl;
        // An unavailable lesson store also sends empty arrays. Only the counts are authoritative.
        if (cl.lessons_available === false || ![cl.active_count, cl.approved_count, cl.pending_l2_count].every(isCount)) {
          return reconnecting();
        }
        if (refresh) lastManualMs = Number.isFinite(measured) ? measured : Date.now();
        hasCounts = true;
        const manual = cl.tick_source === "manual" || cl.tick_state === "manual";
        const active = !manual && cl.enabled && cl.closed_loop && cl.tick_state === "active" && cl.last_outcome === "success";
        const state = cl.last_outcome === "off" ? "TICKER OFF"
          : cl.tick_state === "stale" ? "STALE"
          : cl.tick_state === "manual" ? "MANUAL REFRESH"
          : active ? "CLOSED-LOOP · ON" : "IDLE";
        if (led) led.className = active ? "led ok" : "led amber";
        const ltag = document.getElementById("fwCoachLessonsTag");
        const pendHdr = document.getElementById("fwCoachPendingHdr");
        const pendList = document.getElementById("fwCoachPendingList");
        const lesHdr = document.getElementById("fwCoachLessonsHdr");
        const lesList = document.getElementById("fwCoachLessonsList");
        const pend = Array.isArray(cl.pending_l2) ? cl.pending_l2 : [];
        const les = Array.isArray(cl.lessons) ? cl.lessons : [];
        const { pending_l2_count: pendCount, active_count: l3Count, approved_count: l2Count } = cl;
        const liveCount = l3Count + l2Count;
        const liveText = l2Count > 0 ? (liveCount + " live (" + l3Count + " L3 + " + l2Count + " L2)") : String(liveCount);
        const outcomeText = typeof cl.last_outcome === "string" ? cl.last_outcome : "unknown";
        if (tag) {
          tag.textContent = state;
          tag.className = "tag mono " + (active ? "ok" : "amber");
        }
        if (ltag) ltag.textContent = cl.lessons_enabled ? ("Lessons · " + liveText) : "Lessons Off";
        renderCoachGates(cl);
        const automatic = active ? "Automatic tick & refresh active"
          : cl.mode === "off" ? "Coach mode is off"
          : cl.tick_enabled === false ? "Automatic ticks are disabled"
          : cl.refresh_enabled === false ? "Automatic refresh is disabled"
          : manual ? "No automatic intake recorded"
          : "Automatic tick & refresh unconfirmed";
        if (summary) summary.textContent = automatic
          + (manual ? " · Manual refresh: " : " · Last tick: ") + outcomeText + (cl.last_error ? " · " + cl.last_error : "")
          + (cl.last_success_at > 0 ? " · Last success: " + new Date(cl.last_success_at * COACH_MS_PER_SECOND).toLocaleString() : "");
        if (pendHdr) pendHdr.textContent = "Pending L2 Approvals (" + pendCount + ")";
        if (pendList) {
          pendList.replaceChildren();
          if (!pend.length) {
            pendList.appendChild(makeEmptyNote(pendCount + " pending L2 lessons awaiting approval."));
          } else {
            pend.forEach((it) => {
              const row = document.createElement("div");
              row.className = "switch-row";
              const info = document.createElement("div");
              info.style.minWidth = "0";
              info.style.flex = "1";
              const lbl = document.createElement("div");
              lbl.className = "switch-label";
              lbl.textContent = (it && (it.title || it.claim || it.id)) ? String(it.title || it.claim || it.id) : "Pending lesson";
              const subEl = document.createElement("div");
              subEl.className = "switch-sub mono";
              subEl.textContent = (it && (it.file || it.path)) ? String(it.file || it.path) : "";
              info.append(lbl, subEl);
              const badge = document.createElement("span");
              badge.className = "tag amber mono";
              badge.textContent = "L2 Pending";
              row.append(info, badge);
              pendList.appendChild(row);
            });
          }
        }
        if (lesHdr) lesHdr.textContent = l2Count > 0 ? ("Active Lessons · " + liveText) : ("Active Lessons (" + liveCount + ")");
        if (lesList) {
          lesList.replaceChildren();
          if (!les.length) {
            lesList.appendChild(makeEmptyNote(liveCount ? "Lesson details unavailable." : "No distilled lesson files yet — Coach Loop will populate lessons as runs complete."));
          } else {
            const openLessonDetail = (it) => {
              let dlg = document.getElementById("fwCoachLessonDialog");
              if (!dlg) {
                dlg = document.createElement("dialog");
                dlg.id = "fwCoachLessonDialog";
                dlg.className = "fws-dialog";
                dlg.addEventListener("click", (ev) => { if (ev.target === dlg) dlg.close(); });
                document.body.appendChild(dlg);
              }
              dlg.replaceChildren();
              const wrap = document.createElement("div");
              wrap.className = "fws-form";
              const hd = document.createElement("div");
              hd.className = "fws-dlg-head";
              const hdTitle = document.createElement("strong");
              hdTitle.className = "fws-dlg-title";
              hdTitle.textContent = (it.id || "Lesson") + " · " + (it.tier || "L3");
              const cbtn = document.createElement("button");
              cbtn.type = "button"; cbtn.className = "fws-btn"; cbtn.textContent = "Close";
              cbtn.addEventListener("click", () => dlg.close());
              hd.append(hdTitle, cbtn);
              wrap.appendChild(hd);
              const meta = document.createElement("div");
              meta.className = "fws-menu-meta mono";
              meta.textContent = "State: " + (it.state || "active") + " · Category: " + (it.category || "general") + (Array.isArray(it.nodes) && it.nodes.length ? (" · Scope: " +
                it.nodes.join(", ")) : "");
              wrap.appendChild(meta);
              const bodyEl = document.createElement("div");
              bodyEl.style.fontSize = "13.5px";
              bodyEl.style.lineHeight = "1.55";
              bodyEl.style.color = "var(--ink)";
              bodyEl.style.whiteSpace = "pre-wrap";
              bodyEl.textContent = it.claim || it.title || "";
              wrap.appendChild(bodyEl);
              if (it.note) {
                const noteEl = document.createElement("div");
                noteEl.className = "fws-menu-meta";
                noteEl.style.marginTop = "8px";
                noteEl.textContent = "Verification: " + it.note;
                wrap.appendChild(noteEl);
              }
              dlg.appendChild(wrap);
              try { dlg.showModal(); } catch (_) { dlg.open = true; }
            };
            les.forEach((it) => {
              const row = document.createElement("div");
              row.className = "switch-row";
              row.style.cursor = "pointer";
              const metaSub = (it.id || "") + (it.category ? (" · " + it.category) : "") + (Array.isArray(it.nodes) && it.nodes.length ? (" · " + it.nodes.join(", ")) : "");
              const info = document.createElement("div");
              info.style.minWidth = "0";
              info.style.flex = "1";
              const lbl = document.createElement("div");
              lbl.className = "switch-label";
              lbl.style.whiteSpace = "normal";
              lbl.style.lineHeight = "1.35";
              lbl.textContent = it.claim || it.title || it.id || "";
              const subEl = document.createElement("div");
              subEl.className = "switch-sub mono";
              subEl.textContent = metaSub;
              info.append(lbl, subEl);
              const tierTag = document.createElement("span");
              tierTag.className = "tag ok mono";
              tierTag.textContent = it.tier || "L3";
              row.append(info, tierTag);
              row.addEventListener("click", () => openLessonDetail(it));
              lesList.appendChild(row);
            });
          }
        }
      } catch (_) {
        if (request === generation) reconnecting();
      } finally {
        if (request === generation) refreshing = false;
      }
    }
    setTimeout(() => {
      if (!refreshing) return pollCoach(document.getElementById("fleet-coach")?.classList?.contains("is-active") === true);
    }, COACH_POLL_INITIAL_DELAY_MS);
    fwVisibleInterval(() => pollCoach(), COACH_POLL_INTERVAL_MS, 120000);
  })();

  // TogglePatch has no per-lever fields. Keep switches read-only (never mutate),
  // but hydrate live daemon capability state once /v1/live or /v1/toggles is loaded.
  (function initUsageEffLevers() {
    function syncUsageEffLevers(live, maxUsage) {
      const tag = document.getElementById("usageEffActiveTag");
      const buttons = Array.from(document.querySelectorAll("#usageEffLeversList [data-usage-lever]"));
      const hasLive = !!(live && typeof live === "object");
      if (!hasLive) {
        if (tag) { tag.textContent = "Unavailable"; tag.className = "tag mono"; }
        for (const button of buttons) {
          button.disabled = true;
          button.title = "Individual switches are unavailable on this daemon";
          button.setAttribute("aria-checked", "false");
        }
        return;
      }
      const mu = (maxUsage && typeof maxUsage === "object") ? maxUsage : (live.toggles && live.toggles.maximize_usage);
      const muEnabled = !!(mu && mu.enabled);
      const muMods = (mu && mu.modules) || {};
      const ragHealthy = !!(live.rag && live.rag.healthy === true);
      const hasVectors = ragHealthy && (
        Number(live.rag.vectors) > 0 ||
        (Array.isArray(live.rag.vector_collections) && live.rag.vector_collections.length > 0) ||
        (typeof live.rag.backend === "string" && live.rag.backend.length > 0)
      );
      const svcs = live.services || {};
      const localOffloadUp = !!(
        (svcs.bonsai && svcs.bonsai.up === true) ||
        (svcs.qwen4_local && svcs.qwen4_local.up === true) ||
        (live.colab && live.colab.ok === true) ||
        (live.providers && live.providers.colab && live.providers.colab.ok === true) ||
        (muEnabled && muMods.spillover)
      );
      const boundedWorkers = !!(
        live.gate_queue &&
        live.gate_queue.available !== false &&
        !(live.toggles && live.toggles.gate_queue_enabled === false)
      );
      const statusMap = {
        symbol_rag: ragHealthy,
        local_embeddings: hasVectors,
        review_packets: !!(muEnabled && muMods.cacheBatch),
        local_offload: localOffloadUp,
        step_down_pacing: !!(muEnabled && muMods.glidePath),
        bounded_workers: boundedWorkers
      };
      let activeCount = 0;
      for (const button of buttons) {
        const key = button.getAttribute("data-usage-lever") || "";
        const active = !!statusMap[key];
        if (active) activeCount++;
        button.disabled = true;
        button.setAttribute("aria-checked", String(active));
        button.title = active
          ? "Read-only live daemon status: active (managed by daemon / Maximize Token Mode)"
          : "Read-only live daemon status: inactive (managed by daemon / Maximize Token Mode)";
      }
      if (tag) {
        tag.textContent = activeCount + "/" + buttons.length + " Active";
        tag.className = "tag " + (activeCount > 0 ? "ok " : "") + "mono";
      }
    }
    window.syncUsageEffLevers = syncUsageEffLevers;
    syncUsageEffLevers(window.liveData, typeof state !== "undefined" ? state.maximizeUsage : null);
  })();

  // Place the disclosure in the flex column so it shares the available height with chat.
  const pinAdvancedBottom = () => {
    const adv = document.getElementById("newAdvancedOverview");
    const column = document.querySelector("#tab-overview .fw-chats-main");
    if (adv && column && adv.parentElement !== column) column.append(adv);
  };
  pinAdvancedBottom();
  setTimeout(pinAdvancedBottom, 350);
  setTimeout(pinAdvancedBottom, 1200);

  // Drawer gestures already own the embedded inspectors.
  if (puDlg?.tagName === "DIALOG") attachSheetFlickDismiss(puDlg, puBody);
  attachSheetFlickDismiss(document.getElementById("fwThreadInspectorDialog"), body);
  attachSheetFlickDismiss(document.getElementById("fwSafetyBuilderDialog"), document.getElementById("fwSafetyBuilderBody"));

  // Unified Edit & Remove CRUD Bottom Sheet for Guardrails, Schedules, Skills, Services, Stores (Opus IA)
  const CRUD_STORE_KEY = "fw_registry_crud_v1";
  function loadCrudStore() {
    try { return JSON.parse(localStorage.getItem(CRUD_STORE_KEY) || "{}") || {}; } catch (_) { return {}; }
  }
  function saveCrudStore(st) {
    try { localStorage.setItem(CRUD_STORE_KEY, JSON.stringify(st)); } catch (_) {}
  }
  let crudDlg = document.getElementById("fwCrudSheetDialog");
  if (!crudDlg) {
    crudDlg = document.createElement("dialog");
    crudDlg.id = "fwCrudSheetDialog";
    crudDlg.className = "fw-ti-dialog";
    crudDlg.style.cssText = "background:var(--bg-shell);color:var(--ink);border:1px solid var(--line-strong);border-radius:18px;padding:0;overflow:hidden;" +
      "box-shadow:0 24px 64px rgba(0,0,0,0.45);backdrop-filter:var(--fw-touch-filter, blur(22px));" +
      "-webkit-backdrop-filter:var(--fw-touch-filter, blur(22px));max-width:min(520px,92vw);width:92vw;";
    crudDlg.innerHTML = '<div class="fw-ti-head" style="background:var(--bg-raised);color:var(--ink);border-bottom:1px solid var(--line);padding:14px ' +
      '16px;"><div class="fw-ti-title-wrap"><span class="led accent"></span><strong id="fwCrudTitle" style="color:var(--ink);">Edit Item</strong>' +
        '<span class="tag mono" id="fwCrudKindTag">Guardrail</span></div><button type="button" class="mini-btn" id="fwCrudClose">Close</button></div>' +
          '<div class="fw-ti-body" id="fwCrudBody" style="background:var(--bg-shell);color:var(--ink);padding:16px;"></div>';
    document.body.appendChild(crudDlg);
    crudDlg.querySelector("#fwCrudClose").addEventListener("click", () => crudDlg.close());
    crudDlg.addEventListener("click", (e) => { if (e.target === crudDlg) crudDlg.close(); });
    attachSheetFlickDismiss(crudDlg, crudDlg.querySelector("#fwCrudBody"));
  }
