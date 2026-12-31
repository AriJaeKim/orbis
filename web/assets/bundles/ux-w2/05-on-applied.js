  // Verify the raw echo first. Sanitizing it could hide a missing field or dropped row.
  function onApplied(result, c = collectEngine(), routeSaved = false) {
    if (routeSaved && result?.ok) {
      const saved = result?.toggles?.auto_routing_rules;
      const pro = Array.isArray(saved) ? saved.filter((r) => r && typeof r.primary === "string") : null;
      const sent = c.routing_rules;
      const ok = pro && Array.isArray(sent) && pro.length === sent.length && sent.every((s, i) => {
        const r = pro[i];
        return r.id === s.id && r.name === s.name && r.primary === s.primary && r.enabled === s.enabled &&
          r.task_match === s.task_match && r.offload === s.offload && r.priority === s.priority &&
          Array.isArray(r.fallbacks) && r.fallbacks.length === s.fallbacks.length &&
          s.fallbacks.every((model, j) => r.fallbacks[j] === model);
      });
      if (!ok) return { ok: false, error: "daemon did not persist routing rules" };
      if (!c._routeEditedDuringSave) { rules = sanitizeRules(pro); writeRulesHidden(); }
      routingSaved = rules.length > 0; renderRules();
    }
    if (result?.ok) ({slot_refill: savedRefill, prefix_stagger_ms: savedStagger} = c.engine_settings);
    const settings = result?.ok ? { ...c.engine_settings, limits: c.limits } : store.get(CFG.engineKey);
    store.set(CFG.engineKey, { ...settings, saved_at: new Date().toISOString() });
    return { ok: true };
  }
  function initEngine() {
    const page = $("settingsPageEngine");
    if (!page || $("fwxLimitsGroup")) return;
    const limitsGroup = document.createElement("div");
    limitsGroup.className = "setting-group";
    limitsGroup.id = "fwxLimitsGroup";
    const numberBox = (id, label, attrs) => '<div class="fwx-limit-ctl"><input class="num-stepper-input mono" id="' + id +
      '" type="number" inputmode="numeric" aria-label="' + label + '" ' + attrs + '></div></div>';
    const numberRow = (id, name, desc, attrs) =>
      '<div class="setting-row"><div><div class="setting-name">' + name + '</div>' +
      '<div class="setting-desc">' + desc + '</div></div>' + numberBox(id, name, attrs);
    const rows = LIMITS.map((spec) =>
      '<div class="setting-row"><div><div class="setting-name">' + spec.name + '</div><div class="setting-desc">' + spec.desc + '</div></div>' +
      '<div class="fwx-limit-ctl"><input class="num-stepper-input mono" id="' + spec.id + '" type="number" min="1" step="1" inputmode="numeric" placeholder="∞" aria-label="' +
        spec.name + '" disabled>' +
      '<button class="fwx-unl" id="' + spec.id + 'Unl" type="button" role="switch" aria-checked="true" aria-label="' + spec.name + ' unlimited">∞ Unlimited</button></div></div>').join("");
    limitsGroup.innerHTML =
      '<div class="setting-group-label">Engine Limits &amp; Refill</div>' + rows +
      '<div class="setting-row"><div><div class="setting-name">Enable Refill Hook</div><div class="setting-desc">' +
      'Start queued work as soon as a slot frees up</div></div>' +
      '<button class="hw-toggle" id="fwxRefillToggle" type="button" role="switch" aria-checked="' + (CFG.refillDefault ? "true" : "false") + '" aria-label="Enable Refill Hook"></button></div>' +
      '<div class="setting-row"><div><div class="setting-name">Min Active Streams</div><div class="fwx-refill-copy">' +
      'Target for automatic refill<div id="fwxRefillStatus" role="status"></div></div></div>' +
      numberBox("fwxMinStreams", "Min Active Streams", 'min="1" value="' + CFG.minStreamsDefault + '"') +
      numberRow("fwxBurnStreams", "Min Streams During Burn", "Leave blank to use config.json, or 2. Above 2 also needs a higher max_heavy_local.",
        'min="1" max="' + CFG.limitMax + '" placeholder="Default"') +
      numberRow("fwxMaxStreams", "Max Active Streams", "Leave blank for unlimited streams. The maximum must be at least the minimum.",
        'min="1" max="' + CFG.limitMax + '" placeholder="Unlimited"') +
      numberRow("fwxMaxRamPct", "RAM Ceiling (%)", "Refill pauses at or above this percentage of host RAM.",
        'min="' + CFG.ramMinPct + '" max="' + CFG.ramMaxPct + '" value="' + CFG.ramDefaultPct + '"') +
      numberRow("fwxPrefixStagger", "Gap Between Similar Launches (ms)",
        "Space out agents on one model to reuse its cache. Blank uses config.json, or no gap.",
        'min="0" max="' + CFG.staggerMaxMs + '" step="100" placeholder="Default"');
    const routing = document.createElement("div");
    routing.className = "setting-group";
    routing.id = "fwxRoutingGroup";
    routing.innerHTML =
      '<input type="hidden" id="fwxRoutingJson" value="">' +
      '<details class="fwx-routing-details" id="fwxRoutingDetails">' +
        '<summary class="fwx-routing-summary">' +
          '<span class="fwx-routing-summary-left">' +
            '<span class="setting-group-label" style="margin:0;">Pro Routing Rules</span>' +
            '<span class="tag mono" id="fwxRoutingCount"></span>' +
            '<span class="tag">Used by Auto dispatch</span>' +
          '</span>' +
          '<span class="fwx-routing-chev" aria-hidden="true">▾</span>' +
        '</summary>' +
        '<div class="fwx-routing-body">' +
          '<div class="setting-desc">Match a task, then pick its primary model and the fallbacks to try next. ' +
            'Apply saves these rules to the daemon. For a matching task, Auto dispatch tries the models in order ' +
            'and skips any the provider does not serve. If none are served, it uses the Auto Routing tiers. ' +
            'For eligible tasks below high risk, Auto tries cloud offload after fallbacks. ' +
            'A text offload target selects that endpoint for text-only delegation.</div>' +
          '<div id="fwxRoutingList"></div>' +
          '<button class="keycap-btn fwx-rule-add" type="button" id="fwxRoutingAdd">+ Add Rule</button>' +
        '</div>' +
      '</details>';
    const anchor = $("settingsDelegationGroup");
    if (anchor && anchor.parentElement === page) { anchor.after(limitsGroup); limitsGroup.after(routing); }
    else { page.appendChild(limitsGroup); page.appendChild(routing); }

    LIMITS.forEach((spec) => {
      const input = $(spec.id), sw = $(spec.id + "Unl");
      sw.addEventListener("click", () => {
        const unlimited = !isOn(sw);
        setSwitch(sw, unlimited);
        input.disabled = unlimited;
        if (unlimited) { input.value = ""; input.removeAttribute("aria-invalid"); }
        else {
          if (parsePositive(input.value) == null) input.value = String(CFG.finiteDefaults[spec.key]);
          input.focus();
        }
      });
      input.addEventListener("input", () => setInvalid(input, !input.disabled && parsePositive(input.value) == null));
      input.addEventListener("change", () => {
        if (input.disabled) return;
        const n = parsePositive(Math.round(Number(input.value)));
        input.value = String(n == null ? CFG.finiteDefaults[spec.key] : n);
        input.removeAttribute("aria-invalid");
      });
    });
    const refill = $("fwxRefillToggle");
    refill.addEventListener("click", () => setSwitch(refill, !isOn(refill)));
    const minInput = $("fwxMinStreams");
    minInput.addEventListener("change", () => {
      const n = parsePositive(Math.round(Number(minInput.value)));
      minInput.value = String(n == null ? CFG.minStreamsDefault : n);
    });
    const hidden = $("fwxRoutingJson");
    hidden.addEventListener("change", () => {
      try { const r = sanitizeRules(JSON.parse(hidden.value)); if (r) { rules = r; renderRules(); } } catch (_) {}
    });
    $("fwxRoutingAdd").addEventListener("click", () => {
      if (rules.length >= CFG.rulesMax) return;
      let n = rules.length + 1, id = "custom-" + n;
      while (rules.some((r) => r.id === id)) id = "custom-" + (++n);
      const maxPriority = rules.reduce((m, r) => Math.max(m, r.priority || 0), 0);
      rules.push({ id, enabled: true, name: "Custom rule " + n, task_match: "custom", primary: DEFAULT_RULES[0].primary, fallbacks: [], offload: null, priority: Math.min(
        maxPriority + 10, CFG.priorityMax) });
      writeRulesHidden();
      renderRules();
    });
    writeRulesHidden();
    renderRules();
    applyEngineState(store.get(CFG.engineKey));
    window.fwUxW2.engineReady = serverToggles().then(t => {
      if (!t) return false;
      const engine = window.fwUx5Engine, es = t.engine_settings;
      if (es && typeof es === "object") window.fwEngineEnv.restore(es, engine?.accept);
      applyEngineState({...es, limits: es?.limits || t.limits, routing_rules: null}, engine?.accept);
      hydrateRouting(t.auto_routing_rules, engine?.accept);
      return true;
    });
  }

  /* ---------- (4) Orbis flowchart zoom ---------- */
  let zoom = 1;
  function initFlowZoom() {
    const wrap = $("orb-stage-wrap"), mount = $("orbFlowchartMount");
    if (!wrap || !mount || wrap.querySelector(".fwx-flow-zoom")) return;
    const saved = Number(store.get(CFG.zoomKey));
    zoom = Number.isFinite(saved) && saved >= CFG.zoomMin && saved <= CFG.zoomMax ? saved : 1;
    const bar = document.createElement("div");
    bar.className = "fwx-flow-zoom";
    bar.setAttribute("role", "toolbar");
    bar.setAttribute("aria-label", "Flowchart zoom");
    bar.innerHTML = '<button type="button" class="fwx-zoom-out" aria-label="Zoom out">−</button>' +
      '<button type="button" class="fwx-zoom-pct" id="fwxFlowZoomPct" title="Reset to 100%">100%</button>' +
      '<button type="button" class="fwx-zoom-in" aria-label="Zoom in">+</button>' +
      '<button type="button" class="fwx-zoom-fit" id="fwxFlowFit" title="Fit all 5 stages">Fit All</button>';
    wrap.appendChild(bar);
    const pct = bar.querySelector(".fwx-zoom-pct");
    const clamp = (z) => Math.min(CFG.zoomMax, Math.max(CFG.zoomMin, Math.round(z * 100) / 100));
    function apply(z) {
      pct.textContent = Math.round(z * 100) + "%";
      const grid = mount.querySelector(".orbis-flow__grid");
      if (!grid) return;
      const root = grid.parentElement;
      grid.style.width = ""; grid.style.transform = ""; grid.style.transformOrigin = "";
      if (root) { root.style.height = ""; root.style.overflow = ""; }
      if (Math.abs(z - 1) < 0.001 || mount.hidden) return;
      const w = grid.offsetWidth;
      if (!w) return;
      grid.style.width = (w / z) + "px";
      const h = grid.offsetHeight;
      const rootH = root ? root.offsetHeight : 0;
      grid.style.transformOrigin = "0 0";
      grid.style.transform = "scale(" + z + ")";
      if (root && rootH) { root.style.height = Math.max(0, rootH - h + h * z) + "px"; root.style.overflow = "clip"; }
    }
    function set(z, persist) {
      zoom = clamp(z);
      apply(zoom);
      if (persist !== false) store.set(CFG.zoomKey, zoom);
    }
    function fit() {
      let z = 1;
      apply(z);
      while (z > CFG.zoomMin && mount.scrollHeight > mount.clientHeight + 1) {
        z = clamp(z - CFG.fitStep);
        apply(z);
      }
      set(z);
    }
    bar.querySelector(".fwx-zoom-out").addEventListener("click", () => set(zoom - CFG.zoomStep));
    bar.querySelector(".fwx-zoom-in").addEventListener("click", () => set(zoom + CFG.zoomStep));
    pct.addEventListener("click", () => set(1));
    bar.querySelector(".fwx-zoom-fit").addEventListener("click", fit);
    mount.addEventListener("wheel", (ev) => {
      if (!ev.ctrlKey && !ev.metaKey) return;
      ev.preventDefault();
      set(zoom * (ev.deltaY < 0 ? 1.1 : 1 / 1.1));
    }, { passive: false });
    let raf = 0;
    const schedule = () => { if (raf) return; raf = requestAnimationFrame(() => { raf = 0; apply(zoom); }); };
    new MutationObserver(schedule).observe(mount, { childList: true, subtree: true, attributes: true, attributeFilter: ["hidden"] });
    window.addEventListener("resize", schedule);
    pct.textContent = Math.round(zoom * 100) + "%";
    window.fwUxW2.flowZoom = { set, fit, get: () => zoom, min: CFG.zoomMin };
  }

  function init() {
    initTokenEconomics();
    try { initEngine(); } catch (err) { console.warn("[FW] engine limits init failed", err); }
    // Deferred: W5 moves Providers/Engine nodes during its own init, after this script.
    setTimeout(() => { try { initGrid(); } catch (err) { console.warn("[FW] grid reorder init failed", err); } }, 0);
    try { initFlowZoom(); } catch (err) { console.warn("[FW] flow zoom init failed", err); }
  }
  window.fwUxW2 = {
    shippedTags, serverToggles, collectEngine, onApplied, applyLayout, currentLayout, resetLayout,
    resetSection, gridInfo, isGridReady: () => gridReady, lastDrop: () => lastDrop, config: CFG
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init); else init();
})();
