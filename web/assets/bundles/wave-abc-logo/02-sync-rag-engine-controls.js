  function ensureRagConfigInputs(host, prefix) {
    if (!host || typeof document.createElement !== "function") return {};
    const mk = (tag, id, attrs) => {
      let el = document.getElementById(id);
      if (el) return el;
      el = document.createElement(tag);
      el.id = id;
      Object.entries(attrs || {}).forEach(([k, v]) => el.setAttribute(k, v));
      return el;
    };
    const bgeRow = mk("div", prefix + "BgeConfigRow", { class: "fw-rag-custom-row" });
    bgeRow.hidden = true;
    bgeRow.style.cssText = "display:grid;gap:6px;margin-top:8px;";
    const bgeDir = mk("input", prefix + "BgeModelDir", {
      class: "settings-input mono", type: "text",
      placeholder: "Optional BGE-Small model dir (model.onnx + tokenizer.json)",
      "aria-label": "Local BGE-Small model directory"
    });
    const bgeHint = mk("div", prefix + "BgeStatusHint", { class: "fw-wave-status mono", role: "status" });
    if (!bgeDir.parentNode) bgeRow.append(bgeDir, bgeHint);
    if (!bgeRow.parentNode && host.parentNode) host.parentNode.insertBefore(bgeRow, host);

    const grid = mk("div", prefix + "ExternalExtraRow", {});
    grid.style.cssText = "display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:6px;margin-top:6px;";
    const adapter = mk("select", prefix + "ExternalAdapter", { class: "tool-select", "aria-label": "External RAG adapter" });
    if (!adapter.options.length) {
      [["generic", "Generic JSON HTTP"], ["qdrant", "Qdrant"], ["chroma", "Chroma"]].forEach(([val, txt]) => {
        const opt = document.createElement("option");
        opt.value = val; opt.textContent = txt; adapter.append(opt);
      });
    }
    const collection = mk("input", prefix + "ExternalCollection", {
      class: "settings-input mono", type: "text", placeholder: "Collection (default: orbis)",
      "aria-label": "External RAG collection"
    });
    const apiKeyEnv = mk("input", prefix + "ExternalApiKeyEnv", {
      class: "settings-input mono", type: "text", placeholder: "API key env (ORBIS_RAG_KEY_*)",
      "aria-label": "External RAG API key env"
    });
    const timeoutMs = mk("input", prefix + "ExternalTimeoutMs", {
      class: "settings-input mono", type: "number", min: "100", max: "15000", step: "100",
      placeholder: "Timeout ms (3000)", "aria-label": "External RAG timeout ms"
    });
    const bgeVecWrap = mk("label", prefix + "SendBgeVecWrap", { class: "fw-wave-status mono" });
    bgeVecWrap.style.cssText = "display:flex;align-items:center;gap:6px;grid-column:1/-1;";
    const sendBgeVec = mk("input", prefix + "SendBgeVec", { type: "checkbox" });
    if (!sendBgeVec.parentNode) bgeVecWrap.append(sendBgeVec, "Send BGE vectors (Qdrant/Chroma)");
    if (!adapter.parentNode) grid.append(adapter, collection, apiKeyEnv, timeoutMs, bgeVecWrap);
    if (!grid.parentNode) {
      if (host.tagName === "INPUT" && host.parentNode) {
        grid.hidden = true;
        host.parentNode.insertBefore(grid, host.nextSibling);
      } else {
        host.append(grid);
      }
    }
    return { bgeRow, bgeDir, bgeHint, extraRow: grid, adapter, collection, apiKeyEnv, timeoutMs, sendBgeVec };
  }

  const ragExtra = ensureRagConfigInputs(ragCustomRow, "fwRag");
  const ragBgeConfigRow = ragExtra.bgeRow || document.getElementById("fwRagBgeConfigRow");
  const ragBgeModelDir = ragExtra.bgeDir || document.getElementById("fwRagBgeModelDir");
  const ragBgeStatusHint = ragExtra.bgeHint || document.getElementById("fwRagBgeStatusHint");
  const ragExternalAdapter = ragExtra.adapter || document.getElementById("fwRagExternalAdapter");
  const ragExternalCollection = ragExtra.collection || document.getElementById("fwRagExternalCollection");
  const ragExternalApiKeyEnv = ragExtra.apiKeyEnv || document.getElementById("fwRagExternalApiKeyEnv");
  const ragExternalTimeoutMs = ragExtra.timeoutMs || document.getElementById("fwRagExternalTimeoutMs");
  const ragSendBgeVec = ragExtra.sendBgeVec || document.getElementById("fwRagSendBgeVec");
  const engExtra = ensureRagConfigInputs(engRagCustomUrl, "fwEngineRag");
  const engRagBgeModelDir = engExtra.bgeDir || document.getElementById("fwEngineRagBgeModelDir");
  const engRagBgeRow = engExtra.bgeRow || engRagBgeModelDir;
  const engRagCustomFields = engExtra.extraRow || document.getElementById("fwEngineRagCustomFields");
  const engRagExternalAdapter = engExtra.adapter || document.getElementById("fwEngineRagExternalAdapter");
  const engRagExternalCollection = engExtra.collection || document.getElementById("fwEngineRagExternalCollection");
  const engRagExternalApiKeyEnv = engExtra.apiKeyEnv || document.getElementById("fwEngineRagExternalApiKeyEnv");
  const engRagExternalTimeoutMs = engExtra.timeoutMs || document.getElementById("fwEngineRagExternalTimeoutMs");
  const engRagSendBgeVec = engExtra.sendBgeVec || document.getElementById("fwEngineRagSendBgeVec");

  function syncRagEngineControls() {
    const warn = activeRagEngine === "off" || ragEngineUnavailable(activeRagEngine);
    const cannotApply = ragSaving || ragEngineUnavailable(selectedRagEngine);
    if (ragApplyBtn) ragApplyBtn.disabled = cannotApply;
    if (engRagApplyBtn) engRagApplyBtn.disabled = cannotApply;
    const activeLabel = activeRagEngine ? (RAG_ENGINE_LABELS[activeRagEngine] || activeRagEngine) : "—";
    if (ragActiveTag) {
      ragActiveTag.textContent = activeLabel;
      ragActiveTag.className = "tag mono" + (activeRagEngine ? (warn ? " amber" : " ok") : "");
    }
    if (engRagActiveTag) {
      engRagActiveTag.textContent = activeLabel;
      engRagActiveTag.className = "tag mono" + (activeRagEngine ? (warn ? " amber" : " ok") : "");
    }
    if (ragEngineLed) {
      ragEngineLed.className = "led " + (!activeRagEngine ? "" : (warn ? "amber" : "ok"));
    }
    if (ragEngineGrid) {
      ragEngineGrid.querySelectorAll("[data-rag-engine]").forEach((btn) => {
        const val = btn.getAttribute("data-rag-engine");
        const isSel = Boolean(selectedRagEngine && val === selectedRagEngine);
        btn.classList.toggle("is-selected", isSel);
        btn.setAttribute("aria-checked", String(isSel));
      });
    }
    if (engRagSelect && selectedRagEngine && RAG_ENGINE_LABELS[selectedRagEngine]) {
      engRagSelect.value = selectedRagEngine;
    }
    const showBge = selectedRagEngine === "hybrid_bge_small";
    if (ragBgeConfigRow) ragBgeConfigRow.hidden = !showBge;
    if (typeof engRagBgeRow !== "undefined" && engRagBgeRow) engRagBgeRow.hidden = !showBge;
    const showCustom = selectedRagEngine === "external_http";
    if (ragCustomRow) ragCustomRow.hidden = !showCustom;
    if (engRagCustomUrl) engRagCustomUrl.hidden = !showCustom;
    if (engRagCustomFields) engRagCustomFields.hidden = !showCustom;
  }

  function hydrateRagEngineFields(data, before) {
    const dirty = (els) => els.some(f => f && f.value !== before.get(f));
    const ragDirty = dirty([ragCustomUrl, ragExternalAdapter, ragExternalCollection]);
    const engDirty = dirty([engRagCustomUrl, engRagExternalAdapter, engRagExternalCollection]);
    const setBoth = (a, b, val, fallback = "") => {
      if (val === undefined) return;
      const value = val == null || val === "" ? fallback : String(val);
      for (const f of [a, b]) if (f && f.value === before.get(f)) f.value = value;
    };
    setBoth(ragCustomUrl, engRagCustomUrl, data.external_url);
    setBoth(ragExternalAdapter, engRagExternalAdapter, data.external_adapter, "generic");
    setBoth(ragExternalCollection, engRagExternalCollection, data.external_collection);
    setBoth(ragExternalApiKeyEnv, engRagExternalApiKeyEnv, data.external_api_key_env);
    setBoth(ragExternalTimeoutMs, engRagExternalTimeoutMs, data.external_timeout_ms);
    setBoth(ragBgeModelDir, engRagBgeModelDir, data.bge_model_dir);
    if (data.send_local_bge_query_vector !== undefined) {
      const v = !!data.send_local_bge_query_vector;
      for (const [cb, d] of [[ragSendBgeVec, ragDirty], [engRagSendBgeVec, engDirty]])
        if (cb && cb.checked === before.get(cb) && !(v && d)) cb.checked = v;
    }
    if (data.bge_status && typeof data.bge_status === "object") {
      const ready = !!data.bge_status.ready;
      if (ragBgeBadge) {
        ragBgeBadge.textContent = ready ? (data.bge_status.mode === "loopback_http" ? "Loopback Ready" : "ONNX Ready") : "FTS5 Fallback";
        ragBgeBadge.className = "tag" + (ready ? " ok" : " amber");
      }
      if (ragBgeStatusHint) {
        const hint = ready
          ? ("Local BGE-Small ready (" + data.bge_status.mode + ")")
          : (data.bge_status.setup_hint || "Model files missing — FTS5 lexical fallback active.");
        setStatus(ragBgeStatusHint, hint, ready ? "is-ok" : "is-warn");
      }
    }
  }

  // Each panel can be edited independently while a GET or POST is in flight.
  function snapshotRagEngineFields() {
    const fields = [
      ragCustomUrl, engRagCustomUrl, ragExternalAdapter, engRagExternalAdapter,
      ragExternalCollection, engRagExternalCollection, ragExternalApiKeyEnv, engRagExternalApiKeyEnv,
      ragExternalTimeoutMs, engRagExternalTimeoutMs, ragBgeModelDir, engRagBgeModelDir,
      ragSendBgeVec, engRagSendBgeVec
    ];
    const readField = f => (f.type === "checkbox" ? f.checked : f.value);
    return new Map(fields.filter(Boolean).map(field => [field, readField(field)]));
  }

  var ragEngineLive = false;
  var ragEngineShown = false;
  var ragEngineLoad = null;
  function loadRagEngine() {
    if (!ragEngineLoad) ragEngineLoad = fetchRagEngine().finally(() => { ragEngineLoad = null; });
    return ragEngineLoad;
  }

  async function fetchRagEngine() {
    const before = snapshotRagEngineFields();
    const selection = selectedRagEngine;
    const res = await apiJsonLive("/v1/rag/engine");
    ragEngineLive = !!res.ok;
    if (res.ok && res.data && typeof res.data === "object") {
      const eng = res.data.engine || res.data.active_engine || res.data.type || null;
      activeRagEngine = eng ? String(eng) : null;
      if (selectedRagEngine === selection && activeRagEngine) selectedRagEngine = activeRagEngine;
      hydrateRagEngineFields(res.data, before);
      const label = RAG_ENGINE_LABELS[activeRagEngine] || activeRagEngine || "—";
      const unavailable = ragEngineUnavailable(activeRagEngine);
      const msg = unavailable
        ? "Saved engine " + label + " cannot run queries. Choose an available engine."
        : "Active engine: " + label;
      const tone = unavailable ? "is-warn" : activeRagEngine ? "is-ok" : "";
      setStatus(ragStatus, msg, tone);
      setStatus(engRagStatus, msg, tone);
    } else {
      activeRagEngine = null;
      const msg = (res.status === 404 || res.status === 405 || res.status === 501)
        ? "— (daemon endpoint /v1/rag/engine unavailable)"
        : ("— (unavailable · HTTP " + (res.status || "offline") + ")");
      setStatus(ragStatus, msg, "is-warn");
      setStatus(engRagStatus, msg, "is-warn");
    }
    syncRagEngineControls();
  }

  async function applyRagEngine(engineChoice, fromSettings) {
    const engine = engineChoice || selectedRagEngine ||
      (engRagSelect && engRagSelect.value) || "fts5_keyword_only";
    if (ragSaving || ragEngineUnavailable(engine)) return;
    selectedRagEngine = engine;
    ragSaving = true;
    syncRagEngineControls();
    setStatus(ragStatus, "Applying RAG engine via POST /v1/rag/engine…", "");
    setStatus(engRagStatus, "Applying RAG engine…", "");
    const payload = { engine };
    if (engine === "external_http") {
      const urlEl = fromSettings ? engRagCustomUrl : ragCustomUrl;
      const adapterEl = fromSettings ? engRagExternalAdapter : ragExternalAdapter;
      const colEl = fromSettings ? engRagExternalCollection : ragExternalCollection;
      const keyEl = fromSettings ? engRagExternalApiKeyEnv : ragExternalApiKeyEnv;
      const toEl = fromSettings ? engRagExternalTimeoutMs : ragExternalTimeoutMs;
      payload.external_url = String((urlEl && urlEl.value) || "").trim();
      if (adapterEl && adapterEl.value) payload.external_adapter = adapterEl.value;
      const col = String((colEl && colEl.value) || "").trim();
      if (col) payload.external_collection = col;
      const keyEnv = String((keyEl && keyEl.value) || "").trim();
      if (keyEnv) payload.external_api_key_env = keyEnv;
      const rawTimeoutStr = String((toEl && toEl.value) || "").trim();
      if (rawTimeoutStr !== "") {
        const parsedTimeout = Number(rawTimeoutStr);
        payload.external_timeout_ms = Number.isFinite(parsedTimeout) ? Math.trunc(parsedTimeout) : rawTimeoutStr;
      }
      const sendVecEl = fromSettings ? engRagSendBgeVec : ragSendBgeVec;
      if (sendVecEl) payload.send_local_bge_query_vector = !!sendVecEl.checked;
    } else if (engine === "hybrid_bge_small") {
      const dirEl = fromSettings ? engRagBgeModelDir : ragBgeModelDir;
      const bgeDir = String((dirEl && dirEl.value) || "").trim();
      if (bgeDir) payload.bge_model_dir = bgeDir;
    }
    try {
      const before = snapshotRagEngineFields();
      const res = await apiJson("/v1/rag/engine", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload)
      });
      if (res.ok && res.data && res.data.ok === true && res.data.engine === engine) {
        activeRagEngine = res.data.engine;
        hydrateRagEngineFields(res.data, before);
        const okMsg = "Active RAG engine updated: " + (RAG_ENGINE_LABELS[activeRagEngine] || activeRagEngine);
        setStatus(ragStatus, okMsg, "is-ok");
        setStatus(engRagStatus, okMsg, "is-ok");
        toast(okMsg);
      } else if (res.status === 404 || res.status === 405 || res.status === 501) {
        const msg = "Daemon endpoint POST /v1/rag/engine unavailable (HTTP " + res.status + ").";
        setStatus(ragStatus, msg, "is-warn");
        setStatus(engRagStatus, msg, "is-warn");
      } else {
        const e = res.data && res.data.error;
        const detail = (e && typeof e === "object" ? e.code : e) || res.error || (res.ok ? "unexpected daemon response" : "HTTP " + res.status);
        setStatus(ragStatus, "Apply failed: " + detail, "is-err");
        setStatus(engRagStatus, "Apply failed: " + detail, "is-err");
      }
    } finally {
      ragSaving = false;
      syncRagEngineControls();
    }
  }

  if (ragEngineGrid) {
    ragEngineGrid.addEventListener("click", (ev) => {
      const btn = ev.target && ev.target.closest ? ev.target.closest("[data-rag-engine]") : null;
      if (!btn || btn.disabled) return;
      selectedRagEngine = btn.getAttribute("data-rag-engine");
      syncRagEngineControls();
    });
  }
  if (engRagSelect) {
    engRagSelect.addEventListener("change", () => {
      selectedRagEngine = engRagSelect.value;
      syncRagEngineControls();
    });
  }
  if (ragApplyBtn) {
    ragApplyBtn.addEventListener("click", () => applyRagEngine(selectedRagEngine, false));
  }
  if (engRagApplyBtn) {
    engRagApplyBtn.addEventListener("click", () => applyRagEngine(engRagSelect && engRagSelect.value, true));
  }
  if (ragRefreshBtn) ragRefreshBtn.addEventListener("click", loadRagEngine);
  const bindVecReset = (cb, els) => {
    if (cb) els.forEach(el => el && el.addEventListener("change", () => { cb.checked = false; }));
  };
  bindVecReset(ragSendBgeVec, [ragCustomUrl, ragExternalAdapter, ragExternalCollection]);
  bindVecReset(engRagSendBgeVec, [engRagCustomUrl, engRagExternalAdapter, engRagExternalCollection]);

  function putSettings(path, data) {
    return apiJson(path, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(data)
    });
  }

  const BYTES_PER_UNIT = 1024;
  const BYTE_UNITS = ["B", "KiB", "MiB", "GiB", "TiB"];
  const NO_BREAK_SPACE = "\u00a0";

  // Binary units with one decimal. Missing or invalid sizes stay "Unknown", never 0 B.
  function formatBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes < 0) return "Unknown";
    let value = bytes, unit = 0;
    while (value >= BYTES_PER_UNIT && unit < BYTE_UNITS.length - 1) { value /= BYTES_PER_UNIT; unit += 1; }
    return unit === 0 ? value + NO_BREAK_SPACE + BYTE_UNITS[0] : value.toFixed(1) + NO_BREAK_SPACE + BYTE_UNITS[unit];
  }

  // Split into date and time so the time (and its AM/PM) can never wrap onto its own line.
  function formatUpdated(iso, locale) {
    const when = iso ? new Date(iso) : null;
    if (!when || Number.isNaN(when.getTime())) return null;
    const keepMeridiem = text => text.replace(/\s+(AM|PM)$/i, NO_BREAK_SPACE + "$1");
    return {
      date: when.toLocaleDateString(locale, { dateStyle: "medium" }),
      time: keepMeridiem(when.toLocaleTimeString(locale, { timeStyle: "short" }))
    };
  }

  // Pure view model for one collection row; unknown values are shown as Unknown, never 0.
  function vectorCatalogCells(row, personalEnabled, locale) {
    const count = n => Number.isFinite(n) ? n.toLocaleString(locale) : "Unknown";
    const name = row.name + (row.id ? " (" + row.id + ")" : "");
    const updated = formatUpdated(row.updated_at, locale);
    const chunks = Number.isFinite(row.indexed_chunks) ? row.indexed_chunks : null;
    return [
      { kind: "project", label: "Project", text: row.project_id || "Shared" },
      { kind: "domain", label: "Domain", text: row.domain, duplicate: name === row.domain },
      { kind: "name", label: "Name", text: name },
      { kind: "stat", label: "Vectors", text: count(row.vectors),
        sub: chunks !== null ? "of " + count(chunks) + " lexical chunks" :
          row.dense_store_present === false ? "No dense store" : null,
        title: chunks === null ? null : "Lexical chunks and dense vectors are counted independently" },
      { kind: "stat", label: "Bytes", text: formatBytes(row.on_disk_bytes),
        title: Number.isFinite(row.on_disk_bytes) ? row.on_disk_bytes.toLocaleString(locale) + " bytes" : null },
      { kind: "stat", label: "Updated", text: updated ? updated.date + ", " + updated.time : "Unknown", updated,
        title: row.updated_at || null },
      { kind: "state", label: "State", text: !row.enabled ? "Disabled" :
        row.domain === "personal" && !personalEnabled ? "Personal RAG off" : "Enabled" }
    ];
  }

  function bindVectorCatalog() {
    const panel = document.getElementById("fwVectorCatalog");
    if (!panel) return;
    const form = document.getElementById("fwVectorForm");
    const fields = form.elements;
    const rows = document.getElementById("fwVectorRows");
    const status = document.getElementById("fwVectorStatus");
    const path = "/v1/rag/collections";
    let busy = false;
    let editing = null;
    let collections = [];

    function edit(row) {
      if (busy) return;
      editing = row;
      form.hidden = false;
      document.getElementById("fwVectorTitle").textContent = row ? "Edit collection" : "New project collection";
      fields.project.value = row ? row.project_id || "Shared" : "";
      fields.domain.value = row ? row.domain : "docs";
      fields.custom.value = row ? row.id || "" : "";
      fields.project.disabled = fields.domain.disabled = fields.custom.disabled = !!row;
      fields.label.value = row ? row.name : "";
      fields.enabled.checked = !!(row && row.enabled);
      (row ? fields.label : fields.project).focus();
    }

    async function refresh(saved) {
      if (busy) return;
      busy = true;
      setStatus(status, "Reading collections...", "");
      const res = await apiJsonLive(path);
      busy = false;
      rows.replaceChildren();
      collections = [];
      if (!res.ok || !Array.isArray(res.data?.collections)) {
        setStatus(status, "Collection status unavailable. Reload to try again.", "is-warn");
        return;
      }
      collections = res.data.collections;
      collections.forEach(row => {
        const tr = rows.insertRow();
        tr.className = "fw-vc-row";
        vectorCatalogCells(row, res.data.personal_enabled).forEach(info => {
          const cell = tr.insertCell();
          cell.className = "fw-vc-" + info.kind + (info.duplicate ? " is-duplicate" : "");
          cell.dataset.label = info.label;
          if (info.title) cell.title = info.title;
          if (info.updated) {
            const date = document.createElement("span"), time = document.createElement("span");
            date.className = "fw-vc-date";
            date.textContent = info.updated.date;
            time.className = "fw-vc-time";
            time.textContent = info.updated.time;
            cell.append(date, " ", time);
            return;
          }
          cell.textContent = info.text;
          if (info.sub) {
            const sub = document.createElement("span");
            sub.className = "fw-vc-sub";
            sub.textContent = info.sub;
            cell.append(" ", sub);
          }
        });
        const actions = tr.insertCell();
        actions.className = "fw-vc-actions";
        const button = document.createElement("button");
        button.className = "mini-btn";
        button.type = "button";
        button.textContent = "Edit";
        button.addEventListener("click", () => edit(row));
        const toggle = document.createElement("button");
        toggle.className = "mini-btn";
        toggle.type = "button";
        toggle.textContent = row.enabled ? "Disable" : "Enable";
        toggle.addEventListener("click", async () => {
          if (busy) return;
          toggle.disabled = true;
          const ok = await setVectorCollectionEnabled(row, !row.enabled);
          if (!ok) setStatus(status, "Could not change this collection. Check the daemon connection.", "is-err");
          await refresh(ok);
        });
        actions.append(button, toggle);
      });
      setStatus(status, saved ? "Collection saved." : "Unknown means no index or count available.", "");
    }

    form.addEventListener("submit", async event => {
      event.preventDefault();
      if (busy) return;
      const key = {
        project_id: editing ? editing.project_id : fields.project.value.trim(),
        domain: fields.domain.value,
        id: fields.custom.value.trim() || null
      };
      if (!editing && collections.some(row => row.project_id === key.project_id && row.domain === key.domain && row.id === key.id)) {
        setStatus(status, "That collection exists. Use Edit to change it.", "is-warn");
        return;
      }
      const collection = { key, name: fields.label.value.trim(), enabled: fields.enabled.checked };
      busy = true;
      form.querySelector("fieldset").disabled = true;
      const res = await apiJson(path, { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "configure", collection }) });
      busy = false;
      form.querySelector("fieldset").disabled = false;
      if (!res.ok || !res.data?.ok) {
        setStatus(status, "Could not save. " + (res.data?.error || "Check the daemon connection."), "is-err");
        return;
      }
      form.hidden = true;
      await refresh(true);
    });
    document.getElementById("fwVectorNew").addEventListener("click", () => edit(null));
    document.getElementById("fwVectorCancel").addEventListener("click", () => { form.hidden = true; });
    document.getElementById("fwVectorReload").addEventListener("click", () => refresh(false));
    panel.addEventListener("toggle", () => { if (panel.open) refresh(false); });
    window.__fwRefreshVectorCatalog = () => (panel.open ? refresh(false) : undefined);
  }

  // Enable or disable one collection through the existing configure endpoint.
  async function setVectorCollectionEnabled(row, enabled) {
    const key = { project_id: row.project_id, domain: row.domain, id: row.id || null };
    const res = await apiJson("/v1/rag/collections", { method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "configure", collection: { key, name: row.name, enabled } }) });
    return !!(res.ok && res.data && res.data.ok);
  }

  function windowUpdate(policy, flags, rows) {
    const [global, ...profiles] = rows;
    const update = { ...policy, ...flags, threshold_overrides: profiles };
    for (const key of ["auto_compact_threshold_tokens", "auto_clear_threshold_tokens"]) {
      delete update[key];
      if (global[key] != null) update[key] = global[key];
    }
    const seen = new Set();
    for (const row of rows) {
      if (row !== global) {
        const key = [row.model, row.task, row.effort];
        if (!key.some(Boolean)) throw Error("Choose a model, task or effort for each profile.");
        if (seen.has(JSON.stringify(key))) throw Error("Duplicate profile selectors.");
        seen.add(JSON.stringify(key));
        if (!row.auto_compact_threshold_tokens && !row.auto_clear_threshold_tokens) throw Error("Set a token limit for each profile.");
      }
      const compact = row.auto_compact_threshold_tokens ?? global.auto_compact_threshold_tokens;
      const clear = row.auto_clear_threshold_tokens ?? global.auto_clear_threshold_tokens;
      if (clear != null && compact != null && clear + MIN_CLEAR_TO_COMPACT_GAP_TOKENS > compact) {
        const gap = MIN_CLEAR_TO_COMPACT_GAP_TOKENS.toLocaleString("en-US");
        throw Error(`Compact tokens must exceed clear tokens by at least ${gap}.`);
      }
    }
    return update;
  }

  const MIN_CLEAR_TO_COMPACT_GAP_TOKENS = 40000;

