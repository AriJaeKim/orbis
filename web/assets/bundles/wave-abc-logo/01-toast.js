(function initWaveABCLogoAndTransparency() {
  "use strict";

  function toast(msg) {
    if (typeof window.showToast === "function") window.showToast(msg);
  }

  const WAVE_API_TIMEOUT_MS = 8000;
  async function apiJson(url, opts) {
    try {
      const req = Object.assign({ cache: "no-store", credentials: "same-origin" }, opts || {});
      if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function" && !req.signal) {
        req.signal = AbortSignal.timeout(WAVE_API_TIMEOUT_MS);
      }
      const res = await fetch(url, req);
      const text = await res.text();
      let data = null;
      try { data = text ? JSON.parse(text) : null; } catch (_) { data = text || null; }
      return { ok: res.ok, status: res.status, data };
    } catch (err) {
      return { ok: false, status: 0, error: String(err && err.message ? err.message : err) };
    }
  }
  const apiJsonLive = url => fwRetryRead(() => apiJson(url));
  function setStatus(el, msg, tone) {
    if (!el) return;
    el.textContent = msg;
    el.classList.remove("is-ok", "is-warn", "is-err");
    if (tone) el.classList.add(tone);
  }

  function slugify(raw) {
    return String(raw || "")
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9_-]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 64);
  }

  // ═══════════════════════════════════════════════════════════════
  // WAVE A: Universal + Add Any Provider + Optional Model Ingestion
  // ═══════════════════════════════════════════════════════════════
  const PRESET_DEFAULTS = {
    "openai-compatible": { label: "Base URL", placeholder: "https://api.openai.com/v1", env: "OPENAI_API_KEY", model: "gpt-4.1" },
    "anthropic-compatible": { label: "Base URL", placeholder: "https://api.anthropic.com", env: "ANTHROPIC_API_KEY", model: "claude-sonnet-4-5" },
    "openrouter": { label: "Base URL", placeholder: "https://openrouter.ai/api/v1", env: "OPENROUTER_API_KEY", model: "anthropic/claude-sonnet-4" },
    "ollama": { label: "Base URL", placeholder: "http://127.0.0.1:11434", env: "", model: "llama3.3:latest" },
    "llama.cpp": { label: "Base URL", placeholder: "http://127.0.0.1:8080/v1", env: "", model: "local-gguf" },
    "vllm": { label: "Base URL", placeholder: "http://127.0.0.1:8000/v1", env: "VLLM_API_KEY", model: "Qwen/Qwen2.5-Coder-32B" },
    "groq": { label: "Base URL", placeholder: "https://api.groq.com/openai/v1", env: "GROQ_API_KEY", model: "llama-3.3-70b-versatile" },
    "deepseek": { label: "Base URL", placeholder: "https://api.deepseek.com/v1", env: "DEEPSEEK_API_KEY", model: "deepseek-reasoner" },
    "custom-http": { label: "Base URL", placeholder: "https://llm.example.com/v1", env: "CUSTOM_LLM_API_KEY", model: "default" },
    "custom-cli": { label: "Optional base URL. Configure commands in Custom Harnesses", placeholder: "", env: "", model: "default" }
  };

  const RAW_SECRET_RE = /^(sk-[A-Za-z0-9_-]{12,}|ghp_[A-Za-z0-9]{12,}|gho_[A-Za-z0-9]{12,}|AIza[0-9A-Za-z_-]{16,}|xoxb-[A-Za-z0-9-]{12,}|Bearer\s+\S+)/i;

  const waToggleBtn = document.getElementById("fwWaToggleFormBtn");
  const waForm = document.getElementById("fwWaProviderForm");
  const waName = document.getElementById("fwWaProvName");
  const waId = document.getElementById("fwWaProvId");
  const waPreset = document.getElementById("fwWaProvPreset");
  const waEndpointLbl = document.getElementById("fwWaProvEndpointLabel");
  const waEndpoint = document.getElementById("fwWaProvEndpoint");
  const waApiKeyEnv = document.getElementById("fwWaProvApiKeyEnv");
  const waModel = document.getElementById("fwWaProvModel");
  const waRunIngest = document.getElementById("fwWaProvRunIngest");
  const waSaveBtn = document.getElementById("fwWaProvSaveBtn");
  const waIngestBtn = document.getElementById("fwWaProvIngestBtn");
  const waRefreshBtn = document.getElementById("fwWaProvRefreshBtn");
  const waCountTag = document.getElementById("fwWaCountTag");
  const waStatus = document.getElementById("fwWaStatus");
  const waIngestCard = document.getElementById("fwWaIngestResult");
  const waIngestTitle = document.getElementById("fwWaIngestTitle");
  const waIngestModelTag = document.getElementById("fwWaIngestModelTag");
  const waIngestTtft = document.getElementById("fwWaIngestTtft");
  const waIngestSpeed = document.getElementById("fwWaIngestSpeed");
  const waIngestCtx = document.getElementById("fwWaIngestCtx");
  const waIngestCaps = document.getElementById("fwWaIngestCaps");
  const waIngestEffort = document.getElementById("fwWaIngestEffort");
  const waList = document.getElementById("fwWaCustomProvidersList");
  const fleetAddAnyBtn = document.getElementById("fleetAddAnyProviderBtn");
  let waveACustomProviders = [];

  function syncPresetPlaceholders() {
    if (!waPreset) return;
    const cfg = PRESET_DEFAULTS[waPreset.value] || PRESET_DEFAULTS["openai-compatible"];
    if (waEndpointLbl) waEndpointLbl.textContent = cfg.label;
    if (waEndpoint) waEndpoint.placeholder = cfg.placeholder;
    if (waModel && !waModel.value) waModel.placeholder = "e.g. " + cfg.model;
    if (waApiKeyEnv) {
      waApiKeyEnv.placeholder = cfg.env
        ? ("e.g. " + cfg.env + " (env var name only)")
        : "Optional env var name (none needed for local)";
    }
  }

  if (waPreset) {
    waPreset.addEventListener("change", syncPresetPlaceholders);
    syncPresetPlaceholders();
  }

  if (waToggleBtn && waForm) {
    waToggleBtn.addEventListener("click", () => {
      const fold = document.getElementById("settingsUniversalProviderFold");
      if (fold && !fold.open) {
        fold.open = true;
        waForm.hidden = false;
        waToggleBtn.setAttribute("aria-expanded", "true");
        if (waName) waName.focus();
        return;
      }
      const nextHidden = !waForm.hidden;
      waForm.hidden = nextHidden;
      waToggleBtn.setAttribute("aria-expanded", String(!nextHidden));
      if (!nextHidden && waName) waName.focus();
    });
  }

  if (fleetAddAnyBtn) {
    fleetAddAnyBtn.addEventListener("click", () => {
      const openBtn = document.getElementById("openSettingsBtn") || document.querySelector("[data-open-settings]");
      if (openBtn && typeof openBtn.click === "function") openBtn.click();
      const provTab = document.getElementById("settingsTabProviders");
      if (provTab && typeof provTab.click === "function") provTab.click();
      const fold = document.getElementById("settingsUniversalProviderFold");
      if (fold) fold.open = true;
      if (waForm) {
        waForm.hidden = false;
        if (waToggleBtn) waToggleBtn.setAttribute("aria-expanded", "true");
      }
      setTimeout(() => {
        const card = document.getElementById("fwWaveAProvidersCard");
        if (card && typeof card.scrollIntoView === "function") card.scrollIntoView({ behavior: "smooth", block: "start" });
        if (waName) waName.focus();
      }, 120);
    });
  }

  function renderChipList(container, items, tone) {
    if (!container) return;
    container.replaceChildren();
    if (!items || !items.length) {
      const none = document.createElement("span");
      none.className = "tag mono";
      none.textContent = "—";
      container.appendChild(none);
      return;
    }
    items.forEach((item) => {
      const span = document.createElement("span");
      span.className = "tag mono" + (tone ? (" " + tone) : "");
      span.textContent = String(item);
      container.appendChild(span);
    });
  }

  function renderIngestionResult(raw, fallbackModel) {
    if (!waIngestCard) return;
    const report = raw?.result || raw?.ingestion || raw?.capabilities_probe || raw || {};
    const d = report.ingested_models?.find(m => m.id === fallbackModel) || report.ingested_models?.[0] || report;
    waIngestCard.hidden = false;
    if (waIngestTitle) waIngestTitle.textContent = "Model Capability Ingestion";
    if (waIngestModelTag) waIngestModelTag.textContent = String(d.id || d.model || fallbackModel || "—");

    const ttft = d.ttft_ms != null ? d.ttft_ms : d.ttft;
    const speed = d.tok_per_sec != null ? d.tok_per_sec : (d.speed_tps != null ? d.speed_tps : d.tokens_per_sec ?? d.tokens_per_second);
    const ctx = d.context_length != null ? d.context_length : (d.context_window != null ? d.context_window : (d.capabilities && d.capabilities.context_length));

    if (waIngestTtft) waIngestTtft.textContent = (typeof ttft === "number" && isFinite(ttft)) ? (Math.round(ttft) + " ms") : "—";
    if (waIngestSpeed) waIngestSpeed.textContent = (typeof speed === "number" && isFinite(speed)) ? (speed.toFixed(1) + " tok/s") : "—";
    if (waIngestCtx) {
      if (typeof ctx === "number" && isFinite(ctx) && ctx > 0) {
        waIngestCtx.textContent = ctx >= 1000 ? (Math.round(ctx / 1000) + "k ctx") : (ctx + " tok");
      } else {
        waIngestCtx.textContent = "—";
      }
    }

    const capsObj = (d.capabilities && typeof d.capabilities === "object" && !Array.isArray(d.capabilities)) ? d.capabilities : d;
    const capLabels = [];
    if (Array.isArray(d.capabilities)) {
      d.capabilities.forEach((c) => capLabels.push(String(c)));
    } else {
      [["tools", "tools"], ["json", "json"], ["json_mode", "json"], ["vision", "vision"], ["thinking", "thinking"], ["reasoning", "reasoning"]].forEach(([k, lbl]) => {
        if (capsObj && (capsObj[k] === true || capsObj["supports_" + k] === true) && capLabels.indexOf(lbl) === -1) capLabels.push(lbl);
      });
    }
    renderChipList(waIngestCaps, capLabels, "ok");

    const efforts = Array.isArray(d.effort_levels) ? d.effort_levels
      : (Array.isArray(d.efforts) ? d.efforts : []);
    renderChipList(waIngestEffort, efforts, "accent");
  }

  function buildProviderPayload() {
    const name = (waName && waName.value || "").trim();
    const preset = (waPreset && waPreset.value) || "openai-compatible";
    const id = waId?.value.trim() || slugify(name);
    const endpoint = (waEndpoint && waEndpoint.value || "").trim();
    const apiKeyEnv = (waApiKeyEnv && waApiKeyEnv.value || "").trim();
    const defaultModel = (waModel && waModel.value || "").trim();

    if (apiKeyEnv && RAW_SECRET_RE.test(apiKeyEnv)) {
      return { error: "Refused raw secret in Env Var field — enter an environment variable NAME (e.g. OPENROUTER_API_KEY), never a raw API key." };
    }
    if (apiKeyEnv && !/^[A-Z][A-Z0-9_]{1,127}$/.test(apiKeyEnv)) {
      return { error: "Use an uppercase environment variable name (letters, digits, underscores — e.g. GROQ_API_KEY)." };
    }
    if (!name) {
      return { error: "Provider Name is required." };
    }
    if (!/^[a-z0-9][a-z0-9_-]*$/.test(id)) return {error: "Use lowercase letters, numbers, underscores or hyphens for the provider ID."};
    return {payload: window.FWModelPanel.providerPayload({id, name, preset, endpoint, apiKeyEnv, defaultModel})};
  }

  async function runModelIngestion(opts) {
    if (waIngestBtn) waIngestBtn.disabled = true;
    setStatus(waStatus, "Running model capability ingestion via POST /v1/providers/ingest…", "");
    try {
      const res = await apiJson("/v1/providers/ingest", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({provider_id: opts.provider_id})
      });
      if (res.ok && res.data) {
        await loadCustomProviders();
        if (!waSaveBtn?.disabled) window.__fwReloadModelCatalog?.();
        renderIngestionResult(res.data, opts.model);
        setStatus(waStatus, "Model capability ingestion complete.", "is-ok");
        toast("Model capability ingestion complete");
      } else if (res.status === 404 || res.status === 405 || res.status === 501) {
        setStatus(waStatus, "Wave A endpoint POST /v1/providers/ingest not yet active on this daemon (HTTP " + res.status +
          "). Upgrade fw-daemon to Wave A to run live capability probing.", "is-warn");
      } else {
        const detail = (res.data && (res.data.error || res.data.detail)) || res.error || ("HTTP " + res.status);
        setStatus(waStatus, "Capability ingestion unavailable: " + detail, "is-warn");
      }
    } finally {
      if (waIngestBtn) waIngestBtn.disabled = false;
    }
  }

  function renderCustomProvidersList(items) {
    if (!waList) return;
    waList.replaceChildren();
    if (!Array.isArray(items) || !items.length) {
      const empty = document.createElement("div");
      empty.className = "setting-desc mono";
      empty.textContent = "No universal custom providers registered on this daemon yet.";
      waList.appendChild(empty);
      return;
    }
    items.forEach((p) => {
      const row = document.createElement("div");
      row.className = "fw-wa-prov-row";
      const meta = document.createElement("div");
      meta.className = "fw-wa-prov-meta";

      const title = document.createElement("div");
      title.className = "fw-wa-prov-title";
      const nameSpan = document.createElement("span");
      nameSpan.textContent = String(p.display_name || p.id || "Custom Provider");
      const presetTag = document.createElement("span");
      presetTag.className = "tag mono";
      presetTag.textContent = String(p.kind || "custom");
      title.append(nameSpan, presetTag);
      if (p.default_model) {
        const modTag = document.createElement("span");
        modTag.className = "tag accent mono";
        modTag.textContent = String(p.default_model);
        title.appendChild(modTag);
      }

      const sub = document.createElement("div");
      sub.className = "fw-wa-prov-sub mono";
      const target = p.cli_command || p.base_url || "—";
      const envTxt = p.api_key_env ? (" · key env: " + p.api_key_env) : "";
      sub.textContent = target + envTxt;
      meta.append(title, sub);

      const acts = document.createElement("div");
      acts.className = "fw-wa-prov-actions";
      const ingestBtn = document.createElement("button");
      ingestBtn.type = "button";
      ingestBtn.className = "mini-btn";
      ingestBtn.textContent = "Ingest";
      ingestBtn.addEventListener("click", () => runModelIngestion({provider_id: p.id, model: p.default_model}));
      const edit = document.createElement("button");
      edit.type = "button";
      edit.className = "mini-btn";
      edit.textContent = "Edit";
      edit.onclick = () => {
        waForm.hidden = false;
        waToggleBtn.setAttribute("aria-expanded", "true");
        waName.value = p.display_name;
        waId.value = p.id;
        waPreset.value = window.FWModelPanel.presetFor(p.kind);
        waEndpoint.value = p.base_url || "";
        waApiKeyEnv.value = p.api_key_env || "";
        waModel.value = p.default_model || "";
        syncPresetPlaceholders();
        waName.focus();
      };
      acts.append(edit, ingestBtn);

      if (p.id) {
        const delBtn = document.createElement("button");
        delBtn.type = "button";
        delBtn.className = "mini-btn fw-danger-btn";
        delBtn.textContent = "Remove";
        delBtn.addEventListener("click", async () => {
          const r = await apiJson("/v1/providers/custom/" + encodeURIComponent(p.id), { method: "DELETE" });
          if (r.ok) {
            toast("Removed provider " + p.name);
            loadCustomProviders();
          } else {
            setStatus(waStatus, "Could not remove provider (HTTP " + (r.status || "err") + ").", "is-warn");
          }
        });
        acts.appendChild(delBtn);
      }

      row.append(meta, acts);
      waList.appendChild(row);
    });
  }

  async function loadCustomProviders() {
    const res = await apiJson(window.fwCustomProvidersPath);
    if (res.ok && res.data) {
      const items = Array.isArray(res.data) ? res.data : (Array.isArray(res.data.providers) ? res.data.providers : []);
      waveACustomProviders = items.slice();
      window.__fwRefreshFallbackCatalog?.(items);
      if (waCountTag) waCountTag.textContent = items.length + " custom";
      renderCustomProvidersList(items);
      if (typeof populateLoopProviderSelect === "function" && loopEditDlg && loopEditDlg.open && loopEditProvider) {
        populateLoopProviderSelect(loopEditProvider.value);
      }
      setStatus(waStatus, "Synced with /v1/providers/custom (" + items.length + " saved).", "is-ok");
    } else if (res.status === 404 || res.status === 405 || res.status === 501) {
      waveACustomProviders = [];
      if (waCountTag) waCountTag.textContent = "—";
      renderCustomProvidersList([]);
      setStatus(waStatus, "Daemon has not been upgraded to Wave A yet (/v1/providers/custom returned HTTP " + res.status + "). Form ready once Wave A daemon is running.", "is-warn");
    } else {
      waveACustomProviders = [];
      if (waCountTag) waCountTag.textContent = "—";
      setStatus(waStatus, "Provider sync unavailable (HTTP " + (res.status || "offline") + ").", "is-warn");
    }
  }

  if (waForm) {
    waForm.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const built = buildProviderPayload();
      if (built.error) {
        setStatus(waStatus, built.error, "is-err");
        return;
      }
      if (waSaveBtn) waSaveBtn.disabled = true;
      setStatus(waStatus, "Saving provider via POST /v1/providers/custom…", "");
      try {
        const res = await apiJson("/v1/providers/custom", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(built.payload)
        });
        if (res.ok) {
          setStatus(waStatus, "Saved provider \"" + built.payload.display_name + "\" via /v1/providers/custom.", "is-ok");
          toast("Saved provider: " + built.payload.display_name);
          await loadCustomProviders();
          if (waRunIngest?.checked) await runModelIngestion({provider_id: built.payload.id, model: built.payload.default_model});
          window.__fwReloadModelCatalog?.();
        } else if (res.status === 404 || res.status === 405 || res.status === 501) {
          setStatus(waStatus, "Daemon not yet upgraded to Wave A (POST /v1/providers/custom → HTTP " + res.status + "). Zero secrets written to localStorage.", "is-warn");
        } else {
          const detail = (res.data && (res.data.error || res.data.detail)) || res.error || ("HTTP " + res.status);
          setStatus(waStatus, "Save failed: " + detail, "is-err");
        }
      } finally {
        if (waSaveBtn) waSaveBtn.disabled = false;
      }
    });
  }

  if (waIngestBtn) {
    waIngestBtn.addEventListener("click", () => {
      const built = buildProviderPayload();
      if (built.error) {
        setStatus(waStatus, built.error, "is-err");
        return;
      }
      runModelIngestion({provider_id: built.payload.id, model: built.payload.default_model});
    });
  }

  if (waRefreshBtn) waRefreshBtn.addEventListener("click", loadCustomProviders);

  // ═══════════════════════════════════════════════════════════════
  // WAVE B: RAG Engine Type Selector + Improvement & Autopilot Loops
  // ═══════════════════════════════════════════════════════════════
  const RAG_ENGINE_LABELS = {
    hybrid_bge_small: "Hybrid FTS5 + Local BGE-Small",
    binary_compact_1bit: "1-Bit Binary Compact",
    fts5_keyword_only: "FTS5 Keyword-Only",
    external_http: "Custom HTTP / External",
    tree_index: "Markdown Tree Index",
    hybrid: "Hybrid Tree + Keyword",
    off: "Off"
  };

  let selectedRagEngine = null;
  let activeRagEngine = null;

  const ragActiveTag = document.getElementById("fwRagEngineActiveTag");
  const ragEngineLed = document.getElementById("fwRagEngineLed");
  const ragEngineGrid = document.getElementById("fwRagEngineGrid");
  const ragBgeBadge = document.getElementById("fwRagBgeBadge");
  const ragBgeConfigRow = document.getElementById("fwRagBgeConfigRow");
  const ragBgeModelDir = document.getElementById("fwRagBgeModelDir");
  const ragBgeStatusHint = document.getElementById("fwRagBgeStatusHint");
  const ragCustomRow = document.getElementById("fwRagEngineCustomRow");
  const ragCustomUrl = document.getElementById("fwRagEngineCustomUrl");
  const ragExternalAdapter = document.getElementById("fwRagExternalAdapter");
  const ragExternalCollection = document.getElementById("fwRagExternalCollection");
  const ragExternalApiKeyEnv = document.getElementById("fwRagExternalApiKeyEnv");
  const ragExternalTimeoutMs = document.getElementById("fwRagExternalTimeoutMs");
  const ragApplyBtn = document.getElementById("fwRagEngineApplyBtn");
  const ragRefreshBtn = document.getElementById("fwRagEngineRefreshBtn");
  const ragStatus = document.getElementById("fwRagEngineStatus");

  const engRagActiveTag = document.getElementById("fwEngineRagActiveTag");
  const engRagSelect = document.getElementById("fwEngineRagEngineSelect");
  const engRagBgeModelDir = document.getElementById("fwEngineRagBgeModelDir");
  const engRagCustomFields = document.getElementById("fwEngineRagCustomFields");
  const engRagCustomUrl = document.getElementById("fwEngineRagCustomUrl");
  const engRagExternalAdapter = document.getElementById("fwEngineRagExternalAdapter");
  const engRagExternalCollection = document.getElementById("fwEngineRagExternalCollection");
  const engRagExternalApiKeyEnv = document.getElementById("fwEngineRagExternalApiKeyEnv");
  const engRagExternalTimeoutMs = document.getElementById("fwEngineRagExternalTimeoutMs");
  const engRagApplyBtn = document.getElementById("fwEngineRagApplyBtn");
  const engRagStatus = document.getElementById("fwEngineRagStatus");

  let ragSaving = false;
  function ragEngineUnavailable(engine) {
    if (!engine) return false;
    if (!Object.hasOwn(RAG_ENGINE_LABELS, engine)) return true;
    return Array.from(engRagSelect?.options || []).some(option => option.value === engine && option.disabled);
  }
