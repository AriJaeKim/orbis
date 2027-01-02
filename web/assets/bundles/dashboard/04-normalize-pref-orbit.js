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
      key: "protected_path_overlay_and_diff_gate",
      label: "Protected-path overlay & AST diff gate",
      sub: "Blocks destructive edits and unapproved protected-path mutations",
      involves: "safety_guardrails.protected_path_overlay_and_diff_gate"
    },
    {
      key: "signed_junit_merge_receipts",
      label: "Runner-signed JUnit merge receipts",
      sub: "Requires verified JUnit test receipts before merge gates clear",
      involves: "safety_guardrails.signed_junit_merge_receipts"
    },
    {
      key: "claude_ml_context_isolation",
      label: "Claude ML-context isolation",
      sub: "Isolates ML/weights context routing under daemon guardrails",
      involves: "safety_guardrails.claude_ml_context_isolation"
    },
    {
      key: "commit_reveal_blind_review_receipts",
      label: "Commit-reveal blind review receipts",
      sub: "Enforces commit-before-share blind review verdict isolation",
      involves: "safety_guardrails.commit_reveal_blind_review_receipts"
    },
    {
      key: "mutation_and_drift_canaries",
      label: "Mutation spot-checks & drift canaries",
      sub: "Runs mutation spot-checks and schema/config drift canaries",
      involves: "safety_guardrails.mutation_and_drift_canaries"
    }
  ];

  function ensureSafetyTogglesHub() {
    if (globalThis.__fwSafetyTogglesHub) return globalThis.__fwSafetyTogglesHub;
    const subs = new Set();
    let snapshot = null;
    const hub = {
      getSnapshot: () => snapshot ? JSON.parse(JSON.stringify(snapshot)) : null,
      publish(rawToggles, source) {
        const t = rawToggles && typeof rawToggles === "object" && "toggles" in rawToggles ? rawToggles.toggles : rawToggles;
        if (!t || typeof t !== "object" || !t.safety_guardrails || typeof t.safety_guardrails !== "object") return null;
        const sg = {};
        PRO_HOOK_DEFS.forEach((d) => {
          if (typeof t.safety_guardrails[d.key] === "boolean") sg[d.key] = t.safety_guardrails[d.key];
        });
        if (!Object.keys(sg).length) return null;
        const prevSg = snapshot && snapshot.safety_guardrails ? snapshot.safety_guardrails : {};
        snapshot = {
          safety_guardrails: Object.assign({}, prevSg, sg),
          auto_dispatch_feature_requests: typeof t.auto_dispatch_feature_requests === "boolean"
            ? t.auto_dispatch_feature_requests : (snapshot ? snapshot.auto_dispatch_feature_requests : null),
          oss_reuse_check: typeof t.oss_reuse_check === "boolean"
            ? t.oss_reuse_check : (snapshot ? snapshot.oss_reuse_check : null)
        };
        const copy = hub.getSnapshot();
        subs.forEach((fn) => { try { fn(copy, source); } catch (_) {} });
        return copy;
      },
      subscribe(fn) {
        subs.add(fn);
        if (snapshot) { try { fn(hub.getSnapshot(), "init"); } catch (_) {} }
        return () => subs.delete(fn);
      }
    };
    globalThis.__fwSafetyTogglesHub = hub;
    return hub;
  }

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
        protected_path_overlay_and_diff_gate: true,
        signed_junit_merge_receipts: true,
        claude_ml_context_isolation: true,
        commit_reveal_blind_review_receipts: true,
        mutation_and_drift_canaries: true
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
  async function resolveDashTogglesUrl() {
    return (typeof window !== "undefined" && window?.V1_ROUTES?.getToggles)
      || (await import("/assets/generated/v1-routes.js")).V1_ROUTES.getToggles;
  }
  let _openPrCapSyncQueue = Promise.resolve();
  async function hydrateOpenPrCapFromDaemon() {
    if (typeof fetch !== "function" || (typeof fwDemoActive === "function" && fwDemoActive())) return { ok: false, offline: true };
    const atStart = _openPrCapSyncQueue;
    try {
      await atStart;
      const res = await fetch(await resolveDashTogglesUrl(), { cache: "no-store", credentials: "same-origin" });
      if (!res.ok) return { ok: false, status: res.status };
      const body = await res.json().catch(() => null), lim = body?.toggles?.engine_settings?.limits;
      if (atStart !== _openPrCapSyncQueue || !lim || typeof lim !== "object" || !("max_open_prs" in lim)) return { ok: false };
      state.proEnv.gates.openPrCap = lim.max_open_prs === null ? "unlimited" : normalizePrCap(lim.max_open_prs);
      saveProEnv(); renderProEnvSettings();
      return { ok: true, openPrCap: state.proEnv.gates.openPrCap };
    } catch (_) { return { ok: false, offline: true }; }
  }
  function buildFallbackEngineSettings() {
    const env = state.proEnv || createDefaultProEnv(), gb = env.gates.diskFreeGateGb;
    return {
      disk_free_gb: gb === "auto" ? null : (Number(gb) || 25),
      tailscale_enabled: !!env.tailscale.enabled,
      tailscale_hosts: cleanTailnetHosts(env.tailscale.hosts),
      phone_https_bridge: !!env.tailscale.phoneHttpsBridge,
      parallel_streams: null,
      slot_refill: { enabled: false, min_active_streams: 1 },
      limits: { max_concurrent_agents: null, max_open_prs: null, max_backlog_items: null }
    };
  }
  function persistOpenPrCapToDaemon(val, prevVal) {
    const parsed = parseDaemonPrCap(val);
    if (!parsed.ok) {
      if (prevVal !== undefined) { state.proEnv.gates.openPrCap = prevVal; saveProEnv(); renderProEnvSettings(); }
      showToast(parsed.error);
      return Promise.resolve({ ok: false, invalid: true, error: parsed.error });
    }
    if (typeof fetch !== "function" || (typeof fwDemoActive === "function" && fwDemoActive())) return Promise.resolve({ ok: false, offline: true });
    let job;
    job = _openPrCapSyncQueue.then(async () => {
      try {
        const togglesUrl = await resolveDashTogglesUrl();
        const curRes = await fetch(togglesUrl, { cache: "no-store", credentials: "same-origin" });
        if (!curRes.ok) throw new Error("HTTP " + curRes.status);
        const curBody = await curRes.json().catch(() => null);
        const baseEs = curBody?.toggles?.engine_settings && typeof curBody.toggles.engine_settings === "object"
          ? JSON.parse(JSON.stringify(curBody.toggles.engine_settings)) : buildFallbackEngineSettings();
        baseEs.limits = Object.assign({ max_concurrent_agents: null, max_open_prs: null, max_backlog_items: null },
          baseEs.limits || {}, { max_open_prs: parsed.wire });
        const res = await fetch(togglesUrl, {
          method: "POST", cache: "no-store", credentials: "same-origin",
          headers: { "Content-Type": "application/json" }, body: JSON.stringify({ engine_settings: baseEs })
        });
        const body = await res.json().catch(() => null), savedLim = body?.ok !== false ? body?.toggles?.engine_settings?.limits : null;
        if (!res.ok || !savedLim || savedLim.max_open_prs !== parsed.wire) throw new Error("HTTP " + res.status);
        state.proEnv.gates.openPrCap = parsed.value; saveProEnv(); renderProEnvSettings();
        return { ok: true, openPrCap: parsed.value, wire: parsed.wire };
      } catch (err) {
        if (prevVal !== undefined) {
          state.proEnv.gates.openPrCap = prevVal;
          if (typeof onboardingDraft === "object" && onboardingDraft?.proEnv?.gates) onboardingDraft.proEnv.gates.openPrCap = prevVal;
          saveProEnv(); renderProEnvSettings();
          showToast("Open PR cap save failed — reverted");
        }
        return { ok: false, reverted: true, error: String(err?.message || "save_failed") };
      }
    });
    _openPrCapSyncQueue = job.then(() => undefined, () => undefined);
    return job;
  }

