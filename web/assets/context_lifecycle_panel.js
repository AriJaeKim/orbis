/* Per-thread context lifecycle health, policy overrides, dry-run evaluation, bookmark, clear, and restore. */
(function (host) {
  "use strict";
  const {mount, el, button} = host.FWOperatorPanel;
  const BOOL_FIELDS = [
    ["auto_compact_enabled", "Auto-compact enabled"], ["auto_clear_enabled", "Auto-clear enabled"],
    ["auto_bookmark_enabled", "Auto-bookmark enabled"], ["auto_restore_enabled", "Auto-restore enabled"],
  ];
  const NUM_FIELDS = [
    ["auto_compact_threshold_pct", "Auto-compact threshold (%)", 50, 95],
    ["auto_compact_threshold_tokens", "Auto-compact threshold (tokens)", 4000, 2000000],
    ["compact_rearm_pct", "Compact rearm hysteresis (%)", 30, 94],
    ["auto_clear_threshold_pct", "Auto-clear threshold (%)", 25, 94],
    ["auto_clear_threshold_tokens", "Auto-clear threshold (tokens)", 4000, 2000000],
  ];
  const CLEAR_TRIGGERS = [
    ["", "Inherit"], ["after_task_handoff", "After task handoff"], ["at_95_full", "At 95% full"],
    ["manual_only", "Manual only"], ["after_idle_minutes", "After idle minutes"],
  ];
  const TRI_OPTS = [["", "Inherit"], ["true", "Enabled"], ["false", "Disabled"]];

  async function request(path, method = "GET", payload, signal) {
    const headers = payload === undefined ? {} : {"Content-Type": "application/json"};
    const body = payload === undefined ? undefined : JSON.stringify(payload);
    const res = await host.fetch(path, {
      method, credentials: "same-origin", cache: "no-store", redirect: "error", headers, body, signal,
    });
    const data = await res.json().catch(() => null);
    signal?.throwIfAborted();
    if (!res.ok || !isObj(data) || data.error) {
      const msg = data?.error?.message || data?.error?.code || data?.error || "Invalid daemon response";
      throw Object.assign(new Error("HTTP " + res.status + " · " + msg), {status: res.status, data});
    }
    return data;
  }
  function parseThreadKey(raw) {
    const value = String(raw || "").trim();
    if (!value) throw new Error("Thread key is required (orbis:<id> or t3:<id>)");
    if (value.startsWith("t3:")) {
      const inner = value.slice(3);
      if (!inner || inner.length > 256 || inner.includes("..") || (inner.includes("%") && !inner.startsWith("thread:delegated-task:"))
          || !/^[a-zA-Z0-9](?:[a-zA-Z0-9:_.-]|%3A)*$/.test(inner)) {
        throw new Error("Invalid t3 thread key");
      }
      return {key: value, kind: "t3", nativeId: null};
    }
    const bare = value.startsWith("orbis:") ? value.slice(6) : value;
    if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(bare)) throw new Error("Invalid orbis thread key");
    return {key: "orbis:" + bare, kind: "orbis", nativeId: bare};
  }
  const actions = host.document?.getElementById("threadContextActions");
  if (actions) import("./thread_context_actions.js").then(m => m.mountContextActions(host, actions, parseThreadKey, request)).catch(() => {});
  function initialThreadSelection() {
    const active = typeof host.__fwActiveChatThreadId === "string" ? host.__fwActiveChatThreadId.trim() : "";
    if (!active) return {raw: "orbis:main-console", parsed: parseThreadKey("orbis:main-console"), error: ""};
    try { const parsed = parseThreadKey(active); return {raw: parsed.key, parsed, error: ""}; }
    catch (err) { return {raw: active, parsed: null, error: err.message}; }
  }
  function makeInput(opts = {}) {
    const ctrl = el(opts.tag || "input", null, opts.type === "checkbox" ? undefined : "tool-select");
    for (const [k, v] of Object.entries(opts)) if (k !== "tag" && v !== undefined) ctrl[k] = v;
    return ctrl;
  }
  function makeSelect(name, items) {
    const select = el("select", null, "tool-select");
    if (name) select.name = name;
    for (const item of items) {
      const [val, text] = Array.isArray(item) ? item : [item, item];
      const opt = el("option", text); opt.value = val; select.append(opt);
    }
    return select;
  }
  function fieldWrap(labelText, control, fieldName) {
    const label = el("label", labelText), tag = el("span", "", "setting-desc");
    if (fieldName) label.dataset.field = fieldName; label.append(" ", tag, control); return {label, tag, control};
  }
  function makeForm(fields, ...tail) {
    const form = el("form"); for (const [label, ctrl] of fields) form.append(fieldWrap(label, ctrl).label);
    form.append(...tail); return form;
  }
  const makeSection = (title, ...nodes) => { const s = el("section"); s.append(el("strong", title), ...nodes); return s; };
  const fmtPct = v => v == null ? "—" : v + "%";
  const fmtCount = v => v == null ? "—" : String(v);
  const isObj = v => Boolean(v && typeof v === "object" && !Array.isArray(v));
  const validProfile = (p, k) => isObj(p) && p.thread_key === k && isObj(p.overrides) && isObj(p.effective_policy);
  const validHealth = (h, k) => isObj(h) && h.thread_key === k;
  const validBookmark = (b, k) => isObj(b) && b.thread_key === k && ((b.bookmark === null && b.content_sha256 == null)
    || (isObj(b.bookmark) && b.bookmark.thread_key === k && typeof b.content_sha256 === "string"
      && b.content_sha256.trim() && b.bookmark.content_sha256 === b.content_sha256));
  const lastNativeMsgId = (d, id) => {
    const t = isObj(d?.thread) ? d.thread : d, ms = Array.isArray(d?.messages) ? d.messages : (Array.isArray(t?.messages) ? t.messages : null);
    return isObj(t) && t.id === id && ms?.length && typeof ms[ms.length - 1]?.id === "string" ? ms[ms.length - 1].id.trim() : "";
  };
  const splitList = raw => String(raw || "").split(/\r?\n|,/).map(s => s.trim()).filter(Boolean);
  const readTri = sel => sel.value === "true" ? true : sel.value === "false" ? false : null;
  const setTri = (sel, v) => { sel.value = v === true ? "true" : v === false ? "false" : ""; };
  function decodeTrigger(value) {
    if (typeof value === "string") return {mode: value, minutes: ""};
    return value && typeof value === "object" && Number.isFinite(value.after_idle_minutes)
      ? {mode: "after_idle_minutes", minutes: String(value.after_idle_minutes)} : {mode: "", minutes: ""};
  }
  function encodeTrigger(mode, minutesRaw) {
    if (!mode) return null;
    if (mode !== "after_idle_minutes") return mode;
    const mins = Number(minutesRaw);
    if (!Number.isInteger(mins) || mins < 1) throw new Error("Idle minutes must be a positive integer");
    return {after_idle_minutes: mins};
  }

  mount("contextLifecyclePanel", async (content, run) => {
    const { v1Route } = await import("./generated/v1-routes.js");
    const activeThreadId = () => typeof host.__fwActiveChatThreadId === "string" ? host.__fwActiveChatThreadId.trim() : "";
    let lastActiveId = activeThreadId(), initSel = initialThreadSelection();
    let current = initSel.parsed, latestProfile = null, latestBookmark = null, latestHealthSha = "", latestHealthCleared = false, sawRuntimeSha = false;
    let threadLoaded = false, loadedKey = null, loadedBookmarkSha = "", loadSeq = 0, canResetConflict = false, bookmarkStale = false;
    const dirty = {bookmark: false, clear: false, restore: false}, dirtyProfile = new Set();
    const bindDirty = (group, ...nodes) => { const mark = () => { dirty[group] = true; }; for (const n of nodes) { n.addEventListener("input", mark); n.addEventListener("change", mark); } };
    const bindFieldDirty = (name, ...nodes) => { const mark = () => dirtyProfile.add(name); for (const n of nodes) { n.addEventListener("input", mark); n.addEventListener("change", mark); } };
    const onSubmit = (form, fn) => form.addEventListener("submit", ev => { ev.preventDefault(); run(fn); });
    const keyMatches = () => threadLoaded && current && activeThreadId() === lastActiveId && keyInput.value.trim() === loadedKey;
    const resetMatches = () => canResetConflict && current && activeThreadId() === lastActiveId && keyInput.value.trim() === loadedKey;
    const requireLoaded = () => { if (!keyMatches()) throw new Error("Load a thread before modifying lifecycle state"); };

    // 1. Thread key bar
    const keyInput = makeInput({name: "thread_key", value: initSel.raw, placeholder: "orbis:main-console or t3:<id>"});
    keyInput.addEventListener("input", () => {
      if (!keyMatches()) clearRestorePrompt();
      setControlsDisabled(!keyMatches());
      if (resetMatches()) resetBtn.disabled = false;
    });
    const keyForm = makeForm([["Thread key", keyInput]], el("button", "Load thread", "tool-btn"));

    const mlBadge = el("strong", "ML-Isolated (Claude Excluded)"); mlBadge.hidden = true;
    const healthSummary = el("p", "Observed context: —"), healthWarnings = el("p", "Warnings: none");
    const healthSection = makeSection("Thread Health", " ", mlBadge, healthSummary, healthWarnings);
    const profileError = el("p", "", "setting-desc"); profileError.hidden = true;
    const profileForm = el("form"), fieldRows = {};
    for (const [name, label] of BOOL_FIELDS) {
      fieldRows[name] = fieldWrap(label, makeSelect(name, TRI_OPTS), name);
      bindFieldDirty(name, fieldRows[name].control);
      profileForm.append(fieldRows[name].label);
    }
    for (const [name, label, min, max] of NUM_FIELDS) {
      const ctrl = makeInput({type: "number", name, min: String(min), max: String(max)});
      fieldRows[name] = fieldWrap(label, ctrl, name);
      bindFieldDirty(name, ctrl);
      profileForm.append(fieldRows[name].label);
    }
    const triggerSelect = makeSelect("auto_clear_trigger", CLEAR_TRIGGERS);
    const idleInput = makeInput({type: "number", name: "auto_clear_idle_minutes", min: "1", placeholder: "Idle minutes", hidden: true, disabled: true});
    const syncIdleInput = (panelDisabled = false) => { const hide = triggerSelect.value !== "after_idle_minutes"; idleInput.hidden = hide; idleInput.disabled = panelDisabled || hide; };
    triggerSelect.addEventListener("change", () => { dirtyProfile.add("auto_clear_trigger"); syncIdleInput(); });
    fieldRows.auto_clear_trigger = fieldWrap("Auto-clear trigger", triggerSelect, "auto_clear_trigger");
    const customPathInput = makeInput({name: "custom_bookmark_md_path", placeholder: "Absolute .md path (blank to inherit)"});
    fieldRows.custom_bookmark_md_path = fieldWrap("Custom bookmark .md path", customPathInput, "custom_bookmark_md_path");
    bindFieldDirty("auto_clear_trigger", idleInput);
    bindFieldDirty("custom_bookmark_md_path", customPathInput);
    const saveProfileBtn = el("button", "Save profile", "tool-btn");
    const resetBtn = button("Reset overrides", () => run(() => patchProfile(null, "Overrides reset for ")));
    profileForm.append(
      fieldRows.auto_clear_trigger.label, idleInput,
      fieldRows.custom_bookmark_md_path.label, saveProfileBtn, resetBtn,
    );
    const profileSection = makeSection("Per-Thread Policy Overrides", profileError, profileForm);
    // 4. Lifecycle dry-run evaluator
    const evalProvider = makeInput({value: "codex"}), evalModel = makeInput({value: "gpt-6.3-astra"});
    const evalWindow = makeInput({type: "number", value: "200000"}), evalTokens = makeInput({type: "number", value: "150000"});
    const evalCache = makeSelect("cache_state", ["unknown", "warm", "cold"]);
    const evalUnavailable = makeInput({type: "checkbox"}), evalHandoff = makeInput({type: "checkbox"}), evalBtn = el("button", "Evaluate lifecycle", "tool-btn");
    const evalForm = makeForm([
      ["Provider", evalProvider], ["Model", evalModel], ["Context window", evalWindow],
      ["Current tokens", evalTokens], ["Cache state", evalCache],
      ["Bookmark unavailable", evalUnavailable], ["Task handoff complete", evalHandoff],
    ], evalBtn);
    const evalOutput = el("pre", "No evaluation run yet.");
    const evalSection = makeSection("Lifecycle Dry-Run Evaluator", evalForm, evalOutput);
    // 5. Manual Bookmark, Clear, and Restore
    const bookmarkInfo = el("p", "No bookmark loaded.");
    const bookmarkPreview = el("pre", "");
    const bookmarkSummary = makeInput({tag: "textarea", placeholder: "Bookmark summary", required: true});
    const bookmarkGoals = makeInput({placeholder: "Active goals (comma-separated)"});
    const bookmarkNext = makeInput({placeholder: "Next step"});
    bindDirty("bookmark", bookmarkSummary, bookmarkGoals, bookmarkNext);
    const saveBookmarkBtn = el("button", "Save bookmark", "tool-btn");
    const bookmarkForm = makeForm([
      ["Summary", bookmarkSummary], ["Active goals", bookmarkGoals], ["Next step", bookmarkNext],
    ], saveBookmarkBtn);
    const clearNote = el("p", "", "setting-desc");
    const clearLastMsg = makeInput({placeholder: "Expected last message ID"});
    const clearHandoff = makeInput({tag: "textarea", placeholder: "Handoff summary for cleared thread"});
    bindDirty("clear", clearLastMsg, clearHandoff);
    const clearBtn = el("button", "Clear native thread", "tool-btn");
    const clearForm = makeForm([
      ["Expected last message ID", clearLastMsg], ["Handoff summary", clearHandoff],
    ], clearBtn);
    const restoreShaInput = makeInput({placeholder: "Expected SHA-256 (optional)"});
    bindDirty("restore", restoreShaInput);
    const restorePromptBox = el("pre", "");
    const copyPromptBtn = button("Copy restore prompt", () => run(async () => {
      if (!keyMatches()) { clearRestorePrompt(); return "Active thread changed; restore prompt cleared"; }
      const text = restorePromptBox.textContent || "";
      if (!text) return "No restore prompt to copy";
      if (!host.navigator?.clipboard?.writeText) return "Clipboard unavailable";
      await host.navigator.clipboard.writeText(text);
      return "Restore prompt copied";
    }));
    const restoreBtn = el("button", "Restore bookmark", "tool-btn");
    copyPromptBtn.disabled = true;
    const restoreForm = makeForm([["Expected SHA-256", restoreShaInput]], restoreBtn, copyPromptBtn);
    const actionSection = makeSection(
      "Bookmark / Clear / Restore", bookmarkInfo, bookmarkPreview, bookmarkForm,
      clearNote, clearForm, restoreForm, restorePromptBox,
    );
    content.append(keyForm, healthSection, profileSection, evalSection, actionSection);
    const clearRestorePrompt = () => { restorePromptBox.textContent = ""; copyPromptBtn.disabled = true; };
    const isSwitched = (activeBefore, targetKey) => activeThreadId() !== activeBefore || current?.key !== targetKey;
    async function handleSwitched(okMsg) {
      clearRestorePrompt();
      try { await loadAll({reset: true}); return okMsg + " (switched active thread)"; }
      catch (err) { return okMsg + " (switched active thread; reload failed: " + err.message + ")"; }
    }
    host.addEventListener?.("fw:active-thread-changed", () => { if (activeThreadId() !== lastActiveId) { clearRestorePrompt(); setControlsDisabled(true); } });
    const isConflict = err => {
      const msg = String(err?.message || "");
      return err?.status === 409 || /\b409\b/.test(msg) || msg.includes("invalid_effective_policy");
    };
    function surfacePolicyError(err) {
      const msg = String(err?.message || ""), status = err?.status;
      if (isConflict(err)) {
        profileError.textContent = "Policy conflict (409 invalid_effective_policy): " + msg;
        profileError.hidden = false;
      } else if (status === 400 || /\b400\b/.test(msg) || msg.includes("invalid_")) {
        profileError.textContent = "Validation error (400): " + msg;
        profileError.hidden = false;
      }
    }
    async function patchProfile(overrides, prefix) {
      const recovering = overrides === null && resetMatches();
      if (!recovering) requireLoaded();
      const targetKey = current.key, activeBefore = activeThreadId(), seq = loadSeq; profileError.hidden = true;
      try {
        const saved = await request(v1Route("patchThreadsIdProfile", targetKey), "PATCH", {overrides});
        if (!validProfile(saved, targetKey)) throw new Error("Invalid daemon profile response");
        if (isSwitched(activeBefore, targetKey)) return handleSwitched(prefix + targetKey);
        if (seq !== loadSeq) return prefix + targetKey;
        if (recovering) { dirtyProfile.clear(); renderProfile(saved); canResetConflict = false; resetBtn.disabled = true;
          try { await loadAll(); return prefix + targetKey; } catch (e) { return prefix + targetKey + " (reload failed: " + e.message + ")"; } }
        dirtyProfile.clear(); renderProfile(saved); return refreshHealth(prefix + targetKey, saved, activeBefore, seq);
      } catch (err) { if (seq === loadSeq && !isSwitched(activeBefore, targetKey)) surfacePolicyError(err); throw err; }
    }
    function setControlsDisabled(disabled) {
      for (const ctrl of [...Object.values(fieldRows).map(r => r.control), saveProfileBtn, resetBtn, evalProvider, evalModel,
        evalWindow, evalTokens, evalCache, evalUnavailable, evalHandoff, evalBtn, bookmarkSummary, bookmarkGoals, bookmarkNext, saveBookmarkBtn, restoreShaInput]) ctrl.disabled = disabled;
      restoreBtn.disabled = disabled || bookmarkStale; syncIdleInput(disabled);
      if (disabled) clearBtn.disabled = clearLastMsg.disabled = clearHandoff.disabled = true; else updateClearAvailability();
    }
    function resetThreadState() {
      threadLoaded = canResetConflict = bookmarkStale = latestHealthCleared = sawRuntimeSha = false; loadedKey = latestProfile = latestBookmark = null; loadedBookmarkSha = latestHealthSha = "";
      dirtyProfile.clear(); dirty.bookmark = dirty.clear = dirty.restore = false;
      profileError.hidden = mlBadge.hidden = idleInput.hidden = true; clearRestorePrompt();
      healthSummary.textContent = "Observed context: —"; healthWarnings.textContent = "Warnings: none";
      for (const [name] of BOOL_FIELDS) setTri(fieldRows[name].control, null);
      for (const [name] of NUM_FIELDS) { fieldRows[name].control.value = ""; fieldRows[name].control.placeholder = "inherit"; }
      triggerSelect.value = idleInput.value = customPathInput.value = "";
      for (const row of Object.values(fieldRows)) { row.label.dataset.overridden = "false"; row.tag.textContent = ""; }
      evalOutput.textContent = "No evaluation run yet.";
      bookmarkInfo.textContent = "No bookmark loaded.";
      bookmarkPreview.textContent = bookmarkSummary.value = bookmarkGoals.value = bookmarkNext.value = "";
      clearLastMsg.value = clearHandoff.value = restoreShaInput.value = "";
      setControlsDisabled(true);
    }
    function updateClearAvailability() {
      const isNative = current?.kind === "orbis";
      clearBtn.disabled = clearLastMsg.disabled = clearHandoff.disabled = !isNative;
      clearNote.textContent = isNative
        ? "Native thread clear requires confirmation and preserves the handoff summary."
        : "Clear is disabled for t3:* threads (only native orbis:* threads can be cleared here).";
    }
    function invalidateBookmark(msg) {
      clearRestorePrompt(); bookmarkStale = true; latestBookmark = null; loadedBookmarkSha = "";
      bookmarkInfo.textContent = msg; bookmarkPreview.textContent = "";
      if (!dirty.restore) restoreShaInput.value = ""; restoreBtn.disabled = true;
    }
    const rtSha = o => (typeof o?.runtime?.last_bookmark_sha === "string" ? o.runtime.last_bookmark_sha.trim() : "");
    const rtGone = o => Boolean(sawRuntimeSha && isObj(o?.runtime) && !rtSha(o));
    function renderHealth(health, profile, checkProfileSha = false) {
      const rt = health?.runtime || profile?.runtime || {}, hSha = rtSha(health), pSha = checkProfileSha ? rtSha(profile) : "";
      if (hSha || pSha) sawRuntimeSha = true;
      latestHealthSha = hSha || pSha; latestHealthCleared = rtGone(health) || (checkProfileSha && rtGone(profile));
      if (loadedBookmarkSha && ((hSha && hSha !== loadedBookmarkSha) || (pSha && pSha !== loadedBookmarkSha) || latestHealthCleared))
        invalidateBookmark("Bookmark changed for " + current.key + " · reload required.");
      mlBadge.hidden = !(profile?.bindings?.ml_claude_excluded === true || health?.bindings?.ml_claude_excluded === true);
      const compactions = health?.compaction_count ?? rt.compaction_count ?? rt.prior_compactions, clears = health?.clear_count ?? rt.clear_count ?? rt.generation;
      healthSummary.textContent = ["Observed context: " + fmtPct(rt.observed_context_pct), "Compactions: " + fmtCount(compactions),
        "Clears: " + fmtCount(clears), "Last clear blocked: " + (rt.last_clear_blocked_reason || "none")].join(" · ");
      const warnings = Array.isArray(health?.warnings) ? health.warnings : [];
      healthWarnings.textContent = "Warnings: " + (warnings.length ? warnings.join(", ") : "none");
    }
    function renderProfile(profile, {preserveDirty = false} = {}) {
      latestProfile = profile;
      const overrides = profile?.overrides || {}, effective = profile?.effective_policy || {};
      const overridden = new Set(Array.isArray(profile?.overridden_fields) ? profile.overridden_fields : []);
      const keep = name => preserveDirty && dirtyProfile.has(name);
      for (const [name] of NUM_FIELDS) {
        const eff = effective[name];
        fieldRows[name].control.placeholder = eff == null ? "inherit" : "effective: " + eff;
      }
      for (const [name] of BOOL_FIELDS) if (!keep(name)) setTri(fieldRows[name].control, overrides[name]);
      for (const [name] of NUM_FIELDS) if (!keep(name)) fieldRows[name].control.value = overrides[name] == null ? "" : String(overrides[name]);
      if (!keep("auto_clear_trigger")) { const trig = decodeTrigger(overrides.auto_clear_trigger); triggerSelect.value = trig.mode; idleInput.value = trig.minutes; syncIdleInput(); }
      if (!keep("custom_bookmark_md_path")) customPathInput.value = overrides.custom_bookmark_md_path || "";
      for (const [name, row] of Object.entries(fieldRows)) { const o = overridden.has(name); row.label.dataset.overridden = o ? "true" : "false"; row.tag.textContent = o ? "[overridden]" : ""; }
      const pSha = rtSha(profile); if (pSha) sawRuntimeSha = true;
      if (loadedBookmarkSha && ((pSha && pSha !== loadedBookmarkSha) || rtGone(profile))) invalidateBookmark("Bookmark changed for " + current.key + " · reload required.");
    }
    function renderBookmark(data, {defaultNeedsRestore = false, skipRestoreSha = false} = {}) {
      bookmarkStale = !data?.bookmark; latestBookmark = data?.bookmark ? data : null;
      const bm = data?.bookmark, sha = data?.content_sha256 || bm?.content_sha256 || "";
      if (loadedBookmarkSha && sha !== loadedBookmarkSha) clearRestorePrompt();
      loadedBookmarkSha = sha; if (!skipRestoreSha) restoreShaInput.value = sha;
      if (!bm) { bookmarkInfo.textContent = "No bookmark saved for " + current.key + "."; bookmarkPreview.textContent = ""; return; }
      const needsRestore = data.restore_state ? Boolean(data.restore_state.needs_restore) : Boolean(defaultNeedsRestore);
      bookmarkInfo.textContent = ["Generation " + fmtCount(bm.generation), "SHA " + sha.slice(0, 12),
        needsRestore ? "Needs restore" : "Restored/current", data.markdown_path || data.paths?.markdown_path || ""].filter(Boolean).join(" · ");
      bookmarkPreview.textContent = data.markdown_preview || bm.summary || "";
    }
    function enterConflict(err, targetKey) {
      threadLoaded = false; setControlsDisabled(true); surfacePolicyError(err);
      canResetConflict = true; loadedKey = targetKey; resetBtn.disabled = !resetMatches();
    }
    async function refreshHealth(okMsg, profile = latestProfile, activeBefore = activeThreadId(), seq = loadSeq) {
      const targetKey = current.key;
      try {
        const health = await request(v1Route("getThreadsIdHealth", targetKey));
        if (!validHealth(health, targetKey)) throw new Error("Invalid daemon health response");
        if (isSwitched(activeBefore, targetKey)) return handleSwitched(okMsg);
        if (seq !== loadSeq) return okMsg; renderHealth(health, profile); return okMsg;
      } catch (err) {
        const m = okMsg + " (health refresh failed: " + err.message + ")";
        if (isSwitched(activeBefore, targetKey)) return handleSwitched(m);
        if (seq === loadSeq && isConflict(err)) enterConflict(err, targetKey); return m;
      }
    }
    async function loadAll({reset = false, fromForm = false} = {}) {
      const liveActive = activeThreadId();
      if (fromForm) { lastActiveId = liveActive; }
      else if (liveActive !== lastActiveId) { lastActiveId = liveActive; initSel = initialThreadSelection(); current = initSel.parsed; keyInput.value = initSel.raw; resetThreadState(); }
      if (!current) {
        resetThreadState();
        if (initSel.error && keyInput.value.trim() === initSel.raw) {
          profileError.textContent = "Unsupported thread key: " + initSel.raw + " (" + initSel.error + ")";
          profileError.hidden = false; return "Unsupported thread key: " + initSel.raw;
        }
        return "No valid thread selected";
      }
      const seq = ++loadSeq, targetKey = current.key;
      const preserveDrafts = !reset && loadedKey === targetKey;
      if (!preserveDrafts) { resetThreadState(); updateClearAvailability(); clearBtn.disabled = clearLastMsg.disabled = clearHandoff.disabled = true; }
      try {
        const [pRes, hRes, bRes, nRes] = await Promise.allSettled([
          request(v1Route("getThreadsIdProfile", targetKey)), request(v1Route("getThreadsIdHealth", targetKey)),
          request(v1Route("getThreadsIdBookmark", targetKey)),
          current.kind === "orbis" && current.nativeId ? request(v1Route("getThreadsId", current.nativeId)).catch(() => null) : null,
        ]);
        if (seq !== loadSeq) return "Superseded load for " + targetKey;
        if (!fromForm && activeThreadId() !== liveActive) return loadAll({reset: true});
        const pVal = pRes.status === "fulfilled" && validProfile(pRes.value, targetKey) ? pRes.value : null;
        const hVal = hRes.status === "fulfilled" && validHealth(hRes.value, targetKey) ? hRes.value : null;
        const bVal = bRes.status === "fulfilled" && validBookmark(bRes.value, targetKey) ? bRes.value : null;
        const pSha = rtSha(pVal), hSha = rtSha(hVal); if (pSha || hSha) sawRuntimeSha = true;
        const bChanged = bVal && (!bVal.bookmark || (bVal.content_sha256 || bVal.bookmark.content_sha256 || "") !== loadedBookmarkSha);
        const errRes = [pRes, hRes, bRes].find(r => r.status === "rejected" && isConflict(r.reason)) || [pRes, hRes, bRes].find(r => r.status === "rejected");
        const drift = () => loadedBookmarkSha && ((hSha && hSha !== loadedBookmarkSha) || (pSha && pSha !== loadedBookmarkSha) || rtGone(hVal) || rtGone(pVal) || bChanged)
          && invalidateBookmark("Bookmark changed for " + targetKey + " · reload required.");
        if (errRes) { drift(); throw errRes.reason; }
        const profile = pRes.value, health = hRes.value, bookmark = bRes.value, nativeThread = nRes.status === "fulfilled" ? nRes.value : null;
        if (!validProfile(profile, targetKey) || !validHealth(health, targetKey) || !validBookmark(bookmark, targetKey)) { drift(); throw new Error("Invalid daemon lifecycle response"); }
        renderProfile(profile, {preserveDirty: preserveDrafts}); renderBookmark(bookmark, {skipRestoreSha: preserveDrafts && dirty.restore}); renderHealth(health, profile, true);
        if (current.kind === "orbis" && !(preserveDrafts && dirty.clear)) clearLastMsg.value = lastNativeMsgId(nativeThread, current.nativeId);
        canResetConflict = false; profileError.hidden = true; threadLoaded = true; loadedKey = targetKey;
        setControlsDisabled(!keyMatches());
        return "Loaded lifecycle state for " + targetKey;
      } catch (err) {
        if (seq === loadSeq && !fromForm && activeThreadId() !== liveActive) return loadAll({reset: true});
        if (seq === loadSeq && (!preserveDrafts || isConflict(err))) { if (!preserveDrafts) resetThreadState(); if (isConflict(err)) enterConflict(err, targetKey); }
        throw err;
      }
    }
    onSubmit(keyForm, () => {
      loadSeq++; current = null; resetThreadState(); current = parseThreadKey(keyInput.value);
      keyInput.value = current.key; return loadAll({reset: true, fromForm: true});
    });
    onSubmit(profileForm, () => {
      requireLoaded();
      if (dirtyProfile.size === 0) return "No profile changes to save.";
      const overrides = {};
      for (const [name] of BOOL_FIELDS) if (dirtyProfile.has(name)) overrides[name] = readTri(fieldRows[name].control);
      for (const [name] of NUM_FIELDS) if (dirtyProfile.has(name)) {
        const raw = fieldRows[name].control.value.trim();
        overrides[name] = raw === "" ? null : Number(raw);
      }
      if (dirtyProfile.has("auto_clear_trigger")) overrides.auto_clear_trigger = encodeTrigger(triggerSelect.value, idleInput.value.trim());
      if (dirtyProfile.has("custom_bookmark_md_path")) overrides.custom_bookmark_md_path = customPathInput.value.trim() || null;
      return patchProfile(overrides, "Saved profile for ");
    });
    onSubmit(evalForm, async () => {
      requireLoaded();
      const targetKey = current.key, activeBefore = activeThreadId(), seq = loadSeq;
      let res; try {
        res = await request(v1Route("postThreadsIdLifecycleEvaluate", targetKey), "POST", {
          provider: evalProvider.value.trim() || "codex", model: evalModel.value.trim() || "gpt-6.3-astra",
          context_window: Number(evalWindow.value), current_tokens: Number(evalTokens.value),
          cache_state: evalCache.value || "unknown", cache_ttl_seconds: null,
          bookmark_unavailable: evalUnavailable.checked, task_handoff_complete: evalHandoff.checked,
        });
      } catch (err) { if (seq === loadSeq && !isSwitched(activeBefore, targetKey) && isConflict(err)) enterConflict(err, targetKey); throw err; }
      if (typeof res.decision !== "string" || !res.decision.trim()) throw new Error("Invalid daemon evaluate response");
      const msg = "Evaluated " + targetKey + ": " + res.decision; if (isSwitched(activeBefore, targetKey)) return handleSwitched(msg); if (seq !== loadSeq) return msg;
      const cost = res.cost_comparison || {}, reasons = Array.isArray(res.reason_codes) && res.reason_codes.length ? res.reason_codes.join(", ") : "none";
      evalOutput.textContent = [
        "decision: " + res.decision, "trigger_hit: " + String(res.trigger_hit), "next_armed: " + String(res.next_armed),
        "rearm_tokens: " + fmtCount(res.rearm_tokens), "hard_clear_tokens: " + fmtCount(res.hard_clear_tokens), "reason_codes: " + reasons,
        "cost_comparison: compact=" + fmtCount(cost.compact_effective_tokens) + ", clear_restore=" + fmtCount(cost.clear_restore_effective_tokens)
          + ", savings=" + fmtCount(cost.estimated_savings_tokens) + " (" + fmtPct(cost.estimated_savings_pct) + ")",
      ].join("\n");
      return msg;
    });
    onSubmit(bookmarkForm, async () => {
      requireLoaded();
      const targetKey = current.key, activeBefore = activeThreadId(), seq = loadSeq, summary = bookmarkSummary.value.trim();
      if (!summary) throw new Error("Bookmark summary is required");
      const saved = await request(v1Route("postThreadsIdBookmark", targetKey), "POST", {
        source: "manual", summary, active_goals: splitList(bookmarkGoals.value), next_step: bookmarkNext.value.trim() || null,
      });
      const bm = saved?.bookmark, rawSha = saved?.content_sha256;
      if (!validBookmark(saved, targetKey) || !isObj(bm) || typeof rawSha !== "string" || !rawSha.trim()) throw new Error("Invalid daemon bookmark response");
      if (isSwitched(activeBefore, targetKey)) return handleSwitched("Saved bookmark for " + targetKey);
      if (seq !== loadSeq) return "Saved bookmark for " + targetKey;
      clearRestorePrompt(); bookmarkSummary.value = bookmarkGoals.value = bookmarkNext.value = ""; dirty.bookmark = dirty.restore = false;
      renderBookmark(saved, {defaultNeedsRestore: true}); restoreBtn.disabled = !keyMatches() || bookmarkStale;
      return refreshHealth("Saved bookmark for " + targetKey, latestProfile, activeBefore, seq);
    });
    onSubmit(clearForm, async () => {
      requireLoaded();
      if (current.kind !== "orbis" || !current.nativeId) throw new Error("Clear is only available for native orbis:* threads");
      const expectedLast = clearLastMsg.value.trim(), handoff = clearHandoff.value.trim(), targetKey = current.key, nativeId = current.nativeId, activeBefore = activeThreadId(), seq = loadSeq;
      if (!expectedLast || !handoff) throw new Error("Expected last message ID and handoff summary are required");
      if (!host.confirm("Clear native thread " + targetKey + " and keep only the handoff summary?")) return "Clear canceled";
      const cleared = await request(v1Route("postThreadsIdClear", nativeId), "POST", {
        expected_last_message_id: expectedLast, handoff_summary: handoff,
      });
      const t = cleared?.thread, ev = Array.isArray(t?.clear_events) ? t.clear_events.at(-1) : null, hid = ev?.handoff_message_id;
      if (!isObj(t) || t.id !== nativeId || typeof hid !== "string" || !hid.trim()
          || !Array.isArray(t.messages) || t.messages.length !== 1 || !isObj(t.messages[0]) || t.messages[0].id !== hid) throw new Error("Invalid daemon clear response");
      if (isSwitched(activeBefore, targetKey)) { try { host.__fwApplyClearedThread?.(nativeId, cleared); } catch (_) {} return handleSwitched("Cleared " + targetKey); }
      if (seq !== loadSeq) { try { host.__fwApplyClearedThread?.(nativeId, cleared); } catch (_) {} return "Cleared " + targetKey; }
      invalidateBookmark("Cleared " + targetKey + " · reload required."); clearLastMsg.value = clearHandoff.value = ""; dirty.clear = false;
      try { host.__fwApplyClearedThread?.(nativeId, cleared); } catch (_) {}
      try { await loadAll({reset: false}); return "Cleared " + targetKey; } catch (err) { return "Cleared " + targetKey + " (reload failed: " + err.message + ")"; }
    });
    onSubmit(restoreForm, async () => {
      requireLoaded();
      if (bookmarkStale) throw new Error("Bookmark state cleared; refresh or save a bookmark first");
      const targetKey = current.key, sha = restoreShaInput.value.trim(), activeBefore = activeThreadId(), seq = loadSeq;
      let bundle;
      try { bundle = await request(v1Route("postThreadsIdRestore", targetKey), "POST", sha ? {expected_sha256: sha} : {}); }
      catch (err) {
        if (seq === loadSeq && !isSwitched(activeBefore, targetKey)) {
          if (err?.status === 409 || err?.status === 404) invalidateBookmark("Bookmark conflict or removed for " + targetKey + " · reload required."); else clearRestorePrompt();
        }
        throw err;
      }
      const bm = bundle?.bookmark, nextSha = bundle?.content_sha256;
      if (!validBookmark(bundle, targetKey) || !isObj(bm) || typeof nextSha !== "string" || !nextSha.trim()
          || (sha && nextSha !== sha) || typeof bundle.restore_prompt !== "string" || !bundle.restore_prompt.trim()) {
        if (seq === loadSeq && !isSwitched(activeBefore, targetKey)) clearRestorePrompt();
        throw new Error("Invalid daemon restore response");
      }
      if (isSwitched(activeBefore, targetKey)) return handleSwitched("Restored bookmark for " + targetKey);
      if (seq !== loadSeq) return "Restored bookmark for " + targetKey;
      dirty.restore = false;
      const base = nextSha === (latestBookmark?.content_sha256 || latestBookmark?.bookmark?.content_sha256) ? latestBookmark : {};
      latestHealthSha = ""; latestHealthCleared = false;
      const msg = await refreshHealth("Restored bookmark for " + targetKey, latestProfile, activeBefore, seq);
      if (seq !== loadSeq || isSwitched(activeBefore, targetKey)) return msg;
      if ((latestHealthSha && latestHealthSha !== nextSha) || latestHealthCleared) {
        invalidateBookmark("Bookmark changed for " + targetKey + " · reload required.");
        try { await loadAll({reset: false}); return "Bookmark changed during restore for " + targetKey + "; reloaded"; }
        catch (err) { return "Bookmark changed during restore for " + targetKey + " (reload failed: " + err.message + ")"; }
      }
      renderBookmark({...base, ...bundle, bookmark: bm, restore_state: {needs_restore: false}});
      restoreBtn.disabled = !keyMatches() || bookmarkStale;
      if (keyMatches()) { restorePromptBox.textContent = bundle.restore_prompt; copyPromptBtn.disabled = false; } else clearRestorePrompt();
      return msg;
    });

    setControlsDisabled(true);
    return () => loadAll();
  });
})(window);
