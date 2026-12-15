/* FW Web Server Monitor & Ops Panels: live daemon views for telemetry, wake,
   watched PRs/CI, delegates, experiments, review receipts, and diagnostics export.
   Strictly DOM createElement/textContent only, zero fake data, and
   unknown/unavailable values are never rendered as 0. */
(function () {
  "use strict";

  const UNKNOWN = "\u2014";
  const ACTIVE_STATES = new Set(["starting", "queued", "running", "working", "pending", "in_progress"]);
  const TERMINAL_STATES = new Set(["completed", "failed", "cancelled"]);
  const flag = (value, yes, no) => typeof value === "boolean" ? (value ? yes : no) : "Unknown";
  const REFRESH_INTERVAL_MS = 30000;

  function el(tag, props, children) {
    const node = document.createElement(tag);
    if (props) Object.assign(node, props);
    for (const child of children || []) if (child != null) node.append(child);
    return node;
  }
  const note = text => el("div", { className: "live-empty-note", textContent: text });
  const kv = (k, v) => el("div", { className: "list-row" }, [
    el("span", { className: "mono", textContent: k }),
    el("span", { className: "mono", textContent: v })
  ]);
  function btn(text, onClick, extra) {
    const node = el("button", Object.assign({ type: "button", className: "mini-btn", textContent: text }, extra));
    node.addEventListener("click", onClick);
    return node;
  }
  const fmtNum = (v, d) => (typeof v === "number" && Number.isFinite(v) ? (d == null ? String(v) : v.toFixed(d)) : UNKNOWN);
  const fmtMiB = b => (typeof b === "number" && Number.isFinite(b) ? (b / 1048576).toFixed(1) + " MiB" : UNKNOWN);
  const fmtText = v => (v == null || v === "" ? UNKNOWN : String(v));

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
    const res = await fetch(url, {
      method, credentials: "same-origin", redirect: "error", cache: "no-store", headers, body
    });
    let data = null;
    try { data = await res.json(); } catch (_) { data = null; }
    if (!res.ok) {
      const code = data && data.error && data.error.code ? String(data.error.code) : "";
      const err = new Error(code || ("HTTP " + res.status));
      err.status = res.status;
      err.code = code;
      throw err;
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
    return { card, tag, body };
  }

  function showUnavailable(card, err) {
    card.tag.className = "tag amber mono";
    card.tag.textContent = "UNAVAILABLE";
    card.body.replaceChildren(note(formatErr(err)));
  }

  async function showDetail(pre, fn) {
    try {
      const data = await fn();
      if (data !== undefined) { pre.hidden = false; pre.textContent = JSON.stringify(data, null, 2); }
    } catch (err) {
      pre.hidden = false;
      pre.textContent = formatErr(err);
    }
  }

  function mount(target) {
    const host = target || document.getElementById("tab-monitor");
    if (!host) return null;
    const existing = document.getElementById("fwOpsPanels");
    if (existing) existing.remove();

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
        telemetryCard.tag.className = "tag ok mono";
        telemetryCard.tag.textContent = samples.length + " samples";
        if (!latest) {
          telemetryCard.body.replaceChildren(note("No resource samples recorded yet."));
          return;
        }
        const cpu = fmtNum(latest.cpu_percent, 1) + (typeof latest.cpu_percent === "number" && Number.isFinite(latest.cpu_percent) ? "%" : "");
        telemetryCard.body.replaceChildren(
          kv("CPU %", cpu),
          kv("Resident memory", fmtMiB(latest.resident_bytes)),
          kv("PID", fmtNum(latest.pid)),
          kv("Sampled at (ms)", fmtNum(latest.sampled_at_ms))
        );
      } catch (err) { showUnavailable(telemetryCard, err); }
    }

    // 2. Wake Router & Inbox (/v1/wake/status, /v1/wake/inbox, /v1/wake/poll, /v1/wake/delivery)
    const wakeCard = makeCard("fwOpsWake", "Wake Router & Inbox", () => loadWake());
    async function loadWake() {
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
    const urlInput = el("input", {
      type: "url", placeholder: "https://github.com/owner/repo/pull/123", ariaLabel: "PR URL to watch"
    });
    const prList = el("div");
    prsCard.body.replaceChildren(el("div", { className: "list-row" }, [
      urlInput,
      btn("Watch PR", () => {
        const url = String(urlInput.value || "").trim();
        if (!url) return;
        return showDetail(prDetail, async () => {
          await request("/v1/prs/watch", { method: "POST", body: { url } });
          if (urlInput.value.trim() === url) urlInput.value = "";
          await loadPrs();
        });
      })
    ]), prList);
    async function loadPrs() {
      try {
        const data = await request("/v1/prs");
        const watches = Array.isArray(data && data.watches) ? data.watches : null;
        if (!watches) throw new Error("invalid_prs_payload");
        prsCard.tag.className = "tag ok mono";
        prsCard.tag.textContent = watches.length + " watched";
        const nodes = [];
        if (!watches.length) nodes.push(note("No pull requests currently watched."));
        for (const w of watches) {
          const label = fmtText(w.repository) + " #" + fmtNum(w.number) + " (" + fmtText(w.last_event || "watching") + ")";
          nodes.push(el("div", { className: "list-row" }, [
            el("span", { className: "mono", textContent: label }),
            el("span", {}, [
              btn("CI logs", () => showDetail(prDetail, () => request("/v1/prs/" + encodeURIComponent(w.id) + "/ci-logs"))),
              btn("Rerun CI", () => showDetail(prDetail, () => request("/v1/prs/" + encodeURIComponent(w.id) + "/ci-rerun", { method: "POST" }))),
              btn("Unwatch", () => showDetail(prDetail, async () => {
                await request("/v1/prs/watch/" + encodeURIComponent(w.id), { method: "DELETE" });
                await loadPrs();
              }))
            ])
          ]));
        }
        nodes.push(prDetail);
        prList.replaceChildren(...nodes);
      } catch (err) { showUnavailable({ tag: prsCard.tag, body: prList }, err); }
    }

    // 4. Delegates (/v1/delegates, /v1/delegates/{id}, /v1/delegates/{id}/cancel)
    const delegatesCard = makeCard("fwOpsDelegates", "Delegates", () => loadDelegates());
    const delegateDetail = el("pre", { className: "mono", id: "fwOpsDelegateDetail", hidden: true });
    async function loadDelegates() {
      try {
        const data = await request("/v1/delegates");
        const list = Array.isArray(data && data.delegates) ? data.delegates : null;
        if (!list) throw new Error("invalid_delegates_payload");
        const states = list.map(d => String(d?.state || "").toLowerCase());
        const unknown = states.some(s => !ACTIVE_STATES.has(s) && !TERMINAL_STATES.has(s));
        const active = unknown ? "?" : states.filter(s => ACTIVE_STATES.has(s)).length;
        delegatesCard.tag.className = unknown ? "tag amber mono" : "tag ok mono";
        delegatesCard.tag.textContent = active + " active / " + list.length;
        const nodes = list.length ? [] : [note("No delegates recorded.")];
        for (const d of list.slice(0, 12)) {
          const actions = [btn("Inspect", () => showDetail(delegateDetail, async () => {
            const res = await request("/v1/delegates/" + encodeURIComponent(d.id));
            return res && res.delegate ? res.delegate : res;
          }))];
          if (ACTIVE_STATES.has(String(d && d.state || "").toLowerCase()) && d.id) {
            actions.push(btn("Cancel", () => showDetail(delegateDetail, async () => {
              await request("/v1/delegates/" + encodeURIComponent(d.id) + "/cancel", { method: "POST", body: {} });
              await loadDelegates();
            })));
          }
          nodes.push(el("div", { className: "list-row" }, [
            el("span", { className: "mono", textContent: fmtText(d.id) + " · " + fmtText(d.provider) + " · " + fmtText(d.state) }),
            el("span", {}, actions)
          ]));
        }
        nodes.push(delegateDetail);
        delegatesCard.body.replaceChildren(...nodes);
      } catch (err) { showUnavailable(delegatesCard, err); }
    }

    // 5. Experiments (/v1/experiments, /v1/experiments/settings, /v1/experiments/{id})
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

    // 6. Review Receipts (/v1/reviews, /v1/reviews/{id})
    const reviewsCard = makeCard("fwOpsReviews", "Review Receipts", () => {
      if (reviewIdInput.value.trim()) lookupReview(reviewIdInput.value.trim());
    });
    const reviewIdInput = el("input", { type: "text", placeholder: "32-char hex review ID", ariaLabel: "Review receipt ID" });
    const reviewBaseInput = el("input", { type: "text", placeholder: "base_ref (e.g. main)", ariaLabel: "Base ref" });
    const reviewHeadInput = el("input", { type: "text", placeholder: "40-char head_sha", ariaLabel: "Head SHA" });
    const reviewRepoInput = el("input", { type: "text", placeholder: "worktree_id (optional)", ariaLabel: "Worktree ID" });
    const reviewOut = el("div", { className: "stack", id: "fwOpsReviewOut" });
    function renderReview(r) {
      reviewsCard.tag.className = "tag ok mono";
      reviewsCard.tag.textContent = fmtText(r.status);
      reviewOut.replaceChildren(
        kv("Review ID", fmtText(r.review_id)),
        kv("Head SHA", fmtText(r.head_sha)),
        kv("Coverage complete", typeof r.coverage_complete === "boolean" ? String(r.coverage_complete) : UNKNOWN),
        kv("Diff SHA-256", fmtText(r.diff_sha256))
      );
    }
    async function lookupReview(id) {
      try {
        const data = await request("/v1/reviews/" + encodeURIComponent(id));
        if (!data || !data.review) throw new Error("invalid_review_payload");
        renderReview(data.review);
      } catch (err) {
        reviewsCard.tag.className = "tag amber mono";
        reviewsCard.tag.textContent = "UNAVAILABLE";
        reviewOut.replaceChildren(note(formatErr(err)));
      }
    }
    async function createReview(payload) {
      try {
        const data = await request("/v1/reviews", { method: "POST", body: payload });
        if (!data || !data.review) throw new Error("invalid_review_payload");
        renderReview(data.review);
      } catch (err) {
        reviewsCard.tag.className = "tag amber mono";
        reviewsCard.tag.textContent = "UNAVAILABLE";
        reviewOut.replaceChildren(note(formatErr(err)));
      }
    }
    reviewsCard.tag.textContent = "READY";
    reviewsCard.body.replaceChildren(
      el("div", { className: "list-row" }, [reviewIdInput, btn("Lookup", () => lookupReview(reviewIdInput.value.trim()))]),
      el("div", { className: "list-row" }, [reviewRepoInput, reviewBaseInput, reviewHeadInput, btn("Create receipt", () => {
        const payload = { base_ref: reviewBaseInput.value.trim(), head_sha: reviewHeadInput.value.trim() };
        if (reviewRepoInput.value.trim()) payload.worktree_id = reviewRepoInput.value.trim();
        createReview(payload);
      })]),
      reviewOut
    );

    // 7. Diagnostics Export (/v1/diagnostics/export)
    const diagCard = makeCard("fwOpsDiagnostics", "Diagnostics Export", () => exportDiagnostics());
    const diagOut = el("div", { className: "stack", id: "fwOpsDiagOut" });
    async function exportDiagnostics() {
      diagCard.tag.className = "tag accent mono";
      diagCard.tag.textContent = "EXPORTING\u2026";
      try {
        const data = await request("/v1/diagnostics/export", { method: "POST", body: {} });
        diagCard.tag.className = "tag ok mono";
        diagCard.tag.textContent = fmtNum(data && data.zip_bytes) + " B";
        const rows = [
          kv("SHA-256", fmtText(data && data.sha256)),
          kv("Included / Missing / Skipped",
            fmtNum(data && data.included_count) + " / " + fmtNum(data && data.missing_count) + " / " + fmtNum(data && data.skipped_count)),
          kv("Redactions", fmtNum(data && data.redactions)),
          kv("Generated at", fmtText(data && data.generated_at))
        ];
        if (data && typeof data.zip_base64 === "string" && data.zip_base64.length > 0) {
          rows.push(el("a", {
            className: "mini-btn", href: "data:application/zip;base64," + data.zip_base64,
            download: "orbis-diagnostics.zip", textContent: "Download redacted .zip"
          }));
        }
        diagOut.replaceChildren(...rows);
      } catch (err) {
        diagCard.tag.className = "tag amber mono";
        diagCard.tag.textContent = "UNAVAILABLE";
        diagOut.replaceChildren(note(formatErr(err)));
      }
    }
    diagCard.tag.textContent = "ON DEMAND";
    diagCard.body.replaceChildren(el("div", { className: "list-row" }, [
      el("span", { textContent: "Collect read-only redacted daemon diagnostics." }),
      btn("Export redacted bundle", exportDiagnostics)
    ]), diagOut);

    section.append(
      telemetryCard.card, wakeCard.card, prsCard.card,
      delegatesCard.card, experimentsCard.card, reviewsCard.card, diagCard.card
    );
    host.append(section);

    function refreshAll() {
      return Promise.allSettled([loadTelemetry(), loadWake(), loadPrs(), loadDelegates(), loadExperiments()]);
    }
    if (typeof fwVisibleInterval === "function") fwVisibleInterval(refreshAll, REFRESH_INTERVAL_MS);

    return Object.freeze({
      section, refreshAll, loadTelemetry, loadWake, loadPrs,
      loadDelegates, loadExperiments, lookupReview, createReview, exportDiagnostics
    });
  }

  window.fwOpsPanels = Object.freeze({ mount });
  function boot() {
    const mon = document.getElementById("tab-monitor");
    if (mon) { const api = mount(mon); if (api) api.refreshAll(); }
  }
  if (typeof document !== "undefined") {
    if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot, { once: true });
    else boot();
  }
})();
