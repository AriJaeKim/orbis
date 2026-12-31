  function normalizePrefOrbit(raw) {
    if (raw === "2d" || raw === "3d" || raw === "flashy") return raw;
    return null;
  }

  const DEFAULT_ORBIT_RING_ORDER = ["devices", "control", "providers"];
  const ORBIT_RING_GROUPS = {
    providers: {
      key: "providers",
      name: "AI Providers",
      shortLabel: "PROVIDERS",
      dotColor: "var(--orb-info)",
      title: "AI Providers (Claude, Codex, Gemini, Local AI)"
    },
    control: {
      key: "control",
      name: "Control & Safety",
      shortLabel: "CONTROL PLANE",
      dotColor: "var(--orb-ok)",
      title: "Control & Safety (Usage Daemon, Safety Hooks, Test Gate, PRs)"
    },
    devices: {
      key: "devices",
      name: "Devices & Tools",
      shortLabel: "FLEET & SURFACES",
      dotColor: "var(--orb-text-muted)",
      title: "Devices & Tools (Your Phone, Other Computers, Storage, Skills)"
    }
  };

  function normalizeOrbitRingOrder(raw) {
    const valid = DEFAULT_ORBIT_RING_ORDER;
    if (!Array.isArray(raw)) return valid.slice();
    const out = [];
    for (let i = 0; i < raw.length; i++) {
      const k = String(raw[i] || "").trim().toLowerCase();
      if (valid.indexOf(k) !== -1 && out.indexOf(k) === -1) out.push(k);
    }
    for (let i = 0; i < valid.length; i++) {
      if (out.indexOf(valid[i]) === -1) out.push(valid[i]);
    }
    return out;
  }

  function readLivePrefsCookie() {
    try {
      const parts = (document.cookie || "").split(";");
      for (let i = 0; i < parts.length; i++) {
        const pair = parts[i].trim();
        if (pair.indexOf(LIVE_PREFS_COOKIE_NAME + "=") === 0) {
          const decoded = decodeURIComponent(pair.slice(LIVE_PREFS_COOKIE_NAME.length + 1));
          const parsed = JSON.parse(decoded);
          if (parsed && typeof parsed === "object") return parsed;
        }
      }
    } catch (_) {
      // Ignore malformed or unavailable cookies
    }
    return null;
  }

  function writeLivePrefsCookie(jsonStr) {
    if (fwDemoActive()) return;
    try {
      const isHttps = !!(window.location && window.location.protocol === "https:");
      const attrs = "; path=/; max-age=" + LIVE_PREFS_COOKIE_MAX_AGE + "; SameSite=Lax" + (isHttps ? "; Secure" : "");
      document.cookie = LIVE_PREFS_COOKIE_NAME + "=" + encodeURIComponent(jsonStr) + attrs;
    } catch (_) {
      // Ignore cookie write failures
    }
  }

  function readLivePrefs() {
    let parsed = null;
    try {
      const raw = window.localStorage.getItem(LIVE_PREFS_STORAGE_KEY);
      if (raw) {
        const obj = JSON.parse(raw);
        if (obj && typeof obj === "object") parsed = obj;
      }
    } catch (_) {
      // Ignore unavailable/corrupt localStorage
    }
    if (!parsed) {
      parsed = readLivePrefsCookie();
      if (parsed && !fwDemoActive()) {
        try {
          window.localStorage.setItem(LIVE_PREFS_STORAGE_KEY, JSON.stringify(parsed));
        } catch (_) {}
      }
    }
    if (!parsed && window.__fwBootPrefs && typeof window.__fwBootPrefs === "object") {
      parsed = window.__fwBootPrefs;
    }
    return parsed;
  }

  function saveLivePrefs() {
    if (prefsHydrating || fwDemoActive()) return;
    try {
      const minObj = (typeof minimizedMap === "object" && minimizedMap) ? minimizedMap : {};
      const minIds = Object.keys(minObj).filter((k) => !!minObj[k]);
      const minimizedPanelsOut = {};
      minIds.forEach((k) => { minimizedPanelsOut[k] = true; });
      const zoomVal = (typeof swimlaneZoom === "number" && !isNaN(swimlaneZoom)) ? swimlaneZoom : 1.0;
      const orbitMode = normalizePrefOrbit(
        state.orbitView || (orbitEngine && typeof orbitEngine.getMode === "function" ? orbitEngine.getMode() : "3d")
      ) || "3d";
      const compEl = $("composerEnv");
      const provEl = $("composerFamily");
      const modEl = $("composerModel");
      const effEl = $("composerEffort");
      const savedComputer = normalizeComposerComputer(
        (compEl && compEl.value) || (state.composer && state.composer.computer) || composerComputerSelection
      );
      const savedProvider = normalizeComposerProvider(
        (provEl && provEl.value) || (state.composer && state.composer.provider) || "Auto"
      );
      const validModels = getModelsForProvider(savedProvider);
      const rawModel = (modEl && modEl.value) || (state.composer && state.composer.model) || validModels[0];
      const savedModel = validModels.includes(rawModel) ? rawModel : validModels[0];
      const savedEffort = normalizeComposerEffort(
        window.fwThreadMainModel?.composerOwnEffort?.() || (effEl && effEl.value) || (state.composer && state.composer.effort) || "Auto"
      );
      const enabledProvidersOut = {};
      BUILTIN_COMPOSER_PROVIDERS.forEach((p) => {
        enabledProvidersOut[p] = state.enabledProviders[p] !== false;
      });
      const customProvidersOut = (Array.isArray(state.customProviders) ? state.customProviders : []).slice(0, 12).map((cp) => ({
        name: sanitizePlainProviderText(cp.name, 40),
        models: sanitizeCustomModelsInput(cp.models)
      })).filter((cp) => !!cp.name);
      const payload = {
        v: 1,
        mode: state.mode,
        theme: state.theme,
        themeId: state.themeId || "obsidian",
        customTheme: state.customTheme || null,
        backgroundStyle: normalizeBgStyle(state.backgroundStyle),
        bgBlurPx: Math.max(0, Math.min(20, Math.round(Number(state.bgBlurPx) || 0))),
        bgDimPct: Math.max(0, Math.min(85, Math.round(Number(state.bgDimPct) || 0))),
        companionEnabled: !!state.companionEnabled,
        companionAvatar: normalizeCompanionAvatar(state.companionAvatar),
        companionName: String(state.companionName || "Mika").slice(0, 24),
        companionPersona: String(state.companionPersona || "Calm co-pilot · cheers wins, flags quota holds").slice(0, 80),
        tab: state.tab,
        fleetSub: state.fleetSub,
        computer: savedComputer,
        provider: savedProvider,
        model: savedModel,
        effort: savedEffort,
        explicitTarget: Boolean(window.__fwExplicitComposerTarget),
        enabledProviders: enabledProvidersOut,
        customProviders: customProvidersOut,
        showOrbitThreads: !!state.showOrbitThreads,
        muteOfflineOrbit: !!state.muteOfflineOrbit,
        showOrbitLegend: !!state.showOrbitLegend,
        orbitRingOrder: normalizeOrbitRingOrder(state.orbitRingOrder),
        orbitDensity: state.orbitDensity === "detailed" ? "detailed" : "calm",
        orbitDensityManual: !!state.orbitDensityManual,
        maxToken: {
          en: !!state.maximizeUsage.enabled,
          m: Object.assign({}, state.maximizeUsage.modules)
        },
        min: minIds,
        minimizedPanels: minimizedPanelsOut,
        blocks: Object.assign({}, state.overviewBlocks),
        orbit: orbitMode,
        zoom: Math.max(1.0, Math.min(2.6, Math.round(zoomVal * 100) / 100)),
        swimlaneMode: (typeof swimlaneGroupMode === "string" && swimlaneGroupMode === "provider") ? "provider" : "project"
      };
      const json = JSON.stringify(payload);
      try {
        window.localStorage.setItem(LIVE_PREFS_STORAGE_KEY, json);
      } catch (_) {}
      writeLivePrefsCookie(json);
    } catch (_) {
      // Ignore storage serialization errors
    }
  }
  const MODE_LABELS = {
    default: "Default",
    vibe: "Vibe Coders",
    engineer: "Engineer",
    complex: "Complex"
  };
  const DEFAULT_AGENT_COUNT = "auto";
  const AUTO_EFFECTIVE_AGENTS = 8;
  const UNLIMITED_EFFECTIVE_AGENTS = 16;

  const PRO_HOOK_DEFS = [
    {
      key: "preToolSafety",
      label: "Pre-Tool Safety Guard",
      sub: "Blocks destructive ops & path escapes",
      involves: "git push --force, rm -rf, gh pr merge, chmod/chown, destructive shell ops"
    },
    {
      key: "secretRedaction",
      label: "Secret & PII Redaction Hook",
      sub: "Scrubs tokens, keys, and PII from logs",
      involves: "env, cat .env, Authorization/Bearer tokens, API keys, SSH private keys"
    },
    {
      key: "quotaPacing",
      label: "Quota & Pacing Gate Hook",
      sub: "Auto-throttles fan-out near provider cap",
      involves: "claude / codex / gemini dispatch, high-burn fan-out, provider failover"
    },
    {
      key: "resourceMeter",
      label: "Turn-Tail Resource Meter Hook",
      sub: "KV-cache-safe token & cost footer",
      involves: "every agent turn end — RAM %, token usage, latency & cost receipt"
    },
    {
      key: "autoCompact",
      label: "Context / Auto-Compact Guard",
      sub: "Compacts long threads before context overflow",
      involves: "context > 85% compact trigger, thread truncation & handoff summary"
    }
  ];

  const PRO_COMPUTE_FLEET_DEFS = [
    { key: "workstation", label: "This Workstation", status: "Online · Primary" },
    { key: "linuxCi", label: "Remote Linux Server / CI", status: "Ready · SSH" },
    { key: "secondaryLaptop", label: "Secondary Laptop", status: "Standby" },
    { key: "localGpu", label: "Local GPU (Bonsai)", status: "Warm · 27B" },
    { key: "colabT4", label: "Colab T4", status: "On-Demand" }
  ];

  function createDefaultProEnv() {
    return {
      hooks: {
        preToolSafety: true,
        secretRedaction: true,
        quotaPacing: true,
        resourceMeter: true,
        autoCompact: true
      },
      computeFleet: {
        workstation: true,
        linuxCi: true,
        secondaryLaptop: false,
        localGpu: true,
        colabT4: false
      },
      gates: {
        ramGatePct: 90,          // 50..98
        cpuGatePct: 85,          // 50..100 | "off"
        maxHeavyJobs: 2,         // 1..16 | "auto"
        openPrCap: 10,           // 1..50 | "unlimited"
        diskFreeGateGb: 25       // 5..500 | "auto"
      },
      tailscale: {
        enabled: true,
        hosts: "",
        phoneHttpsBridge: true
      }
    };
  }

  function normalizeAgentCount(val) {
    const raw = String(val == null ? "" : val).trim().toLowerCase();
    if (!raw || raw === "auto" || raw === "default") return "auto";
    if (raw === "unlimited" || raw === "inf" || raw === "∞") return "unlimited";
    const parsed = parseInt(raw, 10);
    if (!isNaN(parsed)) return Math.max(1, Math.min(64, parsed));
    return "auto";
  }

  function formatAgentCountLabel(val) {
    const norm = normalizeAgentCount(val);
    if (norm === "auto") return "Auto — scales to quota & RAM";
    if (norm === "unlimited") return "Unlimited (RAM & quota bounded)";
    return norm + (norm === 1 ? " agent" : " agents");
  }

  function formatAgentCountShort(val) {
    const norm = normalizeAgentCount(val);
    if (norm === "auto") return "Auto";
    if (norm === "unlimited") return "Unlimited";
    return norm + (norm === 1 ? " agent" : " agents");
  }

  function getEffectiveAgentCount(val) {
    const norm = normalizeAgentCount(val);
    if (norm === "auto") return AUTO_EFFECTIVE_AGENTS;
    if (norm === "unlimited") return UNLIMITED_EFFECTIVE_AGENTS;
    return Math.max(1, Math.min(16, Number(norm) || AUTO_EFFECTIVE_AGENTS));
  }
  const ENCRYPTION_META = {
    keychain: { label: "OS Keychain / DPAPI", tagClass: "ok", ledClass: "ok" },
    passphrase: { label: "Local Passphrase (AES-256-GCM)", tagClass: "ok", ledClass: "ok" },
    hardware: { label: "Hardware Key (FIDO2)", tagClass: "ok", ledClass: "ok" },
    none: { label: "None (Plaintext)", tagClass: "amber", ledClass: "danger" }
  };

  const OVERVIEW_BLOCK_DEFS = [
    { key: "statusBanner", label: "Status & Guidance", desc: "Plain-English readiness card and Pro guidance strip" },
    { key: "maximizeToken", label: "Maximize Token Mode", desc: "Prominent per-provider Maximize Token Mode toggle & status pills" },
    { key: "providerBlocks", label: "Providers & Compute", desc: "Dynamic cards for cloud LLMs, local GPUs, Colab, and harnesses" },
    { key: "composer", label: "Goal-First Composer", desc: "Prompt box, quick starters, and execution selectors" },
    { key: "tempoCard", label: "Build Tempo / Guided Card", desc: "Safe/Fast rocker (Vibe) and Safe & Guided shield (Default)" },
    { key: "openPrs", label: "Open PRs", desc: "Live open repository PRs & mergeable status" },
    { key: "gateQueue", label: "CORE Gate Queue", desc: "Live CORE verification queue & host RAM/disk capacity" },
    { key: "backlog", label: "Backlog", desc: "Staged local feature branches ready for PRs & queued To-Do items" }
  ];

  const DEFAULT_OVERVIEW_BLOCKS = {
    statusBanner: true,
    maximizeToken: true,
    providerBlocks: true,
    composer: true,
    tempoCard: true,
    kpiStrip: true,
    openPrs: true,
    gateQueue: true,
    backlog: true
  };

  const DEFAULT_INBOX_ITEMS = [
    {
      id: "inb-release-scope",
      kind: "decision",
        needs_response: true,
      kindLabel: "Needs Decision",
      title: "Approve v4.1 Release Candidate Scope",
      body: "Deferring Billing Analytics keeps the 10-day ship window at 91% MVP viability with all 4 core essentials intact. Confirm this cut-line?",
      time: "2m ago",
      unread: true,
      status: "pending"
    },
    {
      id: "inb-oauth-blocker",
      kind: "blocker",
      kindLabel: "Blocker",
      title: "Staging OAuth Callback Mismatch",
      body: "Preview login redirects to legacy port 3000 on staging workers. Isolated fix is ready in worktree wt/auth-callback — needs founder go-ahead to apply.",
      time: "18m ago",
      unread: true,
      status: "pending"
    },
    {
      id: "inb-reliability-milestone",
      kind: "milestone",
      kindLabel: "Milestone",
      title: "Core Reliability Suite Reached 98.4%",
      body: "Automated failover and secret-redaction checks passed 48/48 scenarios with 0.4ms p50 hook latency across local and cloud streams.",
      time: "1h ago",
      unread: false,
      status: "none"
    },
    {
      id: "inb-morning-digest",
      kind: "digest",
      kindLabel: "Morning Digest",
      title: "Daily Fleet Brief — 3 Streams On Pace",
      body: "Claude 5h window at 62% (4% ahead of pace), local Bonsai 27B handled 38% of refactor tokens, and 0 destructive hook holds triggered overnight.",
      time: "Today 07:00",
      unread: false,
      status: "none"
    },
    {
      id: "inb-gpu-spillover",
      kind: "decision",
        needs_response: true,
      kindLabel: "Needs Decision",
      title: "Enable Auto-Spillover to Local GPU at 85%?",
      body: "When rolling cloud quota crosses 85%, automatically route low-risk docs and spec checks to local GPU to protect ship-window headroom.",
      time: "Yesterday",
      unread: false,
      status: "pending"
    }
  ];

  let LIVE_PRIO_ITEMS = [];

