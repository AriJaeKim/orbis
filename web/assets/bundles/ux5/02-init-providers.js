  function initProviders() {
    const page = $("settingsPageProviders");
    if (!page || $("fwxProvShell")) return;
    const shell = document.createElement("div");
    shell.id = "fwxProvShell";
    shell.innerHTML =
      '<div id="fwxProviderUnlock" role="alert" hidden>Provider access requires authorization. ' +
      '<button type="button" class="mini-btn" id="fwxUnlockBtn">Sign in / Unlock</button>' +
      '<p>On the host computer, open <a href="http://127.0.0.1:39180/#login" rel="noreferrer">http://127.0.0.1:39180/#login</a> and follow the steps to Enable Login. ' +
      'Save the recovery codes privately, then return here and sign in.</p></div>' +
      '<div class="segmented fwx-subtabs" role="tablist" aria-label="Providers view">' +
      '<button class="seg-btn" type="button" role="tab" id="fwxTabQuick" aria-controls="fwxPaneQuick" data-fwx-subtab="quick">Quick Connect</button>' +
      '<button class="seg-btn" type="button" role="tab" id="fwxTabAdv" aria-controls="fwxPaneAdv" data-fwx-subtab="advanced">Advanced Granularity</button></div>' +
      '<div class="fwx-pane" id="fwxPaneQuick" role="tabpanel" aria-labelledby="fwxTabQuick"><div class="setting-group">' +
      '<div class="setting-row" style="padding-bottom:2px;"><div class="setting-group-label" style="margin:0;">Quick Connect</div>' +
      '<span style="display:flex;gap:6px;align-items:center;"><span class="tag mono" id="fwxQuickTag">checking…</span><button class="mini-btn" ' +
        'type="button" id="fwxQuickRefresh">Refresh</button></span></div>' +
      '<div class="setting-desc">' + (FWX_DEMO ? "Demo auth states (sanitized)." : "Live local auth status.") +
        ' Copy a login command, test the connection, or switch a provider off. API keys are sent to your daemon and the chosen API endpoint.</div>' +
      '<div class="fwx-prov-grid" id="fwxQuickGrid"></div><div class="fwx-adv-list" id="fwxCodexApi"></div></div></div>' +
      '<div class="fwx-pane" id="fwxPaneAdv" role="tabpanel" aria-labelledby="fwxTabAdv" hidden><div class="setting-group" id="fwxAdvGroup">' +
      '<div class="setting-row" style="padding-bottom:2px;"><div class="setting-group-label" style="margin:0;">Per-Provider Granularity</div><span class="tag ok mono">synced to daemon</span></div>' +
      '<div class="setting-desc">Auth mode, endpoint, default model, reasoning effort, parallel streams and pacing per provider. This tab stores only ' +
        'environment variable names. Manage Codex API keys in Quick Connect.</div>' +
      '<div class="fwx-adv-list" id="fwxAdvList"></div></div></div>';
    // The markup keeps the default address in case the guide or the origin is unusable.
    const hostLink = shell.querySelector("#fwxProviderUnlock a");
    try {
      hostLink.href = hostLink.textContent = window.fwConnectGuide.setupLink(window.location.origin);
    } catch { /* keep the default link */ }
    const advPane = shell.querySelector("#fwxPaneAdv");
    while (page.firstChild) advPane.appendChild(page.firstChild);
    page.appendChild(shell);
    const advListEl = document.getElementById("fwxAdvList");
    if (advListEl) advListEl.addEventListener("change", (ev) => {
      const card = ev.target && ev.target.closest ? ev.target.closest("[data-prov]") : null;
      if (card) card.setAttribute("data-fwx-dirty", "1");
    });
    if (typeof providerHelp === "function") shell.prepend(providerHelp("Auto Mode", "routing"));

    function setSub(which) {
      const quickOn = which !== "advanced";
      shell.querySelectorAll("[data-fwx-subtab]").forEach((b) => {
        const active = (b.dataset.fwxSubtab === "quick") === quickOn;
        b.classList.toggle("is-active", active); b.setAttribute("aria-selected", String(active)); b.tabIndex = active ? 0 : -1;
      });
      $("fwxPaneQuick").hidden = !quickOn; $("fwxPaneAdv").hidden = quickOn;
      store.set(KEYS.subtab, quickOn ? "quick" : "advanced");
    }
    shell.addEventListener("click", (ev) => {
      const t = ev.target.closest("button"); if (!t || !shell.contains(t)) return;
      if (t.dataset.fwxSubtab) return setSub(t.dataset.fwxSubtab);
      if (t.id === "fwxUnlockBtn") {
        $("closeSettingsBtn").click();
        window.__fwCheckAuthGate?.();
        $("fwAuthLoginOverlay")?.querySelector("input")?.focus();
        return;
      }
      if (t.id === "fwxQuickRefresh") { loadAuth(); hydrateQuickConnect(false); return; }
      if (t.dataset.apiAction) return saveApiProfile(t);
      if (t.dataset.fwxTest) return testProvider(t.dataset.fwxTest, t);
      if (t.dataset.fwxCopy) {
        const text = cmdOf(PROVIDERS.find((x) => x.id === t.dataset.fwxCopy));
        const done = () => { t.textContent = "Copied"; setTimeout(() => { t.textContent = "Copy"; }, 1200); };
        if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(text).then(done, () => { t.textContent = "Copy failed"; });
        else t.textContent = "Copy failed";
        return;
      }
      if (t.dataset.fwxOnoff) {
        toggleQuickConnect(t.dataset.fwxOnoff); return;
      }
      const segEl = t.closest("[data-fwx-seg]"), card = t.closest(".fwx-adv-card");
      if (segEl && card) {
        segEl.querySelectorAll(".seg-btn").forEach((b) => { const on = b === t; b.classList.toggle("is-active", on); b.setAttribute("aria-checked", String(on)); });
        const field = segEl.dataset.fwxSeg; saveAdv(card.dataset.prov, { [field]: t.dataset.value }, card);
        if (field === "authMode") { const env = card.querySelector('[data-fwx-adv="envVar"]'); if (env) env.disabled = t.dataset.value !== "api_key_env"; }
      }
    });
    shell.addEventListener("fw4:provider-status", (ev) => {
      const d = ev.detail || {}, card = ev.target && ev.target.closest && ev.target.closest(".fwx-prov-card");
      if (card && card.getAttribute("data-prov") === d.provider) applyCardStatus(d.provider, card, d.status);
    });
    shell.addEventListener("change", (ev) => {
      const el = ev.target, card = el.closest && el.closest(".fwx-adv-card"); if (!card || !el.dataset.fwxAdv) return;
      const id = card.dataset.prov, field = el.dataset.fwxAdv, err = card.querySelector('[data-fwx-err="' + field + '"]');
      if (field === "envVar" || field === "endpoint") {
        const r = field === "envVar" ? checkEnvName(el.value) : checkEndpoint(el.value);
        if (!r.ok) { if (err) err.textContent = r.msg; el.value = provAdv(id)[field]; return; }
        if (err) err.textContent = ""; el.value = r.value; saveAdv(id, { [field]: r.value }, card);
      } else if (field === "streams") {
        if (!el.reportValidity()) return;
        const next = el.value === "" ? "unlimited" : el.valueAsNumber;
        if (next !== "unlimited" && (!Number.isSafeInteger(next) || next < 1 || next > MAX_PARALLEL_STREAMS)) return;
        el.dataset.edited = "1";
        saveAdv(id, { streams: next }, card);
      } else saveAdv(id, { [field]: el.value }, card);
    });
    shell.addEventListener("paste", (ev) => {
      const el = ev.target; if (!el || el.dataset.fwxAdv !== "envVar") return;
      const text = (ev.clipboardData || window.clipboardData).getData("text");
      if (!checkEnvName(text).ok) { ev.preventDefault(); const err = el.closest(".fwx-adv-card").querySelector('[data-fwx-err="envVar"]'); if (err) err.textContent = checkEnvName(text).msg; }
    });
    renderQuick(); renderAdv(); setSub(store.get(KEYS.subtab, "quick")); loadAuth(); hydratePacing(); hydrateProviderStreams(); hydrateQuickConnect(true);
    const tab = $("settingsTabProviders");
    if (tab) tab.addEventListener("click", () => { if (!FWX_DEMO) { loadAuth(); hydratePacing(); hydrateQuickConnect(false); } });
    window.addEventListener("focus", hydratePacing); fwVisibleInterval(hydratePacing, 30000, 120000);
  }

  let quickEpoch = 0;
  function setQuickCardError(id, msg) {
    const out = $("fwxQuickGrid")?.querySelector('[data-prov="' + id + '"] [data-fwx-result]');
    if (!out) return;
    out.dataset.tone = msg ? "bad" : "";
    out.textContent = msg ? ("✕ " + msg) : "";
  }
  async function hydrateQuickConnect(useCached) {
    if (FWX_DEMO) return { ok: false, demo: true };
    const epoch = quickEpoch;
    try {
      let settings = null;
      if (useCached && window.fwUxW2 && typeof window.fwUxW2.serverToggles === "function") {
        settings = await window.fwUxW2.serverToggles();
      }
      if (!settings) {
        const r = await getToggles();
        settings = r.ok ? r.toggles : null;
      }
      if (!settings || typeof settings !== "object" || epoch !== quickEpoch) return { ok: false };
      const saved = settings.quick_connect && typeof settings.quick_connect === "object" ? settings.quick_connect : {};
      let changed = false;
      for (const p of PROVIDERS) {
        if (quickSaving[p.id]) continue;
        if (typeof saved[p.id] === "boolean" && quick[p.id] !== saved[p.id]) {
          quick[p.id] = saved[p.id];
          changed = true;
        }
      }
      if (changed) store.set(KEYS.quick, quick);
      renderQuick();
      return { ok: true, quick: Object.assign({}, quick) };
    } catch (_) {
      return { ok: false, error: "offline" };
    }
  }
  async function toggleQuickConnect(id) {
    const p = PROVIDERS.find((x) => x.id === id);
    if (!p || quickSaving[p.id]) return { ok: false, busy: true };
    const prevHad = Object.prototype.hasOwnProperty.call(quick, p.id);
    const prevVal = quick[p.id];
    const nextOn = !isOn(p);
    quick[p.id] = nextOn;
    if (FWX_DEMO) {
      store.set(KEYS.quick, quick);
      renderQuick();
      toast(p.name + (nextOn ? " ON" : " OFF"));
      return { ok: true, on: nextOn };
    }
    quickSaving[p.id] = true;
    quickEpoch += 1;
    renderQuick();
    const r = await postToggles({ quick_connect: { [p.id]: nextOn } });
    delete quickSaving[p.id];
    quickEpoch += 1;
    const echoedMap = r && r.ok && r.toggles && r.toggles.quick_connect && typeof r.toggles.quick_connect === "object"
      ? r.toggles.quick_connect : null;
    if (echoedMap && echoedMap[p.id] === nextOn) {
      for (const prov of PROVIDERS) {
        if (!quickSaving[prov.id] && typeof echoedMap[prov.id] === "boolean") quick[prov.id] = echoedMap[prov.id];
      }
      store.set(KEYS.quick, quick);
      renderQuick();
      setQuickCardError(p.id, "");
      toast(p.name + (nextOn ? " ON" : " OFF"));
      return { ok: true, on: nextOn };
    }
    if (prevHad) quick[p.id] = prevVal;
    else delete quick[p.id];
    renderQuick();
    const why = (r && r.error) ? r.error : "daemon did not confirm quick_connect";
    setQuickCardError(p.id, "Save failed (" + why + ")");
    toast("Could not save " + p.name + ": " + why);
    return { ok: false, reverted: true, error: why, on: isOn(p) };
  }

  /* ═════════ 2. ENGINE: explicit Apply Changes / Reset bar ═════════ */
  function initEngine() {
    const page = $("settingsPageEngine");
    if (!page || $("fwxEngineBar")) return;
    const bar = document.createElement("div");
    bar.className = "fwx-apply-bar";
    bar.id = "fwxEngineBar";
    bar.setAttribute("role", "region");
    bar.setAttribute("aria-label", "Engine settings changes");
    bar.innerHTML = '<span class="fwx-apply-status" id="fwxEngineStatus" role="status" aria-live="polite">No pending changes</span>' +
      '<span class="fwx-apply-btns"><button class="keycap-btn" type="button" id="fwxEngineReset" disabled>Reset</button>' +
      '<button class="keycap-btn is-accent" type="button" id="fwxEngineApply" disabled>Apply Changes</button></span>';
    page.appendChild(bar);
    const statusEl = $("fwxEngineStatus"), applyBtn = $("fwxEngineApply"), resetBtn = $("fwxEngineReset");
    // TLS, safety switches and automation have their own save handlers.
    const SEL = "#settingsDiskGateInput, #settingsTailscaleToggle, #settingsTailscaleHostsInput, #settingsPhoneBridgeToggle, " +
      "#fwxLimitsGroup input, #fwxLimitsGroup [role=switch], #fwxRoutingJson";
    const valueOf = el => el.matches('[role="switch"]') ? el.getAttribute("aria-checked") === "true" : el.value;
    // Keep references to the same controls when Safety reparents the routing editor.
    const controls = new Map(Array.from(document.querySelectorAll(SEL), el => ["#" + el.id, el]));
    const snapshot = () => Object.fromEntries(Array.from(controls, ([key, el]) => [key, valueOf(el)]));
    const routeKey = "#fwxRoutingJson", hostKey = "#settingsTailscaleHostsInput";
    let baseline = snapshot(), applying = false, resetting = false, hydrated = null;
    Promise.resolve(window.fwUxW2?.engineReady).catch(() => false).then(ok => { hydrated = !!ok; refresh(); });
    window.fwUx5Engine = {
      prefillHost(value) { baseline[hostKey] = value; },
      hostDirty: () => controls.get(hostKey)?.value !== baseline[hostKey],
      // Keep drafts, but make Reset target the server value. A limit and its Unlimited switch form one preference.
      accept(values) {
        let clean = true;
        for (const [id, value] of Object.entries(values)) {
          const key = "#" + id, el = controls.get(key);
          if (el && (valueOf(el) !== baseline[key] || (key === hostKey && window.fwEngineEnv.hostEdited))) clean = false;
          baseline[key] = value;
        }
        return clean;
      }
    };
    const dirtyKeys = () => Array.from(controls.keys()).filter(k => valueOf(controls.get(k)) !== baseline[k]);
    function refresh(note, tone) {
      const dirty = dirtyKeys(), waiting = !hydrated && dirty.length > 0;
      bar.dataset.dirty = dirty.length ? "1" : "0";
      resetBtn.disabled = !!applying || !dirty.length;
      applyBtn.disabled = resetBtn.disabled || waiting;
      if (waiting) note = hydrated === false ? "Could not load settings. Reload before applying." : "Loading saved settings...";
      if (note) { statusEl.textContent = note; statusEl.dataset.tone = tone || ""; }
      else { statusEl.dataset.tone = ""; statusEl.textContent = dirty.length ? (dirty.length + " unsaved change" + (dirty.length === 1 ? "" : "s")) : "No pending changes"; }
      try { document.dispatchEvent(new CustomEvent("fw:engine-dirty", { detail: { dirty: dirty.length, text: statusEl.textContent, tone: statusEl.dataset.tone || "" } }));
        } catch (err) { /* ignore */ }
    }
    function settle(ev) {
      if (!resetting && !applying && !bar.contains(ev.target)) refresh();
    }
    ["click", "change", "input"].forEach(type => page.addEventListener(type, settle));
    controls.get(routeKey)?.addEventListener("input", settle);
    applyBtn.addEventListener("click", async () => {
      const dirty = dirtyKeys();
      if (applying || !dirty.length) return;
      const routeDirty = dirty.includes(routeKey), draft = window.fwUxW2.collectEngine();
      if (routeDirty && draft.routingInvalid) return refresh("Fix the highlighted routing fields before applying.", "bad");
      if (dirty.length === 1 && routeDirty) {
        if (!hydrated) return;
        applyBtn.disabled = true; resetBtn.disabled = true;
        const routeValue = controls.get(routeKey).value;
        applying = postToggles({ auto_routing_rules: draft.routing_rules });
        const r = await applying;
        applying = false;
        if (!r.ok) return refresh("✗ Routing rules not saved: daemon rejected the change (" + r.error + ").", "bad");
        const routeEdited = controls.get(routeKey).value !== routeValue;
        draft._routeEditedDuringSave = routeEdited;
        const applied = window.fwUxW2.onApplied(r, draft, true);
        if (applied && applied.ok === false) return refresh("✗ Routing rules not saved: " + applied.error + ".", "bad");
        baseline[routeKey] = routeEdited ? routeValue : controls.get(routeKey).value;
        toast("Routing rules saved");
        return refresh(routeEdited ? "" : "✓ Routing rules saved to the daemon", routeEdited ? "" : "ok");
      }
      if (!hydrated || $("settingsDiskGateInput")?.reportValidity?.() === false) return;
      if (draft.refillInvalid) return refresh("Check the stream limits, RAM ceiling and launch gap before applying.", "bad");
      const now = snapshot(), w2 = window.fwUxW2.collectEngine();
      const payload = { engine_settings: {
        disk_free_gb: now["#settingsDiskGateInput"] ? Number(now["#settingsDiskGateInput"]) : null,
        tailscale_enabled: now["#settingsTailscaleToggle"], phone_https_bridge: now["#settingsPhoneBridgeToggle"],
        tailscale_hosts: window.fwEngineEnv.cleanTailnetHosts(now["#settingsTailscaleHostsInput"]), limits: w2.limits
      } };
      Object.assign(payload.engine_settings, w2.engine_settings);
      if (new TextEncoder().encode(payload.engine_settings.tailscale_hosts).length > 240) return refresh("Shorten the Tailnet host list to 240 UTF-8 bytes or fewer.", "bad");
      applyBtn.disabled = true; resetBtn.disabled = true;
      if (routeDirty) payload.auto_routing_rules = w2.routing_rules;
      statusEl.textContent = "Applying…"; statusEl.dataset.tone = "";
      applying = postToggles(payload);
      const r = await applying;
      applying = false;
      if (!r.ok) { refresh("✗ Not applied: daemon rejected the change (" + r.error + "). Changes are still unsaved.", "bad"); toast("Engine settings not applied: " + r.error); return; }
      store.set(KEYS.engine, payload.engine_settings);
      const current = snapshot(), changed = Object.keys(now).filter(k => current[k] !== now[k]);
      const routeEdited = routeDirty && current[routeKey] !== now[routeKey];
      w2._routeEditedDuringSave = routeEdited;
      const applied = window.fwUxW2.onApplied(r, w2, routeDirty);
      if (routeDirty && applied && applied.ok === false) { refresh("✗ Engine saved, but routing rules were not persisted (" + applied.error + ").", "bad"); return; }
      baseline = now;
      if (routeDirty && !routeEdited) baseline[routeKey] = controls.get(routeKey).value;
      if (!changed.length) {
        window.fwEngineEnv.restore(payload.engine_settings);
        baseline[hostKey] = controls.get(hostKey)?.value;
      }
      refresh(changed.length ? "" : "✓ Applied " + clock() + " · saved to the daemon", "ok");
      toast("Engine settings applied");
    });
    resetBtn.addEventListener("click", () => {
      const dirty = dirtyKeys();
      resetting = true;
      try {
        dirty.forEach((k) => {
          const el = controls.get(k);
          if (!el) return;
          const want = baseline[k];
          if (el.matches('[role="switch"]')) { if (valueOf(el) !== want) el.click(); return; }
          el.value = want;
          el.dispatchEvent(new Event("input", { bubbles: true }));
          el.dispatchEvent(new Event("change", { bubbles: true }));
        });
      } finally { resetting = false; }
      refresh("↺ Reverted to last applied settings", "ok");
    });
    refresh();
  }

  function init() {
    try { initProviders(); } catch (err) { console.warn("[FW] providers UX init failed", err); }
    try { initEngine(); } catch (err) { console.warn("[FW] engine apply bar init failed", err); }
  }
  window.fwUx5 = { getToggles, postToggles, queueToggles, checkEnvName, hydrateQuickConnect, toggleQuickConnect };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init); else init();
})();
