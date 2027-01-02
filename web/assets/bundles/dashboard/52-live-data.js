  function buildLiveProviders(data) {
    normalizeLiveMeters(data);
    if (!window.__fwColabPacingFetching && (!window.__fwColabPacingCache || (Date.now() - (window.__fwColabPacingAt || 0)) > 25000)) {
        window.__fwColabPacingFetching = true;
        fetch("/v1/colab/pacing").then((r) => (r.ok ? r.json() : null)).then((j) => {
          window.__fwColabPacingCache = window.FWModelPanel.pacing(j?.colab || j);
          if (window.__fwColabPacingCache) {
              window.__fwColabPacingAt = Date.now();
              if (window.liveData && typeof buildLiveProviders === "function") {
                try {
                  window.liveData.providers.colab = window.__fwColabPacingCache;
                  state.providers = buildLiveProviders(window.liveData);
                  if (typeof renderOverviewProviders === "function") renderOverviewProviders();
                  if (typeof renderCustomizeProviders === "function") renderCustomizeProviders();
                } catch (_) {}
              }
          }
        }).catch(() => { window.__fwColabPacingCache = null; }).finally(() => { window.__fwColabPacingFetching = false; });
      }
      /* fw-colab-controls:begin */
      if (!window.__fwColabControlsInit) {
        window.__fwColabControlsInit = true; window.__fwColabRuntime = window.__fwColabRuntime || { status: "unknown", gpu_tier: null, busy: false };
        window.__fwColabSelectedTier = window.__fwColabSelectedTier || "t4";
        // Start returns "starting" at once; poll /v1/colab/status until running, last_error, or the warm-up limit.
        window.__fwColabWatchEveryMs = window.__fwColabWatchEveryMs || 3000; window.__fwColabWatchMaxMs = window.__fwColabWatchMaxMs || 360000;
        const colabRerender = () => { if (typeof renderOverviewProviders === "function") renderOverviewProviders(); if (typeof renderProviders === "function") renderProviders(); };
        if (window.fwColabSettings) window.fwColabSettings.redraw = colabRerender;
        const colabToast = (msg) => { if (typeof showToast === "function") showToast(msg); };
        const colabStatusOf = (rt) => (rt && typeof rt.status === "string" ? rt.status.trim().toLowerCase() : "") || "unknown";
        const colabSetRuntime = (next) => { window.__fwColabRuntime = next; colabRerender(); };
        const colabPatch = (extra) => colabSetRuntime(Object.assign({}, window.__fwColabRuntime || {}, extra));
        const colabHasStatus = (b) => Boolean(b && typeof b === "object" && typeof b.status === "string" && b.status.trim());
        // Trust only keys a body carries: missing last_error/fleet clears the old one; missing status never means "running".
        const colabMerge = function(prev, body, extra) {
          const next = Object.assign({}, prev, body, extra || {});
          if (!body || !Object.prototype.hasOwnProperty.call(body, "last_error")) delete next.last_error;
          if (!body || !Object.prototype.hasOwnProperty.call(body, "fleet")) delete next.fleet;
          if (!colabHasStatus(body)) next.status = "unknown"; return next;
        }; window.__fwFormatColabErr = function(data, status) {
          const e = data && data.error, eo = Boolean(e) && typeof e === "object";
          const code = eo && e.code ? String(e.code) : "", message = eo ? String(e.message || "") : (typeof e === "string" ? e : ""); const hints = {
            unauthorized: "fw-daemon rejected the Web UI session; reload the page and sign in again", not_found: "this fw-daemon has no Colab API; update and restart fw-daemon",
            method_not_allowed: "this fw-daemon build has an incompatible Colab API; update fw-daemon", invalid_request: "fw-daemon rejected the request; reload the Web UI",
            invalid_json: "fw-daemon could not parse the request; reload the Web UI", colab_internal_error: "fw-daemon hit an internal Colab error; check the fw-daemon log",
            colab_controller_unavailable: "fw-daemon cannot run the Colab launcher; check ~/.fleet-watch/tools/qwen4_colab_warm_server.py",
            cu_cap_reached: "Colab CU cap reached; raise the Colab CU/day limit or wait for the daily reset", cu_budget_unknown: "Colab CU budget unknown; fw-daemon refuses to start fail-closed",
            colab_state_conflict: "a Colab start, stop or local runner is still active; wait for it to finish",
          }; const text = message || hints[code] || code || (status ? "fw-daemon returned no error details" : "no response from fw-daemon");
          const tail = (code && text.indexOf(code) < 0 ? [code] : []).concat(status ? ["HTTP " + status] : []); return tail.length ? text + " [" + tail.join(", ") + "]" : text;
        };
        // A superseded poll (newer fetch or failed guard()) never commits; each fetch aborts after __fwColabFetchTimeoutMs.
        window.__fwRefreshColabStatus = function(force, guard) {
          // A GET issued during a PATCH can return the pre-save settings even after confirmation.
          if (window.fwColabSettings?.pending) return Promise.resolve(null);
          if (window.__fwColabStatusPromise && !force) return window.__fwColabStatusPromise; const fresh = window.__fwColabStatusAt && (Date.now() - window.__fwColabStatusAt) < 15000;
          if (!force && fresh) return Promise.resolve(window.__fwColabRuntime); window.__fwColabStatusFetching = true;
          const gen = window.__fwColabStatusGen = (window.__fwColabStatusGen || 0) + 1; const stale = () => gen !== window.__fwColabStatusGen || (typeof guard === "function" && !guard());
          const ac = typeof AbortController === "function" ? new AbortController() : null;
          const abortTimer = ac ? window.setTimeout(() => ac.abort(), window.__fwColabFetchTimeoutMs || 15000) : null;
          const p = fetch("/v1/colab/status", ac ? { credentials: "same-origin", signal: ac.signal } : { credentials: "same-origin" })
            .then(async (r) => {
              const j = await r.json().catch(() => null); if (stale()) return null; const prev = window.__fwColabRuntime || {}; if (!r.ok || !j || typeof j !== "object") {
                colabPatch({ status_error: "Colab status unavailable: " + window.__fwFormatColabErr(j, r.status) }); return null;
              }
              const next = colabMerge(prev, j, { busy: prev.busy || false, status_error: null });
              if (j.gpu_tier && !window.__fwColabTierUserPicked) window.__fwColabSelectedTier = String(j.gpu_tier).toLowerCase(); window.__fwColabStatusAt = Date.now();
              colabSetRuntime(next); return next;
            })
            .catch(() => { if (!stale()) colabPatch({ status_error: "Colab status unavailable: could not reach /v1/colab/status" }); return null; })
            .finally(() => {
              if (abortTimer != null) window.clearTimeout(abortTimer);
              if (window.__fwColabStatusPromise === p) {
                window.__fwColabStatusFetching = false;
                window.__fwColabStatusPromise = null;
              }
            });
          window.__fwColabStatusPromise = p; return p;
        };
        window.__fwRefreshColabStatus.invalidate = () => {
          window.__fwColabStatusGen = (window.__fwColabStatusGen || 0) + 1;
          window.__fwColabStatusPromise = null;
          window.__fwColabStatusFetching = false;
        };
        window.__fwStopColabWatch = function() {
          if (window.__fwColabWatchTimer) window.clearTimeout(window.__fwColabWatchTimer); window.__fwColabWatchTimer = null;
          window.__fwColabWatchToken = (window.__fwColabWatchToken || 0) + 1; if (window.__fwColabActionBusy === "watch") window.__fwColabActionBusy = false;
        }; window.__fwWatchColabStart = function(tier) {
          window.__fwStopColabWatch();
          window.__fwColabActionBusy = "watch"; colabPatch({ busy: "starting" }); // Start/Stop stay locked until this poll ends
          const token = window.__fwColabWatchToken, startedAt = Date.now(), live = () => token === window.__fwColabWatchToken;
          const label = "Colab (" + String(tier || "").toUpperCase() + ")";
          const end = (msg, extra) => { window.__fwColabActionBusy = false; colabPatch(Object.assign({ busy: false }, extra)); return colabToast(msg); }; const tick = function() {
            window.__fwColabWatchTimer = null; if (!live()) return Promise.resolve(); return window.__fwRefreshColabStatus(true, live).then((rt) => {
              if (!live()) return; const cur = window.__fwColabRuntime || {}, st = colabStatusOf(cur); if (cur.last_error) return end(label + " did not start: " + cur.last_error);
              if (rt && st === "running") return end(label + " is running");
              if (rt && st !== "starting") return end(label + " did not start: fw-daemon reports status \"" + st + "\" and no error");
              if (Date.now() - startedAt >= window.__fwColabWatchMaxMs) {
                const msg = label + " is still not running after " + Math.round(window.__fwColabWatchMaxMs / 60000) + " min; check ~/.fleet-watch/qwen4-*-colab-*-warm/last-error.txt";
                return end(msg, { status_error: msg });
              }
              window.__fwColabWatchTimer = window.setTimeout(tick, window.__fwColabWatchEveryMs);
            });
          }; window.__fwColabWatchTimer = window.setTimeout(tick, window.__fwColabWatchEveryMs);
        }; window.__fwRenderColabControlsHtml = function() {
          const rt = window.__fwColabRuntime || { status: "unknown", gpu_tier: null, busy: false };
          const fleet = rt.fleet;
          const rows = Array.isArray(fleet?.runtimes) ? fleet.runtimes : [];
          const isRuntimeActive = (r) => {
            const s = colabStatusOf(r);
            return s === "running" || s === "starting" || s === "stopping";
          };
          const active = rows.filter(isRuntimeActive);
          const anyUnknown = Boolean(fleet && rows.length > 0 && active.length === 0 &&
            rows.some(r => colabStatusOf(r) === "unknown"));
          const st = anyUnknown ? "unknown" : colabStatusOf(rt);
          const activeTier = rt.gpu_tier ? String(rt.gpu_tier).toLowerCase() : null;
          const selTier = window.__fwColabSelectedTier || activeTier || "t4";
          const isRunning = st === "running";
          const isStopping = !anyUnknown && (rt.busy === "stopping" || st === "stopping");
          const isStarting = !anyUnknown && (st === "starting" || rt.busy === "starting");
          // last_error is fw-daemon's reason; action_error a request this page could not complete.
          const lastError = [rt.last_error, rt.action_error].filter(Boolean).join(" · ");
          const statusError = String(rt.status_error || "");
          const lockHeld = !isRunning && !isStarting && !isStopping &&
            (rt.lock_held ?? /admission|teardown|unverified|lock/i.test(lastError));
          const isFailed = !isRunning && !isStarting && !isStopping && Boolean(lastError);
          const shownTier = (activeTier || selTier).toUpperCase();
          const badgeColor = isRunning ? "var(--ok, #34d399)"
            : (isStarting ? "var(--amber, #fbbf24)" : (isFailed ? "#f87171" : "var(--ink-3, #94a3b8)"));
          const idleText = st === "stopped" ? "Stopped" : (st === "unknown" ? "Status unknown" : "Idle");
          const badgeText = isStopping ? "Stopping…" : (isStarting ? "Starting " + shownTier + "…"
            : (isRunning ? "Running · " + shownTier : (isFailed ? "Start failed" : idleText)));
          const tierOpts = ["t4", "l4", "a100", "g4", "h100"].map((t) =>
            '<option value="' + t + '"' + (selTier === t ? ' selected' : '') + '>' + t.toUpperCase() + '</option>').join("");
          const startLabel = isStarting ? "Starting…" : (isRunning && activeTier && activeTier !== selTier
            ? ("▶ Start " + selTier.toUpperCase()) : (isFailed ? "▶ Retry Colab" : "▶ Start Colab"));
          const showStart = fleet
            ? active.length < fleet.max_concurrent_runtimes &&
              !active.some(r => r.tier === selTier)
            : !isRunning || (activeTier && activeTier !== selTier);
          const alwaysActive = Boolean(rt.always_active);
          const cu = n => Number.isFinite(n) ? n.toFixed(2) : "unknown";
          const runtimeRow = (r, i) => {
            const fields = [
              r.runtime_id,
              r.status,
              r.pinned ? "Pinned" : "Worker",
              r.endpoint_url,
              r.endpoint_health,
              r.job,
              r.busy === true ? "Busy" : r.busy === false ? "Idle" : null,
              r.teardown_verified ? "Teardown verified" : null,
              cu(r.cu_per_hour) + " CU/hr",
              r.lease_id && Number.isFinite(r.committed_cu)
                ? cu(r.committed_cu) + " CU reserved" : null
            ];
            const summary = escapeHtml(fields.filter(Boolean).join(" \u00b7 "));
            const stop = r.lease_id && !r.pinned && isRuntimeActive(r)
              ? ' <button type="button" class="mini-btn" data-colab-action="worker"' +
                ' data-worker="' + i + '">Stop worker</button>'
              : '';
            return '<div style="margin-top:6px">' + summary + stop + '</div>';
          };
          const fleetHtml = !fleet ? "" :
            '<div style="flex-basis:100%;font-size:12px;overflow-wrap:anywhere">' +
            '<label>Runtime limit <select data-colab-limit class="tool-select">' +
            [1, 2, 3, 4, 5].map(n => {
              const selected = n === fleet.max_concurrent_runtimes;
              return '<option' + (selected ? ' selected' : '') + '>' + n + '</option>';
            }).join("") +
            '</select></label> \u00b7 ' +
            '<label title="Leave blank for tier defaults: T4 10, L4 25, A100/G4/H100 50">CU/runtime ' +
            '<input data-colab-runtime-cap type="number" min="1" max="3000" step="any" placeholder="Auto" style="width:6em" value="' +
            (Number.isFinite(rt.per_runtime_cu_cap) ? rt.per_runtime_cu_cap : "") + '"></label> \u00b7 ' +
            cu(fleet.cu_per_hour) + ' CU/hr \u00b7 ' +
            cu(rt.daily_settled_cu) + ' spent today \u00b7 ' +
            cu(fleet.committed_cu) + ' reserved \u00b7 ' +
            cu(rt.daily_cu_cap) + ' CU/day' +
            rows.map(runtimeRow).join("") + '</div>';
          const btnStyle = "min-height:26px;padding:0 10px;border-radius:999px;font-size:11px;font-weight:600;cursor:pointer;";
          const noteStyle = "flex-basis:100%;font-size:11px;line-height:1.35;overflow-wrap:anywhere;"; return (
            '<div class="colab-ctrl-row" data-colab-ctrl-row style="display:flex;align-items:center;justify-content:space-between;gap:8px;' +
              'flex-wrap:wrap;margin-top:8px;padding-top:8px;border-top:1px solid rgba(255,255,255,0.08);">' +
              '<span data-colab-badge style="display:inline-flex;align-items:center;gap:6px;font-size:11px;font-family:var(--font-mono,monospace);color:' + badgeColor + ';">' +
                '<span style="width:7px;height:7px;border-radius:999px;background:' + badgeColor + ';display:inline-block;"></span>' + escapeHtml(badgeText) +
              '</span>' +
              '<div style="display:inline-flex;align-items:center;gap:6px;flex-wrap:wrap;">' +
                '<label style="display:inline-flex;align-items:center;gap:4px;font-size:11px;font-family:var(--font-mono,monospace);' +
                  'color:var(--ink-2);cursor:pointer;padding:0 6px;min-height:26px;border-radius:999px;border:1px solid rgba(255,255,255,0.12);" title="Keep Colab warm 24/7 (always_active)">' +
                  '<input type="checkbox" data-colab-always-active' + (alwaysActive ? ' checked' : '') + ' style="margin:0;accent-color:var(--accent,#a855f7);cursor:pointer;"><span>24/7</span>' +
                '</label>' +
                '<select class="tool-select" data-colab-tier-select aria-label="Colab GPU tier" style="min-height:26px;height:26px;padding:0 20px 0 ' +
                  '8px;border-radius:999px;font-size:11px;font-family:var(--font-mono,monospace);line-height:1;">' +
                  tierOpts +
                '</select>' +
                (showStart ? '<button type="button" class="mini-btn is-accent" data-colab-action="start"' +
                  (isStarting || isStopping ? ' disabled aria-busy="true"' : '') + ' style="' + btnStyle + '">' + escapeHtml(startLabel) + '</button>' : '') +
                (isRunning && !active.some(r => r.lease_id) ? '<button type="button" class="mini-btn" data-colab-action="stop"' + (isStopping ? ' disabled aria-busy="true"' : '') +
                  ' style="' + btnStyle + 'border-color:rgba(248,113,113,0.45);color:#fca5a5;">' + (isStopping ? "Stopping…" : "■ Stop Colab") + '</button>' : '') +
                (lockHeld ? '<button type="button" class="mini-btn" data-colab-action="clear-lock" style="' + btnStyle +
                  '" title="Remove a stale Colab admission/teardown lock (refused while a local runner is active)">Clear Lock</button>' : '') +
              '</div>' +
              fleetHtml + (lastError ? '<div data-colab-last-error role="alert" style="' + noteStyle + 'color:#fca5a5;">' + escapeHtml(lastError) + '</div>' : '') +
              (statusError ? '<div data-colab-status-error role="status" style="' + noteStyle + 'color:var(--amber, #fbbf24);">' + escapeHtml(statusError) + '</div>' : '') +
            '</div>'
          );
        };
        // Sends one Colab request: { res, data } (data null for a non-JSON body) or { res: null } when fw-daemon is unreachable.
        const request = function(path, body, method) {
          const init = { method: method || "POST", credentials: "same-origin" };
          if (body) Object.assign(init, { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }); return fetch(path, init)
            .then(async (res) => ({ res: res, data: await res.json().catch(() => null) }), () => ({ res: null, data: null }));
        };
        // Runtime actions and settings can finish in either order. Roll back the
        // action's status without rolling back a setting confirmed in the meantime.
        function preserveColabSettings() {
          const revision = window.fwColabSettings?.revision;
          return next => {
            if (revision === window.fwColabSettings?.revision) return next;
            const current = window.__fwColabRuntime;
            for (const key of ["daily_cu_cap", "per_runtime_cu_cap", "always_active", "max_concurrent_runtimes"]) {
              if (key in current) next[key] = current[key];
            }
            if (current.fleet?.max_concurrent_runtimes != null) {
              next.fleet = { ...next.fleet, max_concurrent_runtimes: current.fleet.max_concurrent_runtimes };
            }
            return next;
          };
        }
        const colabFail = function(verb, what, path, base, res, data) {
          if (res && res.ok) return false; const msg = res ? window.__fwFormatColabErr(data, res.status) : "";
          colabSetRuntime(Object.assign(base, { action_error: res ? verb + " refused: " + msg : verb + " failed: could not reach fw-daemon at " + path }));
          colabToast(res ? "Could not " + what + ": " + msg : "Could not reach " + path + "; is fw-daemon running?"); return true;
        }; window.__fwColabStartAction = async function(tier) {
          if (window.__fwColabActionBusy) return false; window.__fwColabActionBusy = "start"; window.__fwStopColabWatch(); const prev = Object.assign({}, window.__fwColabRuntime || {});
          const preserve = preserveColabSettings();
          // A rejected start restores the pre-click state; it never leaves "starting" behind.
          const restored = Object.assign({}, prev, { busy: false }, colabStatusOf(prev) === "starting" ? { status: "unknown" } : {});
          const pending = Object.assign({}, prev, { status: "starting", busy: "starting", gpu_tier: tier, status_error: null, action_error: null });
          delete pending.last_error; colabSetRuntime(pending); colabToast("Starting Colab (" + tier.toUpperCase() + ")…");
          let watch = false; const { res, data } = await request("/v1/colab/start", { tier: tier });
          window.__fwColabActionBusy = false; // a status poll started below re-takes the lock until it ends
          if (!colabFail("Start", "start Colab", "/v1/colab/start", preserve(restored), res, data) && !colabHasStatus(data)) {
            const why = "Colab start returned no status (HTTP " + res.status + "); checking /v1/colab/status";
            colabSetRuntime(Object.assign({}, restored, { status: "unknown", status_error: why })); colabToast("Colab start sent, but fw-daemon returned no status; checking…"); watch = true;
          } else if (res && res.ok) {
            const next = preserve(colabMerge(prev, data, { busy: false, status_error: null }));
            const st = colabStatusOf(next), label = "Colab (" + String(next.gpu_tier || tier).toUpperCase() + ")";
            window.__fwColabStatusAt = Date.now(); colabSetRuntime(next); watch = !next.last_error && st !== "running";
            colabToast(label + (next.last_error ? " did not start: " + next.last_error : (st === "running" ? " is running"
              : (st === "starting" ? " is starting; warm-up can take a few minutes" : " start returned status \"" + st + "\"; checking…"))));
          }
          if (watch) window.__fwWatchColabStart(tier);
          else await window.__fwRefreshColabStatus(true); return true;
        }; window.__fwColabStopAction = async function(target) {
          if (window.__fwColabActionBusy) return false; window.__fwColabActionBusy = "stop"; window.__fwStopColabWatch(); const prev = Object.assign({}, window.__fwColabRuntime || {});
          const preserve = preserveColabSettings();
          colabSetRuntime(Object.assign({}, prev, { busy: "stopping", action_error: null })); colabToast(target ? "Stopping worker..." : "Stopping Colab\u2026");
          const { res, data } = await request("/v1/colab/stop", target);
          window.__fwColabActionBusy = false; const after = preserve(Object.assign({}, prev, { busy: false }));
          if (!colabFail("Stop", "stop Colab", "/v1/colab/stop", after, res, data) && !colabHasStatus(data)) {
            const why = "Colab stop returned no status (HTTP " + res.status + "); checking /v1/colab/status"; colabSetRuntime(Object.assign(after, { status: "unknown", status_error: why }));
            colabToast("Colab stop sent, but fw-daemon returned no status; checking…");
          } else if (res && res.ok) {
            const next = preserve(colabMerge(prev, data, { busy: false, status_error: null })), st = colabStatusOf(next);
            window.__fwColabStatusAt = Date.now(); colabSetRuntime(next);
            colabToast(st === "stopped" ? "Colab stopped" : (st === "stopping" ? "Colab is stopping…" : "Colab stop returned status \"" + st + "\""));
            // "stopping" until teardown is verified: poll (lock held) until it settles.
            for (let t0 = Date.now(), n = st; n === "stopping" && Date.now() - t0 < window.__fwColabWatchMaxMs; n = colabStatusOf(window.__fwColabRuntime)) {
              window.__fwColabActionBusy = "stop"; await new Promise((r) => window.setTimeout(r, window.__fwColabWatchEveryMs)); await window.__fwRefreshColabStatus(true);
            }
            window.__fwColabActionBusy = false;
          }
          await window.__fwRefreshColabStatus(true); return true;
        };
        window.__fwColabClearLockAction = async function() {
          if (window.__fwColabActionBusy) return false; window.__fwColabActionBusy = "clear-lock"; const prev = Object.assign({}, window.__fwColabRuntime || {});
          const preserve = preserveColabSettings();
          const { res, data } = await request("/v1/colab/clear-lock", {}); window.__fwColabActionBusy = false;
          if (!colabFail("Clear lock", "clear the Colab lock", "/v1/colab/clear-lock", preserve({ ...prev, busy: false }), res, data)) {
            window.__fwColabStatusAt = Date.now();
            colabSetRuntime(preserve(colabMerge(prev, data, { busy: false, status_error: null, action_error: null })));
            colabToast("Colab lock cleared");
          }
          await window.__fwRefreshColabStatus(true); return true;
        };
        const saveColabSettings = patch => window.fwColabSettings.patch(patch).catch(() => ({ res: null, data: null }));
        window.__fwBindColabControls = function(root) {
          if (!root) return; root.querySelectorAll("[data-colab-always-active]").forEach((cb) => {
            cb.addEventListener("click", (e) => e.stopPropagation()); cb.addEventListener("change", async (e) => {
              e.stopPropagation(); const nextVal = Boolean(cb.checked), prevVal = Boolean((window.__fwColabRuntime || {}).always_active);
              if (window.fwColabSettings.pending) { cb.checked = prevVal; return; }
              cb.disabled = true;
              const { res, data } = await saveColabSettings({ always_active: nextVal });
              const body = data || {};
              if (res && res.ok && body.always_active === nextVal) {
                window.__fwColabRuntime = Object.assign({}, window.__fwColabRuntime, body);
                window.__fwColabStatusAt = Date.now();
                colabToast("Colab 24/7 " + (nextVal ? "enabled" : "disabled"));
              } else {
                cb.checked = window.__fwColabRuntime?.always_active ?? prevVal;
                colabToast(res ? "Could not update Colab 24/7: " + window.__fwFormatColabErr(data, res.status)
                  : "Could not reach /v1/colab/settings; is fw-daemon running?");
              }
              cb.disabled = false; colabRerender();
            });
          }); root.querySelectorAll("[data-colab-tier-select]").forEach((sel) => {
            sel.addEventListener("change", (e) => {
              window.__fwColabSelectedTier = String(e.target.value || "t4").toLowerCase(); window.__fwColabTierUserPicked = true; colabRerender();
            });
          }); root.querySelectorAll("[data-colab-runtime-cap]").forEach(input => {
            input.addEventListener("change", async e => {
              e.stopPropagation();
              if (!input.reportValidity() || window.fwColabSettings.pending) {
                input.value = window.__fwColabRuntime?.per_runtime_cu_cap ?? "";
                return;
              }
              input.disabled = true;
              const {res, data} = await saveColabSettings({
                per_runtime_cu_cap: input.value === "" ? null : input.valueAsNumber
              });
              input.disabled = false;
              colabPatch(res?.ok ? data : {action_error: "Could not save the per-runtime CU cap"});
            });
          }); root.querySelectorAll("[data-colab-limit]").forEach(sel => {
            sel.addEventListener("change", async e => {
              e.stopPropagation();
              if (window.fwColabSettings.pending) {
                sel.value = String(window.__fwColabRuntime?.fleet?.max_concurrent_runtimes ?? "");
                return;
              }
              sel.disabled = true;
              const {res, data} = await saveColabSettings({
                max_concurrent_runtimes: Number(sel.value)
              });
              sel.disabled = false;
              if (res?.ok) colabPatch(data);
              else colabPatch({action_error: "Could not save the runtime limit"});
            });
          }); root.querySelectorAll("[data-colab-action]").forEach((btn) => {
            btn.addEventListener("click", (e) => {
              e.stopPropagation(); if (btn.disabled || window.__fwColabActionBusy) return; const action = btn.getAttribute("data-colab-action");
              if (action === "start") { btn.disabled = true; window.__fwColabStartAction(window.__fwColabSelectedTier || "t4"); }
              else if (action === "stop") { btn.disabled = true; window.__fwColabStopAction(); }
              else if (action === "worker") {
                const idx = Number(btn.getAttribute("data-worker"));
                const worker = Number.isInteger(idx) ? window.__fwColabRuntime?.fleet?.runtimes?.[idx] : null;
                if (worker && worker.lease_id && !worker.pinned) {
                  btn.disabled = true;
                  window.__fwColabStopAction({runtime_id: worker.runtime_id, lease_id: worker.lease_id});
                }
              }
              else if (action === "clear-lock") { btn.disabled = true; window.__fwColabClearLockAction(); }
            });
          });
        };
      }
      /* fw-colab-controls:end */
      if (typeof window.__fwRefreshColabStatus === "function") {
        window.__fwRefreshColabStatus(false);
      }
    window.liveData = window.__fwLiveSnapshot = data;
    if (typeof window.__fwAiRoutingNotify === "function") {
      try { window.__fwAiRoutingNotify(); } catch (_) {}
    }
    const provs = (data && data.providers) || {};
    const hw = (data && data.hardware) || {};
    const svcs = (data && data.services) || {};
    const claude = provs.claude || {};
    const codex = provs.codex || {};
    const gemini = provs.gemini || {};
    const readPct = (raw) =>
      typeof raw === "number" && Number.isFinite(raw) && raw >= 0 && raw <= 100 ? raw : null;
    const readProviderPct = (raw) =>
      typeof raw === "number" && Number.isFinite(raw) && raw >= 0 ? raw : null;
    const SENSOR_BADGES = { fresh: "FRESH", stale: "STALE", uncertain: "UNCERTAIN", unknown: "UNKNOWN" };
    const readSensor = (env, fallbackRaw) => {
      if (env && typeof env === "object") {
        const rawSt = typeof env.state === "string" ? env.state.trim().toLowerCase() : "";
        const st = Object.prototype.hasOwnProperty.call(SENSOR_BADGES, rawSt) ? rawSt : "uncertain";
        const obs = Number.isFinite(env.observed_at_ms) ? env.observed_at_ms : null;
        const age = Number.isFinite(env.age_ms) ? env.age_ms : null;
        if (st === "unknown" || st === "uncertain") return { state: st, value: null, chartValue: NaN, badge: SENSOR_BADGES[st], observed_at_ms: obs, age_ms: age };
        const val = readPct(env.value);
        if (val === null) {
          const missSt = st === "stale" && env.value == null ? "stale" : "uncertain";
          return { state: missSt, value: null, chartValue: NaN, badge: SENSOR_BADGES[missSt], observed_at_ms: obs, age_ms: age };
        }
        return { state: st, value: val, chartValue: val, badge: SENSOR_BADGES[st], observed_at_ms: obs, age_ms: age };
      }
      if (fallbackRaw == null) return { state: "unknown", value: null, chartValue: NaN, badge: "UNKNOWN", observed_at_ms: null, age_ms: null };
      const val = readPct(fallbackRaw);
      if (val === null) return { state: "uncertain", value: null, chartValue: NaN, badge: "UNCERTAIN", observed_at_ms: null, age_ms: null };
      return { state: "fresh", value: val, chartValue: val, badge: "FRESH", observed_at_ms: null, age_ms: null };
    };

    // "Last good 5h 12% · 7d 40% at Dec 23 10:15", or "" when nothing good was read.
    const lastGoodText = (last) => {
      if (!last || typeof last !== "object") return "";
      const LABELS = { 300: "5h", 10080: "7d" };
      const shown = {};
      [[last.five_hour, 300], [last.seven_day, 10080], [last.primary, null], [last.secondary, null]].forEach(([w, min]) => {
        const label = w && LABELS[w.window_min != null ? w.window_min : min];
        if (label && !shown[label] && readProviderPct(w.pct) != null) shown[label] = label + " " + fmtPctOrUnknown(w.pct);
      });
      const parts = [shown["5h"], shown["7d"]].filter(Boolean);
      return parts.length ? "Last good " + parts.join(" · ") + " at " + fmtDateTimeShort(last.as_of || last.checked_at) : "";
    };
    // Adds what the numbers alone hide: the last good reading, its age, or a poll that just failed.
    const meterNote = (meter, unknown, note) => {
      if (unknown) return [note, lastGoodText(meter.last_ok)].filter(Boolean).join(" · ");
      if (meter.stale) return note + " · Stale since " + fmtDateTimeShort(meter.as_of || meter.checked_at);
      if (meter.last_error && meter.last_error.error) return note + " · Last poll failed (" + meter.last_error.error + ")";
      return note;
    };

    const cUnknown = !claude.ok || (claude.session_pct == null && claude.weekly_pct == null);
    const cNoOpen5h = !cUnknown && claude.session_pct == null && /no open window/i.test(String(provs.pace_line || ""));
    const c5 = (!cUnknown && claude.session_pct != null) ? readProviderPct(claude.session_pct) : null;
    const c5Exp = claude.session_elapsed_pct != null ? readProviderPct(claude.session_elapsed_pct) : null;
    const c7 = (!cUnknown && claude.weekly_pct != null) ? readProviderPct(claude.weekly_pct) : null;
    const c7Exp = claude.weekly_elapsed_pct != null ? readProviderPct(claude.weekly_elapsed_pct) : null;
    const cLevel = String(claude.level || provs.level || "unknown").toUpperCase();
    const cColor = cUnknown ? "muted" : (cLevel === "STOP" || (c5 != null && c5 >= 95) || (c7 != null && c7 >= 95) ? "danger" : ((c5 != null && c5 >= 80) || (c7 != null &&
      c7 >= 75) ? "amber" : "ok"));

    const xWeeklyOnly = codex.five_hour_applicable === false;
    const xUnknown = !codex.ok || (codex.session_pct == null && codex.weekly_pct == null);
    const x5 = (!xUnknown && !xWeeklyOnly && codex.session_pct != null) ? readProviderPct(codex.session_pct) : null;
    const x5Exp = (!xUnknown && !xWeeklyOnly && codex.session_elapsed_pct != null) ? readProviderPct(codex.session_elapsed_pct) : null;
    const x7 = (!xUnknown && codex.weekly_pct != null) ? readProviderPct(codex.weekly_pct) : null;
    const x7Exp = codex.weekly_elapsed_pct != null ? readProviderPct(codex.weekly_elapsed_pct) : null;
    const xColor = xUnknown ? "muted" : ((x5 != null && x5 >= 90) || (x7 != null && x7 >= 90) ? "danger" : ((x5 != null && x5 >= 75) || (x7 != null && x7 >= 75) ? "amber" : "accent"));

    const gUnknown = !gemini.ok || (gemini.session_pct == null && gemini.weekly_pct == null);
    const g5 = (!gUnknown && gemini.session_pct != null) ? readProviderPct(gemini.session_pct) : null;
    const g7 = (!gUnknown && gemini.weekly_pct != null) ? readProviderPct(gemini.weekly_pct) : null;
    const g5Exp = gemini.session_elapsed_pct != null ? readProviderPct(gemini.session_elapsed_pct) : null;
    const g7Exp = gemini.weekly_elapsed_pct != null ? readProviderPct(gemini.weekly_elapsed_pct) : null;
    const gColor = gUnknown ? "muted" : ((g5 != null && g5 >= 90) || (g7 != null && g7 >= 90) ? "danger" : ((g5 != null && g5 >= 75) || (g7 != null && g7 >= 75) ? "amber" : "ok"));

    const rawSensors = (data && typeof data === "object")
      ? ((data.sensors && typeof data.sensors === "object" && data.sensors)
        || (data.sensor_envelopes && typeof data.sensor_envelopes === "object" && data.sensor_envelopes) || {})
      : {};
    const waveInhibit = Boolean((data && data.wave_inhibit === true) || rawSensors.wave_inhibit === true);
    const sensorEnvelopes = {
      ram: readSensor(rawSensors.ram, hw.ram && hw.ram.used_pct),
      commit: readSensor(rawSensors.commit, hw.ram && hw.ram.commit_pct),
      cpu: readSensor(rawSensors.cpu, hw.cpu_pct),
      disk: readSensor(rawSensors.disk, hw.disk_c && hw.disk_c.used_pct),
      gpu: readSensor(rawSensors.gpu, hw.gpu && hw.gpu.used_pct),
      wave_inhibit: waveInhibit,
    };
    if (data && typeof data === "object") { data.sensor_envelopes = sensorEnvelopes; data.wave_inhibit = waveInhibit; }
    const sensorEl = typeof document !== "undefined" && document.getElementById ? document.getElementById("fwSensorStatus") : null;
    if (sensorEl) {
      const entries = [["CPU", sensorEnvelopes.cpu], ["RAM", sensorEnvelopes.ram], ["DISK", sensorEnvelopes.disk], ["GPU", sensorEnvelopes.gpu]];
      const worst = entries.some(([, e]) => e.state === "uncertain") ? "uncertain"
        : entries.some(([, e]) => e.state === "unknown") ? "unknown"
        : entries.some(([, e]) => e.state === "stale") ? "stale" : "fresh";
      const parts = waveInhibit ? ["WAVE INHIBIT"] : [];
      entries.forEach(([k, e]) => parts.push(k + " " + (e.value != null ? e.value + "% " : "") + e.badge));
      sensorEl.textContent = parts.join(" · ");
      if (sensorEl.dataset) { sensorEl.dataset.sensorState = worst; sensorEl.dataset.waveInhibit = waveInhibit ? "true" : "false"; }
    }
    const bonsaiUp = !!(svcs.bonsai && svcs.bonsai.up);
    const bonsaiLat = svcs.bonsai && svcs.bonsai.latency_ms != null ? svcs.bonsai.latency_ms + "ms" : "OFFLINE";
    const ramPct = sensorEnvelopes.ram.value;
    const commitPct = sensorEnvelopes.commit.value;
    const t3Up = !!(svcs.t3_code && svcs.t3_code.up);
    const t3Lat = svcs.t3_code && svcs.t3_code.latency_ms != null ? svcs.t3_code.latency_ms + "ms" : "OFFLINE";
    const cpuPct = sensorEnvelopes.cpu.value;
    const diskPct = sensorEnvelopes.disk.value;

    const ollamaUp = !!(svcs.ollama && svcs.ollama.up);

    const tgPools = Array.isArray(data && data.team_gate && data.team_gate.pools) ? data.team_gate.pools : [];
    const paceFromGate = (providerKey, used, exp, fallback) => {
      const pool = tgPools.find((pl) => Array.isArray(pl.meters) && pl.meters.some((m) => String(m).startsWith(providerKey + "/")));
      if (pool) {
        if (Array.isArray(pool.burn_providers) && pool.burn_providers.includes(providerKey)) return "Burn";
        if (pool.step_down === providerKey) return "Slow";
        if (pool.state === "hold") return "Hold";
        if (pool.state === "open") return "Auto";
      }
      if (used == null || exp == null) return fallback || "Auto";
      const g = Number(used) - Number(exp);
      if (g > 10) return "Hold";
      if (g > 1) return "Slow";
      if (g <= -3) return "Catch-up";
      return "Auto";
    };

