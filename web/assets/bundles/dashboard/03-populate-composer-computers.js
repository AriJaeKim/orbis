  function populateComposerComputers(nodes, preferredComputer) {
    const envEl = $("composerEnv");
    if (!envEl) return;
    const rawNodes = Array.isArray(nodes) ? nodes : [];
    if (rawNodes.length === 0) return;

    const selfNodes = [];
    const onlinePeers = [];
    const offlinePeers = [];
    const seen = {};

    rawNodes.forEach((n) => {
      if (!n || typeof n !== "object") return;
      const host = String(n.host || "").trim();
      if (!host || seen[host]) return;
      seen[host] = true;
      if (n.is_self) {
        selfNodes.push(n);
      } else if (n.online) {
        onlinePeers.push(n);
      } else {
        offlinePeers.push(n);
      }
    });

    const ordered = selfNodes.concat(onlinePeers, offlinePeers);
    if (ordered.length === 0) return;

    const opts = ordered.map((n) => {
      const host = String(n.host || "Local Host").trim();
      const dot = n.online !== false ? "●" : "○";
      const label = n.is_self
        ? (dot + " " + host + " (Local)")
        : (n.online ? (dot + " " + host) : (dot + " " + host + " (offline)"));
      return { value: host, label: label };
    });

    const desired = preferredComputer != null
      ? normalizeComposerComputer(preferredComputer)
      : normalizeComposerComputer(composerComputerSelection || envEl.value);
    const hasDesired = opts.some((o) => o.value === desired);
    const chosen = hasDesired ? desired : opts[0].value;

    const sig = JSON.stringify(opts);
    if (sig !== lastComposerComputerSig) {
      envEl.innerHTML = opts.map((o) =>
        '<option value="' + escapeHtml(o.value) + '">' + escapeHtml(o.label) + '</option>'
      ).join("");
      lastComposerComputerSig = sig;
    }

    envEl.value = chosen;
    composerComputerSelection = chosen;
    if (typeof state !== "undefined" && state && state.composer) {
      state.composer.computer = chosen;
    }
    syncOrbitPrompterFromOverview();
  }

  function populateComposerEfforts(providerVal, modelVal, preferredEffort) {
    const effortEl = $("composerEffort");
    if (!effortEl) return;
    // An open thread's saved level replaces the composer's own choice.
    const saved = window.fwThreadMainModel?.composerEffort?.();
    if (saved) preferredEffort = saved.level ? formatEffortLabel(saved.level) : "Auto";
    const prev = normalizeComposerEffort(preferredEffort != null ? preferredEffort : effortEl.value, modelVal);
    const efforts = saved?.labels && (!modelVal || modelVal === "Auto") ? saved.labels : window.fwModelEfforts(providerVal, modelVal);
    setSelectOptionsSafe(effortEl, efforts.map(value => ({value, label: "Effort: " + value})));
    effortEl.value = efforts.includes(preferredEffort) ? preferredEffort : efforts.includes(prev) ? prev : "Auto";
  }

  function setSelectOptionsSafe(selEl, items) {
    if (!selEl) return;
    selEl.textContent = "";
    items.forEach((item) => {
      const opt = document.createElement("option");
      opt.value = item.value;
      opt.textContent = item.label;
      selEl.appendChild(opt);
    });
  }

  function cloneSelectOptionsSafe(srcEl, dstEl) {
    if (!srcEl || !dstEl) return;
    let same = srcEl.options.length === dstEl.options.length;
    if (same) {
      for (let i = 0; i < srcEl.options.length; i++) {
        if (srcEl.options[i].value !== dstEl.options[i].value || srcEl.options[i].textContent !== dstEl.options[i].textContent) {
          same = false;
          break;
        }
      }
    }
    if (!same) {
      dstEl.textContent = "";
      for (let i = 0; i < srcEl.options.length; i++) {
        const opt = document.createElement("option");
        opt.value = srcEl.options[i].value;
        opt.textContent = srcEl.options[i].textContent;
        dstEl.appendChild(opt);
      }
    }
    dstEl.value = srcEl.value;
  }

  function populateComposerProviders(preferredProvider) {
    const famEl = $("composerFamily");
    if (!famEl) return "Auto";
    const active = getActiveComposerProviders();
    const desired = preferredProvider != null ? preferredProvider : famEl.value;
    if ((desired === "Local" || desired === "Colab") && !active.includes(desired)) active.push(desired);
    const chosen = active.includes(desired) ? desired : "Auto";
    setSelectOptionsSafe(famEl, active.map((p) => ({
      value: p,
      label: p === "Auto" ? "Provider: Auto" : (p === "Antigravity" ? "Gemini" : p)
    })));
    famEl.value = chosen;
    return chosen;
  }

  function populateComposerModels(providerVal, preferredModel) {
    const modelEl = $("composerModel");
    if (!modelEl) return;
    const prov = normalizeComposerProvider(providerVal);
    const list = getModelsForProvider(prov);
    const prev = preferredModel != null ? preferredModel : modelEl.value;
    setSelectOptionsSafe(modelEl, list.map((m) => ({
      value: m,
      label: MODEL_DISPLAY_LABELS[m] || (m === "Auto" ? "Model: Auto" : m)
    })));
    modelEl.value = list.includes(prev) ? prev : list[0];
  }

  function syncOrbitPrompterFromOverview() {
    cloneSelectOptionsSafe($("composerFamily"), $("orbitFamily"));
    cloneSelectOptionsSafe($("composerModel"), $("orbitModel"));
    cloneSelectOptionsSafe($("composerEffort"), $("orbitEffort"));
    cloneSelectOptionsSafe($("composerEnv"), $("orbitEnv"));
  }

  function syncComposerModelCascade(providerVal, modelVal, effortVal, opts) {
    const famEl = $("composerFamily");
    const modelEl = $("composerModel");
    const effortEl = $("composerEffort");
    if (!famEl || !modelEl) return;
    const requested = providerVal != null ? normalizeComposerProvider(providerVal) : normalizeComposerProvider(famEl.value);
    const prov = populateComposerProviders(requested);
    populateComposerModels(prov, modelVal);
    populateComposerEfforts(prov, modelEl.value, effortVal);
    if (typeof state !== "undefined" && state && state.composer) {
      state.composer.provider = famEl.value;
      state.composer.model = modelEl.value;
      state.composer.effort = effortEl ? effortEl.value : "Auto";
    }
    syncOrbitPrompterFromOverview();
    if (typeof window.__syncComposerTargetPill === "function") {
      window.__syncComposerTargetPill();
    }
    if (typeof window.__fwSyncOrchTargetFromComposer === "function") {
      window.__fwSyncOrchTargetFromComposer();
    }
    if (!(opts && opts.skipSave)) {
      saveLivePrefs();
    }
  }
  window.__fwShowComposerEffort = (own) => {
    populateComposerEfforts($("composerFamily")?.value || "Auto", $("composerModel")?.value || "Auto", own);
    if (state?.composer) state.composer.effort = $("composerEffort")?.value || "Auto";
    syncOrbitPrompterFromOverview();
    window.__syncComposerTargetPill?.();
    window.__fwSyncOrchTargetFromComposer?.();
  };
  window.__fwSetComposerTarget = function fwSetComposerTarget(providerVal, modelVal, effortVal, opts) {
    const normProv = normalizeComposerProvider(providerVal);
    const normMod = modelVal || "Auto";
    window.__fwExplicitComposerTarget = !(normProv === "Auto" && (!normMod || normMod === "Auto"));
    syncComposerModelCascade(normProv, normMod, effortVal || "Auto", opts);
  };

  const NL_ROUTE_TARGETS = {
    gemini_pro: {
      key: "gemini_pro",
      display: "Gemini Pro",
      provider: "Antigravity",
      apiProvider: "antigravity",
      model: "gemini-4-neon",
      toastText: "Switched model to Gemini 4 (antigravity \u00b7 gemini-4-neon)"
    },
    hydrogen: {
      key: "hydrogen",
      display: "Hydrogen",
      provider: "Antigravity",
      apiProvider: "antigravity",
      model: "gemini-4-hydrogen",
      toastText: "Switched model to Hydrogen (antigravity \u00b7 gemini-4-hydrogen)"
    },
    carbon: {
      key: "carbon",
      display: "Carbon",
      provider: "Antigravity",
      apiProvider: "antigravity",
      model: "gemini-4-carbon",
      toastText: "Switched model to Carbon (antigravity \u00b7 gemini-4-carbon)"
    },
    claude: {
      key: "claude",
      display: "Claude",
      provider: "Claude",
      apiProvider: "claude",
      model: "Auto",
      toastText: "Switched model to Claude (claude)"
    },
    codex: {
      key: "codex",
      display: "Codex",
      provider: "Codex",
      apiProvider: "codex",
      model: "Auto",
      toastText: "Switched model to Codex (codex)"
    },
    gemini: {
      key: "gemini",
      display: "Gemini",
      provider: "Antigravity",
      apiProvider: "gemini",
      model: "Auto",
      toastText: "Switched model to Gemini (gemini)"
    },
    qwen: {
      key: "qwen4",
      display: "Qwen4",
      provider: "Local",
      apiProvider: "qwen4",
      model: "qwen4-35b-abliterated-ud-iq4_xs",
      toastText: "Switched model to Qwen4 (qwen4 \u00b7 qwen4-35b-abliterated-ud-iq4_xs)"
    },
    auto: {
      key: "auto",
      display: "Auto",
      provider: "Auto",
      apiProvider: "auto",
      model: "Auto",
      toastText: "Switched model to Auto (auto)"
    }
  };
  const NL_ROUTE_ALIASES = {
    "gemini-4-neon": "gemini_pro",
    "gemini 4 neon": "gemini_pro",
    "hydrogen": "hydrogen",
    "gemini-4-hydrogen": "hydrogen",
    "gemini 4 hydrogen": "hydrogen",
    "carbon": "carbon",
    "gemini-4-carbon": "carbon",
    "gemini 4 carbon": "carbon",
    "claude": "claude",
    "codex": "codex",
    "gemini": "gemini",
    "qwen": "qwen",
    "qwen4": "qwen",
    "local": "qwen",
    "auto": "auto"
  };

  function parseNlModelRoute(rawText) {
    const text = String(rawText || "").trim();
    if (!text) return { matched: false };
    const re = new RegExp(
      String.raw`^(?:(?:please|can\s+you|could\s+you|hey)\s+)?` +
      String.raw`(route(?:\s+me)?\s+to|switch(?:\s+me)?\s+to|change(?:\s+model)?\s+to|set(?:\s+model)?\s+to|use|select|pick|go\s+to)\s+(?:the\s+)?(?:model\s+)?` +
      String.raw`(gemini[- ]?4[- ]?neon|gemini[- ]?4[- ]?hydrogen|hydrogen|gemini[- ]?4[- ]?carbon|carbon|claude|codex|gemini|qwen4|qwen|local|auto)` +
      String.raw`(?:\s+model)?(?:\s*(?:,|;|:|\.|!|\?|-|\u2014|\band\b|\bthen\b|\bto\b)\s*|\s+|$)([\s\S]*)$`, "i");
    const m = re.exec(text);
    if (!m) return { matched: false };
    const verb = String(m[1] || "").toLowerCase();
    const rawTarget = String(m[2] || "").toLowerCase().replace(/\s+/g, " ").trim();
    const aliasKey = NL_ROUTE_ALIASES[rawTarget] || NL_ROUTE_ALIASES[rawTarget.replace(/\s+/g, "-")];
    const target = aliasKey ? NL_ROUTE_TARGETS[aliasKey] : null;
    if (!target) return { matched: false };
    let trailing = String(m[3] || "").trim();
    trailing = trailing.replace(/^(?:and|then|please)\s+/i, "").trim();
    if (/^(?:please|now|instead)[.!\s]*$/i.test(trailing)) trailing = "";
    if (/^use\b/i.test(verb) && trailing && /^(?:storage|localstorage|cache|memory|colors?|lights?|signs?|fonts?|css|effect|effects|mode|theme|themes)\b/i.test(trailing)) {
      return { matched: false };
    }
    return { matched: true, target, trailingPrompt: trailing };
  }
  window.__fwParseNlModelRoute = parseNlModelRoute;
  window.__fwHandleNlModelRoute = function handleNlModelRoute(rawText) {
    const parsed = parseNlModelRoute(rawText);
    if (!parsed.matched) return parsed;
    if (typeof window.__fwSetComposerTarget === "function") {
      window.__fwSetComposerTarget(parsed.target.provider, parsed.target.model, "Auto");
    }
    if (typeof showToast === "function") {
      showToast(parsed.target.toastText);
    }
    return parsed;
  };

  const autoDefaults = window.FW_COMPOSER_DEFAULTS = Object.freeze({
    "Auto": "Auto",
    "Claude": "Claude Sonnet 5.5",
    "Codex": "GPT-6.2 Sol",
    "Codex API Key": "CLI default",
    "Antigravity": "Gemini 4 Neon",
    "Bonsai (Local)": "Bonsai 2.5 27B (Local)",
    "OpenCode": "Default",
    "Kiro": "Default",
    "Ollama": "Default"
  });

  function resolveComposerSelection() {
    const comp = $("composerEnv") ? $("composerEnv").value : composerComputerSelection;
    const routing = window.FW_AI_ROUTING;
    const { family: prov, model: mod, effort: eff } = composerIntent();
    // Auto = first connected provider (subscription / API key / local LLM), or the user's saved per-task choice.
    const routedAny = routing ? routing.pick("chat") : null;
    const routed = routedAny && (prov === "Auto" || routedAny.family === prov) ? routedAny : null;
    const savedPref = (typeof state !== "undefined" && state && typeof state.defaultModel === "string"
      && state.defaultModel.trim() && state.defaultModel.trim().toLowerCase() !== "auto")
      ? state.defaultModel.trim() : "";
    const useSavedPref = mod === "Auto" && Boolean(savedPref) && (!routed || routed.source !== "custom")
      && (prov === "Auto" || getModelsForProvider(prov).includes(savedPref) || findFamilyForModel(savedPref) === prov);
    const fallbackMod = (routed && routed.model) || apiProfiles.get(prov)?.defaultModel
      || autoDefaults[prov] || getModelsForProvider(prov)[0] || "Auto";
    const resolvedModel = mod === "Auto" ? ((useSavedPref ? savedPref : "") || fallbackMod) : mod;
    const autoFamily = useSavedPref
      ? (findFamilyForModel(savedPref) || (routed ? routed.family : "Auto"))
      : (routed ? routed.family : resolvedModel === "Auto" ? "Auto" : findFamilyForModel(resolvedModel));
    const resolvedFamily = prov === "Auto" ? autoFamily : prov;
    const resolvedEffort = eff === "Auto" ? (routedAny ? routedAny.effort : "Medium") : eff;
    const isAllAuto = prov === "Auto" && mod === "Auto" && eff === "Auto";
    const label = isAllAuto
      ? resolvedModel === "Auto" ? "Auto" : ("Auto (" + resolvedModel + " · " + resolvedEffort + ")")
      : (
          (prov === "Auto" ? "Auto" : prov) + " · " +
          (mod === "Auto" ? ("Auto → " + resolvedModel) : mod) + " · " +
          (eff === "Auto" ? "Auto effort" : (eff + " effort"))
        );
    return {
      computer: comp,
      provider: prov,
      family: prov,
      model: mod,
      effort: eff,
      resolvedFamily,
      resolvedModel,
      resolvedEffort,
      routed,
      ...(useSavedPref ? { savedDefaultModel: savedPref } : {}),
      isAllAuto,
      label
    };
  }

  window.__fwComposerIntent = () => composerIntent();
  // Queue and Clarify compare the user's intent, even when reconnect changes the Auto pick.
  function composerIntent() {
    const routing = window.FW_AI_ROUTING || null;
    // Default and Vibe are all-Auto: the picker is hidden, so never honour a saved/explicit manual target there.
    // The saved selection stays in the hidden selects, so Engineer/Complex still restore it.
    const simpleMode = (function () {
      try {
        const m = String(document.documentElement.getAttribute("data-mode") || "default").trim().toLowerCase();
        return m === "default" || m === "vibe";
      } catch (_) { return true; }
    })();
    const manualPickers = !simpleMode && (!routing || routing.isManualMode() || Boolean(window.__fwExplicitComposerTarget));
    const prov = manualPickers && $("composerFamily") ? $("composerFamily").value : "Auto";
    const mod = manualPickers && $("composerModel") ? $("composerModel").value : "Auto";
    const eff = manualPickers && $("composerEffort") ? $("composerEffort").value : "Auto";
    return { manualPickers, family: prov, model: mod, effort: eff };
  }

  const DELEGATION_MODES = {
    off: {
      label: "Off · Single agent",
      short: "Off · 1x",
      fleetTitle: "Auto-Delegate · Off · Single agent",
      desc: "Off · Single agent execution (no parallel fan-out)"
    },
    smart: {
      label: "Smart · Auto-split",
      short: "Smart",
      fleetTitle: "Auto-Delegate · Smart · Auto-split",
      desc: "Smart · Auto-split across isolated worktrees"
    },
    full: {
      label: "Full Fleet · Parallel + blind review",
      short: "Full Fleet",
      fleetTitle: "Auto-Delegate · Full Fleet · Parallel + blind review",
      desc: "Full Fleet · Parallel streams + independent blind review"
    }
  };

  const MAX_USAGE_LEVERS = [
    { key: "kickoff", label: "5h Window Kickoff" },
    { key: "glidePath", label: "Weekly Glide Path" },
    { key: "endBurn", label: "End-of-Window Burn" },
    { key: "cacheBatch", label: "Cache-Warmth Batching" },
    { key: "spillover", label: "Cross-Provider Spillover" }
  ];

  const CUSTOMIZE_STORAGE_KEY = "fw_live_customize_v1";
  const PASS3_STORAGE_KEY = "fw_live_pass3_v1";
  const ONBOARDING_STORAGE_KEY = "fw_live_onboarding_v1";
  const INBOX_STORAGE_KEY = "fw_live_inbox_v1";
  const PRO_ENV_STORAGE_KEY = "fw_live_pro_env_v1";
  const LIVE_PREFS_STORAGE_KEY = "fw_live_prefs";
  const LIVE_PREFS_COOKIE_NAME = "fw_live_prefs";
  const LIVE_PREFS_COOKIE_MAX_AGE = 2592000;
  let prefsHydrating = true;

  function normalizePrefMode(raw) {
    if (raw === "default" || raw === "new" || raw === "new-to-ai") return "default";
    if (raw === "vibe" || raw === "simple") return "vibe";
    if (raw === "engineer") return "engineer";
    if (raw === "complex" || raw === "pro") return "complex";
    return null;
  }

  function isProLikeMode(m) {
    return m === "engineer" || m === "complex";
  }

  function normalizePrefTheme(raw) {
    if (raw === "contrast" || raw === "high-contrast") return "high-contrast";
    if (raw === "light" || raw === "alabaster") return "light";
    if (raw === "dark" || raw === "obsidian") return "dark";
    return null;
  }

  const CURATED_THEME_IDS = ["obsidian", "alabaster", "midnight-neon", "forest-calm", "amber-terminal", "sakura-anime", "high-contrast", "xreal-hud"];
  function normalizePrefThemeId(raw) {
    const s = String(raw || "").trim().toLowerCase();
    if (s === "dark") return "obsidian";
    if (s === "light") return "alabaster";
    if (s === "contrast") return "high-contrast";
    if (s === "custom") return "custom";
    if (CURATED_THEME_IDS.indexOf(s) !== -1) return s;
    return null;
  }

  const VALID_BG_STYLES = ["solid", "aurora", "grid", "starfield", "wallpaper"];
  function normalizeBgStyle(raw) {
    const s = String(raw || "").trim().toLowerCase();
    return VALID_BG_STYLES.indexOf(s) !== -1 ? s : "solid";
  }

  const VALID_COMPANION_AVATARS = ["sakura", "neon", "catdev", "zenorb", "custom"];
  function normalizeCompanionAvatar(raw) {
    const s = String(raw || "").trim().toLowerCase();
    return VALID_COMPANION_AVATARS.indexOf(s) !== -1 ? s : "sakura";
  }

  const WALLPAPER_STORAGE_KEY = "fw_live_wallpaper_v1";
  const COMPANION_AVATAR_STORAGE_KEY = "fw_live_companion_avatar_v1";
  const WALLPAPER_MAX_BYTES = 2 * 1024 * 1024; // 2 MiB strict local cap
  const COMPANION_AVATAR_MAX_BYTES = 512 * 1024; // 512 KiB local cap

  function normalizePrefTab(raw) {
    if (raw === "overview") return "overview";
    if (raw === "timeline" || raw === "quotas") return "quotas";
    if (raw === "orbit" || raw === "constellation") return "constellation";
    if (raw === "safety") return "safety";
    if (raw === "fleet") return "fleet";
    return null;
  }

