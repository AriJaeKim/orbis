(() => {
  "use strict";
  const DEPTH_KEY = "fw_clarify_depth_v1";

  function loadDepth() {
    const def = { mode: "comprehensive", count: 5 };
    try {
      const raw = JSON.parse(localStorage.getItem(DEPTH_KEY) || "null");
      if (raw && typeof raw === "object") {
        if (raw.mode === "quick" || raw.mode === "comprehensive" || raw.mode === "custom") def.mode = raw.mode;
        const c = parseInt(raw.count, 10);
        if (Number.isFinite(c) && c >= 1 && c <= 20) def.count = c;
      }
    } catch (_) {}
    return def;
  }

  let depthState = loadDepth();
  const depthListeners = [];
  function saveDepth(next) {
    depthState = {
      mode: (next.mode === "quick" || next.mode === "custom") ? next.mode : "comprehensive",
      count: Math.max(1, Math.min(20, parseInt(next.count, 10) || 5))
    };
    try { localStorage.setItem(DEPTH_KEY, JSON.stringify(depthState)); } catch (_) {}
    depthListeners.forEach((fn) => { try { fn(depthState); } catch (_) {} });
  }
  window.FW_CLARIFY_DEPTH = {
    get: () => ({ ...depthState }),
    set: (mode, count) => saveDepth({ mode: mode || depthState.mode, count: count != null ? count : depthState.count })
  };

  function makeInlineDepthControl(idPrefix) {
    const wrap = document.createElement("span");
    wrap.className = "fw-clarify-depth-wrap";
    wrap.id = idPrefix + "DepthWrap";

    const sel = document.createElement("select");
    sel.className = "fw-clarify-depth-sel";
    sel.id = idPrefix + "DepthSel";
    sel.setAttribute("aria-label", "Clarify depth");
    [
      ["comprehensive", "Comprehensive (Unlimited)"],
      ["quick", "Quick (2–3 Qs)"],
      ["custom", "Custom Qs"]
    ].forEach(([val, lbl]) => {
      const o = document.createElement("option");
      o.value = val;
      o.textContent = lbl;
      sel.appendChild(o);
    });

    const num = document.createElement("input");
    num.type = "number";
    num.min = "1";
    num.max = "20";
    num.className = "fw-clarify-depth-num";
    num.id = idPrefix + "DepthNum";
    num.setAttribute("aria-label", "Custom clarifying question count");
    num.title = "Number of clarifying questions (1–20)";

    const sync = (st) => {
      sel.value = st.mode;
      num.value = String(st.count);
      num.hidden = st.mode !== "custom";
    };
    sel.addEventListener("change", () => saveDepth({ mode: sel.value, count: depthState.count }));
    num.addEventListener("change", () => saveDepth({ mode: "custom", count: num.value }));
    depthListeners.push(sync);
    sync(depthState);

    wrap.append(sel, num);
    return wrap;
  }

  // 1. Clarify Depth is now embedded directly inside the Clarify pill when ON (see #fwOrbisUxFixesScript)
  document.getElementById("orchClarifyDepthWrap")?.remove();
  document.getElementById("compClarifyDepthWrap")?.remove();

  // 2. Mount Clarify Depth card in Settings -> General
  const genPage = document.getElementById("settingsPageGeneral");
  if (genPage && !document.getElementById("fwClarifyDepthSettingsCard")) {
    const card = document.createElement("div");
    card.className = "setting-group";
    card.id = "fwClarifyDepthSettingsCard";
    const title = document.createElement("div");
    title.className = "setting-title";
    title.textContent = "Clarify Depth";
    const desc = document.createElement("div");
    desc.className = "setting-desc";
    desc.textContent = "Controls how many clarifying questions are asked before executing when Clarify is ON. Default: Comprehensive (Unlimited).";

    const seg = document.createElement("div");
    seg.className = "fw-clarify-seg";
    const segBtns = [
      ["quick", "Quick (2–3 Qs)"],
      ["comprehensive", "Comprehensive (Unlimited)"],
      ["custom", "Custom (1–20)"]
    ].map(([mode, lbl]) => {
      const b = document.createElement("button");
      b.type = "button";
      b.setAttribute("data-clarify-mode", mode);
      b.textContent = lbl;
      b.addEventListener("click", () => saveDepth({ mode, count: depthState.count }));
      seg.appendChild(b);
      return b;
    });

    const customRow = document.createElement("div");
    customRow.style.cssText = "display:flex;align-items:center;gap:8px;margin-top:8px;";
    const customLbl = document.createElement("label");
    customLbl.textContent = "Question count (1–20):";
    customLbl.style.fontSize = "12px";
    const customInput = document.createElement("input");
    customInput.type = "number";
    customInput.min = "1";
    customInput.max = "20";
    customInput.className = "fw-clarify-depth-num";
    customInput.id = "settingsClarifyCustomCount";
    customInput.addEventListener("change", () => saveDepth({ mode: "custom", count: customInput.value }));
    customRow.append(customLbl, customInput);

    const syncSettings = (st) => {
      segBtns.forEach((b) => {
        const on = b.getAttribute("data-clarify-mode") === st.mode;
        b.classList.toggle("is-active", on);
        b.setAttribute("aria-pressed", String(on));
      });
      customInput.value = String(st.count);
      customRow.hidden = st.mode !== "custom";
    };
    depthListeners.push(syncSettings);
    syncSettings(depthState);

    card.append(title, desc, seg, customRow);
    genPage.insertBefore(card, genPage.querySelector(":scope > #fwPhoneSettingsGroup"));
  }

  // 3. Real end-to-end Clarify turn interceptor in Main Chat (#orchForm)
  const form = document.getElementById("orchForm") || document.querySelector("#orchPageOverlay form");
  const draft = document.getElementById("orchDraft");
  const stream = document.getElementById("orchStream");
  if (!form || !draft || !stream) return;

  let bypassClarifyOnce = false;
  let clarifyInFlight = false;
  let revision = 0;
  draft.addEventListener("input", () => ++revision);

  function watchDraft() {
    const value = draft.value, version = revision;
    const read = () => window.__fwComposerSnapshot?.() || { thread: window.__fwActiveChatThreadId, attachments: [] };
    const start = read();
    return () => {
      const now = read();
      const current = version === revision && value === draft.value && now.thread === start.thread &&
        now.route === start.route && now.uploads === start.uploads &&
        now.attachments.length === start.attachments.length &&
        now.attachments.every((file, i) => file === start.attachments[i]);
      if (!current) window.showToast?.("Draft or destination changed — review and resend");
      return current;
    };
  }
  function submitOnce() {
    bypassClarifyOnce = true;
    try { form.requestSubmit(); } finally { bypassClarifyOnce = false; }
  }

  function isClarifyEnabled() {
    const pill = document.getElementById("orchClarify");
    return !!(pill && pill.getAttribute("aria-checked") === "true");
  }

  function renderClarifyCard(origPrompt, payload, current) {
    const card = document.createElement("div");
    card.className = "fw-clarify-card";
    card.setAttribute("data-fw-clarify-card", "1");

    const head = document.createElement("div");
    head.className = "fw-clarify-card-head";
    const t = document.createElement("span");
    t.className = "fw-clarify-card-title";
    const modeLabel = payload.depth === "quick" ? "Quick" : (payload.depth === "custom" ? ("Custom · " + payload.questions.length + " Qs") : "Comprehensive");
    t.textContent = "Clarify (" + modeLabel + ")";
    const meta = document.createElement("span");
    meta.className = "fw-clarify-card-meta";
    meta.textContent = (payload.provider || "local") + (payload.model ? " · " + payload.model : "") + (payload.latency_ms ? " · " + (payload.latency_ms / 1000).toFixed(1) + "s" : "");
    head.append(t, meta);

    const list = document.createElement("div");
    list.className = "fw-clarify-q-list";
    const inputs = [];
    (payload.questions || []).forEach((q, idx) => {
      const item = document.createElement("div");
      item.className = "fw-clarify-q-item";
      const lbl = document.createElement("label");
      lbl.className = "fw-clarify-q-label";
      lbl.textContent = (idx + 1) + ". " + q;
      const inp = document.createElement("input");
      inp.type = "text";
      inp.className = "fw-clarify-q-input";
      inp.placeholder = "Your answer (optional)…";
      item.append(lbl, inp);
      list.appendChild(item);
      inputs.push({ q, inp });
    });

    const actions = document.createElement("div");
    actions.className = "fw-clarify-actions";
    const skipBtn = document.createElement("button");
    skipBtn.type = "button";
    skipBtn.className = "mini-btn";
    skipBtn.textContent = "Skip & Run Now";
    const runBtn = document.createElement("button");
    runBtn.type = "button";
    runBtn.className = "keycap-btn is-accent";
    runBtn.textContent = "Submit Answers & Run";
    actions.append(skipBtn, runBtn);

    function dispatchFinal(foldedPrompt) {
      if (!current()) return;
      skipBtn.disabled = true;
      runBtn.disabled = true;
      inputs.forEach((x) => { x.inp.disabled = true; });
      draft.value = foldedPrompt;
      draft.dispatchEvent(new Event("input", { bubbles: true }));
      submitOnce();
    }

    skipBtn.addEventListener("click", () => dispatchFinal(origPrompt));
    runBtn.addEventListener("click", () => {
      const answers = inputs
        .map((x, i) => ({ i: i + 1, q: x.q, a: x.inp.value.trim() }))
        .filter((x) => x.a.length > 0);
      if (!answers.length) {
        dispatchFinal(origPrompt);
        return;
      }
      const folded = origPrompt + "\n\nClarifications:\n" + answers.map((x) => x.i + ". " + x.q + "\nAnswer: " + x.a).join("\n");
      dispatchFinal(folded);
    });

    card.append(head, list, actions);
    stream.appendChild(card);
    stream.scrollTop = stream.scrollHeight;
    if (inputs[0]) inputs[0].inp.focus();
  }

  form.addEventListener("submit", async (event) => {
    if (window.__fwCurrentT3?.()) return;
    if (bypassClarifyOnce) {
      bypassClarifyOnce = false;
      return;
    }
    if (clarifyInFlight) {
      event.preventDefault();
      event.stopImmediatePropagation();
      return;
    }
    const rawDraft = draft.value.trim();
    if (rawDraft && typeof window.__fwParseNlModelRoute === "function") {
      const nlPre = window.__fwParseNlModelRoute(rawDraft);
      if (nlPre && nlPre.matched) {
        if (!nlPre.trailingPrompt) return;
        if (typeof window.__fwHandleNlModelRoute === "function") window.__fwHandleNlModelRoute(rawDraft);
        draft.value = nlPre.trailingPrompt;
      }
    }
    if (!isClarifyEnabled()) return;
    const origPrompt = draft.value.trim();
    if (!origPrompt) return;

    event.preventDefault();
    event.stopImmediatePropagation();
    const current = watchDraft();
    clarifyInFlight = true;

    const loading = document.createElement("div");
    loading.className = "fw-clarify-card";
    loading.textContent = "Clarifying (" + depthState.mode + ")…";
    stream.appendChild(loading);
    stream.scrollTop = stream.scrollHeight;

    try {
      let data;
      const activeMode = (document.documentElement.getAttribute("data-mode") || "default").toLowerCase();
      if (window.fwDemoActive?.() || window.FW_DEMO) {
        const byMode = {
          default: [
            "What does 'done' look like for you in plain English?",
            "Who will use this, and what's the #1 thing they should see or be able to do?",
            "Are there any parts you definitely want left as-is?",
            "Should this work on phone first, desktop, or both?",
            "How would you like to check the finished result?"
          ],
          vibe: [
            "What visual vibe, mood, or reference feel should this match?",
            "Walk through the ideal tap/click flow — what happens first and what feels rewarding?",
            "Should animations and glass surfaces feel subtle and calm or bold and expressive?",
            "Any mobile layout priorities or elements that should stay super clean and uncluttered?",
            "Are there existing components whose style we should match or elevate?"
          ],
          power: [
            "Which modules, API contracts, or data schemas are in scope vs. frozen?",
            "What failure modes, concurrency/lock boundaries, or security invariants must fail closed?",
            "Should this be a minimal surgical patch or a broader refactor across callers?",
            "What exact test suites, benchmarks, or gate checks define acceptance?",
            "Are there rollback, migration, or cross-environment sync constraints?"
          ]
        };
        const base = activeMode === "vibe" ? byMode.vibe : ((activeMode === "engineer" || activeMode === "complex") ? byMode.power : byMode.default);
        const qs = depthState.mode === "quick" ? base.slice(0, 3) : (depthState.mode === "custom" ? Array.from({ length: depthState.count }, (_, i) => base[i % base.length]) : base);
        data = { ok: true, depth: depthState.mode, mode: activeMode, questions: qs, provider: "Demo", model: "Clarify", latency_ms: 120 };
      } else {
        const rawClarifyProv = (document.getElementById("composerFamily")?.value || "Auto").trim();
        const rawClarifyMod = (document.getElementById("composerModel")?.value || "Auto").trim();
        const body = {
          prompt: origPrompt,
          mode: activeMode,
          depth: depthState.mode,
          count: depthState.count,
          provider: (!rawClarifyProv || /^auto$/i.test(rawClarifyProv)) ? "auto" : rawClarifyProv.toLowerCase(),
          model: (!rawClarifyMod || /^auto$/i.test(rawClarifyMod)) ? "" : rawClarifyMod,
          effort: "low"
        };
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const r = await fetch(V1_ROUTES.postClarify, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body)
        });
        if (!r.ok) throw Error();
        data = await r.json();
      }
      if (!current()) { loading.remove(); return; }
      if (!data?.ok || !Array.isArray(data.questions)) throw Error();
      loading.remove();
      if (data.questions.length) {
        renderClarifyCard(origPrompt, data, current);
      } else submitOnce();
    } catch (_) {
      if (!current()) { loading.remove(); return; }
      loading.textContent = "Clarify failed. Your draft is unchanged. ";
      for (const label of ["Retry", "Send original"]) {
        const button = document.createElement("button");
        button.type = "button";
        button.textContent = label;
        button.addEventListener("click", () => {
          loading.remove();
          if (!current() || clarifyInFlight) return;
          if (label === "Retry") form.requestSubmit();
          else submitOnce();
        });
        loading.append(button);
      }
    } finally {
      clarifyInFlight = false;
    }
  }, true);
})();
