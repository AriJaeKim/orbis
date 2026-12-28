  function nameFromIntent(text, tab) {
    var words = String(text).replace(/[^A-Za-z0-9 ]+/g, " ").trim().split(/\s+/).filter(Boolean).slice(0, 6);
    if (!words.length) return "New " + tabById(tab).label.toLowerCase();
    var s = words.join(" ");
    return (s.charAt(0).toUpperCase() + s.slice(1)).slice(0, 60);
  }

  /** Deterministic, offline intent → draft parser. Always followed by normalizeRule before anything is saved. */
  function draftFromIntent(tabId, intent) {
    var text = String(intent || "").trim();
    var lc = text.toLowerCase();
    var name = nameFromIntent(text, tabId);
    var spec;
    if (tabId === "safety") {
      var action = /approv|confirm|\bask\b|human/.test(lc) ? "require_approval" : /\bwarn|alert|notify/.test(lc) ? "warn" : "block";
      var tool = /force.?push|\bgit\b|shell|command|bash|powershell|\brm\b/.test(lc) ? "shell"
        : /outbound|external|\bsend|email|slack|upload|publish|network|http/.test(lc) ? "outbound"
        : /\bfile|path|\.env|ssh|credential|secret|\bkey/.test(lc) ? "file" : "any";
      spec = { type: "safety", action: action, tool: tool };
      var quoted = text.match(/["'`]([^"'`]{2,120})["'`]/);
      if (/force.?push/.test(lc)) spec.pattern = "git push --force|git push -f";
      else if (quoted) spec.pattern = quoted[1];
      else if (tool === "outbound") spec.pattern = "send|post|upload|publish";
      if (/\.env|ssh|credential|secret|sensitive|private key/.test(lc)) { spec.paths = [".env", "**/.ssh/**", "**/credentials*"]; if (tool === "any") spec.tool = "file"; }
      spec.message = ("Rule: " + name).slice(0, 120);
    } else if (tabId === "hook") {
      var phase = /before|\bpre\b|prior/.test(lc) ? "pre_tool" : /after|\bpost\b/.test(lc) ? "post_tool" : /start|begin|launch/.test(lc) ? "session_start" : "on_idle";
      var trigger = /queue|floor|refill|backlog/.test(lc) ? "queue_below_floor" : /usage|quota|limit|pace/.test(lc) ? "usage_threshold"
        : /session end|finish|shutdown/.test(lc) ? "session_end" : phase === "session_start" ? "session_start" : "tool_call";
      var hAction = /refill|queue/.test(lc) ? "refill_queue" : /check|test|lint|verify/.test(lc) ? "run_check" : /block|deny|stop/.test(lc) ? "block" : /log|record/.test(lc) ? "log" : "notify";
      spec = { type: "hook", phase: phase, trigger: trigger, action: hAction };
      var fl = lc.match(/(?:below|under|floor of|floor)\D{0,6}(\d{1,3})/);
      if (trigger === "queue_below_floor") spec.floor = fl ? Number(fl[1]) : 3;
    } else if (tabId === "routing") {
      var map = [["opus", "claude-opus"], ["sonnet", "claude-sonnet"], ["codex", "codex"], ["neon", "gemini-neon"],
        ["helium", "gemini-helium"], ["hydrogen", "gemini-hydrogen"], ["carbon", "gemini-carbon"],
        ["bonsai", "local-bonsai"], ["ollama", "ollama"], ["colab", "colab-t4"], ["t4", "colab-t4"]];
      var found = [];
      map.forEach(function (pair) { var at = lc.indexOf(pair[0]); if (at >= 0 && found.map(function (f) { return f.m; }).indexOf(pair[1]) < 0) found.push({ at: at, m: pair[1] }); });
      found.sort(function (a, b) { return a.at - b.at; });
      var words = (lc.match(/\b(review|audit|verify|regression|sweep|build|test|refactor|summar\w+|research|triage)\b/g) || []).filter(function (w, i, a) { return a.indexOf(w) === i; });
      spec = { type: "routing", task_match: (words.join("|") || "*").slice(0, 80), models: found.map(function (f) { return f.m; }) };
      if (/remote|colab|offload/.test(lc)) spec.offload = "remote_pool";
      else if (/local/.test(lc)) spec.offload = "local_pool";
    } else {
      var cond = /\bram\b|memory/.test(lc) ? "ram_high" : /usage|quota|pace|over/.test(lc) ? "usage_over_pace" : /queue|empty|idle/.test(lc) ? "queue_empty" :
        /outbound|external|send/.test(lc) ? "outbound_action" : "always";
      var pAction = /hold|pause|stop/.test(lc) ? "hold_dispatch" : /approv|human|confirm/.test(lc) ? "require_approval" : /notify|alert|warn/.test(lc) ? "notify" : "throttle";
      var scope = /provider|claude|codex|gemini|ollama|bonsai/.test(lc) ? "provider" : /team/.test(lc) ? "team" : "fleet";
      spec = { type: "policy", scope: scope, condition: cond, action: pAction };
      var pct = lc.match(/(\d{1,3})\s*(?:%|percent|pct)/);
      if (pct) spec.threshold_pct = Math.min(100, Math.max(1, Number(pct[1])));
      else if (cond === "ram_high") spec.threshold_pct = 85;
      else if (cond === "usage_over_pace") spec.threshold_pct = 90;
    }
    return { name: name, enabled: true, fail_closed: true, spec: spec };
  }

  /* ═════════════════════════ 2. Model checkbox dropdown ═════════════════════════ */

  function cleanChain(list) {
    var seen = {}; var out = [];
    (Array.isArray(list) ? list : []).forEach(function (m) {
      if (typeof m !== "string") return;
      var t = m.trim();
      if (MODEL_RE.test(t) && !seen[t]) { seen[t] = true; out.push(t); }
    });
    return out.slice(0, CHAIN_MAX);
  }

  function createModelCheckboxDropdown(selectedModels, onChange) {
    ensureStyle();
    var chain = cleanChain(selectedModels);
    var open = false;
    var focusKey = null;
    var msg = "";

    var trigger = h("button", { type: "button", class: "fw4-btn", "aria-haspopup": "listbox", "aria-expanded": "false" });
    var panel = h("div", { class: "fw4-dd-panel", role: "group", "aria-label": "Model chain" });
    panel.hidden = true;
    var el = h("div", { class: "fw4 fw4-dd" }, [trigger, panel]);

    function emit() {
      if (typeof onChange === "function") { try { onChange(chain.slice()); } catch (_) { /* host errors must not break the control */ } }
    }
    function summary() {
      if (!chain.length) return "Select models ▾";
      return "#1 " + chain[0] + (chain.length > 1 ? "  +" + (chain.length - 1) + " fallback" + (chain.length > 2 ? "s" : "") : "") + " ▾";
    }
    function setOpen(v) {
      open = !!v;
      panel.hidden = !open;
      trigger.setAttribute("aria-expanded", open ? "true" : "false");
    }
    function move(i, d) {
      var j = i + d;
      if (j < 0 || j >= chain.length) return;
      var tmp = chain[i]; chain[i] = chain[j]; chain[j] = tmp;
      focusKey = chain[j] + "|" + (d < 0 ? "up" : "down");
      render(); emit();
    }
    function toggle(model, on) {
      var at = chain.indexOf(model);
      if (on && at < 0) {
        if (chain.length >= CHAIN_MAX) { msg = "Chain is limited to " + CHAIN_MAX + " models."; render(); return; }
        chain.push(model);
      } else if (!on && at >= 0) chain.splice(at, 1);
      msg = ""; focusKey = model + "|check";
      render(); emit();
    }
    function addCustom(input) {
      var v = String(input.value || "").trim();
      if (!v) return;
      if (!MODEL_RE.test(v)) { msg = "Use 1–60 safe characters (letters, digits, . _ : / @ + - space)."; render(); return; }
      if (chain.indexOf(v) >= 0) { msg = "Already in the chain."; render(); return; }
      if (chain.length >= CHAIN_MAX) { msg = "Chain is limited to " + CHAIN_MAX + " models."; render(); return; }
      chain.push(v); msg = ""; focusKey = "custom-input";
      render(); emit();
    }
    function row(model, idx) {
      var selected = idx >= 0;
      var id = "fw4-m-" + hashBase36(model) + "-" + Math.floor(Math.random() * 1e6).toString(36);
      var kids = [];
      if (selected) kids.push(h("span", { class: "fw4-badge", text: "#" + (idx + 1), title: idx === 0 ? "Primary" : "Fallback " + idx }));
      kids.push(h("input", {
        type: "checkbox", id: id, data: { key: model + "|check" }, props: { checked: selected },
        on: { change: function (e) { toggle(model, e.target.checked); } }
      }));
      kids.push(h("label", { for: id, class: "fw4-code", text: model }));
      if (selected) {
        kids.push(h("button", { type: "button", class: "fw4-btn fw4-sm", text: "↑", "aria-label": "Move " + model + " up", data: { key: model + "|up" }, props: { disabled: idx ===
          0 }, on: { click: function () { move(idx, -1); } } }));
        kids.push(h("button", { type: "button", class: "fw4-btn fw4-sm", text: "↓", "aria-label": "Move " + model + " down", data: { key: model + "|down" }, props: { disabled:
          idx === chain.length - 1 }, on: { click: function () { move(idx, 1); } } }));
      }
      return h("div", { class: "fw4-dd-item" }, kids);
    }
    function render() {
      trigger.textContent = summary();
      clear(panel);
      panel.appendChild(h("div", { class: "fw4-label", text: "Chain order (#1 is tried first)" }));
      if (!chain.length) panel.appendChild(h("div", { class: "fw4-label", text: "No models selected." }));
      chain.forEach(function (m, i) { panel.appendChild(row(m, i)); });
      var rest = MODEL_CATALOG.filter(function (m) { return chain.indexOf(m) < 0; });
      if (rest.length) {
        panel.appendChild(h("div", { class: "fw4-label", text: "Available" }));
        rest.forEach(function (m) { panel.appendChild(row(m, -1)); });
      }
      var custom = h("input", { type: "text", class: "fw4-input fw4-code", placeholder: "+ Custom model", "aria-label": "Custom model name", maxlength: "60", data: { key: "custom-input" } });
      custom.addEventListener("keydown", function (e) { if (e.key === "Enter") { e.preventDefault(); addCustom(custom); } });
      panel.appendChild(h("div", { class: "fw4-row", style: "margin-top:6px" }, [
        custom,
        h("button", { type: "button", class: "fw4-btn fw4-sm", text: "+ Custom model", on: { click: function () { addCustom(custom); } } })
      ]));
      if (msg) panel.appendChild(h("div", { class: "fw4-status fw4-bad", role: "alert", text: msg }));
      if (focusKey && open) {
        var nodes = panel.querySelectorAll("[data-key]");
        for (var i = 0; i < nodes.length; i++) {
          if (nodes[i].dataset.key === focusKey && !nodes[i].disabled) { nodes[i].focus(); break; }
        }
      }
      focusKey = null;
    }

    trigger.addEventListener("click", function () { setOpen(!open); if (open) render(); });
    el.addEventListener("keydown", function (e) { if (e.key === "Escape" && open) { e.preventDefault(); setOpen(false); trigger.focus(); } });
    function outside(e) {
      if (!el.isConnected) { root.document.removeEventListener("mousedown", outside); return; }
      if (open && !el.contains(e.target)) setOpen(false);
    }
    root.document.addEventListener("mousedown", outside);

    el.getValue = function () { return chain.slice(); };
    el.setValue = function (list) { chain = cleanChain(list); msg = ""; render(); };
    render();
    return el;
  }

  /* ═════════════════════════ 1. Rule builder ═════════════════════════ */

  async function loadRules() {
    if (isDemo()) { var l = lsGet("custom_rules", []); return Array.isArray(l) ? l : []; }
    var t = await getToggles();
    if (t && Array.isArray(t.custom_rules)) return t.custom_rules;
    var fb = lsGet("custom_rules", []);
    return Array.isArray(fb) ? fb : [];
  }
  async function saveRules(rules) { return persist("custom_rules", { custom_rules: rules }, rules); }

  function mountRuleBuilder(container, opts) {
    ensureStyle();
    opts = opts || {};
    var state = { tab: "safety", name: "", enabled: true, failClosed: true, spec: { type: "safety" }, specText: "{\n  \"type\": \"safety\"\n}", specError: null, intent: "", busy: false };
    var saved = [];

    var tabsEl = h("div", { class: "fw4-tabs", role: "tablist", "aria-label": "Rule type" });
    var intentEl = h("textarea", { class: "fw4-textarea", placeholder: "Describe it in plain English — e.g. “Never let agents force-push”", "aria-label": "Plain-English intent", maxlength: "400" });
    var aiBtn = h("button", { type: "button", class: "fw4-btn fw4-primary", text: "Use AI to Create" });
    var aiNote = h("div", { class: "fw4-status fw4-label", "aria-live": "polite" });
    var chipsEl = h("div", { class: "fw4-row", role: "group", "aria-label": "Starter templates" });
    var nameEl = h("input", { type: "text", class: "fw4-input", maxlength: "80", "aria-label": "Rule name", placeholder: "Rule name" });
    var enabledEl = h("input", { type: "checkbox", props: { checked: true }, id: "fw4-en-" + hashBase36(String(Math.random())) });
    var failEl = h("input", { type: "checkbox", props: { checked: true }, id: "fw4-fc-" + hashBase36(String(Math.random())) });
    var failNote = h("span", { class: "fw4-label" });
    var modelsHost = h("div");
    var specEl = h("textarea", { class: "fw4-textarea fw4-code", spellcheck: "false", "aria-label": "Rule spec (JSON)", style: "min-height:140px" });
    var previewEl = h("pre", { class: "fw4-pre fw4-code", "aria-label": "Normalized preview" });
    var verdictEl = h("div", { class: "fw4-status", role: "status", "aria-live": "polite" });
    var saveBtn = h("button", { type: "button", class: "fw4-btn fw4-primary", text: "Approve & Save" });
    var saveStatus = h("div", { class: "fw4-status", role: "status", "aria-live": "polite" });
    var savedEl = h("div", { class: "fw4-stack" });
    var dropdown = null;

    var root_ = h("div", { class: "fw4 fw4-stack" }, [
      tabsEl,
      h("div", { class: "fw4-stack" }, [
        h("label", { class: "fw4-label", text: "What should this do?" }),
        intentEl,
        h("div", { class: "fw4-row" }, [aiBtn, aiNote]),
        h("div", { class: "fw4-label", text: "Starter templates" }),
        chipsEl
      ]),
      h("div", { class: "fw4-card fw4-stack" }, [
        h("label", { class: "fw4-label", text: "Name" }), nameEl,
        h("div", { class: "fw4-row" }, [
          h("label", { class: "fw4-row", for: enabledEl.id }, [enabledEl, "Enabled"]),
          h("label", { class: "fw4-row", for: failEl.id }, [failEl, "Fail-closed"]),
          failNote
        ]),
        modelsHost,
        h("label", { class: "fw4-label", text: "Spec (JSON — edit freely, it is re-validated on every keystroke)" }),
        specEl
      ]),
      h("div", { class: "fw4-stack" }, [
        h("div", { class: "fw4-label", text: "Normalized preview" }),
        previewEl, verdictEl,
        h("div", { class: "fw4-row" }, [saveBtn, saveStatus])
      ]),
      h("div", { class: "fw4-stack" }, [h("div", { class: "fw4-label", text: "Saved custom rules" }), savedEl])
    ]);

    function currentDraft() {
      return { name: state.name, enabled: state.enabled, fail_closed: state.failClosed, spec: state.specError ? null : state.spec };
    }
    function syncSpecText() { state.specText = JSON.stringify(state.spec, null, 2); specEl.value = state.specText; state.specError = null; }
    function lockState() {
      var locked = state.tab === "safety" || (state.tab === "hook" && isObj(state.spec) && state.spec.phase === "pre_tool");
      if (locked) state.failClosed = true;
      failEl.checked = state.failClosed;
      failEl.disabled = !!locked;
      failNote.textContent = locked ? "Always on for safety rules and pre-tool hooks." : "Default on; turn off only for non-safety policies.";
    }
    function renderPreview() {
      lockState();
      var res;
      if (state.specError) res = { ok: false, errors: [state.specError], rule: null };
      else res = normalizeRule(state.tab, currentDraft());
      clear(verdictEl);
      if (res.ok) {
        previewEl.textContent = JSON.stringify(res.rule, null, 2);
        verdictEl.className = "fw4-status fw4-ok";
        verdictEl.textContent = "✓ Valid" + (res.rule.fail_closed ? " — fail_closed: true" : "") + ". Review, then approve.";
      } else {
        previewEl.textContent = "(no valid rule yet)";
        verdictEl.className = "fw4-status fw4-bad";
        res.errors.forEach(function (e) { verdictEl.appendChild(h("div", { text: "✗ " + e })); });
      }
      saveBtn.disabled = !res.ok || state.busy;
      state.lastResult = res;
    }
    function renderTabs() {
      clear(tabsEl);
      TABS.forEach(function (t) {
        tabsEl.appendChild(h("button", {
          type: "button", class: "fw4-btn", role: "tab", text: t.label, "aria-selected": t.id === state.tab ? "true" : "false",
          on: { click: function () { selectTab(t.id); } }
        }));
      });
      clear(chipsEl);
      TEMPLATES.forEach(function (tpl) {
        chipsEl.appendChild(h("button", { type: "button", class: "fw4-chip", text: tpl.label, title: tpl.intent, on: { click: function () { applyTemplate(tpl); } } }));
      });
    }
    function renderModels() {
      clear(modelsHost);
      dropdown = null;
      if (state.tab !== "routing") return;
      var models = state.spec && Array.isArray(state.spec.models) ? state.spec.models : [];
      dropdown = createModelCheckboxDropdown(models, function (list) {
        if (!isObj(state.spec)) state.spec = { type: "routing" };
        state.spec.models = list;
        syncSpecText(); renderPreview();
      });
      modelsHost.appendChild(h("div", { class: "fw4-label", text: "Model chain (primary + fallbacks)" }));
      modelsHost.appendChild(dropdown);
    }
    function refresh() {
      nameEl.value = state.name;
      enabledEl.checked = state.enabled;
      specEl.value = state.specText;
      renderTabs(); renderModels(); renderPreview();
    }
    function selectTab(id) {
      state.tab = id;
      state.spec = { type: id };
      syncSpecText();
      aiNote.textContent = "";
      refresh();
    }
    function applyTemplate(tpl) {
      state.tab = tpl.tab;
      state.name = tpl.name;
      state.enabled = true; state.failClosed = true;
      state.spec = JSON.parse(JSON.stringify(tpl.spec));
      state.intent = tpl.intent; intentEl.value = tpl.intent;
      syncSpecText();
      aiNote.textContent = "Template loaded — review the preview.";
      refresh();
    }
    async function runAi() {
      var text = intentEl.value.trim();
      if (!text) { aiNote.className = "fw4-status fw4-bad"; aiNote.textContent = "Describe the rule first."; return; }
      if (containsSecret(text)) { aiNote.className = "fw4-status fw4-bad"; aiNote.textContent = "Remove the secret from the description — it is never used."; return; }
      aiBtn.disabled = true;
      var draft = null; var how = "deterministic parser";
      try {
        if (typeof opts.aiDraft === "function") {
          aiNote.className = "fw4-status fw4-label";
          aiNote.textContent = "Drafting with your low-tier model…";
          var out = await opts.aiDraft(text, state.tab, draftFromIntent(state.tab, text));
          if (isObj(out) && isObj(out.draft)) { draft = out.draft; how = (typeof out.via === "string" && out.via) ? out.via : "AI"; }
          else if (isObj(out)) { draft = out; how = "AI"; }
        }
      } catch (_) { draft = null; }
      if (!draft) draft = draftFromIntent(state.tab, text);
      state.name = typeof draft.name === "string" ? draft.name : state.name;
      state.enabled = draft.enabled !== false;
      state.failClosed = draft.fail_closed !== false;
      state.spec = isObj(draft.spec) ? draft.spec : { type: state.tab };
      syncSpecText();
      aiNote.className = "fw4-status fw4-label";
      aiNote.textContent = "Drafted by the " + how + " — every field is re-checked below before you can save.";
      aiBtn.disabled = false;
      refresh();
    }
    async function save() {
      var res = state.lastResult;
      if (!res || !res.ok) return;
      state.busy = true; saveBtn.disabled = true;
      saveStatus.className = "fw4-status"; saveStatus.textContent = "Saving…";
      var rules = (await loadRules()).filter(function (r) { return r && r.id !== res.rule.id; });
      if (rules.length >= RULES_MAX) {
        saveStatus.className = "fw4-status fw4-bad";
        saveStatus.textContent = "Rule limit reached (" + RULES_MAX + ").";
        state.busy = false; renderPreview(); return;
      }
      rules.push(res.rule);
      var r = await saveRules(rules);
      saveStatus.className = "fw4-status " + (r.ok ? "fw4-ok" : "fw4-warn");
      saveStatus.textContent = describeResult(r);
      state.busy = false;
      saved = rules;
      renderSaved(); renderPreview();
      if (typeof opts.onSaved === "function") { try { opts.onSaved(res.rule, r); } catch (_) { /* ignore */ } }
    }
    async function removeRule(id) {
      var rules = saved.filter(function (r) { return r.id !== id; });
      var r = await saveRules(rules);
      saved = rules;
      saveStatus.className = "fw4-status " + (r.ok ? "fw4-ok" : "fw4-warn");
      saveStatus.textContent = "Removed. " + describeResult(r);
      renderSaved();
    }
    function renderSaved() {
      clear(savedEl);
      if (!saved.length) { savedEl.appendChild(h("div", { class: "fw4-label", text: "None yet." })); return; }
      saved.forEach(function (r) {
        savedEl.appendChild(h("div", { class: "fw4-row" }, [
          h("span", { class: "fw4-badge", text: String(r.kind) }),
          h("span", { text: String(r.name) }),
          r.fail_closed ? h("span", { class: "fw4-label", text: "fail-closed" }) : null,
          h("button", { type: "button", class: "fw4-btn fw4-sm", text: "Remove", "aria-label": "Remove rule " + String(r.name), on: { click: function () { removeRule(r.id); } } })
        ]));
      });
    }

    nameEl.addEventListener("input", function () { state.name = nameEl.value; renderPreview(); });
    enabledEl.addEventListener("change", function () { state.enabled = enabledEl.checked; renderPreview(); });
    failEl.addEventListener("change", function () { state.failClosed = failEl.checked; renderPreview(); });
    specEl.addEventListener("input", function () {
      state.specText = specEl.value;
      try {
        var parsed = JSON.parse(specEl.value);
        state.spec = parsed; state.specError = null;
        if (dropdown && isObj(parsed) && Array.isArray(parsed.models)) dropdown.setValue(parsed.models);
      } catch (_) { state.specError = "Spec is not valid JSON."; }
      renderPreview();
    });
    aiBtn.addEventListener("click", runAi);
    saveBtn.addEventListener("click", save);

    clear(container);
    container.appendChild(root_);
    syncSpecText();
    refresh();
    renderSaved();
    loadRules().then(function (rules) { saved = rules; renderSaved(); });

    return {
      el: root_,
      getDraft: function () { return normalizeRule(state.tab, currentDraft()); },
      reload: function () { return loadRules().then(function (rules) { saved = rules; renderSaved(); return rules; }); }
    };
  }

  /* ═════════════════════════ 3. Provider quotas & pace ═════════════════════════ */

  var PACING_PROVIDERS = [["claude", "Claude"], ["codex", "Codex"], ["gemini", "Gemini"], ["bonsai", "Bonsai"], ["ollama", "Ollama"]];
  var PACING_MODES = window.ORBIS_PACING_MODES.map(function (m) { return [m.wire, m.label]; });
  var PACING_DEFAULT = { mode: "auto", reserve_5h_pct: 15, hard_cap_pct: 85, max_streams: null };
  var RESERVE_WARN_PCT = 50; // Same limit as RESERVE_5H_WARN_PCT in toggles/providers.rs.
  var RESET_BURN_DISABLED_MINS = 0;
  var DEMO_RESET_BURN_MAX_MINS = 180;

  var MAX_PARALLEL_STREAMS = 64;
  var STREAMS_MAX = MAX_PARALLEL_STREAMS;
  var STREAMS_DEFAULT = 4;

  function isInt(n) { return typeof n === "number" && isFinite(n) && Math.floor(n) === n; }
  function coercePacing(row) {
    row = isObj(row) ? row : {};
    var mode = typeof row.mode === "string" ? row.mode.replace("-", "_").toLowerCase() : "";
    var out = {
      mode: mode || PACING_DEFAULT.mode,
      reserve_5h_pct: Number.isFinite(row.reserve_5h_pct) && row.reserve_5h_pct >= 0 && row.reserve_5h_pct <= 100 ? row.reserve_5h_pct : PACING_DEFAULT.reserve_5h_pct,
      hard_cap_pct: Number.isFinite(row.hard_cap_pct) && row.hard_cap_pct >= 0 && row.hard_cap_pct <= 100 ? row.hard_cap_pct : PACING_DEFAULT.hard_cap_pct,
      max_streams: isInt(row.max_streams) && row.max_streams >= 1 ? row.max_streams : null
    };
    return out;
  }
  function validatePacing(f, saved) {
    var errs = [];
    for (const field of ["reserve_5h_pct", "hard_cap_pct"]) {
      if (!Number.isFinite(f[field]) || f[field] < 0 || f[field] > 100) errs.push("Percentages must be between 0 and 100.");
    }
    var checkStreams = !saved || !Object.is(f.max_streams, saved.max_streams);
    if (checkStreams && f.max_streams !== null && (!isInt(f.max_streams) || f.max_streams < 1 || f.max_streams > STREAMS_MAX)) {
      errs.push("Max Parallel Streams must be a whole number from 1 to " + STREAMS_MAX + ", or Unlimited.");
    }
    return errs;
  }

