  const DEFAULT_PROVIDERS_CATALOG = [
    {
      id: "claude",
      name: "Claude",
      category: "Cloud",
      short: "5h / 7d",
      pace: "Auto",
      win5h: 62,
      expected5h: 58,
      win7d: 41,
      expected7d: 46,
      remainingText: "2h 14m left",
      simpleNote: "Plenty of room to keep building",
      resetText: "Resets in 2h 14m",
      color: "ok",
      enabledOnOverview: true
    },
    {
      id: "codex",
      name: "Codex",
      category: "Cloud",
      short: "7d window",
      pace: "Auto",
      win5h: 28,
      expected5h: 35,
      win7d: 34,
      expected7d: 43,
      remainingText: "5d 4h left",
      simpleNote: "Steady — great for large edits",
      resetText: "Resets in 5d 04h",
      color: "accent",
      enabledOnOverview: true
    },
    {
      id: "gemini",
      name: "Gemini",
      category: "Cloud",
      short: "Daily cap",
      pace: "Auto",
      win5h: 19,
      expected5h: 30,
      win7d: 22,
      expected7d: 38,
      remainingText: "6h 40m left",
      simpleNote: "Fresh window ready anytime",
      resetText: "Resets in 6h 40m",
      color: "ok",
      enabledOnOverview: true
    },
    {
      id: "colab",
      name: "Colab (CLB)",
      category: "Cloud",
      short: "Daily CUs",
      bar2Label: "Monthly Pace (Google AI Plan)",
      pace: "Catch Up",
      win5h: 0.1,
      expected5h: 50.0,
      win7d: 2.3,
      expected7d: 22.5,
      remainingText: "Total CUs: 2,906 / 2,974",
      simpleNote: "Google AI Plan Compute Units",
      resetText: "~121 CU/day · 24d left",
      color: "ok",
      enabledOnOverview: true
    },
    {
      id: "bonsai",
      name: "Local Bonsai",
      category: "Local",
      short: "27B Q4 GPU",
      pace: "Auto",
      win5h: 14,
      expected5h: 25,
      win7d: 14,
      expected7d: 25,
      remainingText: "Unlimited local",
      simpleNote: "Runs right on your computer",
      resetText: "9.2 / 16 GB VRAM",
      color: "amber",
      proOnly: true,
      enabledOnOverview: true
    },
    {
      id: "ollama",
      name: "Ollama Local",
      category: "Local",
      short: "Qwen / Llama GPU",
      pace: "Auto",
      win5h: 22,
      expected5h: 30,
      win7d: 18,
      expected7d: 30,
      remainingText: "Local · Unlimited",
      simpleNote: "Offline local model runtime",
      resetText: "6.4 / 16 GB VRAM",
      color: "amber",
      proOnly: true,
      enabledOnOverview: false
    },
    {
      id: "colab-t4",
      name: "Colab T4",
      category: "Compute",
      short: "Remote T4 · 15 GB",
      pace: "Auto",
      win5h: 8,
      expected5h: 20,
      win7d: 12,
      expected7d: 25,
      remainingText: "Standby · On-demand",
      simpleNote: "Guarded cloud GPU burst compute",
      resetText: "0.0 CU/hr active",
      color: "accent",
      proOnly: true,
      enabledOnOverview: false
    },
    {
      id: "freehand",
      name: "Freehand",
      category: "Harness",
      short: "Agent Harness",
      pace: "Auto",
      win5h: 38,
      expected5h: 40,
      win7d: 31,
      expected7d: 40,
      remainingText: "2 active loops",
      simpleNote: "Multi-provider agent orchestration",
      resetText: "Local harness · OK",
      color: "violet",
      proOnly: true,
      enabledOnOverview: false
    },
    {
      id: "opencode",
      name: "OpenCode",
      category: "Harness",
      short: "CLI Harness",
      pace: "Auto",
      win5h: 26,
      expected5h: 35,
      win7d: 20,
      expected7d: 35,
      remainingText: "Ready · Multi-LLM",
      simpleNote: "Open terminal coding harness",
      resetText: "CLI bridge · Warm",
      color: "violet",
      proOnly: true,
      enabledOnOverview: false
    }
  ];

  function cloneDefaultProviders() {
    return DEFAULT_PROVIDERS_CATALOG.map((p) => Object.assign({}, p));
  }

  function escapeHtml(val) {
    return String(val == null ? "" : val)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  const state = {
    mode: "default",         // default | vibe | engineer | complex
    theme: "dark",           // dark | light | high-contrast (base CSS mode)
    themeId: "obsidian",     // obsidian | alabaster | midnight-neon | forest-calm | amber-terminal | sakura-anime | high-contrast | custom
    customTheme: null,       // optional custom/vibe palette object
    backgroundStyle: "solid",// solid | aurora | grid | starfield | wallpaper
    bgBlurPx: 6,             // 0..20
    bgDimPct: 45,            // 0..85
    companionEnabled: false, // STRICT opt-in default OFF
    companionAvatar: "sakura",
    companionName: "Mika",
    companionPersona: "Calm co-pilot · cheers wins, flags quota holds",
    settingsPage: "general", // general | appearance | providers | orbit | engine
    orbitView: "3d",         // 2d | 3d | flashy
    showOrbitThreads: false, // Show Active Threads in Orbit (OFF by default)
    muteOfflineOrbit: false, // Mute offline Orbit nodes (OFF by default)
    showOrbitLegend: false,  // Orbit Legend hidden by default
    orbitLiveFeedOpen: false, // Live Feed drawer closed by default
    orbitRingOrder: DEFAULT_ORBIT_RING_ORDER.slice(),
    orbitDensity: "calm", // "calm" | "detailed"
    orbitDensityManual: false, // ["devices", "control", "providers"]
    flashy: false,           // false = Calm Flow, true = Flashy Mode
    underTheHood: false,     // zero-opinion opt-in preset active flag
    uthSnapshot: null,       // remembers prior module state for clean restore
    tab: "overview",
    fleetSub: "compute",
    enabledProviders: createDefaultEnabledProviders(),
    customProviders: [],
    composer: {
      computer: "Local Host",
      provider: "Auto",
      model: "Auto",
      effort: "Auto"
    },
    simpleTempo: "safe",     // safe | fast
    askClarifyByMode: {      // default ON in Default (Guided), toggleable in Vibe, Engineer & Complex
      default: true,
      vibe: false,
      engineer: false,
      complex: false
    },
    delegation: {
      enabled: true,         // Master ON/OFF toggle (Auto-Delegate)
      mode: "smart",         // off | smart | full
      lastActiveMode: "smart",
      maxStreams: "unlimited", // "1".."N" | "auto" | "unlimited" (no cap)
      agentCount: "auto"     // "auto" | "unlimited" | 1..64
    },
    hooksEnabled: true,      // Under the hood explicit Hooks toggle
    proEnv: createDefaultProEnv(),
    coreConfig: {
      mode: "bundled",       // "bundled" | "custom"
      endpoint: "",
      verified: false
    },
    encryptionMode: "keychain", // keychain | passphrase | hardware | none
    maximizeUsage: {
      enabled: true,         // Master ON/OFF switch
      telemetryUnknown: true,
      modules: {
        kickoff: true,
        glidePath: true,
        endBurn: true,
        cacheBatch: true,
        spillover: true
      }
    },
    licensed: false,
    ribbonDismissed: false,
    defaultModel: "auto",
    attachments: [],
    attachmentUploads: 0,
    ragEnabled: true,
    ragQueryIdx: 0,
    overviewBlocks: Object.assign({}, DEFAULT_OVERVIEW_BLOCKS),
    providers: [],
    inboxFilter: "all",
    inboxItems: [],
    inboxAcks: {},
    wakeInboxEvents: [],
    wakeInboxError: null,
    prioritization: {
      targetDays: 10,
      parallelAgents: AUTO_EFFECTIVE_AGENTS,
      pinnedIds: [],
      selectedId: "prio-core-ux"
    },
    loops: [],
    audit: [],
    machines: [],
    schedules: [],
    plugins: [],
    skills: [],
    ragPresets: [
      {
        query: "verify auth token rotation edge cases",
        latency: "2.4ms",
        tokens: "2,480 / 8,192 tok injected",
        hit: "94% hit",
        barPct: 31,
        chunks: [
          { path: "src/auth/rotation.ts:44-89", kind: "BM25+Mem", score: "0.94", tok: "840t" },
          { path: "docs/adr-014-session.md:12-40", kind: "Memory", score: "0.89", tok: "620t" },
          { path: "tests/auth-refresh.spec.ts:1-58", kind: "BM25", score: "0.83", tok: "1,020t" }
        ]
      },
      {
        query: "quota pace calculation for 7d catch-up mode",
        latency: "1.9ms",
        tokens: "1,940 / 8,192 tok injected",
        hit: "96% hit",
        barPct: 24,
        chunks: [
          { path: "core/pace/window-math.ts:18-76", kind: "BM25+Mem", score: "0.96", tok: "720t" },
          { path: "core/pace/governor.ts:102-144", kind: "BM25", score: "0.91", tok: "680t" },
          { path: "docs/quota-contract.md:5-31", kind: "Memory", score: "0.86", tok: "540t" }
        ]
      },
      {
        query: "pre-tool hook redaction rules for env files",
        latency: "1.6ms",
        tokens: "1,610 / 8,192 tok injected",
        hit: "95% hit",
        barPct: 20,
        chunks: [
          { path: "hooks/secret-redact.ts:9-52", kind: "BM25+Mem", score: "0.95", tok: "610t" },
          { path: "hooks/path-guard.ts:30-71", kind: "BM25", score: "0.88", tok: "590t" },
          { path: "policy/safety-defaults.json:1-24", kind: "Memory", score: "0.84", tok: "410t" }
        ]
      }
    ]
  };

  /* ──────────────────────────────────────────────────────────
     HELPERS & TOAST
     ────────────────────────────────────────────────────────── */
  const $ = (id) => document.getElementById(id);
  setupPolymathPacks();
  window.fwReviewProcess?.setup({ headers: harnessHeaders });
  const mcpPanelController = window.fwMcpServers?.setup({
    headers: harnessHeaders,
    setBearer: (token) => {
      harnessBearer = token;
      if (window.fwPrivateFetch) window.fwPrivateFetch.mediaAuthEpoch = {};
      window.fwOpsPanels?.refreshPrivate(); window.fwEstopBanner?.refresh?.();
    }
  });
  setupAutomation();
  setupHarnesses();
  let toastTimer = null;

  function showToast(msg) {
    const el = $("toast");
    el.textContent = msg;
    el.classList.add("is-open");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => el.classList.remove("is-open"), 2600);
  }
  window.showToast = showToast;

  /* ──────────────────────────────────────────────────────────
     MODE, THEME, VISUALS, TABS, UNDER THE HOOD PRESET
     ────────────────────────────────────────────────────────── */
  const MODE_DESCRIPTIONS = {
    default: "Default (Guided) — Calm, minimal view with Auto prompt orchestrator and Advanced details tucked away",
    vibe: "Vibe — Streamlined vibe-coder view with clean quota bars, Safe/Fast tempo, and quick model routing",
    engineer: "Engineer — Calm bright-box layout with crisp telemetry cards, swimlanes, and live signals",
    complex: "Complex (Pro Mode) — Full telemetry, pace/burn math, custom Core, hooks, and encryption-at-rest"
  };

  let fallbackCatalog = DEFAULT_T3_MODEL_CATALOG;
  function refreshFallbackCatalog(custom) {
    if (!fallbackSources) fallbackSources = {data: {}, registry: {}, capabilities: {}, custom: {}};
    if (custom) fallbackSources.custom = {providers: custom};
    const {data, registry, capabilities} = fallbackSources;
    const rows = collectModelRows(data, registry, capabilities, fallbackSources.custom, new Map());
    fallbackCatalog = DEFAULT_T3_MODEL_CATALOG.filter(m => !rows.has(m.provider));
    for (const models of rows.values()) fallbackCatalog.push(...models.values());
    renderFallbackModels();
  }
  window.__fwRefreshFallbackCatalog = refreshFallbackCatalog;

  let fallbackSignature;
  function renderFallbackModels(live = window.liveData, force = false) {
    const select = $("settingsDefaultModel");
    const form = $("settingsCustomModelForm");
    if (!select || !form || !form.hidden || (!force && document.activeElement === select)) return;
    const groups = new Map();
    function add(provider, id, label) {
      if (typeof provider !== "string" || typeof id !== "string" || !id.trim() || id === "Auto") return;
      const group = provider === "colab" ? "Colab" : provider === "Antigravity" ? "Antigravity / Gemini"
        : ["Local", "Bonsai (Local)"].includes(provider) ? "Local LLM" : provider;
      if (!groups.has(group)) groups.set(group, new Map());
      const models = groups.get(group);
      const display = Object.hasOwn(MODEL_DISPLAY_LABELS, id) ? MODEL_DISPLAY_LABELS[id] : id;
      if (!models.has(id)) models.set(id, typeof label === "string" && label && label !== id ? label : display);
    }
    for (const m of fallbackCatalog) add(m.provider, m.id, m.label);
    for (const [name, profile] of apiProfiles) for (const id of profile.models) add(name, id);
    for (const [name, id] of window.fwHarnessTargets || []) add(name, id);
    for (const cp of state.customProviders) for (const id of cp.models) add(cp.name, id);
    for (const [name, p] of Object.entries(live?.providers || {})) {
      if (p?.enabled === false || !Array.isArray(p?.models)) continue;
      const family = modelAliases.get(name) || (name === "colab" ? "Colab" : p.display_name || name);
      for (const m of p.models) add(family, typeof m === "string" ? m : m?.id, m?.label);
    }
    const saved = state.defaultModel;
    if (saved !== "Auto" && ![...groups.values()].some(models => models.has(saved))) add("Saved", saved);
    const signature = JSON.stringify([...groups].map(([name, models]) => [name, [...models]]));
    if (signature !== fallbackSignature) {
      const options = document.createDocumentFragment();
      function option(parent, id, label) {
        const item = document.createElement("option");
        item.value = id;
        item.textContent = label;
        parent.append(item);
      }
      option(options, "Auto", "Auto (Best Available)");
      for (const [name, models] of groups) {
        const group = document.createElement("optgroup");
        group.label = name;
        for (const [id, label] of models) option(group, id, label);
        options.append(group);
      }
      option(options, "", "Custom model...");
      select.replaceChildren(options);
      fallbackSignature = signature;
    }
    if (select.value !== saved) select.value = saved;
  }

  function setFallbackModel(id) {
    state.defaultModel = id;
    $("settingsCustomModelForm").hidden = true;
    renderFallbackModels(window.liveData, true);
    saveCustomization();
    showToast("Default model set to " + id);
  }

  function wireFallbackModels() {
    const select = $("settingsDefaultModel");
    const form = $("settingsCustomModelForm");
    const input = $("settingsCustomModelId");
    select.addEventListener("blur", () => renderFallbackModels());
    select.addEventListener("change", () => {
      if (select.value) return setFallbackModel(select.value);
      form.hidden = false;
      input.focus();
    });
    input.addEventListener("input", () => input.setCustomValidity(""));
    form.addEventListener("submit", event => {
      event.preventDefault();
      const id = input.value.trim();
      if (!id || id.length > 256 || /[\u0000-\u001f\u007f<>]/.test(id)) {
        input.setCustomValidity("Enter an available model ID of up to 256 characters.");
        input.reportValidity();
        return;
      }
      setFallbackModel(id);
      input.value = "";
      select.focus();
    });
    renderFallbackModels();
  }

