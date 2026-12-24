  function initDesktopGrid() {
    resetDesktopSections = (targetKeys, clearAll) => {
      const list = clearAll ? SECTIONS.map((s) => s.key) : (Array.isArray(targetKeys) ? targetKeys : []);
      list.forEach((tk) => {
        const root = document.querySelector((SECTIONS.find((s) => s.key === tk) || {}).root || "body");
        sectionContainers(tk).forEach((c) => {
          c.querySelectorAll(":scope > .fw-grid-drop-preview").forEach((p) => p.remove());
          Array.from(c.children).forEach((el) => {
            const id = el.dataset.sizeCard;
            if (!id) return;
            delete sizes[id];
            delete innerOrders[id];
            const bar = el.querySelector(":scope > .fw-size-tools, :scope > .fw-size-readout");
            const entry = originalInner.get(el);
            if (entry) entry.children.forEach((n) => el.insertBefore(n, bar));
            originalInner.delete(el);
            el.querySelectorAll(":scope > .fw-size-tools, :scope > .fw-size-readout, :scope > .fw-resize-edge, :scope > .fw-grid-drag-handle").forEach((n) => n.remove());
            expandedRects.delete(el);
            el.removeAttribute("data-fw-collapsed");
            delete el.dataset.sizeCard;
            delete el.dataset.fwCustomH;
            delete el.dataset.fwSizeLabel;
            el.style.removeProperty("--fw-col");
            el.style.removeProperty("--fw-row");
            el.style.removeProperty("--fw-columns");
            el.style.removeProperty("--fw-rows");
          });
          c.classList.remove("fw-size-grid");
        });
        originalInner.forEach((entry, ownerEl) => {
          if (root && root.contains(ownerEl)) {
            delete innerOrders[entry.key];
            entry.children.forEach((n) => {
              if (entry.anchor && entry.anchor.parentElement === ownerEl) ownerEl.insertBefore(n, entry.anchor);
              else ownerEl.appendChild(n);
            });
            originalInner.delete(ownerEl);
          }
        });
      });
      if (clearAll) {
        Object.keys(sizes).forEach((k) => delete sizes[k]);
        Object.keys(innerOrders).forEach((k) => delete innerOrders[k]);
        Object.keys(detachedItems).forEach((k) => {
          returnDetachedItemToOrigin(k, false);
          delete detachedItems[k];
        });
      } else {
        Object.keys(detachedItems).forEach((k) => {
          const rec = innerItemRegistry.get(k);
          if (!rec || !rec.el) return;
          const matchesSection = list.some((tk) => {
            const r = document.querySelector((SECTIONS.find((s) => s.key === tk) || {}).root || "body");
            return r && (r.contains(rec.el) || (innerGroupsByKey.get(rec.originKey) && r.contains(innerGroupsByKey.get(rec.originKey).ownerEl)));
          });
          if (matchesSection) {
            returnDetachedItemToOrigin(k, false);
            delete detachedItems[k];
          }
        });
      }
      store.set(sizeKey, sizes);
      store.set(sizeKey + ".order", innerOrders);
      store.set(sizeKey + ".detached", detachedItems);
      requestAnimationFrame(installResizeGrid);
    };

    const edit=document.createElement("button"); edit.type="button";edit.id="fwFullEdit";edit.className="keycap-btn";edit.textContent="Full Edit";edit.setAttribute("aria-pressed",
      "false");edit.title="Toggle Full Edit Mode: drag cards on the 24-column 2D grid, resize corners, reorder inner items, or pull elements out into another container or onto the grid";
    document.getElementById("openSettingsBtn")?.before(edit);
    edit.onclick=()=>{
      fullEdit=!fullEdit;
      edit.setAttribute("aria-pressed",String(fullEdit));
      edit.classList.toggle("is-accent",fullEdit);
      edit.textContent=fullEdit?"Full Edit: ON":"Full Edit";
      document.body.classList.toggle("fw-full-edit",fullEdit);
      originalInner.forEach(entry=>entry.children.forEach(n=>n.draggable=fullEdit));
      document.querySelectorAll("[data-fleet-top-btn], .fw5-tile-handle").forEach(n=>{ n.draggable = fullEdit; });
      if (!fullEdit) {
        cancelResize?.();
        cancelDrag2d?.();
        activeInnerDragToken = null;
        clearInnerDropHighlights();
        window.dispatchEvent(new CustomEvent("fw-full-edit-off"));
      }
      window.dispatchEvent(new CustomEvent("fw-full-edit-change", { detail: { enabled: fullEdit } }));
      requestAnimationFrame(installResizeGrid);
    };
    document.addEventListener("click",e=>{
      const reset=e.target.closest("[data-fwx-reset]");
      if(reset) {
        resetSection(reset.dataset.fwxReset);
      } else if (e.target.closest("[data-monitor-sub], [data-fleet-sub], #fwProjBackBtn, .fw-proj-card")) {
        requestAnimationFrame(installResizeGrid);
      }
    });
    let frame=0;
    const observer=new MutationObserver(records=>{
      if(frame || !records.some(r=>Array.from(r.addedNodes).some(n=>n.nodeType===1 && isCard(n))))return;
      frame=requestAnimationFrame(()=>{frame=0;installResizeGrid();});
    });
    containers().forEach(c=>observer.observe(c,{childList:true}));
    new MutationObserver(()=>requestAnimationFrame(installResizeGrid)).observe(document.documentElement,{attributes:true,attributeFilter:["data-mode"]});
    window.addEventListener("fw-tab-change",()=>requestAnimationFrame(installResizeGrid));
    document.addEventListener("fw-min-change",()=>requestAnimationFrame(installResizeGrid));
    if (typeof ResizeObserver === "function") {
      const resize = new ResizeObserver(() => {
        if (desktop.matches && !frame) frame = requestAnimationFrame(() => { frame = 0; installResizeGrid(); });
      });
      for (const id of ["fwAgentRules", "fwFleetCoachPanel"]) {
        const panel = document.getElementById(id);
        if (panel) resize.observe(panel);
      }
    }
    document.addEventListener("toggle",()=>requestAnimationFrame(installResizeGrid),true);
    desktop.addEventListener("change",()=>{
      if (!desktop.matches) { cancelDrag2d?.(); cancelResize?.(); }
      requestAnimationFrame(installResizeGrid);
    });
    requestAnimationFrame(installResizeGrid);
  }
  function initGrid() {
    containers();
    stampIds();
    addBars();
    initDesktopGrid();
    const local = store.get(LAYOUTS_KEY);
    const map = readLayouts();
    Object.keys(map).forEach((k) => applyLayout(map[k], k));
    if (!local && !Array.isArray(store.get(CFG.layoutKey))) {
      serverToggles().then((t) => {
        if (t && Array.isArray(t.grid_layout) && t.grid_layout.length && !store.get(LAYOUTS_KEY)) applyLayout(t.grid_layout);
      });
    }

    let hold = null;
    let drag = null;
    function cardFor(target) {
      if (!target || !target.closest || target.closest(IGNORE)) return null;
      const hits = [];
      containers().forEach((c) => {
        if (!c.contains(target)) return;
        let el = target;
        while (el && el.parentElement !== c) el = el.parentElement;
        if (el && isCard(el)) hits.push({ card: el, container: c });
      });
      // Innermost grid wins (e.g. a panel inside the Visualizer console, not the whole console).
      return hits.find((h) => !hits.some((o) => o !== h && h.card.contains(o.card))) || null;
    }
    function cancelHold() {
      if (!hold) return;
      clearTimeout(hold.timer);
      hold.card.classList.remove("fwx-holding");
      hold = null;
    }
    function clearMarks() { document.querySelectorAll(".fwx-drop-before, .fwx-drop-after").forEach((el) => el.classList.remove("fwx-drop-before", "fwx-drop-after")); }
    function target(x, y) {
      let best = null;
      const singleCol = drag && drag.container && drag.container.clientWidth <= 680;
      cardsOf(drag.container).forEach((el) => {
        if (el === drag.card || el.offsetParent === null) return;
        const r = el.getBoundingClientRect();
        const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
        const d = singleCol ? Math.abs(cy - y) : Math.hypot(cx - x, cy - y);
        const after = singleCol ? (y > cy) : (Math.abs(cy - y) > r.height / 4 ? y > cy : x > cx);
        if (!best || d < best.d) best = { el, d, after };
      });
      return best;
    }
    function blockCardDragScroll(ev) {
      if (ev.cancelable) ev.preventDefault();
    }
    function endDrag(commit) {
      if (!drag) return;
      const d = drag;
      document.removeEventListener("touchmove", blockCardDragScroll);
      drag = null;
      clearMarks();
      d.card.classList.remove("fwx-lifted");
      d.card.style.removeProperty("--fwx-dx");
      d.card.style.removeProperty("--fwx-dy");
      document.body.classList.remove("fwx-grid-dragging");
      try { d.card.releasePointerCapture(d.pointerId); } catch (_) {}
      const swallow = (ev) => { ev.stopPropagation(); ev.preventDefault(); };
      window.addEventListener("click", swallow, { capture: true, once: true });
      setTimeout(() => window.removeEventListener("click", swallow, { capture: true }), 0);
      if (commit && fullEdit && d.drop) {
        if (d.drop.after) d.drop.el.after(d.card); else d.drop.el.before(d.card);
        const key = gridSection.get(d.container) || "overview";
        lastDrop = { card: cardId(d.card), target: cardId(d.drop.el), after: d.drop.after, section: key };
        saveLayout(key).then((r) => toast(r && r.ok ? "Layout saved" : "Layout saved on this device"));
        const advPin = document.getElementById("newAdvancedOverview");
        if (advPin && advPin.parentElement) advPin.parentElement.appendChild(advPin);
      }
    }
    document.addEventListener("pointerdown", (ev) => {
      if (!fullEdit || ev.button !== 0 || drag) return;
      const hit = cardFor(ev.target);
      if (!hit) return;
      if (fullEdit && desktop.matches && hit.card.hasAttribute("data-size-card")) return;
      cancelHold();
      hold = { card: hit.card, container: hit.container, x: ev.clientX, y: ev.clientY, pointerId: ev.pointerId, timer: 0 };
      hit.card.classList.add("fwx-holding");
      hold.timer = setTimeout(() => {
        if (!hold) return;
        const h = hold;
        hold = null;
        h.card.classList.remove("fwx-holding");
        drag = { card: h.card, container: h.container, x: h.x, y: h.y, pointerId: h.pointerId, drop: null };
        document.addEventListener("touchmove", blockCardDragScroll, { passive: false });
        h.card.classList.add("fwx-lifted");
        document.body.classList.add("fwx-grid-dragging");
        try { h.card.setPointerCapture(h.pointerId); } catch (_) {}
      }, CFG.holdMs);
    });
    window.addEventListener("pointermove", (ev) => {
      if (hold && ev.pointerId === hold.pointerId && Math.hypot(ev.clientX - hold.x, ev.clientY - hold.y) > CFG.holdSlopPx) cancelHold();
      if (!drag || ev.pointerId !== drag.pointerId) return;
      ev.preventDefault();
      const singleCol = drag.container && drag.container.clientWidth <= 680;
      const dx = singleCol ? 0 : (ev.clientX - drag.x);
      const dy = ev.clientY - drag.y;
      drag.card.style.setProperty("--fwx-dx", dx + "px");
      drag.card.style.setProperty("--fwx-dy", dy + "px");
      clearMarks();
      drag.drop = target(ev.clientX, ev.clientY);
      if (drag.drop) drag.drop.el.classList.add(drag.drop.after ? "fwx-drop-after" : "fwx-drop-before");
    }, { passive: false });
    window.addEventListener("pointerup", (ev) => { cancelHold(); if (drag && ev.pointerId === drag.pointerId) endDrag(true); });
    const abortLayout=()=>{cancelHold();endDrag(false);cancelResize?.();cancelDrag2d?.();};
    window.addEventListener("fw-full-edit-off",abortLayout);
    window.addEventListener("blur",abortLayout);
    window.addEventListener("pointercancel",abortLayout);
    window.addEventListener("keydown", (ev) => { if (ev.key === "Escape") abortLayout(); });
    document.addEventListener("contextmenu", (ev) => { if (drag || hold) ev.preventDefault(); });
    gridReady = true;
  }
  function gridInfo() {
    return SECTIONS.map((s) => ({ key: s.key, grids: sectionContainers(s.key).length, cards: sectionContainers(s.key).reduce((n, c) => n + cardsOf(c).length, 0) }));
  }
  let gridReady = false;
  let lastDrop = null;

  /* ---------- (2) Engine limits, refill hook, routing ---------- */
  let rules = DEFAULT_RULES.map((r) => JSON.parse(JSON.stringify(r)));
  let routingSaved = false;
  let savedRefill = {}, savedStagger = null;
  function setSwitch(el, on) { el.setAttribute("aria-checked", on ? "true" : "false"); }
  function isOn(el) { return el && el.getAttribute("aria-checked") === "true"; }
  function parsePositive(value) {
    const n = Number(String(value).trim());
    return Number.isInteger(n) && n >= 1 && n <= CFG.limitMax ? n : null;
  }
  function setLimitUI(spec, value, accept) {
    const input = $(spec.id), sw = $(spec.id + "Unl"), unlimited = value == null;
    if (!input || !sw || !accept({[spec.id]: unlimited ? "" : String(value), [spec.id + "Unl"]: unlimited})) return;
    setSwitch(sw, unlimited);
    input.disabled = unlimited;
    input.value = unlimited ? "" : String(value);
    input.removeAttribute("aria-invalid");
  }
  function limitValue(spec) {
    const input = $(spec.id), sw = $(spec.id + "Unl");
    if (!input || !sw || isOn(sw)) return null;
    return parsePositive(input.value);
  }
  function writeRulesHidden() {
    const hidden = $("fwxRoutingJson");
    if (!hidden) return;
    hidden.value = JSON.stringify(rules);
    hidden.dispatchEvent(new Event("input"));
  }
  function ruleField(labelText, value, onInput, opts) {
    const label = document.createElement("label");
    label.textContent = labelText;
    const input = document.createElement("input");
    input.type = "text";
    input.value = value;
    input.spellcheck = false;
    input.autocomplete = "off";
    if (opts && opts.placeholder) input.placeholder = opts.placeholder;
    input.addEventListener("input", () => {
      const ok = onInput(input.value);
      if (ok === false) input.setAttribute("aria-invalid", "true"); else input.removeAttribute("aria-invalid");
      writeRulesHidden();
    });
    label.appendChild(input);
    return label;
  }
  function modelList(text) { return String(text).split(/[,>]+/).map((s) => s.trim()).filter(Boolean); }
  function modelChainField(rule) {
    const W4C = window.FW_WAVE4_CONTROLS;
    if (!W4C || typeof W4C.createModelCheckboxDropdown !== "function") {
      const f = document.createDocumentFragment();
      f.append(
        ruleField("Primary Model", rule.primary, (v) => { rule.primary = v.trim(); return SAFE_MODEL.test(rule.primary); }, { placeholder: "model id" }),
        ruleField("Fallback Chain", (rule.fallbacks || []).join(", "), (v) => { rule.fallbacks = modelList(v); return rule.fallbacks.length <= CFG.fallbacksMax &&
          rule.fallbacks.every((m) => SAFE_MODEL.test(m)); }, { placeholder: "model-a, model-b" })
      );
      return f;
    }
    const box = document.createElement("div");
    box.className = "fw4-chain-field";
    const cap = document.createElement("span");
    cap.textContent = "Model Chain (#1 = primary, then fallbacks in order)";
    const dd = W4C.createModelCheckboxDropdown([rule.primary].concat(rule.fallbacks || []).filter(Boolean), (chain) => {
      const ok = chain.length >= 1 && chain.length <= CFG.fallbacksMax + 1 && chain.every((m) => SAFE_MODEL.test(m));
      box.dataset.invalid = ok ? "0" : "1";
      rule.primary = chain[0] || ""; rule.fallbacks = chain.slice(1);
      writeRulesHidden();
    });
    box.append(cap, dd);
    return box;
  }
  function renderRules() {
    const list = $("fwxRoutingList");
    if (!list) return;
    const countEl = $("fwxRoutingCount");
    if (countEl) countEl.textContent = rules.length + (rules.length === 1 ? " rule" : " rules") + (routingSaved ? " · daemon" : " · not saved");
    list.replaceChildren();
    rules.forEach((rule) => {
      const box = document.createElement("div");
      box.className = "fwx-rule";
      box.dataset.off = rule.enabled ? "0" : "1";
      const head = document.createElement("div");
      head.className = "fwx-rule-head";
      const name = document.createElement("input");
      name.type = "text";
      name.className = "fwx-rule-name";
      name.value = rule.name;
      name.setAttribute("aria-label", "Rule name");
      name.addEventListener("input", () => { rule.name = name.value; setInvalid(name, !clean(name.value, 80)); writeRulesHidden(); });
      const sw = document.createElement("button");
      sw.type = "button";
      sw.className = "hw-toggle";
      sw.setAttribute("role", "switch");
      sw.setAttribute("aria-label", "Enable rule");
      setSwitch(sw, rule.enabled);
      sw.addEventListener("click", () => { rule.enabled = !rule.enabled; setSwitch(sw, rule.enabled); box.dataset.off = rule.enabled ? "0" : "1"; writeRulesHidden(); });
      head.append(name, sw);
      if (!DEFAULT_RULE_IDS.has(rule.id)) {
        const del = document.createElement("button");
        del.type = "button";
        del.className = "fwx-rule-del";
        del.textContent = "Delete";
        del.setAttribute("aria-label", "Delete rule " + rule.name);
        del.addEventListener("click", () => { rules = rules.filter((r) => r !== rule); writeRulesHidden(); renderRules(); });
        head.append(del);
      }
      const grid = document.createElement("div");
      grid.className = "fwx-rule-grid";
      grid.append(
        ruleField("Task Match", rule.task_match, (v) => { rule.task_match = v; return !!clean(v, 200); }, { placeholder: "review|audit" }),
        modelChainField(rule),
        ruleField("Offload Target", rule.offload || "", (v) => { rule.offload = v.trim() || null; return rule.offload == null || SAFE_MODEL.test(rule.offload); }, { placeholder: "none" })
      );
      box.append(head, grid);
      list.appendChild(box);
    });
    const add = $("fwxRoutingAdd");
    if (add) add.disabled = rules.length >= CFG.rulesMax;
  }
  function sanitizeRules(input) {
    if (!Array.isArray(input)) return null;
    const seen = new Set();
    const out = [];
    for (const r of input.slice(0, CFG.rulesMax)) {
      if (!r || typeof r !== "object") continue;
      const id = String(r.id || "");
      if (!SAFE_ID.test(id) || seen.has(id)) continue;
      seen.add(id);
      out.push({
        id,
        enabled: r.enabled !== false,
        name: String(r.name || id),
        task_match: String(r.task_match || ""),
        primary: String(r.primary || ""),
        fallbacks: Array.isArray(r.fallbacks) ? r.fallbacks.map(String) : [],
        offload: r.offload == null || r.offload === "" ? null : String(r.offload),
        priority: Number.isInteger(r.priority) ? Math.min(Math.max(r.priority, 0), CFG.priorityMax) : Math.min((out.length + 1) * 10, CFG.priorityMax)
      });
    }
    return out;
  }
  function validRules() {
    for (const r of rules) {
      const name = clean(r.name, 80), task = clean(r.task_match, 200), primary = String(r.primary || "").trim();
      const fallbacks = (r.fallbacks || []).map((m) => String(m).trim()).filter(Boolean);
      const offload = r.offload == null ? null : String(r.offload).trim() || null;
      if (!name || !task || !SAFE_MODEL.test(primary) || fallbacks.length > CFG.fallbacksMax ||
          !fallbacks.every((m) => SAFE_MODEL.test(m)) || (offload && !SAFE_MODEL.test(offload)) || !SAFE_ID.test(r.id)) return false;
    }
    return true;
  }
  function applyEngineState(state, accept = () => true) {
    if (!state || typeof state !== "object") return;
    const limits = state.limits && typeof state.limits === "object" ? state.limits : {};
    LIMITS.forEach((spec) => {
      const v = spec.key === "parallel_streams" ? state.parallel_streams : limits[spec.key];
      if (v === null || parsePositive(v) != null) setLimitUI(spec, v === null ? null : parsePositive(v), accept);
    });
    const refill = state.slot_refill, stagger = state.prefix_stagger_ms;
    const sync = (id, value) => { if (accept({[id]: value})) $(id).value = value; };
    if (stagger !== undefined) sync("fwxPrefixStagger", String((savedStagger = stagger) ?? ""));
    if (refill && typeof refill === "object") {
      if (typeof refill.enabled === "boolean" && $("fwxRefillToggle") && accept({fwxRefillToggle: refill.enabled})) setSwitch($("fwxRefillToggle"), refill.enabled);
      const min = parsePositive((savedRefill = refill).min_active_streams);
      if (min != null) sync("fwxMinStreams", String(min));
      sync("fwxBurnStreams", String(refill.burn_min_streams ?? ""));
      sync("fwxMaxStreams", String(refill.max_active_streams ?? ""));
      sync("fwxMaxRamPct", String(refill.max_ram_pct ?? CFG.ramDefaultPct));
    }
    const r = sanitizeRules(state.routing_rules);
    if (r && accept({fwxRoutingJson: JSON.stringify(r)})) { rules = r; writeRulesHidden(); renderRules(); }
  }
  // The daemon keeps Pro rows next to its tier rules in auto_routing_rules. Older local drafts stay unsaved.
  function hydrateRouting(list, accept) {
    if (!Array.isArray(list)) return;
    const pro = sanitizeRules(list.filter((r) => r && typeof r.primary === "string")) || [];
    routingSaved = pro.length > 0;
    const suggested = JSON.stringify(sanitizeRules(DEFAULT_RULES));
    if (routingSaved) applyEngineState({routing_rules: pro}, accept);
    else if (accept && JSON.stringify(rules) !== suggested) accept({fwxRoutingJson: suggested});
    renderRules();
  }
  function wireRules() {
    return rules.map((r) => ({ id: r.id, enabled: r.enabled !== false, name: clean(r.name, 80), task_match: clean(r.task_match, 200),
      primary: String(r.primary || "").trim(), fallbacks: (r.fallbacks || []).map((m) => String(m).trim()).filter(Boolean),
      offload: r.offload == null ? null : String(r.offload).trim() || null, priority: r.priority }));
  }
  function collectEngine() {
    const limits = {};
    LIMITS.forEach((spec) => { if (spec.key !== "parallel_streams") limits[spec.key] = limitValue(spec); });
    const minStreams = parsePositive($("fwxMinStreams").value);
    const maxInput = $("fwxMaxStreams"), maxStreams = parsePositive(maxInput.value);
    const burnInput = $("fwxBurnStreams"), burnStreams = parsePositive(burnInput.value);
    const ram = parsePositive($("fwxMaxRamPct").value);
    const gap = $("fwxPrefixStagger"), stagger = gap.value === "" ? null : Number(gap.value);
    const gapInvalid = gap.validity?.badInput || stagger % 1 !== 0 || stagger < 0 || stagger > CFG.staggerMaxMs;
    const refillInvalid = gapInvalid || minStreams == null || maxInput.validity?.badInput || burnInput.validity?.badInput ||
      (burnInput.value !== "" && (burnStreams == null || (maxStreams != null && burnStreams > maxStreams))) ||
      (maxInput.value !== "" && (maxStreams == null || maxStreams < minStreams)) ||
      ram == null || ram < CFG.ramMinPct || ram > CFG.ramMaxPct;
    const slot_refill = { enabled: isOn($("fwxRefillToggle")), min_active_streams: minStreams,
      ...(maxStreams !== null || savedRefill.max_active_streams != null ? {max_active_streams: maxStreams} : {}),
      ...(burnStreams !== null || savedRefill.burn_min_streams != null ? {burn_min_streams: burnStreams} : {}),
      ...(ram !== CFG.ramDefaultPct || savedRefill.max_ram_pct != null ? {max_ram_pct: ram} : {}) };
    return {
      engine_settings: { parallel_streams: limitValue(LIMITS[0]), slot_refill,
        ...(stagger !== null || savedStagger != null ? {prefix_stagger_ms: stagger} : {}) }, refillInvalid,
      limits, routing_rules: wireRules(), routingInvalid: !validRules()
    };
  }
