  function saveMaximizeUsage() {
    const payload = {
      enabled: state.maximizeUsage.enabled,
      modules: { ...state.maximizeUsage.modules }
    };
    try {
      window.localStorage.setItem(MAX_USAGE_STORAGE_KEY, JSON.stringify(payload));
      maxUsageDeviceSaved = true;
    } catch (_e) {
      maxUsageDeviceSaved = false;
    }
    saveLivePrefs();
    return payload;
  }

  function maxUsageEditable() {
    return !maxUsageLive() || maxUsagePhase === "confirmed";
  }

  function maxUsageScope() {
    if (!maxUsageLive()) return maxUsageDeviceSaved ? "Saved on this browser only" : "This browser only";
    return {
      loading: "Reading daemon settings…", pending: "Saving to daemon…",
      confirmed: "Confirmed by the connected daemon",
      conflict: "Changed elsewhere. Reload the daemon settings before editing.",
      failed: maxUsageDeviceSaved ? "Saved on this browser only. Daemon change unconfirmed." : "Daemon settings unconfirmed."
    }[maxUsagePhase];
  }

  function usageRecord(toggles) {
    if (!toggles || typeof toggles !== "object" || Array.isArray(toggles)) throw Error();
    const record = toggles.maximize_usage;
    if (record === undefined) return null;
    if (typeof record?.enabled !== "boolean" ||
        MAX_USAGE_LEVERS.some(({ key }) => typeof record.modules?.[key] !== "boolean")) throw Error();
    return record;
  }

  function sameUsage(a, b) {
    const ordered = (_, value) => value && typeof value === "object" && !Array.isArray(value)
      ? Object.fromEntries(Object.entries(value).sort(([x], [y]) => x < y ? -1 : x > y ? 1 : 0)) : value;
    return JSON.stringify(a, ordered) === JSON.stringify(b, ordered);
  }

  function showUsage(record) {
    state.maximizeUsage.enabled = record?.enabled ?? false;
    for (const { key } of MAX_USAGE_LEVERS) state.maximizeUsage.modules[key] = record?.modules[key] ?? true;
  }

  // Resolves to true only when the change is saved where it takes effect.
  async function persistMaximizeUsage() {
    if (!maxUsageEditable()) return false;
    const payload = saveMaximizeUsage();
    if (!maxUsageLive()) return true;
    maxUsageRevision++;
    maxUsagePhase = "pending";
    const expected = confirmedMaxUsage;
    try {
      const latest = usageRecord(await readUsageToggles());
      if (!sameUsage(latest, expected)) {
        maxUsagePhase = "conflict";
        return false;
      }
      const update = { ...latest, enabled: payload.enabled, modules: { ...latest?.modules, ...payload.modules } };
      const response = await fetch("/v1/toggles", {
        method: "PATCH", credentials: "same-origin", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ maximize_usage: update, expected_maximize_usage: latest }),
        signal: window.AbortSignal?.timeout?.(4000)
      });
      if (response.status === 409) { maxUsagePhase = "conflict"; return false; }
      if (!response.ok) throw Error();
      const result = await response.json();
      if (result.ok === false || !sameUsage(usageRecord(result.toggles), update)) throw Error();
      confirmedMaxUsage = update;
      maxUsagePhase = "confirmed";
      return true;
    } catch {
      maxUsagePhase = "failed";
      return false;
    } finally {
      if (maxUsagePhase !== "confirmed") {
        showUsage(expected);
        saveMaximizeUsage();
        maxUsageDeviceSaved = false; // The stored copy is the confirmed record, not the edit.
      }
      liveRenderFp.snapshot = null;
      renderMaximizeUsage();
      renderOverviewStatus();
    }
  }

  const delegatePreference = $("fleetDelegatePreference");
  function bindDaemonSwitch(button, key, label) {
    let revision = 0, saving = false;
    function render(enabled) {
      button.setAttribute("aria-checked", String(enabled));
      button.querySelector(".hw-toggle")?.setAttribute("aria-checked", String(enabled));
    }
    function hydrate(settings, expected = revision) {
      const enabled = settings?.[key];
      if (typeof enabled !== "boolean" || saving || expected !== revision) return;
      render(enabled);
      button.disabled = false;
    }
    button.addEventListener("click", async () => {
      if (button.disabled || saving) return;
      const enabled = button.getAttribute("aria-checked") !== "true";
      revision++;
      saving = button.disabled = true;
      render(enabled);
      try {
        const response = await fetch("/v1/toggles", {
          method: "PATCH", credentials: "same-origin", headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ [key]: enabled }),
          signal: window.AbortSignal?.timeout?.(4000)
        });
        if (!response.ok || (await response.json()).toggles?.[key] !== enabled) throw Error();
      } catch {
        render(!enabled);
        showToast("Could not save " + label + ". Restored the previous setting.");
      } finally {
        saving = button.disabled = false;
        // A poll may have seen the applied PATCH while hydration was blocked.
        liveRenderFp.snapshot = null;
      }
    });
    return { hydrate, revision: () => revision };
  }
  const delegateSwitch = bindDaemonSwitch(delegatePreference, "prefer_local_colab_mesh_delegates", "the delegate preference");
  const hydrateDelegatePreference = delegateSwitch.hydrate;
  const ossSwitch = bindDaemonSwitch($("ossReuseCheck"), "oss_reuse_check", "the OSS reuse check");

  async function readUsageToggles() {
    const response = await fetch("/v1/toggles", {
      cache: "no-store", credentials: "same-origin", signal: window.AbortSignal?.timeout?.(4000)
    });
    if (!response.ok) throw Error();
    const result = await response.json();
    if (result.ok === false) throw Error();
    return result.toggles;
  }

  async function hydrateLiveMaximizeUsage() {
    if (!maxUsageLive() || maxUsagePhase === "pending") return;
    const revision = ++maxUsageRevision;
    const preferenceRevision = delegateSwitch.revision(), ossRevision = ossSwitch.revision();
    maxUsagePhase = "loading";
    renderMaximizeUsage();
    try {
      const settings = await readUsageToggles();
      if (revision !== maxUsageRevision) return;
      hydrateDelegatePreference(settings, preferenceRevision);
      ossSwitch.hydrate(settings, ossRevision);
      confirmedMaxUsage = usageRecord(settings);
      showUsage(confirmedMaxUsage);
      maxUsagePhase = "confirmed";
    } catch {
      if (revision !== maxUsageRevision) return;
      maxUsagePhase = "failed";
    }
    renderMaximizeUsage();
    renderOverviewStatus();
  }

  function loadMaximizeUsage() {
    try {
      const raw = window.localStorage.getItem(MAX_USAGE_STORAGE_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed === "object") {
        if (typeof parsed.enabled === "boolean") state.maximizeUsage.enabled = parsed.enabled;
        if (parsed.modules && typeof parsed.modules === "object") {
          MAX_USAGE_LEVERS.forEach((lv) => {
            if (typeof parsed.modules[lv.key] === "boolean") {
              state.maximizeUsage.modules[lv.key] = parsed.modules[lv.key];
            }
          });
        }
      }
    } catch (_e) {
      // Ignore corrupt localStorage
    }
  }

  function fmtClockAmPm(iso) {
    if (!iso) return "—";
    try {
      const dt = new Date(iso);
      if (isNaN(dt.getTime())) return fmtClockShort(iso);
      const h24 = dt.getHours();
      const m = String(dt.getMinutes()).padStart(2, "0");
      const suffix = h24 >= 12 ? "pm" : "am";
      const h12 = (h24 % 12) || 12;
      return h12 + ":" + m + suffix;
    } catch (_) {
      return fmtClockShort(iso);
    }
  }

  // Background hydration can replace liveData before the next provider-card render.
  // Use the displayed meters for both the quota pill and the pacing decision.
  function cloudQuota(id) {
    const meter = state.providers.find(p => p.id === id && !p.custom);
    const source = liveData?.providers?.[id];
    if (!liveData || !meter || meter.unknown || meter.stale || meter.cached ||
        source?.stale || source?.cached || source?.ok === false || source?.last_error?.error ||
        liveUsingCachedSnapshot || liveFetchErr || !liveLastOkMs ||
        Date.now() - liveLastOkMs > LIVE_STALE_MS) return null;
    const pct = id === "claude" ? meter.win5h : meter.win7d;
    if (Number.isFinite(pct)) return pct;
    return id === "gemini" && Number.isFinite(meter.win5h) ? meter.win5h : null;
  }

  function getMaximizeProviderStates(data) {
    const mu = state.maximizeUsage;
    const provs = (data && data.providers) || {};
    const svcs = (data && data.services) || {};
    const claudeMeter = state.providers.find(p => p.id === "claude");
    const claude = { ...provs.claude, session_pct: cloudQuota("claude"), weekly_pct: claudeMeter?.win7d };
    const codex = { ...provs.codex, weekly_pct: cloudQuota("codex") };
    const gemini = provs.gemini || {};
    const gPct = cloudQuota("gemini");
    const modeOn = !!mu.enabled && MAX_USAGE_LEVERS.some((lv) => !!mu.modules[lv.key]);

    // 1. Codex
    const xUnknown = codex.weekly_pct == null;
    let codexEntry;
    if (xUnknown) {
      const xDetail = !data ? "Awaiting live telemetry" : (codex.error || "unverified");
      codexEntry = {
        id: "codex",
        name: "Codex",
        stateLabel: "HOLD (Unknown ≠ 0%)",
        detail: xDetail,
        tone: "amber",
        led: "amber",
        unknown: true,
        eligible: false,
        shortSummary: "Codex HOLD (Unknown ≠ 0%)"
      };
    } else if (Number(codex.weekly_pct) >= 95) {
      codexEntry = { id: "codex", name: "Codex", stateLabel: "Waiting reset (" + fmtPctOrUnknown(codex.weekly_pct) + ")", detail: "Resets " + fmtDateTimeShort(
        codex.weekly_resets_at), tone: "danger", led: "danger", unknown: false, eligible: false, shortSummary: "Codex waiting reset (" + fmtPctOrUnknown(codex.weekly_pct) + ")" };
    } else {
      const pctStr = fmtPctOrUnknown(codex.weekly_pct);
      const isWarn = Number(codex.weekly_pct) >= 85;
      codexEntry = {
        id: "codex",
        name: "Codex",
        stateLabel: (modeOn ? (isWarn ? "Throttled" : "Active") : "Ready") + " (" + pctStr + ")",
        detail: "7d " + pctStr + (codex.plan_type ? " · " + codex.plan_type : ""),
        tone: modeOn ? (isWarn ? "amber" : "ok") : "accent",
        led: modeOn ? (isWarn ? "amber" : "ok") : "accent",
        unknown: false,
        eligible: true,
        shortSummary: "Codex " + (modeOn ? "active" : "ready") + " (" + pctStr + ")"
      };
    }

    // 2. Claude
    const cLevel = claudeMeter?.liveLevel;
    const cUnknown = claude.session_pct == null;
    let claudeEntry;
    if (cUnknown) {
      const cDetail = !data ? "Awaiting live telemetry" : (claude.error || "unverified");
      claudeEntry = {
        id: "claude",
        name: "Claude",
        stateLabel: "HOLD (Unknown ≠ 0%)",
        detail: cDetail,
        tone: "amber",
        led: "amber",
        unknown: true,
        eligible: false,
        shortSummary: "Claude HOLD (Unknown ≠ 0%)"
      };
    } else if (cLevel === "STOP" || Number(claude.session_pct) >= 95) {
      const resetAt = fmtClockAmPm(claude.session_resets_at);
      claudeEntry = {
        id: "claude",
        name: "Claude",
        stateLabel: "Waiting 5h reset (" + resetAt + ")",
        detail: "5h " + fmtPctOrUnknown(claude.session_pct) + " · 7d " + fmtPctOrUnknown(claude.weekly_pct),
        tone: "danger",
        led: "danger",
        unknown: false,
        eligible: false,
        shortSummary: "Claude waiting 5h reset (" + resetAt + ")"
      };
    } else {
      const pctStr = fmtPctOrUnknown(claude.session_pct);
      const isSpill = Number(claude.session_pct) >= 85;
      claudeEntry = {
        id: "claude",
        name: "Claude",
        stateLabel: (modeOn ? (isSpill && mu.modules.spillover ? "Spillover" : "Active") : "Ready") + " (" + pctStr + ")",
        detail: "5h " + pctStr + " · 7d " + fmtPctOrUnknown(claude.weekly_pct),
        tone: modeOn ? (isSpill ? "amber" : "ok") : "accent",
        led: modeOn ? (isSpill ? "amber" : "ok") : "accent",
        unknown: false,
        eligible: true,
        shortSummary: "Claude " + (modeOn ? "active" : "ready") + " (" + pctStr + ")"
      };
    }

    // 3. Gemini (strictly fail-closed when unknown)
    const gUnknown = gPct == null;
    let geminiEntry;
    if (gUnknown) {
      geminiEntry = {
        id: "gemini",
        name: "Gemini",
        stateLabel: "HOLD (Unknown ≠ 0%)",
        detail: !data ? "Awaiting live telemetry" : (gemini.error || "account_unverified"),
        tone: "amber",
        led: "amber",
        unknown: true,
        eligible: false,
        shortSummary: "Gemini HOLD (Unknown ≠ 0%)"
      };
    } else {
      const pctStr = fmtPctOrUnknown(gPct);
      geminiEntry = {
        id: "gemini",
        name: "Gemini",
        stateLabel: (modeOn ? "Active" : "Ready") + " (" + pctStr + ")",
        detail: "Live " + pctStr,
        tone: modeOn ? "ok" : "accent",
        led: modeOn ? "ok" : "accent",
        unknown: false,
        eligible: true,
        shortSummary: "Gemini " + (modeOn ? "active" : "ready") + " (" + pctStr + ")"
      };
    }

    // 4. Local Bonsai
    const bUp = !!(svcs.bonsai && svcs.bonsai.up);
    const bonsaiEntry = bUp
      ? {
          id: "bonsai",
          name: "Local Bonsai",
          stateLabel: modeOn ? "Spillover Ready (:8089)" : "Online (:8089)",
          detail: (svcs.bonsai.latency_ms != null ? svcs.bonsai.latency_ms + "ms" : "UP") + " · 0 quota",
          tone: "ok",
          led: "ok",
          unknown: false,
          eligible: true,
          shortSummary: "Local Bonsai ready"
        }
      : {
          id: "bonsai",
          name: "Local Bonsai",
          stateLabel: "Standby",
          detail: ":8089 off · auto-start",
          tone: "muted",
          led: "",
          unknown: false,
          eligible: false,
          shortSummary: "Local Bonsai standby"
        };

    return [codexEntry, claudeEntry, geminiEntry, bonsaiEntry];
  }

  function renderMaxTokenProviderChips(containerEl, providers) {
    if (!containerEl) return;
    containerEl.innerHTML = providers.map((p) =>
      '<div class="maxtoken-prov-chip is-' + escapeHtml(p.tone) + '" data-maxtoken-prov="' + escapeHtml(p.id) + '">' +
        '<div class="maxtoken-prov-top">' +
          '<span class="maxtoken-prov-name-wrap">' +
            '<span class="led ' + escapeHtml(p.led) + '"></span>' +
            '<span class="maxtoken-prov-name">' + escapeHtml(p.name) + '</span>' +
          '</span>' +
        '</div>' +
        '<div class="maxtoken-prov-state">' + escapeHtml(p.stateLabel) + '</div>' +
        '<div class="maxtoken-prov-detail">' + escapeHtml(p.detail) + '</div>' +
      '</div>'
    ).join("");
  }

  function getMaximizeUsageLiveCopy(proj) {
    const provList = proj.providers || [];
    const cloudSummary = provList.slice(0, 3).map((p) => p.shortSummary).join(" · ");
    const holdSuffix = proj.partialUnknown ? (" · " + proj.unknownProviders.length + " HOLD") : "";
    if (proj.telemetryUnknown) {
      return {
        badgeText: "Maximize Token: HOLD",
        badgeClass: "tag amber mono",
        pillClass: "maxu-live-pill is-unknown",
        ledClass: "led amber",
        liveText: "Maximize Token Mode: HOLD · All cloud readings unknown (≠ 0%) — automated escalation paused",
        shortNote: "Maximize Token Mode: HOLD (All Unknown ≠ 0%)."
      };
    }
    if (!proj.enabled || proj.activeCount === 0) {
      return {
        badgeText: "Maximize Token: OFF" + holdSuffix,
        badgeClass: "tag mono",
        pillClass: "maxu-live-pill is-off",
        ledClass: "led",
        liveText: "Maximize Token Mode: OFF · Standard pacing" + (cloudSummary ? (" · " + cloudSummary) : ""),
        shortNote: "Maximize Token Mode: OFF."
      };
    }
    return {
      badgeText: "Maximize Token: ON" + holdSuffix,
      badgeClass: "tag accent mono",
      pillClass: "maxu-live-pill is-partial",
      ledClass: "led accent",
      liveText: "Maximize Token Mode: ON · " + (cloudSummary || (proj.activeCount + "/" + proj.total + " levers selected")),
      shortNote: "Maximize Token Mode: ON for known providers."
    };
  }

  function syncTimelineQuotaSummary() {
    const proj = computeMaxUsageProjection();
    const copy = getMaximizeUsageLiveCopy(proj);
    const badgeEl = $("timelineMaxUsageBadge");
    if (badgeEl) {
      badgeEl.textContent = copy.badgeText;
      badgeEl.className = copy.badgeClass;
    }
    const subEl = $("timelineQuotaSummarySub");
    if (subEl) {
      subEl.textContent = copy.liveText;
    }
    const pillEl = $("timelineQuotaSummaryPill");
    if (pillEl) {
      const p1 = state.providers.find((p) => p.id === "claude");
      pillEl.textContent = ["Claude", "Codex", "Gemini"]
        .map(name => name + " " + fmtPctOrUnknown(cloudQuota(name.toLowerCase()))).join(" · ");
      pillEl.className = "tag mono " + (p1 && p1.liveLevel === "STOP" ? "danger" : (proj.telemetryUnknown ? "amber" : "ok"));
    }
  }

  function computeMaxUsageProjection() {
    const mu = state.maximizeUsage;
    const activeCount = MAX_USAGE_LEVERS.filter(lv => mu.modules[lv.key]).length;
    const providers = getMaximizeProviderStates(liveData);
    const unknownProviders = providers.filter((p) => p.unknown);
    const knownCloudProviders = providers.filter((p) => p.id !== "bonsai" && !p.unknown);
    const eligibleProviders = providers.filter((p) => p.eligible);
    const allUnknown = knownCloudProviders.length === 0;
    const partialUnknown = !allUnknown && unknownProviders.length > 0;
    return {
      telemetryUnknown: allUnknown,
      allUnknown,
      partialUnknown,
      providers,
      unknownProviders,
      knownCloudProviders,
      eligibleProviders,
      enabled: mu.enabled,
      activeCount,
      total: MAX_USAGE_LEVERS.length
    };
  }

  function setMaxUsageEnabled(on, silent) {
    if (!maxUsageEditable()) return false;
    state.maximizeUsage.enabled = !!on;
    const saving = persistMaximizeUsage();
    renderMaximizeUsage();
    renderOverviewStatus();
    if (!silent) {
      const proj = computeMaxUsageProjection();
      const holdNote = proj.telemetryUnknown ? " (HOLD · UNKNOWN)"
        : proj.partialUnknown
          ? (" · " + proj.unknownProviders.map((p) => p.name).join("/") + " stays HOLD (Unknown ≠ 0%)")
          : "";
      const done = "Maximize Token Mode: " + (on ? "ON" : "OFF") + holdNote;
      void saving.then((saved) => showToast(saved ? done : "Maximize Token Mode was not saved"));
    }
    return true;
  }

  function toggleMaxUsageModule(modKey, silent) {
    if (!maxUsageEditable()) return;
    if (!Object.prototype.hasOwnProperty.call(state.maximizeUsage.modules, modKey)) return;
    state.maximizeUsage.modules[modKey] = !state.maximizeUsage.modules[modKey];
    if (state.maximizeUsage.modules[modKey] && !state.maximizeUsage.enabled) {
      state.maximizeUsage.enabled = true;
    }
    const saving = persistMaximizeUsage();
    renderMaximizeUsage();
    renderOverviewStatus();
    if (!silent) {
      const lv = MAX_USAGE_LEVERS.find((x) => x.key === modKey);
      if (lv) {
        const done = lv.label + (state.maximizeUsage.modules[modKey] ? " ON" : " OFF");
        void saving.then((saved) => showToast(saved ? done : lv.label + " was not saved"));
      }
    }
  }

