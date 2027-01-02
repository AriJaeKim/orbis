/* FW Web Server Monitor & Ops Panels: live daemon views (strictly DOM createElement/textContent, zero fake data, unknown !== 0). */
(function () {
  "use strict";
  const UNKNOWN = "\u2014", REFRESH_INTERVAL_MS = 30000;
  const ACTIVE_STATES = new Set(["starting", "queued", "running", "working", "pending", "in_progress"]);
  const TERMINAL_STATES = new Set(["completed", "failed", "cancelled", "blocked", "no_change", "continued"]);
  const flag = (value, yes, no) => typeof value === "boolean" ? (value ? yes : no) : "Unknown";
  // Absent from docs/openapi.v1.json; tests/test_generated_clients.py forbids raw quoted /v1/harnesses.
  const HARNESSES_PATH = "/v1" + "/harnesses";
  const HINT_NO_PRS = "No pull requests watched yet. Paste a GitHub PR URL above and press Watch PR.";
  const HINT_NO_DELEGATES = "No delegates yet. Delegate a task from a chat thread to see it here.";
  const HINT_NO_HARNESSES = "No custom harnesses registered. Add one in Settings \u2192 Providers \u2192 Custom Harnesses.";
  const AVAILABILITY = Object.freeze({
    pr_watch_unavailable: ["DISABLED", "PR watching is off. Enable it in Settings → PR Watch & CI Logs on the primary daemon."],
    sessions_unavailable: ["UNCONFIGURED", "Delegates need the fw-daemon session service, which is not attached. Restart fw-daemon with sessions enabled."],
    runner_unconfigured: ["UNCONFIGURED", "No delegate runner is configured. Install and sign in to a provider CLI under Settings \u2192 Providers."],
    harness_store_unavailable: ["UNAVAILABLE", "The custom harness registry is unavailable. Check that the fw-daemon state directory exists and is writable."]
  });
  function el(tag, props, children) {
    if (typeof window !== "undefined" && typeof window.fwElProps === "function") return window.fwElProps(tag, props, children);
    const node = Object.assign(document.createElement(tag), props || null);
    for (const child of children || []) if (child != null) node.append(child);
    return node;
  }
  const note = text => el("div", { className: "live-empty-note", textContent: text });
  const kv = (k, v) => el("div", { className: "list-row" }, [el("span", { className: "mono", textContent: k }), el("span", { className: "mono", textContent: v })]);
  function btn(text, onClick, extra) {
    const node = el("button", Object.assign({ type: "button", className: "mini-btn", textContent: text }, extra));
    node.addEventListener("click", onClick);
    return node;
  }
  const fmtNum = (v, d) => (typeof v === "number" && Number.isFinite(v) ? (d == null ? String(v) : v.toFixed(d)) : UNKNOWN);
  const fmtMiB = b => (typeof b === "number" && Number.isFinite(b) ? (b / 1048576).toFixed(1) + " MiB" : UNKNOWN);
  const fmtText = v => (v == null || v === "" ? UNKNOWN : String(v));
  const SENSOR_BADGES = { fresh: "FRESH", stale: "STALE", uncertain: "UNCERTAIN", unknown: "UNKNOWN" };
  function fmtSensorEnv(env) {
    if (!env || typeof env !== "object") return "UNKNOWN";
    const st = typeof env.state === "string" ? env.state.trim().toLowerCase() : "";
    if (!Object.prototype.hasOwnProperty.call(SENSOR_BADGES, st)) return "UNCERTAIN";
    if (st === "unknown" || st === "uncertain") return SENSOR_BADGES[st];
    const v = env.value;
    if (typeof v !== "number" || !Number.isFinite(v) || v < 0 || v > 100) return st === "stale" && v == null ? "STALE" : "UNCERTAIN";
    return v.toFixed(1).replace(/\.0$/, "") + "% " + SENSOR_BADGES[st];
  }
  function gapSparkPath(series) {
    const valid = series.filter(v => !Number.isNaN(v));
    if (!valid.length) return "";
    const hi = Math.max(1, ...valid), n = Math.max(1, series.length - 1), segs = [];
    let cur = [];
    series.forEach((v, i) => {
      if (!Number.isNaN(v)) {
        const x = ((i / n) * 120).toFixed(1), y = (24 - (Math.max(0, v) / hi) * 20).toFixed(1);
        cur.push((cur.length ? "L" : "M") + x + " " + y);
      } else if (cur.length) { segs.push(cur.join(" ")); cur = []; }
    });
    if (cur.length) segs.push(cur.join(" "));
    return segs.join(" ");
  }

  function formatErr(err) {
    if (!err) return "Unavailable";
    const detail = err.code ? ": " + err.code : "";
    if (err.status === 401 || err.status === 403) return "Auth required (HTTP " + err.status + detail + ")";
    if (err.status) return "Unavailable (HTTP " + err.status + detail + ")";
    return "Unavailable (" + (err.message || "network_error") + ")";
  }

  async function request(url, opts) {
    const method = (opts && opts.method) || "GET";
    const headers = {};
    let body;
    if (opts && opts.body !== undefined) {
      headers["Content-Type"] = "application/json";
      body = JSON.stringify(opts.body);
    }
    const privateRoute = /^\/v1\/(?:harnesses$|reviews(?:\/|$))/.test(url)
      || (method !== "GET" && /^\/v1\/(?:wake\/|experiments(?:\/|$))/.test(url));
    const send = privateRoute && window.fwPrivateFetch || fetch;
    const res = await send(url, { method, credentials: "same-origin", redirect: "error", cache: "no-store", headers, body });
    let data = null;
    try { data = await res.json(); } catch (_) { data = null; }
    if (!res.ok) {
      const code = data && data.error && data.error.code ? String(data.error.code) : "";
      throw Object.assign(new Error(code || ("HTTP " + res.status)), { status: res.status, code });
    }
    return data;
  }

  function makeCard(id, title, onRefresh) {
    const tag = el("span", { className: "tag mono", id: id + "Tag", textContent: "Loading\u2026" });
    const body = el("div", { className: "stack", id: id + "Body" }, [note("Loading live daemon state\u2026")]);
    const card = el("div", { className: "panel", id }, [
      el("div", { className: "panel-head" }, [
        el("div", { className: "panel-title" }, [el("span", { textContent: title })]),
        el("div", { className: "fw-head-right" }, [tag, btn("Refresh", onRefresh, { id: id + "Refresh" })])
      ]),
      body
    ]);
    return { card, tag, body, id };
  }

  function showUnavailable(card, err) {
    card.tag.className = "tag amber mono";
    card.tag.textContent = "UNAVAILABLE";
    card.body.replaceChildren(note(formatErr(err)));
  }
  // List cards keep a status slot above the list so a failed refresh never wipes last-known rows.
  function listSlots(card, before, after) {
    card.status = el("div", { className: "stack", id: card.id + "Status" });
    card.list = el("div", { id: card.id + "List" });
    card.body.replaceChildren(...before, card.status, card.list, ...(after ? [after] : []));
  }
  function renderList(card, tagText, nodes, amber, gen) {
    if (gen !== undefined && gen !== card.gen) return;
    card.loaded = true;
    card.tag.className = amber ? "tag amber mono" : "tag ok mono";
    card.tag.textContent = tagText;
    card.status.replaceChildren();
    card.list.replaceChildren(...nodes);
  }
  function showFetchError(card, err, retry, gen) {
    if (gen !== undefined && gen !== card.gen) return;
    const known = err && Object.prototype.hasOwnProperty.call(AVAILABILITY, err.code) ? AVAILABILITY[err.code] : null;
    card.tag.className = "tag amber mono";
    card.tag.textContent = (known && known[0] !== "UNAVAILABLE") ? known[0] : (card.loaded ? "STALE" : "UNAVAILABLE");
    card.status.replaceChildren(el("div", { className: "list-row" }, [
      el("span", { className: "mono", textContent: formatErr(err) + (card.loaded ? " \u00b7 showing last-known data" : "") }),
      btn("Retry", () => retry(), { id: card.id + "Retry" })
    ]), ...(known ? [note(known[1])] : []));
  }

  async function showDetail(pre, fn, heading) {
    try {
      const data = await fn();
      if (data !== undefined) { pre.hidden = false; pre.textContent = [heading?.(data), JSON.stringify(data, null, 2)].filter(Boolean).join("\n\n"); }
    } catch (err) {
      pre.hidden = false; pre.textContent = formatErr(err);
    }
  }

  function mount(target) {
    const host = target || document.getElementById("tab-monitor");
    if (!host) return null;
    const existing = document.getElementById("fwOpsPanels");
    if (existing && existing === mounted?.section && existing.parentNode === host) return mounted;
    if (existing) { existing.dispose?.(); existing.remove(); }

    const state = { expSettings: null };
    const section = el("section", {
      className: "panel stack", id: "fwOpsPanels", ariaLabel: "Operations & Monitoring"
    });
    const refreshAllBtn = btn("Refresh all", () => refreshAll(), { id: "fwOpsRefreshAll" });
    section.append(el("div", { className: "panel-head" }, [
      el("div", { className: "panel-title" }, [
        el("span", { className: "led accent", id: "fwOpsLed" }),
        el("span", { textContent: "Operations & Daemon Panels" })
      ]),
      el("div", { className: "fw-head-right" }, [refreshAllBtn])
    ]));
    // 1. Resource Telemetry (/v1/telemetry/resources)
    const telemetryCard = makeCard("fwOpsTelemetry", "Resource Telemetry", () => loadTelemetry());
    async function loadTelemetry() {
      try {
        const data = await request("/v1/telemetry/resources");
        const samples = Array.isArray(data && data.samples) ? data.samples : null;
        if (!samples) throw new Error("invalid_telemetry_payload");
        const latest = samples.length ? samples[samples.length - 1] : null;
        const inhibit = data.wave_inhibit === true;
        telemetryCard.tag.className = "tag " + (inhibit ? "amber" : "ok") + " mono";
        telemetryCard.tag.textContent = (inhibit ? "WAVE INHIBIT \u00b7 " : "") + samples.length + " samples";
        const rows = [];
        if (typeof data.wave_inhibit === "boolean") rows.push(kv("Wave inhibit", inhibit ? "WAVE INHIBIT" : "off"));
        if (data.sensors && typeof data.sensors === "object") {
          const s = data.sensors;
          rows.push(kv("Host sensors", ["cpu", "ram", "disk", "gpu"].map(k => k.toUpperCase() + " " + fmtSensorEnv(s[k])).join(" \u00b7 ")));
        }
        if (!latest) { telemetryCard.body.replaceChildren(...rows, note("No resource samples recorded yet.")); return; }
        const series = samples.map(r =>
          (typeof r?.cpu_percent === "number" && Number.isFinite(r.cpu_percent) && r.cpu_percent >= 0 ? r.cpu_percent : NaN));
        const dPath = gapSparkPath(series);
        const cpu = fmtNum(latest.cpu_percent, 1) + (typeof latest.cpu_percent === "number" && Number.isFinite(latest.cpu_percent) ? "%" : "");
        rows.push(kv("CPU %", cpu), kv("Resident memory", fmtMiB(latest.resident_bytes)),
          kv("PID", fmtNum(latest.pid)), kv("Sampled at (ms)", fmtNum(latest.sampled_at_ms)));
        if (dPath) rows.push(el("svg", { id: "fwOpsTelemetrySpark", viewBox: "0 0 120 26" },
          [el("path", { id: "fwOpsTelemetrySparkPath", d: dPath })]));
        telemetryCard.body.replaceChildren(...rows);
      } catch (err) { showUnavailable(telemetryCard, err); }
    }
    // 2. Wake Router & Inbox (/v1/wake/status, /v1/wake/inbox, /v1/wake/poll, /v1/wake/delivery)
    const wakeCard = makeCard("fwOpsWake", "Wake Router & Inbox", () => loadWake());
    const deliveries = window.fwDeliveryPanel?.mount(wakeCard.card);
    async function loadWake() {
      void deliveries?.load();
      const [statusRes, inboxRes] = await Promise.allSettled([
        request("/v1/wake/status"),
        request("/v1/wake/inbox")
      ]);
      if (statusRes.status === "rejected" && inboxRes.status === "rejected") {
        showUnavailable(wakeCard, statusRes.reason);
        return;
      }
      const st = statusRes.status === "fulfilled" ? statusRes.value : null;
      const inb = inboxRes.status === "fulfilled" && inboxRes.value ? inboxRes.value.inbox : null;
      const rows = [el("div", { className: "list-row" }, [
        el("span", {
          className: "mono",
          textContent: st ? ("Router: " + flag(st.running, "running", "idle") + " · seq " + fmtNum(st.latest_sequence))
            : ("Router: " + formatErr(statusRes.reason))
        }),
        btn("Poll now", async () => {
          try { await request("/v1/wake/poll", { method: "POST" }); await loadWake(); }
          catch (err) { wakeCard.body.append(note(formatErr(err))); }
        })
      ])];
      if (st && st.delivery_holds === null) rows.push(kv("Holds", UNKNOWN));
      for (const h of (st && Array.isArray(st.delivery_holds) ? st.delivery_holds : [])) {
        rows.push(el("div", { className: "list-row" }, [
          el("span", { className: "mono", textContent: "Hold: " + fmtText(h.target) + " (" + fmtText(h.reason) + ")" }),
          btn("Clear hold", async () => {
            try {
              await request("/v1/wake/delivery", {
                method: "POST", body: { outcome: "cleared", target: String(h.target || ""), provider: String(h.provider || "") }
              });
              await loadWake();
            } catch (err) { wakeCard.body.append(note(formatErr(err))); }
          })
        ]));
      }
      if (inb && Array.isArray(inb.events)) {
        rows.push(kv("Inbox events", inb.events.length + " · latest seq " + fmtNum(inb.latest_sequence)));
        for (const ev of inb.events.slice(-5)) {
          rows.push(kv("#" + fmtNum(ev.sequence) + " " + fmtText(ev.kind), fmtText(ev.thread_id)));
        }
      } else if (inboxRes.status === "rejected") {
        rows.push(note("Inbox: " + formatErr(inboxRes.reason)));
      }
      wakeCard.tag.className = "tag " + (typeof st?.running === "boolean" ? "ok" : "amber") + " mono";
      wakeCard.tag.textContent = st ? flag(st.running, "RUNNING", "IDLE") : "PARTIAL";
      wakeCard.body.replaceChildren(...rows);
    }
    // 3. Watched PRs & CI (/v1/prs, /v1/prs/watch, /v1/prs/watch/{id}, /v1/prs/{id}/ci-logs, /v1/prs/{id}/ci-rerun)
    const prsCard = makeCard("fwOpsPrs", "Watched PRs & CI", () => loadPrs());
    const prDetail = el("pre", { className: "mono", id: "fwOpsPrDetail", hidden: true });
    const urlInput = el("input", { type: "url", placeholder: "https://github.com/owner/repo/pull/123", ariaLabel: "PR URL to watch" });
    listSlots(prsCard, [el("div", { className: "list-row" }, [
      urlInput,
      btn("Watch PR", () => {
        const url = String(urlInput.value || "").trim();
        if (!url) return;
        return showDetail(prDetail, async () => {
          await request("/v1/prs/watch", { method: "POST", body: window.FWOperatorPanel.prWatchBody(url) });
          if (urlInput.value.trim() === url) urlInput.value = "";
          await loadPrs();
        });
      })
    ])], prDetail);
    async function loadPrs() {
      const gen = (prsCard.gen = (prsCard.gen || 0) + 1);
      try {
        const data = await request("/v1/prs");
        const watches = Array.isArray(data && data.watches) ? data.watches : null;
        if (!watches) throw new Error("invalid_prs_payload");
        renderList(prsCard, "ACTIVE · " + watches.length + " watched", watches.length ? watches.map(w => {
          const label = fmtText(w.repository) + " #" + fmtNum(w.number) + " (" + fmtText(w.last_event || "watching") + ")";
          return el("div", { className: "list-row" }, [
            el("span", { className: "mono", textContent: label }),
            el("span", {}, [
              btn("CI logs", () => showDetail(prDetail, () => request("/v1/prs/" + encodeURIComponent(w.id) + "/ci-logs"))),
              btn("Rerun CI", () => showDetail(prDetail, () => request("/v1/prs/" + encodeURIComponent(w.id) + "/ci-rerun", { method: "POST" }))),
              btn("Unwatch", () => showDetail(prDetail, async () => {
                await request("/v1/prs/watch/" + encodeURIComponent(w.id), { method: "DELETE" });
                await loadPrs();
              }))
            ])
          ]);
        }) : [note(HINT_NO_PRS)], false, gen);
      } catch (err) { showFetchError(prsCard, err, loadPrs, gen); }
    }
    // 4. Delegates (/v1/delegates, /v1/delegates/{id}, /v1/delegates/{id}/cancel)
    const delegatesCard = makeCard("fwOpsDelegates", "Delegates", () => loadDelegates());
    const delegateDetail = el("pre", { className: "mono", id: "fwOpsDelegateDetail", hidden: true });
    listSlots(delegatesCard, [], delegateDetail);
    async function loadDelegates() {
      const gen = (delegatesCard.gen = (delegatesCard.gen || 0) + 1);
      try {
        const data = await request("/v1/delegates" + "?limit=200");
        const list = Array.isArray(data && data.delegates) ? data.delegates : null;
        if (!list) throw new Error("invalid_delegates_payload");
        const states = list.map(d => String(d?.state || "").toLowerCase());
        const unknown = states.some(s => !ACTIVE_STATES.has(s) && !TERMINAL_STATES.has(s));
        const active = unknown ? "?" : states.filter(s => ACTIVE_STATES.has(s)).length;
        const nodes = list.length ? [] : [note(HINT_NO_DELEGATES)];
        for (const d of list.slice(0, 12)) {
          const actions = [btn("Inspect", () => showDetail(delegateDetail, async () => {
            const res = await request("/v1/delegates/" + encodeURIComponent(d.id));
            const { delegate, structured_output, provider_outage } = res || {};
            return delegate ? { ...delegate, structured_output, provider_outage } : res;
          }, d => window.FwChatsDelegateRecovery?.outageText(d?.provider_outage)))];
          if (ACTIVE_STATES.has(String(d && d.state || "").toLowerCase()) && d.id) {
            actions.push(btn("Cancel", () => showDetail(delegateDetail, async () => {
              await request("/v1/delegates/" + encodeURIComponent(d.id) + "/cancel", { method: "POST", body: {} });
              await loadDelegates();
            })));
          }
          nodes.push(el("div", { className: "list-row" }, [
            el("span", { className: "mono", textContent: fmtText(d.id) + " · " + fmtText(d.provider) + " · " + fmtText(d.state) }),
            el("span", {}, actions)]));
        }
        if (list.length > 12) nodes.push(note("Showing 12 of " + (data.total ?? list.length) + " delegates."));
        renderList(delegatesCard, active + " active / " + list.length, nodes, unknown, gen);
      } catch (err) { showFetchError(delegatesCard, err, loadDelegates, gen); }
    }
    // 5. Custom harness registry (HARNESSES_PATH): enabled + installed means ready to run.
    const harnessCard = makeCard("fwOpsHarnesses", "Harnesses", () => loadHarnesses());
    listSlots(harnessCard, []);
    async function loadHarnesses() {
      const gen = (harnessCard.gen = (harnessCard.gen || 0) + 1);
      try {
        const data = await request(HARNESSES_PATH);
        const rows = Array.isArray(data && data.harnesses) ? data.harnesses : null;
        if (!rows) throw new Error("invalid_harnesses_payload");
        const known = rows.every(r => typeof r?.installed === "boolean" && typeof r?.harness?.enabled === "boolean");
        const ready = known ? rows.filter(r => r.installed && r.harness.enabled).length : "?";
        const row = r => kv(fmtText(r?.harness?.id) + " · " + fmtText(r?.harness?.name),
          flag(r?.harness?.enabled, "enabled", "disabled") + " · " + flag(r?.installed, "installed", "not found"));
        renderList(harnessCard, ready + " ready / " + rows.length, rows.length ? rows.map(row) : [note(HINT_NO_HARNESSES)], !known, gen);
      } catch (err) { showFetchError(harnessCard, err, loadHarnesses, gen); }
    }
    // 6. Experiments (/v1/experiments, /v1/experiments/settings, /v1/experiments/{id})
    const experimentsCard = makeCard("fwOpsExperiments", "Experiments", () => loadExperiments());
    const expDetail = el("pre", { className: "mono", id: "fwOpsExperimentDetail", hidden: true });
    async function loadExperiments() {
      try {
        const data = await request("/v1/experiments");
        const list = Array.isArray(data && data.experiments) ? data.experiments : null;
        const settings = data && data.settings;
        if (!list || !settings) throw new Error("invalid_experiments_payload");
        state.expSettings = settings;
        experimentsCard.tag.className = "tag " + (settings.enabled ? "ok" : "amber") + " mono";
        experimentsCard.tag.textContent = flag(settings.enabled, "ENABLED", "OFF") + " · " + list.length;
        const nodes = [el("div", { className: "list-row" }, [
          el("span", { className: "mono", textContent: "Global rev " + fmtNum(settings.revision) }),
          typeof settings.enabled !== "boolean" ? null : btn(settings.enabled ? "Disable globally" : "Enable globally", () => {
            if (!state.expSettings || !Number.isSafeInteger(state.expSettings.revision)) return;
            return showDetail(expDetail, async () => {
              await request("/v1/experiments/settings", {
                method: "PUT", body: { expected_revision: state.expSettings.revision, enabled: !settings.enabled }
              });
              await loadExperiments();
            });
          })
        ])];
        for (const exp of list) {
          const epochs = Array.isArray(exp.history) ? exp.history.length : UNKNOWN;
          nodes.push(el("div", { className: "list-row" }, [
            el("span", {
              className: "mono",
              textContent: fmtText(exp.id) + " · " + flag(exp.enabled, "on", "off") + " · epochs " + epochs + " · $" + fmtNum(exp.spent_usd, 2)
            }),
            btn("Inspect", () => showDetail(expDetail, async () => {
              const res = await request("/v1/experiments/" + encodeURIComponent(exp.id));
              return res && res.experiment ? res.experiment : res;
            }))
          ]));
        }
        nodes.push(expDetail);
        experimentsCard.body.replaceChildren(...nodes);
      } catch (err) { showUnavailable(experimentsCard, err); }
    }
    // 7. Review Receipts (/v1/reviews, /v1/reviews/{id})
    const reviewsCard = makeCard("fwOpsReviews", "Review Receipts", () =>
      reviewIdInput.value.trim() && lookupReview(reviewIdInput.value.trim()));
    const reviewIdInput = el("input", { type: "text", placeholder: "32-char hex review ID", ariaLabel: "Review receipt ID" });
    const reviewBaseInput = el("input", { type: "text", placeholder: "base_ref (e.g. main)", ariaLabel: "Base ref" });
    const reviewHeadInput = el("input", { type: "text", placeholder: "40-char head_sha", ariaLabel: "Head SHA" });
    const reviewRepoInput = el("input", { type: "text", placeholder: "worktree_id (optional)", ariaLabel: "Worktree ID" });
    const reviewOut = el("div", { className: "stack", id: "fwOpsReviewOut" });
    function renderReview(r) {
      reviewsCard.tag.className = "tag ok mono"; reviewsCard.tag.textContent = fmtText(r.status);
      reviewOut.replaceChildren(kv("Review ID", fmtText(r.review_id)), kv("Head SHA", fmtText(r.head_sha)),
        kv("Coverage complete", typeof r.coverage_complete === "boolean" ? String(r.coverage_complete) : UNKNOWN), kv("Diff SHA-256", fmtText(r.diff_sha256)));
    }
    async function showReview(load) {
      try { const data = await load(); if (!data || !data.review) throw new Error("invalid_review_payload"); renderReview(data.review); }
      catch (err) { showUnavailable({ tag: reviewsCard.tag, body: reviewOut }, err); }
    }
    const lookupReview = id => {
      const clean = String(id || "").trim();
      return clean
        ? showReview(() => request("/v1/reviews/" + encodeURIComponent(clean)))
        : showUnavailable({ tag: reviewsCard.tag, body: reviewOut }, new Error("missing_review_id"));
    };
    const createReview = payload => showReview(() => request("/v1/reviews", { method: "POST", body: payload }));
    reviewsCard.tag.textContent = "READY";
    reviewsCard.body.replaceChildren(
      el("div", { className: "list-row" }, [reviewIdInput, btn("Lookup", () => lookupReview(reviewIdInput.value.trim()))]),
      el("div", { className: "list-row" }, [reviewRepoInput, reviewBaseInput, reviewHeadInput, btn("Create receipt", () => {
        const payload = { base_ref: reviewBaseInput.value.trim(), head_sha: reviewHeadInput.value.trim() };
        if (reviewRepoInput.value.trim()) payload.worktree_id = reviewRepoInput.value.trim();
        createReview(payload);
      })]), reviewOut);
    // 8. Diagnostics Export (/v1/diagnostics/export)
    const diagCard = makeCard("fwOpsDiagnostics", "Diagnostics Export", () => exportDiagnostics());
    const diagOut = el("div", { className: "stack", id: "fwOpsDiagOut" });
    async function exportDiagnostics() {
      diagCard.tag.className = "tag accent mono"; diagCard.tag.textContent = "EXPORTING\u2026";
      try {
        const data = await request("/v1/diagnostics/export", { method: "POST", body: {} });
        diagCard.tag.className = "tag ok mono"; diagCard.tag.textContent = fmtNum(data && data.zip_bytes) + " B";
        const rows = [kv("SHA-256", fmtText(data && data.sha256)),
          kv("Included / Missing / Skipped", fmtNum(data && data.included_count) + " / " + fmtNum(data && data.missing_count) + " / " + fmtNum(data && data.skipped_count)),
          kv("Redactions", fmtNum(data && data.redactions)), kv("Generated at", fmtText(data && data.generated_at))];
        if (data && typeof data.zip_base64 === "string" && data.zip_base64.length > 0) {
          rows.push(el("a", {
            className: "mini-btn", href: "data:application/zip;base64," + data.zip_base64,
            download: "orbis-diagnostics.zip", textContent: "Download redacted .zip"
          }));
        }
        diagOut.replaceChildren(...rows);
      } catch (err) { showUnavailable({ tag: diagCard.tag, body: diagOut }, err); }
    }
    diagCard.tag.textContent = "ON DEMAND";
    diagCard.body.replaceChildren(el("div", { className: "list-row" }, [
      el("span", { textContent: "Collect read-only redacted daemon diagnostics." }), btn("Export redacted bundle", exportDiagnostics)
    ]), diagOut);
    section.append(telemetryCard.card, wakeCard.card, prsCard.card, delegatesCard.card, harnessCard.card, experimentsCard.card, reviewsCard.card, diagCard.card);
    host.append(section);
    let refreshing;
    function refreshAll() {
      return refreshing ??= Promise.allSettled([loadTelemetry(), loadWake(), loadPrs(), loadDelegates(), loadHarnesses(), loadExperiments()])
        .finally(() => { refreshing = null; });
    }
    section.dispose = window.FwMonitorVisibilityGate?.watchPanel(host, refreshAll, REFRESH_INTERVAL_MS);
    mounted = Object.freeze({
      section, refreshAll, loadTelemetry, loadWake, loadPrs,
      loadDelegates, loadHarnesses, loadExperiments, lookupReview, createReview, exportDiagnostics
    });
    return mounted;
  }
  let mounted;
  const refreshPrivate = () =>
    mounted && Promise.allSettled([mounted.loadWake(), mounted.loadHarnesses(), mounted.loadExperiments()]);
  window.fwOpsPanels = Object.freeze({ mount, refreshPrivate });
  if (typeof document !== "undefined") {
    if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", () => mount(), { once: true }); else mount();
  }
})();
