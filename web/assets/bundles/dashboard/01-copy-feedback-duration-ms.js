const COPY_FEEDBACK_DURATION_MS = 1400;
(function () {
  "use strict";

  const PACE_MODES = window.ORBIS_PACING_MODES.filter((m) => m.wire !== "normal").map((m) => m.label);
  const paceName = (pace) => {
    if (pace === "Catch Up" || pace === "Catch-Up") return "Catch-up";
    return pace === "Step Down" ? "Slow" : (pace || "Auto");
  };

  const BUILTIN_COMPOSER_PROVIDERS = [
    "Claude",
    "Codex",
    "Codex API Key",
    "Antigravity",
    "Bonsai (Local)",
    "Qwen4 (Local / Colab)",
    "OpenCode",
    "Kiro",
    "Ollama"
  ];

  const COMPOSER_PROVIDERS = ["Auto"].concat(BUILTIN_COMPOSER_PROVIDERS);

  const GEMINI_DEFAULT_MODELS = [
    "gemini-4-neon",
    "gemini-helium",
    "gemini-4-hydrogen",
    "gemini-4-carbon",
    "claude-opus-5-5"
  ];
  const MODEL_DISPLAY_LABELS = {
    "gemini-4-neon": "Gemini 4 Neon",
    "gemini-helium": "Gemini Helium",
    "gemini-4-hydrogen": "Gemini 4 Hydrogen",
    "gemini-4-carbon": "Gemini 4 Carbon",
    "claude-opus-5-5": "Claude Opus 5.5",
    "claude-sonnet-5-5": "Claude Sonnet 5.5",
    "claude-fable-5-2": "Claude Fable 5.2",
    "claude-haiku-5-5": "Claude Haiku 5.5",
    "gpt-6.2-sol": "GPT-6.2 Sol",
    "gpt-6.3-astra": "GPT-6.3 Astra",
    "gpt-6.2-astra": "GPT-6.2 Astra",
    "gpt-6.1-terra": "GPT-6.1 Terra",
    "gpt-6-luna": "GPT-6 Luna",
    "bonsai-2.5-27b": "Bonsai 2.5 27B (local)",
    "qwen4-35b-abliterated-ud-iq4_xs": "Qwen4 35B Abliterated (Local / Colab)"
  };
  const DEFAULT_T3_MODEL_CATALOG = [
    { id: "gemini-4-neon", provider: "Antigravity", provider_group: "Gemini", label: "Gemini 4 Neon", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh"],
      default_effort: "high", badge: "Live" },
    { id: "gemini-helium", provider: "Antigravity", provider_group: "Gemini", label: "Gemini Helium",
      favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh"], default_effort: "high", badge: "Live" },
    { id: "gemini-4-hydrogen", provider: "Antigravity", provider_group: "Gemini", label: "Gemini 4 Hydrogen", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh"],
      default_effort: "high", badge: "Live" },
    { id: "gemini-4-carbon", provider: "Antigravity", provider_group: "Gemini", label: "Gemini 4 Carbon",
      favorite: true, efforts: ["auto", "low", "medium", "high"], default_effort: "high", badge: "Live" },
    { id: "claude-opus-5-5", provider: "Antigravity", provider_group: "Gemini", label: "Claude Opus 5.5 (Antigravity)", favorite: true, efforts: ["auto", "low", "medium", "high"],
      default_effort: "medium", badge: "Live" },
    { id: "gpt-6.2-sol", provider: "Codex", provider_group: "Codex", label: "GPT-6.2 Sol", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max", "ultra"],
      default_effort: "low", badge: "Live" },
    { id: "gpt-6.3-astra", provider: "Codex", provider_group: "Codex", label: "GPT-6.3 Astra",
      favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"], default_effort: "medium", badge: "Live" },
    { id: "gpt-6.3-astra", provider: "Codex API Key", provider_group: "Codex", label: "GPT-6.3 Astra",
      favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"], default_effort: "low", badge: "Live" },
    { id: "gpt-6.2-astra", provider: "Codex", provider_group: "Codex", label: "GPT-6.2 Astra", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max", "ultra"],
      default_effort: "low", badge: "Live" },
    { id: "gpt-6.1-terra", provider: "Codex", provider_group: "Codex", label: "GPT-6.1 Terra", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max", "ultra"],
      default_effort: "low", badge: "Live" },
    { id: "gpt-6-luna", provider: "Codex", provider_group: "Codex", label: "GPT-6 Luna", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max"], default_effort:
      "medium", badge: "Live" },
    { id: "claude-opus-5-5", provider: "Claude", provider_group: "Claude", label: "Claude Opus 5.5", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max",
      "ultrathink"], default_effort: "medium", badge: "Live" },
    { id: "claude-sonnet-5-5", provider: "Claude", provider_group: "Claude", label: "Claude Sonnet 5.5", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max",
      "ultrathink"], default_effort: "high", badge: "Live" },
    { id: "claude-fable-5-2", provider: "Claude", provider_group: "Claude", label: "Claude Fable 5.2", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max",
      "ultrathink"], default_effort: "medium", badge: "Live" },
    { id: "claude-haiku-5-5", provider: "Claude", provider_group: "Claude", label: "Claude Haiku 5.5", favorite: true, efforts: ["auto", "low", "medium", "high", "xhigh", "max",
      "ultrathink"], default_effort: "medium", badge: "Live" },
    { id: "bonsai-2.5-27b", provider: "Bonsai (Local)", provider_group: "Bonsai", label: "Bonsai 2.5 27B (local)", favorite: true, efforts: ["auto"], default_effort: "auto", badge: "$0 local" },
    { id: "qwen4-35b-abliterated-ud-iq4_xs", provider: "Local", provider_group: "Local", label: "Qwen4 35B Abliterated (Local :8096)", favorite: true, efforts: ["auto"],
      default_effort: "auto", badge: "Local" },
    { id: "qwen4-35b-abliterated-ud-iq2-xs", provider: "Colab", provider_group: "Colab", label: "Qwen4 35B Abliterated (Colab T4)", favorite: true, efforts: ["auto"],
      default_effort: "auto", badge: "Colab T4" },
    { id: "qwen4-35b-abliterated-ud-iq4-xs", provider: "Colab", provider_group: "Colab", label: "Qwen4 35B Abliterated (Colab L4)", favorite: true, efforts: ["auto"],
      default_effort: "auto", badge: "Colab L4" }
  ];
  window.FW_T3_MODEL_CATALOG = DEFAULT_T3_MODEL_CATALOG.slice();
  const MODEL_CATALOG = window.FW_MODEL_CATALOG = {
    Auto: ["Auto"],
    Claude: ["Auto", "claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2", "claude-haiku-5-5"],
    Codex: ["Auto", "gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6-luna"],
    "Codex API Key": ["Auto", "gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6-luna"],
    Gemini: GEMINI_DEFAULT_MODELS.concat(["Auto"]),
    Antigravity: GEMINI_DEFAULT_MODELS.concat(["Auto"]),
    "Bonsai (Local)": ["bonsai-2.5-27b"],
    Local: ["qwen4-35b-abliterated-ud-iq4_xs"],
    Colab: ["qwen4-35b-abliterated-ud-iq2-xs", "qwen4-35b-abliterated-ud-iq4-xs"]
  };
  const builtinModels = { ...MODEL_CATALOG };
  let discovered = {};
  function formatEffortLabel(raw) {
    const k = String(raw || "").trim().toLowerCase();
    if (k === "ultrathink") return "Ultrathink";
    if (k === "persistent") return "Persistent";
    if (k === "ultra") return "Ultra";
    if (k === "xhigh") return "XHigh";
    if (k === "max") return "Max";
    if (k === "high") return "High";
    if (k === "medium" || k === "med") return "Medium";
    if (k === "low") return "Low";
    if (k === "auto") return "Auto";
    return k ? (k.charAt(0).toUpperCase() + k.slice(1)) : "Auto";
  }
  window.fwFormatEffortLabel = formatEffortLabel;
  function isCarbonModelId(raw) {
    const tail = String(raw || "").trim().split("/").pop().split(":")[0].toLowerCase().replace(/-(?:low|medium|high|xhigh|max|ultra|persistent|ultrathink)$/, "");
    return tail === "gemini-4-carbon";
  }
  window.fwModelDisplayLabel = (prov, slug) => {
    const p = String(prov || "").trim();
    const s = String(slug || "").trim();
    const hit = (window.FW_T3_MODEL_CATALOG || []).find((m) => m.id === s && (m.provider === p || (p === "Gemini" && m.provider === "Antigravity") || (p === "Codex API Key" &&
      m.provider === "Codex")));
    if (hit) return hit.label;
    return MODEL_DISPLAY_LABELS[s] || (s === "Auto" ? "Auto" : s);
  };
  // Match the /v1/prompt CLI runner, including catalogs supplied by other hosts.
  window.fwPromptEfforts = (levels, model) => {
    const allowed = levels.filter(e => /^(auto|low|medium|high|xhigh|max)$/i.test(e)
      || (/^(gpt-6\.3-astra|gpt-6\.2-astra|gpt-6\.2-sol|gpt-6\.1-terra)$/.test(model) && /^ultra$/i.test(e))
      || (model === "gpt-6.3-astra" && /^persistent$/i.test(e))
      || (/^(claude-opus-5-5|claude-sonnet-5-5|claude-haiku-5-5|claude-fable-5-2)$/.test(model) && /^ultrathink$/i.test(e)));
    return allowed.length ? allowed : ["auto"];
  };
  window.fwModelEfforts = (family, model) => {
    const fam = String(family || "Auto").trim();
    const mod = String(model || "Auto").trim();
    const hit = (window.FW_T3_MODEL_CATALOG || []).find((m) => m.id === mod && (m.provider === fam || (fam === "Gemini" && m.provider === "Antigravity") || (fam ===
      "Codex API Key" && m.provider === "Codex")));
    if (hit && Array.isArray(hit.efforts) && hit.efforts.length) {
      return window.fwPromptEfforts(hit.efforts, mod).map(formatEffortLabel);
    }
    const disc = discovered[fam]?.[mod];
    if (Array.isArray(disc) && disc.length > 0) {
      const out = [];
      window.fwPromptEfforts(disc, mod).forEach((e) => {
        const lbl = formatEffortLabel(e);
        if (!out.includes(lbl)) out.push(lbl);
      });
      return out.length ? out : ["Auto"];
    }
    if (isCarbonModelId(mod)) return ["Auto", "Low", "Medium", "High"];
    const lowFam = fam.toLowerCase();
    if (lowFam.includes("bonsai")) return ["Auto"];
    if (lowFam.includes("claude")) return ["Auto", "Low", "Medium", "High", "XHigh", "Max"];
    if (lowFam.includes("codex")) return ["Auto", "Low", "Medium", "High", "XHigh", "Max"];
    return ["Auto", "Low", "Medium", "High", "XHigh"];
  };
  const modelAliases = new Map(Object.entries({
      claudeAgent: "Claude", claude: "Claude", codex: "Codex", antigravity: "Antigravity",
      gemini: "Antigravity", Gemini: "Antigravity", bonsai: "Bonsai (Local)",
      colab: "Colab", freehand: "Freehand", qwen4: "Local", ollama: "Ollama", codex_api: "Codex API Key"
  }));

  function collectModelRows(data, registry, capabilities, custom, instanceIds) {
    const aliases = modelAliases;
    const blocked = new Set((Array.isArray(data.providers) ? data.providers : [])
      .filter(p => p.available === false).map(p => p.provider));
    const rows = new Map();
    const enabled = new Set();
    const names = new Map();
    for (const p of [...Object.values(registry.providers || {}), ...(custom.providers || [])]) {
      if (p?.id && p.display_name && !aliases.has(p.id)) names.set(p.id, p.display_name);
    }
    function add(key, model) {
      if (typeof key !== "string" || !key || !model || blocked.has(key) || model.available === false) return;
      let family = aliases.get(key) || names.get(key) || key;
      if (!aliases.has(key) && (BUILTIN_COMPOSER_PROVIDERS.includes(family)
          || (instanceIds.has(family) && instanceIds.get(family) !== key))) family += " (" + key + ")";
      const raw = typeof model === "string" ? model : model?.id || model?.slug;
      const id = typeof raw === "string" ? raw.trim() : "";
      if (!family || !id || id === "Auto" || Object.hasOwn(Object.prototype, family)) return;
      if (!aliases.has(key)) instanceIds.set(family, key);
      if (!rows.has(family)) rows.set(family, new Map());
      const models = rows.get(family);
      if (models.has(id)) return;
      if (isCarbonModelId(id)) {
        const carbon = DEFAULT_T3_MODEL_CATALOG.find(m => m.id === "gemini-4-carbon");
        models.set(id, { ...carbon, id, provider: family, provider_group: family });
        return;
      }
      const levels = model.supported_effort_levels || model.efforts;
      const fallback = DEFAULT_T3_MODEL_CATALOG.find(m => m.id === id && m.provider === family);
      const efforts = Array.isArray(levels) && levels.length ? levels : fallback?.efforts || ["auto"];
      const preferred = model.default_effort || fallback?.default_effort;
      models.set(id, { provider: family, provider_group: family, id,
        label: model.label || model.name || fallback?.label || id, efforts, default_effort: efforts.includes(preferred) ? preferred : efforts[0] });
    }
    for (const m of data.catalog || []) add(m.provider, m);
    if (Array.isArray(data.providers)) {
      for (const p of data.providers) {
        if (!p.available || !Array.isArray(p.models)) continue;
        enabled.add(p.provider);
        for (const model of p.models) add(p.provider, model);
      }
    } else {
      for (const [family, models] of Object.entries(data.providers || {})) {
        for (const [id, efforts] of Object.entries(models || {})) add(family, {id, efforts});
      }
    }
    for (const [key, p] of Object.entries(registry.providers || {})) {
      if (!p?.enabled || !Array.isArray(p.models) || /^codex_api(?:_|$)/.test(p.id || key)) continue;
      const provider = p.id || key;
      enabled.add(provider);
      for (const model of p.models) add(provider, model);
    }
    for (const p of custom.providers || []) {
      if (!p?.id || p.enabled === false) continue;
      enabled.add(p.id);
      for (const model of p.ingested_models || []) add(p.id, model);
      if (p.default_model) add(p.id, p.default_model);
    }
    for (const p of capabilities.profiles || []) {
      if (enabled.has(p.provider)) add(p.provider, p.model);
    }
    return rows;
  }

  let fallbackSources;
  // The daemon resolves these saved providers only for prompts that carry the private bearer.
  // Without one, a saved ID that matches a built-in, such as ollama, still runs the built-in.
  window.fwIsCustomProvider = id => (harnessBearer !== "" || !modelAliases.has(id))
    && (fallbackSources?.custom?.providers || []).some(p => p.id === id && p.kind !== "custom_cli");
  function mergeModelCatalog(data, registry = {}, capabilities = {}, custom = {}) {
    instanceIds.clear();
    discovered = {};
    for (const key of Object.keys(MODEL_CATALOG)) delete MODEL_CATALOG[key];
    Object.assign(MODEL_CATALOG, builtinModels);
    const rows = collectModelRows(data, registry, capabilities, custom, instanceIds);
    for (const p of Array.isArray(data.providers) ? data.providers : []) {
      const family = modelAliases.get(p.provider);
      if (family && !rows.has(family)) rows.set(family, new Map());
    }
    fallbackSources = {data, registry, capabilities, custom};
    if (typeof refreshFallbackCatalog === "function") refreshFallbackCatalog();
    const catalog = DEFAULT_T3_MODEL_CATALOG.filter(m => !rows.has(m.provider));
    for (const [family, models] of rows) {
      catalog.push(...models.values());
      discovered[family] = Object.fromEntries([...models].map(([id, m]) => [id, m.efforts]));
      MODEL_CATALOG[family] = ["Auto", ...models.keys()];
      if (family === "Antigravity") MODEL_CATALOG.Gemini = MODEL_CATALOG[family];
    }
    window.FW_T3_MODEL_CATALOG = catalog;
    // Schedules use discovered rows only, without the composer fallback models.
    window.fwScheduleModels = provider => {
      const family = modelAliases.get(provider) || provider;
      const options = new Map([["", "Auto"]]);
      for (const [name, models] of rows) {
        if (provider !== "auto" && name !== family && !(provider === "bonsai" && name === "Local")) continue;
        for (const {id, label} of models.values()) options.set(id, label || id);
      }
      return options;
    };
    window.__fwRefreshScheduleModels?.();
    for (const profile of apiProfiles.values()) {
      profile.models = [...new Set([...profile.ownModels, ...MODEL_CATALOG.Codex, ...(rows.get("Codex API Key")?.keys() || [])])];
    }
  }
  window.__fwReloadModelCatalog = window.FWModelPanel?.mount(document.getElementById("modelCatalogPanel"), snapshot => {
    const {data, providers, capabilities, custom, registry} = snapshot;
    if (!data) return;
    const catalog = Array.isArray(data.catalog) ? data.catalog.slice() : [];
    for (const m of registry?.models || []) {
      if (m.source === "user_custom" && providers?.providers?.[m.provider_id]?.enabled !== false)
        catalog.push({provider: m.provider_id, id: m.model_id});
    }
    mergeModelCatalog({...data, catalog}, providers || {}, capabilities || {}, custom || {});
    syncComposerModelCascade(state.composer.provider, state.composer.model, state.composer.effort, {skipSave:true});
    window.FW_AI_ROUTING?.notify?.();
    if (typeof window.__fwRefreshModelSheet === "function") window.__fwRefreshModelSheet();
  });
  window.__fwReloadModelCatalog?.();

  function createDefaultEnabledProviders() {
    const map = {};
    BUILTIN_COMPOSER_PROVIDERS.forEach((p) => { map[p] = true; });
    return map;
  }

  function sanitizePlainProviderText(raw, maxLen) {
    if (typeof raw !== "string") return "";
    return raw.replace(/[\u0000-\u001F\u007F<>]/g, "").replace(/\s+/g, " ").trim().slice(0, maxLen || 40);
  }

  function sanitizeCustomModelsInput(raw) {
    const src = Array.isArray(raw) ? raw.join(",") : String(raw || "");
    const seen = Object.create(null);
    const out = [];
    src.split(",").forEach((part) => {
      const m = sanitizePlainProviderText(part, 48);
      if (!m) return;
      const key = m.toLowerCase();
      if (seen[key]) return;
      seen[key] = true;
      out.push(m);
    });
    return out.length > 0 ? out.slice(0, 12) : ["Default"];
  }

  function getCustomProviderByName(name) {
    if (typeof state === "undefined" || !state || !Array.isArray(state.customProviders)) return null;
    const clean = String(name || "").trim();
    if (!clean) return null;
    return state.customProviders.find((cp) => cp && cp.name === clean) || null;
  }

  // Only explicit picks may spend API credit. Never infer API billing from a GPT model id.
  const harnessTargets = new Map();
  window.fwHarnessTargets = harnessTargets;
  let harnessBearer = "";
  function harnessHeaders() {
    return { "Content-Type": "application/json", Authorization: "Bearer " + harnessBearer };
  }
  window.fwFetchWorkspaceFile = (path, root, signal) => {
    const query = root == null ? "?" : "?root=" + encodeURIComponent(root) + "&";
    return fwPrivateFetch("/v1/workspace/file" + query + "path=" + encodeURIComponent(path), signal ? { cache: "no-store", signal } : { cache: "no-store" });
  };
  // Keep the connected private bearer inside this closure. Never follow redirects.
  window.fwPrivateFetch = (path, options = {}) => {
    const url = new URL(path, location.origin);
    const controlRoute = /^\/v1\/(?:wake\/(?:status|inbox|poll|delivery)|harnesses|experiments(?:\/[^/]+)?|reviews(?:\/[^/]+)?)$/.test(url.pathname)
      || /^\/v1\/(?:media\/(?:local|probe)|preview\/html\/(?:prepare|validate)|workspace\/file|attachments)$/.test(url.pathname)
      || /^\/v1\/mcp(?:\/servers(?:\/[A-Za-z0-9._-]{1,64})?)?$/.test(url.pathname)
      || /^\/v1\/(?:custom-scripts|hook-timers)(?:\/[^/]+(?:\/run)?)?$/.test(url.pathname);
    const panelRoute = /^\/v1\/(?:capabilities|estop|fleet\/threads|hooks\/write-scan|status)$/.test(url.pathname)
      || /^\/v1\/models\/(?:drift(?:\/(?:catalog(?:\/ack)?|config|outcome))?|probe)$/.test(url.pathname)
      || /^\/v1\/prs(?:\/(?:settings|watch(?:\/pr_[a-zA-Z0-9_-]+)?|pr_[a-zA-Z0-9_-]+\/ci-(?:logs|rerun)))?$/.test(url.pathname)
      || /^\/v1\/projects\/[a-z0-9][a-z0-9_-]{0,63}\/memory(?:\/[a-zA-Z0-9_-]+)?$/.test(url.pathname);
    const imageRoute = /^\/v1\/(?:uploads\/att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp)|integrations\/t3\/attachments\/[a-z0-9][a-z0-9_-]{0,255})$/i.test(url.pathname);
    if (url.origin !== location.origin || !(controlRoute || panelRoute || imageRoute)) {
      throw new Error("Unexpected private API route");
    }
    const { omitBearer, ...init } = options, headers = new Headers(init.headers);
    if (harnessBearer && !omitBearer) headers.set("Authorization", harnessHeaders().Authorization);
    return fetch(url.pathname + url.search, { ...init, headers, credentials: "same-origin", redirect: "error" });
  };
  window.fwPrivateFetch.hasBearer = () => Boolean(harnessBearer);
  window.sendProjectPrompt = body => fetch("/v1/prompt", {
    method: "POST", credentials: "same-origin", redirect: "error",
    headers: window.userCores?.needsBearer?.(body) ? harnessHeaders() : { "Content-Type": "application/json" },
    body
  });
  function setupPolymathPacks() {
    const panel = $("packPanel");
    if (!panel) return;
    const status = $("packStatus"), editor = $("packEditor"), input = $("packJson");
    if (!["localhost", "127.0.0.1", "[::1]"].includes(location.hostname)) {
      status.textContent = "Open Orbis on loopback to manage packs.";
      $("packLoad").disabled = $("packNew").disabled = true;
      return;
    }
    let editing = null;
    function edit(pack) {
      editing = pack?.id ?? null;
      $("packTitle").textContent = editing ? "Edit " + editing + " (ID is fixed)" : "Create or paste a pack";
      input.value = JSON.stringify(pack ?? {
        id: "my-pack", name: "My pack", domain: "custom", version: "1.0.0",
        description: "Describe your pack", enabled: true, built_in: false,
        assets: [{kind: "prompt", content: "Describe the task"}],
        connectors: [], custom_cores: [], workflow_presets: []
      }, null, 2);
      editor.hidden = false;
      input.focus();
    }
    const provenance = globalThis.FWPackProvenance;
    const context = { panel, status, headers: harnessHeaders, reload: () => request("GET") };
    function render({ packs, provenance: states }) {
      const list = $("packList");
      list.replaceChildren();
      for (const pack of packs) {
        const row = document.createElement("div");
        row.className = "setting-row";
        const label = document.createElement("span");
        label.textContent = [pack.name, pack.domain, pack.version, pack.enabled ? "Enabled" : "Disabled",
          pack.built_in ? "Built-in" : "Custom"].join(" / ");
        row.append(label);
        function action(title, handler) {
          const button = document.createElement("button");
          button.type = "button";
          button.className = "mini-btn";
          button.textContent = title;
          button.onclick = handler;
          row.append(button);
        }
        const path = "/" + encodeURIComponent(pack.id);
        action("Inspect / Edit", () => edit(pack));
        action("Export", () => request("POST", path + "/export"));
        const verb = pack.built_in ? "Reset" : "Delete";
        action(verb, () => {
          if (confirm(verb + " " + pack.id + "?")) return request("DELETE", path);
        });
        list.append(row);
        const details = provenance?.details(context, pack, states?.[pack.id]);
        if (details) list.append(details);
      }
      void provenance?.renderRemovals(context, $("packRemovals"));
    }
    async function request(method, suffix = "", body) {
      panel.inert = true;
      try {
        const response = await fetch("/v1/packs" + suffix, {
          method, body, headers: harnessHeaders(), cache: "no-store", redirect: "error"
        });
        const data = await response.json();
        if (!response.ok) throw new Error(response.status === 401
          ? "Connect with the private daemon bearer above, then retry."
          : data.error?.code || "Request failed (" + response.status + ")");
        if (suffix.endsWith("/export")) {
          const link = document.createElement("a");
          link.download = data.id + ".json";
          link.href = URL.createObjectURL(new Blob([JSON.stringify(data)], {type:"application/json"}));
          link.click();
          setTimeout(() => URL.revokeObjectURL(link.href), 0);
          status.textContent = "Export prepared. Change the ID before importing a copy.";
          return;
        }
        render(data);
        if (method !== "GET") editor.hidden = true;
        status.textContent = method === "GET" ? "Packs loaded." : "Changes saved.";
      } catch (error) {
        status.textContent = error.message;
      } finally {
        panel.inert = false;
      }
    }
    $("packLoad").onclick = () => request("GET");
    $("packNew").onclick = () => edit(null);
    $("packCancel").onclick = () => { editor.hidden = true; };
    $("packSave").onclick = () => {
      try {
        const pack = JSON.parse(input.value);
        if (editing && pack.id !== editing) throw new Error("Keep the original ID or create a new pack.");
        return request(editing ? "PUT" : "POST", editing ? "/" + encodeURIComponent(editing) : "", input.value);
      } catch (error) {
        status.textContent = error.message;
      }
    };
  }
