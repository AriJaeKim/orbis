  function open(preferred, startPage) {
    if (!enabled()) return false;
    build();
    const b = bridge();
    st.mode = [preferred, b.getMode()].find((m) => roleOf(m)) || null;
    st.pages = pagesFor(st.mode);
    st.idx = 0;
    st.auth = null;
    st.authErr = null;
    st.authBusy = false;
    st.scriptOut = {};
    st.scriptBusy = {};
    st.showPrompt = false;
    st.safe = { status: "idle", detail: "", waived: false };
    st.cardIdx = 0;
    st.expertPage = 0;
    if (st.mode && st.pages.includes(startPage)) st.idx = st.pages.indexOf(startPage);
    if (!dlg.open) { try { dlg.showModal(); } catch (_) { dlg.setAttribute("open", ""); } }
    render();
    return true;
  }

  // ---- page 1: role ----
  function renderRole(body) {
    const grid = el("div", "fwt-roles");
    grid.setAttribute("role", "group");
    grid.setAttribute("aria-label", COPY.pages.role.title);
    const labels = bridge().modeLabels || {};
    CFG.roles.forEach((r) => {
      const b = el("button", "fwt-role");
      b.type = "button";
      b.dataset.role = r.key;
      b.setAttribute("aria-pressed", String(st.mode === r.key));
      b.append(el("span", "fwt-role-label", r.label), el("span", "fwt-role-desc", r.desc), el("span", "fwt-role-mode", (labels[r.key] || r.key) + " mode"));
      b.addEventListener("click", () => {
        st.mode = r.key;
        st.pages = pagesFor(r.key);
        grid.querySelectorAll(".fwt-role").forEach((x) => x.setAttribute("aria-pressed", String(x.dataset.role === r.key)));
        renderChrome();
      });
      grid.appendChild(b);
    });
    body.appendChild(grid);
  }

  // ---- page 2: what is Fleet Watch ----
  function renderAbout(body) {
    const c = COPY.about[st.mode] || COPY.about.default;
    body.appendChild(el("p", "fwt-lead", c.lead));
    const ul = el("ul", "fwt-list");
    c.points.forEach((p) => ul.appendChild(el("li", null, p)));
    body.appendChild(ul);
  }

  // ---- page 3: set up ----
  function providerInfo(key) {
    // A Run as Script result fills the pill for its own row even before (or without) Auto check.
    const ran = st.scriptOut[key] && st.scriptOut[key].status ? { status: st.scriptOut[key].status } : null;
    const checked = st.auth ? st.auth[key] : null;
    const a = checked && typeof checked === "object" && checked.status ? checked : ran;
    if (!a) return { text: st.auth ? COPY.setup.unknown : COPY.setup.notChecked, tone: null, hint: "" };
    const s = String(a.status);
    let hint = "";
    if (s === "auth_required" && a.login_cmd) hint = fill(COPY.setup.signInHint, { cmd: a.login_cmd });
    else if (s === "not_installed" && a.login_cmd) hint = fill(COPY.setup.installHint, { cmd: a.login_cmd });
    else if (s === "offline" && a.endpoint) hint = fill(COPY.setup.startHint, { endpoint: a.endpoint });
    return { text: CFG.statusText[s] || s, tone: CFG.statusTone[s] || "warn", hint };
  }
  function connectedCount() {
    if (!st.auth) return null;
    return CFG.providers.filter((p) => st.auth[p.key] && st.auth[p.key].status === CFG.connectedStatus).length;
  }

  async function checkProviders() {
    st.authBusy = true;
    st.authErr = null;
    if (page() === "setup") render("check");
    try { st.auth = await getJson(CFG.api.auth); } catch (e) { st.auth = null; st.authErr = errText(e); }
    st.authBusy = false;
    const R = window.FW_AI_ROUTING;
    if (R && typeof R.refresh === "function") R.refresh(true);
    if (dlg && dlg.open && page() === "setup") render("check");
  }

  function scriptRunner() {
    const W4 = window.FW_WAVE4_CONTROLS;
    return W4 && typeof W4.runProviderScript === "function" && typeof W4.renderScriptRun === "function" ? W4 : null;
  }
  async function runProviderScript(key) {
    const W4 = scriptRunner();
    if (!W4 || st.scriptBusy[key]) return;
    st.scriptBusy[key] = true;
    if (page() === "setup") render("script-" + key);
    const r = await W4.runProviderScript(key);
    st.scriptBusy[key] = false;
    st.scriptOut[key] = r;
    if (r && r.status && st.auth && typeof st.auth === "object") st.auth[key] = Object.assign({}, st.auth[key], { status: r.status });
    if (dlg && dlg.open && page() === "setup") render("script-" + key);
  }

  function promptBox(title, text) {
    const sec = section(title);
    const row = el("div", "fwt-prompt");
    const pre = el("pre", "fwt-prompt-text", text);
    pre.tabIndex = 0;
    const msg = msgEl("");
    msg.setAttribute("aria-live", "polite");
    const copyBtn = btn(COPY.setup.copy, "is-accent", async () => {
      const ok = await copyText(text);
      msg.textContent = ok ? COPY.setup.copied : COPY.setup.copyFailed;
      setTone(msg, ok ? "ok" : "bad");
    });
    row.append(pre, copyBtn);
    sec.append(row, msg);
    return sec;
  }

  function openProviderSetup() {
    const backdrop = document.getElementById("settingsBackdrop");
    if (dlg.open) dlg.close();
    if (typeof window.fwOpenSettings === "function") window.fwOpenSettings("providers");
    else {
      const openBtn = document.getElementById("openSettingsBtn");
      if (openBtn) openBtn.click();
      const tab = document.getElementById("settingsTabProviders");
      if (tab) tab.click();
    }
    // Come back to this page of the tour when Settings closes.
    if (!backdrop || !backdrop.classList.contains("is-open")) { dlg.showModal(); render(); return; }
    settingsWatch = new MutationObserver(() => {
      if (backdrop.classList.contains("is-open")) return;
      settingsWatch.disconnect();
      settingsWatch = null;
      if (!dlg.open) { dlg.showModal(); checkProviders(); }
    });
    settingsWatch.observe(backdrop, { attributes: true, attributeFilter: ["class"] });
  }

  function renderSetup(body) {
    const expert = CFG.expertRoles.includes(st.mode);
    const acts = el("div", "fwt-acts");
    const checkBtn = btn(st.authBusy ? COPY.setup.checking : COPY.setup.checkBtn, "is-accent", checkProviders, { "data-fwt-k": "check" });
    checkBtn.disabled = st.authBusy;
    acts.appendChild(checkBtn);
    if (expert) acts.appendChild(btn(COPY.setup.openSetup, null, openProviderSetup));
    body.appendChild(acts);

    const sec = section(COPY.setup.listTitle);
    sec.setAttribute("aria-live", "polite");
    const rows = el("div", "fwt-rows");
    CFG.providers.forEach((p) => {
      const info = providerInfo(p.key);
      const row = el("div", "fwt-row");
      const pill = el("span", "fwt-status", info.text);
      setTone(pill, info.tone);
      row.append(el("span", "fwt-row-name", p.label), pill);
      const W4 = scriptRunner();
      if (W4) {
        const busy = !!st.scriptBusy[p.key];
        const runBtn = btn(busy ? COPY.setup.runningScript : COPY.setup.runScript, "fwt-run", () => runProviderScript(p.key), { "data-fwt-k": "script-" + p.key, title: COPY.setup.runScriptTitle });
        runBtn.disabled = busy;
        row.appendChild(runBtn);
      }
      if (info.hint) row.appendChild(el("span", "fwt-row-hint", info.hint));
      if (W4 && st.scriptOut[p.key]) {
        const out = el("div", "fwt-runout");
        out.setAttribute("role", "log");
        out.setAttribute("aria-label", p.label + " script output");
        W4.renderScriptRun(out, st.scriptOut[p.key]);
        row.appendChild(out);
      }
      rows.appendChild(row);
    });
    CFG.manualProviders.forEach((name) => {
      const row = el("div", "fwt-row");
      row.append(el("span", "fwt-row-name", name), el("span", "fwt-status", COPY.setup.manualStatus), el("span", "fwt-row-hint", COPY.setup.manualHint));
      rows.appendChild(row);
    });
    sec.appendChild(rows);
    const n = connectedCount();
    if (st.authErr) sec.appendChild(msgEl(fill(COPY.setup.failed, { err: st.authErr }), "bad"));
    else if (n === 0) sec.appendChild(msgEl(COPY.setup.noneConnected, "warn"));
    else if (n) sec.appendChild(msgEl(fill(COPY.setup.someConnected, { n }), "ok"));
    body.appendChild(sec);

    const failed = !!st.authErr || n === 0;
    if (expert) body.appendChild(promptBox(COPY.setup.expertTitle, COPY.setup.expertPrompt));
    else if (failed || st.showPrompt) body.appendChild(promptBox(failed ? COPY.setup.failTitle : COPY.setup.promptTitle, COPY.setup.prompt));
    else body.appendChild(btn(COPY.setup.showPrompt, null, () => { st.showPrompt = true; render(); }));
  }

  // ---- page 4: settings (Coder / Expert) ----
  function routingSection() {
    const S = COPY.settings;
    const sec = section(S.routingTitle, S.routingHint);
    const R = window.FW_AI_ROUTING;
    if (!R || typeof R.setRouting !== "function") { sec.appendChild(msgEl(S.routingMissing, "bad")); return sec; }
    const seg = el("div", "fwt-seg");
    seg.setAttribute("role", "radiogroup");
    seg.setAttribute("aria-label", S.routingTitle);
    const autoB = btn(S.auto, null, null, { role: "radio" });
    const custB = btn(S.custom, null, null, { role: "radio" });
    seg.append(autoB, custB);
    const rows = el("div", "fwt-rows");
    const msg = msgEl("");
    msg.setAttribute("aria-live", "polite");
    sec.append(seg, rows, msg);
    const routeOf = (r) => ({ provider: r.provider, model: r.model, effort: r.effort });

    function paint() {
      const cur = R.getRouting();
      const custom = cur.mode === "custom";
      autoB.setAttribute("aria-checked", String(!custom));
      custB.setAttribute("aria-checked", String(custom));
      rows.textContent = "";
      const conn = R.connectedProviders();
      R.CFG.tasks.forEach((t) => {
        const r = R.pick(t.id);
        const row = el("div", "fwt-row");
        row.appendChild(el("span", "fwt-row-name", t.label));
        const mSel = el("select", "tool-select fwt-select");
        mSel.setAttribute("aria-label", t.label + " model");
        conn.forEach((k) => R.modelsFor(k).forEach((m) => {
          const o = el("option", null, R.CFG.providers[k].label + " · " + m);
          o.value = k + "|" + m;
          mSel.appendChild(o);
        }));
        const eSel = el("select", "tool-select fwt-select");
        eSel.setAttribute("aria-label", t.label + " effort");
        if (r && Array.from(mSel.options).some(o=>o.value===r.provider+"|"+r.model)) mSel.value=r.provider+"|"+r.model;
        const updateEfforts=()=>{
          const [key,model]=mSel.value.split("|");
          eSel.replaceChildren(...window.fwModelEfforts(R.CFG.providers[key]?.family,model).map(e=>new Option(e,e)));
        };
        updateEfforts();mSel.addEventListener("change",updateEfforts);
        if(r && Array.from(eSel.options).some(o=>o.value===r.effort))eSel.value=r.effort;
        mSel.disabled = eSel.disabled = !custom || !conn.length;
        const save = () => {
          const parts = mSel.value.split("|");
          R.setRouting({ routes: { [t.id]: { provider: parts[0], model: parts.slice(1).join("|"), effort: eSel.value } } });
          msg.textContent = S.saved;
          setTone(msg, "ok");
        };
        mSel.addEventListener("change", save);
        eSel.addEventListener("change", save);
        row.append(mSel, eSel);
        if (!r) row.appendChild(el("span", "fwt-row-hint", S.noRoute));
        rows.appendChild(row);
      });
      if (!conn.length) { msg.textContent = S.noProviders; setTone(msg, "warn"); }
    }
    autoB.addEventListener("click", async () => {
      await R.refresh(true);
      const routes = {};
      R.CFG.tasks.forEach((t) => { const r = R.autoRoute(t.id); if (r) routes[t.id] = routeOf(r); });
      R.setRouting({ mode: "auto", routes });
      paint();
      msg.textContent = S.autoDone;
      setTone(msg, "ok");
    });
    custB.addEventListener("click", () => {
      const have = R.getRouting().routes;
      const routes = {};
      R.CFG.tasks.forEach((t) => { if (!have[t.id]) { const r = R.autoRoute(t.id); if (r) routes[t.id] = routeOf(r); } });
      R.setRouting({ mode: "custom", routes });
      paint();
    });
    paint();
    R.refresh().then(() => { if (sec.isConnected) paint(); });
    return sec;
  }

  function pacingSection() {
    const S = COPY.settings;
    const sec = section(S.pacingTitle, S.pacingHint);
    const rows = el("div", "fwt-rows");
    const msg = msgEl(S.loading);
    msg.setAttribute("aria-live", "polite");
    sec.append(rows, msg);
    getJson(CFG.api.toggles).then((j) => {
      const pacing = j && j.provider_pacing;
      msg.textContent = "";
      if (!pacing || typeof pacing !== "object") { msg.textContent = S.pacingMissing; setTone(msg, "warn"); return; }
      CFG.pacingProviders.forEach(([key, label]) => {
        const cur = pacing[key];
        if (!cur || typeof cur !== "object") return;
        const row = el("div", "fwt-row");
        const sel = el("select", "tool-select fwt-select");
        sel.setAttribute("aria-label", label + " pacing");
        const modes = CFG.pacingModes.slice();
        if (cur.mode && !modes.some((m) => m[0] === cur.mode)) modes.push([cur.mode, cur.mode]);
        modes.forEach(([v, t]) => { const o = el("option", null, t); o.value = v; sel.appendChild(o); });
        sel.value = cur.mode || "";
        let prev = sel.value;
        sel.addEventListener("change", () => {
          const want = sel.value;
          sel.disabled = true;
          postJson(CFG.api.toggles, { provider_pacing: { [key]: { mode: want } } })
            .then(() => {
              prev = want;
              msg.textContent = fill(S.pacingSaved, { name: label, mode: sel.options[sel.selectedIndex].textContent });
              setTone(msg, "ok");
            })
            .catch((e) => { sel.value = prev; msg.textContent = fill(S.saveFailed, { err: errText(e) }); setTone(msg, "bad"); })
            .finally(() => { sel.disabled = false; });
        });
        row.append(el("span", "fwt-row-name", label), sel);
        rows.appendChild(row);
      });
      if (!rows.childElementCount) { msg.textContent = S.pacingMissing; setTone(msg, "warn"); }
    }).catch((e) => { msg.textContent = fill(S.loadFailed, { err: errText(e) }); setTone(msg, "bad"); });
    return sec;
  }

  function modulesSection() {
    const S = COPY.settings;
    const sec = section(S.modulesTitle, S.modulesHint);
    const rows = el("div", "fwt-rows");
    const msg = msgEl(S.loading);
    msg.setAttribute("aria-live", "polite");
    sec.append(rows, msg);
    getJson(CFG.api.live).then((j) => {
      const hooks = j?.hooks;
      const mods = hooks?.available && Array.isArray(hooks.modules)
        ? hooks.modules.filter(m => ["guard_commands", "guard_protected_branches",
          "guard_paths"].includes(m?.key) && typeof m.enabled === "boolean") : [];
      msg.textContent = "";
      if (!mods.length) { msg.textContent = S.modulesMissing; setTone(msg, "warn"); return; }
      if (hooks.enabled !== true) {
        rows.appendChild(el("p", "fwt-check-sub", hooks.enabled === false
          ? "Global guard config off" : "Global guard config unknown"));
      }
      mods.forEach((m) => {
        if (!m || typeof m.key !== "string") return;
        const name = m.label || m.key;
        const lab = el("label", "fwt-check");
        const cb = el("input");
        cb.type = "checkbox";
        cb.checked = m.enabled === true;
        const main = el("span", "fwt-check-main");
        main.appendChild(el("span", "fwt-check-title", name));
        if (m.desc) main.appendChild(el("span", "fwt-check-sub", m.desc));
        lab.append(cb, main);
        cb.addEventListener("change", () => {
          const want = cb.checked;
          if (!want && !window.confirm(fill(S.offConfirm, { name }))) { cb.checked = true; return; }
          cb.disabled = true;
          import("/assets/generated/v1-routes.js")
            .then(({ V1_ROUTES }) => postJson(V1_ROUTES.postHookModulesToggle, { key: m.key, enabled: want }))
            .then(() => { msg.textContent = fill(S.moduleSaved, { name, state: want ? "on" : "off" }); setTone(msg, "ok"); })
            .catch((e) => { cb.checked = !want; msg.textContent = fill(S.saveFailed, { err: errText(e) }); setTone(msg, "bad"); })
            .finally(() => { cb.disabled = false; });
        });
        rows.appendChild(lab);
      });
    }).catch((e) => { msg.textContent = fill(S.loadFailed, { err: errText(e) }); setTone(msg, "bad"); });
    return sec;
  }

  function renderSettings(body) {
    body.append(routingSection(), pacingSection(), modulesSection());
  }

  // ---- page 5: safe console check ----
  function safeText() {
    const C = COPY.check;
    if (st.safe.status === "running") return [C.running, null];
    if (st.safe.status === "ok") return [st.safe.detail, "ok"];
    if (st.safe.status === "failed") return [st.safe.detail, "bad"];
    return [C.idle, null];
  }
  function paintSafe() {
    if (!dlg) return;
    const [text, tone] = safeText();
    dlg.querySelectorAll("[data-fwt-safe]").forEach((n) => {
      n.textContent = (n.hasAttribute("data-fwt-safe-prefix") ? COPY.check.statusLabel : "") + text;
      setTone(n, tone);
    });
  }

  async function runSafeCheck() {
    if (st.safe.status === "running") return;
    st.safe = { status: "running", detail: "", waived: false };
    if (page() === "check") render("play"); else paintSafe();
    let res;
    try { res = await bridge().runSafeCheck(bridge().samplePrompt); } catch (e) { res = { ok: false, error: errText(e) }; }
    if (res && res.ok) {
      const ms = Number(res.latency_ms);
      const time = Number.isFinite(ms) ? " in " + (ms / CFG.msPerSecond).toFixed(1) + "s" : "";
      st.safe = { status: "ok", detail: fill(COPY.check.passed, { model: res.model || res.provider || "local", time }), waived: false };
    } else {
      const errObj = res && res.error;
      const errMsg = (errObj && typeof errObj === "object") ? (errObj.message || errObj.code || JSON.stringify(errObj)) : String(errObj || "no reply");
      st.safe = { status: "failed", detail: fill(COPY.check.failed, { err: errMsg }), waived: false };
    }
    if (dlg && dlg.open && page() === "check") render("play");
    else { paintSafe(); if (dlg && dlg.open) renderChrome(); }
  }

  function renderCheck(body) {
    const C = COPY.check;
    if (CFG.autoCheckRoles.includes(st.mode)) {
      body.appendChild(el("p", "fwt-lead", C.guidedLead));
      body.appendChild(btn(C.start, "is-accent fwt-big", () => {
        runSafeCheck();
        st.idx = st.pages.indexOf("tutorial");
        render();
      }));
      return;
    }
    body.appendChild(el("p", "fwt-lead", C.lead));
    const sec = section(C.promptTitle);
    const row = el("div", "fwt-prompt");
    const pre = el("pre", "fwt-prompt-text", bridge().samplePrompt);
    pre.tabIndex = 0;
    const play = btn("▶", "is-accent fwt-play", runSafeCheck, { "aria-label": C.play, title: C.play, "data-fwt-k": "play" });
    play.disabled = st.safe.status === "running";
    row.append(pre, play);
    const status = msgEl("");
    status.setAttribute("data-fwt-safe", "");
    status.setAttribute("aria-live", "polite");
    sec.append(row, status);
    body.appendChild(sec);
    if (st.safe.status === "failed") {
      body.appendChild(btn(C.waive, null, () => { st.safe.waived = true; next(); }));
    }
    paintSafe();
  }

