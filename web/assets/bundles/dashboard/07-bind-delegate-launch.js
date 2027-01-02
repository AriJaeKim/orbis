  function bindDelegateLaunch() {
    const target = $("delegateTarget"), model = $("delegateModel"), status = $("delegateStatus");
    const kinds = new Map();
    function add(id, label, defaultModel, textOnly, unavailable = false) {
      if (!id || kinds.has(id)) return;
      kinds.set(id, { defaultModel, textOnly });
      const option = document.createElement("option");
      option.value = id;
      option.disabled = unavailable;
      option.textContent = label + (unavailable ? " \u00b7 needs loopback bridge" : textOnly ? " \u00b7 text only" : "");
      target.append(option);
    }
    function choose() {
      model.value = kinds.get(target.value)?.defaultModel || "";
      model.disabled = target.value === "auto";
      if (target.value === "agy") model.setAttribute("list", "delegateAgyModels");
      else model.removeAttribute("list");
    }
    target.addEventListener("change", choose);
    $("manualDelegate").addEventListener("toggle", async () => {
      if (!$("manualDelegate").open) return;
      $("delegateParent").value = window.__fwActiveChatThreadId || "main-console";
      kinds.clear();
      target.replaceChildren();
      add("auto", "Auto", "auto", false);
      add("codex", "Codex", "gpt-6.3-astra", false);
      add("agy", "Gemini (Agy)", "gemini-4-neon", false);
      add("claude", "Claude", "claude-sonnet-5-5", false);
      for (const id of ["qwen4", "bonsai", "colab"]) add(id, id, "auto", true);
      choose();
      try {
        const response = await fetch(window.fwCustomProvidersPath, { cache: "no-store", credentials: "same-origin" });
        if (!response.ok) throw new Error();
        for (const row of (await response.json()).providers) {
          const id = row.id?.trim().toLowerCase();
          if (!id || kinds.has(id) || ["anthropic", "openai", "gemini", "antigravity", "freehand", "local", "qwen4_local", "colibri", "qwen4_colab", "colab_t4"].includes(id)) continue;
          add(row.id, row.display_name || row.id, row.default_model, true, !row.base_url?.startsWith("http://"));
        }
      } catch (_) { status.textContent = "Could not load custom providers."; }
    });
    $("delegateLaunch").addEventListener("click", async () => {
      const parent_thread_id = $("delegateParent").value.trim(), prompt = $("delegateTask").value.trim();
      const provider = target.value;
      if (!parent_thread_id || !prompt || !provider || !model.value.trim()) {
        status.textContent = "Enter a thread, provider, model and task."; return;
      }
      const packet = kinds.get(provider)?.textOnly ? { text_only: true, permission_mode: "read_only" } : {};
      $("delegateLaunch").disabled = true;
      try {
        const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
        const response = await fetch(V1_ROUTES.postDelegates, { method: "POST", credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ parent_thread_id, provider, model: model.value.trim(), prompt, ...packet }) });
        const result = await response.json();
        status.textContent = response.ok && result.delegate?.id
          ? "Worker " + result.delegate.id : result.error?.code || "Check Workers before retrying.";
      } catch (_) { status.textContent = "Check Workers before retrying."; }
      finally { $("delegateLaunch").disabled = false; }
    });
  }

  let _delSyncQueue = Promise.resolve();
  let _lastConfirmedDelegation = null;
  function setDelegationSyncBadge(label, ok) {
    const tag = $("settingsDelegationSyncTag");
    if (!tag) return;
    tag.textContent = label;
    tag.classList.toggle("ok", !!ok);
  }
  function applySavedDelegation(saved) {
    if (saved && typeof saved === "object" && DELEGATION_MODES[saved.mode]) {
      _lastConfirmedDelegation = {
        mode: saved.mode,
        enabled: saved.mode !== "off" && saved.enabled !== false,
        always_delegate: saved.always_delegate === true,
        ...(typeof saved.max_streams === "string" && saved.max_streams ? { max_streams: saved.max_streams } : {}),
        ...(typeof saved.agent_count === "string" && saved.agent_count ? { agent_count: saved.agent_count } : {}),
      };
      state.delegation.always = _lastConfirmedDelegation.always_delegate;
      state.delegation.mode = _lastConfirmedDelegation.mode;
      state.delegation.enabled = _lastConfirmedDelegation.enabled;
      if (_lastConfirmedDelegation.mode !== "off") state.delegation.lastActiveMode = _lastConfirmedDelegation.mode;
      if (_lastConfirmedDelegation.max_streams) state.delegation.maxStreams = normalizeStreams(_lastConfirmedDelegation.max_streams) ?? "auto";
      if (_lastConfirmedDelegation.agent_count) state.delegation.agentCount = normalizeAgentCount(_lastConfirmedDelegation.agent_count);
      savePass3State();
      try {
        localStorage.setItem("fw_orch_delegate_mode_v1", state.delegation.mode);
        localStorage.setItem("fw_orch_delegate_agents_v1", String(state.delegation.agentCount));
        if (window.__fwPromptRouting && typeof window.__fwPromptRouting === "object") {
          window.__fwPromptRouting.delegateMode = state.delegation.mode;
          window.__fwPromptRouting.maxAgents = String(state.delegation.agentCount);
        }
      } catch (_) {}
      renderDelegation();
      renderOverviewStatus();
      renderUnderTheHoodCard();
    }
  }
  function persistDelegationToDaemon(change) {
    // Merge with the latest daemon state under its write lock.
    setDelegationSyncBadge("Saving…", false);
    const job = _delSyncQueue.then(async () => {
      try {
        const res = await fetch("/v1/toggles", {
          method: "PATCH",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ auto_delegation: change })
        });
        if (!res.ok) throw new Error();
        const saved = (await res.json()).toggles?.auto_delegation;
        if (job !== _delSyncQueue) return;
        if (!saved || !Object.keys(change).every(key => change[key] === (key === "always_delegate" ? saved[key] === true : saved[key]))) throw new Error();
        applySavedDelegation(saved);
        setDelegationSyncBadge("Synced", true);
      } catch (_) {
        if (job === _delSyncQueue) {
          if (_lastConfirmedDelegation) {
            applySavedDelegation(_lastConfirmedDelegation);
            setDelegationSyncBadge("Reverted", false);
          } else {
            setDelegationSyncBadge("Local only", false);
          }
        }
      }
    });
    _delSyncQueue = job;
  }
  async function hydrateDelegationFromDaemon() {
    const atStart = _delSyncQueue;
    try {
      await atStart;
      const res = await fetch("/v1/toggles", { cache: "no-store", credentials: "same-origin" });
      if (!res.ok) throw new Error();
      const body = await res.json();
      if (atStart !== _delSyncQueue) return;
      applySavedDelegation(body.toggles?.auto_delegation);
      setDelegationSyncBadge("Synced", true);
    } catch (_) {
      if (atStart === _delSyncQueue) setDelegationSyncBadge("Local only", false);
    }
  }

  function setDelegationMode(nextMode, silent) {
    if (!DELEGATION_MODES[nextMode]) return;
    state.delegation.mode = nextMode;
    if (nextMode === "off") {
      state.delegation.enabled = false;
    } else {
      state.delegation.enabled = true;
      state.delegation.lastActiveMode = nextMode;
    }
    savePass3State();
    try {
      localStorage.setItem("fw_orch_delegate_mode_v1", nextMode);
      if (window.__fwPromptRouting && typeof window.__fwPromptRouting === "object") {
        window.__fwPromptRouting.delegateMode = nextMode;
      }
    } catch (_) {}
    renderDelegation();
    renderOverviewStatus();
    renderUnderTheHoodCard();
    persistDelegationToDaemon({ enabled: state.delegation.enabled, mode: nextMode });
    if (!silent) {
      showToast("Auto-Delegate: " + DELEGATION_MODES[nextMode].label);
    }
  }

  function setDelegationEnabled(on, silent) {
    if (on) {
      const target = state.delegation.lastActiveMode && state.delegation.lastActiveMode !== "off"
        ? state.delegation.lastActiveMode
        : "smart";
      setDelegationMode(target, silent);
    } else {
      setDelegationMode("off", silent);
    }
  }

  function setDelegationStreams(streamsVal, silent) {
    const valid = normalizeStreams(streamsVal);
    if (valid === null) return;
    state.delegation.maxStreams = valid;
    savePass3State();
    renderDelegation();
    renderOverviewStatus();
    persistDelegationToDaemon({ max_streams: valid });
    if (!silent) {
      showToast("Max parallel streams set to " + formatStreamsLabel(valid));
    }
  }

  function setDelegationAgentCount(countVal, silent) {
    const next = normalizeAgentCount(countVal);
    state.delegation.agentCount = next;
    savePass3State();
    try {
      localStorage.setItem("fw_orch_delegate_agents_v1", String(next));
      if (window.__fwPromptRouting && typeof window.__fwPromptRouting === "object") {
        window.__fwPromptRouting.maxAgents = String(next);
      }
    } catch (_) {}
    renderDelegation();
    renderOverviewStatus();
    persistDelegationToDaemon({ agent_count: next === "unlimited" ? "auto" : String(next) });
    if (!silent) {
      showToast("Agent count set to " + formatAgentCountLabel(next));
    }
  }

  let _lastActiveHooksSnapshot = null, _safetySyncSeq = 0;
  const safetyTogglesUrl = async () => (typeof resolveDashTogglesUrl === "function" ? resolveDashTogglesUrl()
    : ((typeof window !== "undefined" && window?.V1_ROUTES?.getToggles) || (await import("/assets/generated/v1-routes.js")).V1_ROUTES.getToggles));
  function applyCanonicalSafetyGuardrails(sg) {
    if (!sg || typeof sg !== "object" || !state.proEnv || !state.proEnv.hooks) return false;
    let changed = false;
    PRO_HOOK_DEFS.forEach((h) => { if (typeof sg[h.key] === "boolean") { state.proEnv.hooks[h.key] = sg[h.key]; changed = true; } });
    if (!changed) return false;
    state.hooksEnabled = countActiveProHooks(state.proEnv.hooks) > 0;
    if (state.hooksEnabled) _lastActiveHooksSnapshot = Object.assign({}, state.proEnv.hooks);
    savePass3State(); saveProEnv(); renderHooksControl();
    return true;
  }
  async function hydrateSafetyGuardrailsFromDaemon() {
    if (typeof fetch !== "function" || (typeof fwDemoActive === "function" && fwDemoActive())) return { ok: false, offline: true };
    const seq = _safetySyncSeq;
    try {
      const res = await fetch(await safetyTogglesUrl(), { cache: "no-store", credentials: "same-origin" });
      if (!res.ok) return { ok: false, status: res.status };
      const body = await res.json().catch(() => null);
      if (seq !== _safetySyncSeq || !body?.toggles?.safety_guardrails) return { ok: false };
      applyCanonicalSafetyGuardrails(body.toggles.safety_guardrails);
      if (typeof ensureSafetyTogglesHub === "function") ensureSafetyTogglesHub().publish(body.toggles, "dashboard_hydrate");
      return { ok: true, hooks: Object.assign({}, state.proEnv.hooks), hooksEnabled: state.hooksEnabled };
    } catch (_) { return { ok: false, offline: true }; }
  }
  async function persistSafetyGuardrailsToDaemon(patch, prevHooks, prevEnabled) {
    if (!patch || typeof patch !== "object") return { ok: false, invalid: true };
    if (typeof fetch !== "function" || (typeof fwDemoActive === "function" && fwDemoActive())) return { ok: false, offline: true };
    const seq = ++_safetySyncSeq;
    try {
      const res = await fetch(await safetyTogglesUrl(), {
        method: "POST", cache: "no-store", credentials: "same-origin",
        headers: { "Content-Type": "application/json" }, body: JSON.stringify({ safety_guardrails: patch })
      });
      const body = await res.json().catch(() => null);
      if (seq !== _safetySyncSeq) return { ok: false, superseded: true };
      const echoed = body?.ok !== false ? body?.toggles?.safety_guardrails : null;
      if (!res.ok || !echoed || !Object.keys(patch).every((k) => echoed[k] === patch[k])) throw new Error("HTTP " + res.status);
      applyCanonicalSafetyGuardrails(echoed);
      if (typeof ensureSafetyTogglesHub === "function") ensureSafetyTogglesHub().publish(body.toggles, "dashboard_save");
      return { ok: true, hooks: Object.assign({}, state.proEnv.hooks), hooksEnabled: state.hooksEnabled };
    } catch (err) {
      if (seq === _safetySyncSeq && prevHooks) {
        state.proEnv.hooks = Object.assign({}, prevHooks); state.hooksEnabled = !!prevEnabled;
        savePass3State(); saveProEnv(); renderHooksControl();
        showToast("Safety guardrails save failed — reverted");
      }
      return { ok: false, reverted: true, error: String(err?.message || "save_failed") };
    }
  }
  function setHooksEnabled(on, silent) {
    const nextOn = !!on, prevHooks = Object.assign({}, state.proEnv.hooks), prevEnabled = !!state.hooksEnabled;
    if (!nextOn && countActiveProHooks(prevHooks) > 0) _lastActiveHooksSnapshot = Object.assign({}, prevHooks);
    const restoreSrc = nextOn && _lastActiveHooksSnapshot && countActiveProHooks(_lastActiveHooksSnapshot) > 0 ? _lastActiveHooksSnapshot : null;
    const patch = {};
    PRO_HOOK_DEFS.forEach((h) => {
      const v = nextOn ? (restoreSrc ? restoreSrc[h.key] !== false : true) : false;
      state.proEnv.hooks[h.key] = v; patch[h.key] = v;
    });
    state.hooksEnabled = nextOn;
    savePass3State(); saveProEnv(); renderHooksControl();
    if (!silent) showToast(nextOn ? "Daemon safety guardrails on" : "Daemon safety guardrails off");
    return persistSafetyGuardrailsToDaemon(patch, prevHooks, prevEnabled);
  }
  function renderHooksControl() {
    const activeCount = countActiveProHooks(state.proEnv && state.proEnv.hooks), on = !!state.hooksEnabled && activeCount > 0;
    const btn = $("uthHooksToggle"), badge = $("uthHooksBadge"), sum = $("uthHooksSummaryTag"), foot = $("uthSafetyFootNote");
    if (btn) btn.setAttribute("aria-checked", String(on));
    const label = on ? (activeCount + "/" + PRO_HOOK_DEFS.length + " guardrails ON") : "Guardrails OFF";
    if (badge) { badge.textContent = label; badge.className = "tag mono " + (on ? "ok" : "amber"); }
    if (sum) { sum.textContent = label; sum.className = "tag mono " + (on ? "ok" : "amber"); }
    if (foot) foot.textContent = "Client hooks reported separately";
    if (typeof renderProEnvSettings === "function") renderProEnvSettings();
  }

  /* ──────────────────────────────────────────────────────────
     PASS #6: PRO OPERATOR ENVELOPE (fw_live_pro_env_v1)
     ────────────────────────────────────────────────────────── */
  function countActiveProHooks(hooksObj) {
    if (!hooksObj) return 0;
    return PRO_HOOK_DEFS.reduce((acc, h) => acc + (hooksObj[h.key] !== false ? 1 : 0), 0);
  }

  function countActiveComputeFleet(fleetObj) {
    if (!fleetObj) return 0;
    return PRO_COMPUTE_FLEET_DEFS.reduce((acc, c) => acc + (fleetObj[c.key] ? 1 : 0), 0);
  }

  function normalizeRamGate(val) {
    const n = parseInt(String(val == null ? "" : val).trim(), 10);
    if (isNaN(n)) return 90;
    return Math.max(50, Math.min(98, n));
  }

  function normalizeCpuGate(val) {
    const raw = String(val == null ? "" : val).trim().toLowerCase();
    if (!raw || raw === "off") return "off";
    const n = parseInt(raw, 10);
    if (isNaN(n)) return 85;
    return Math.max(50, Math.min(100, n));
  }

  function normalizeHeavyJobs(val) {
    const raw = String(val == null ? "" : val).trim().toLowerCase();
    if (!raw || raw === "auto") return "auto";
    const n = parseInt(raw, 10);
    if (!isNaN(n)) return Math.max(1, Math.min(16, n));
    return 2;
  }

  function parseDaemonPrCap(rawVal) {
    const raw = String(rawVal == null ? "" : rawVal).trim().toLowerCase();
    if (!raw || raw === "unlimited" || raw === "inf" || raw === "∞") return { ok: true, value: "unlimited", wire: null };
    if (!/^\d+$/.test(raw)) return { ok: false, error: "Open PR cap must be 1–100000 or Unlimited" };
    const n = Number(raw);
    if (!Number.isSafeInteger(n) || n < 1 || n > 100000) return { ok: false, error: "Open PR cap must be 1–100000 or Unlimited" };
    return { ok: true, value: n, wire: n };
  }
  function normalizePrCap(val) {
    const raw = String(val == null ? "" : val).trim().toLowerCase();
    if (!raw || raw === "unlimited" || raw === "inf" || raw === "∞") return "unlimited";
    const n = parseInt(raw, 10);
    return !isNaN(n) ? Math.max(1, Math.min(100000, n)) : 10;
  }

  function normalizeDiskFreeGate(val) {
    const raw = String(val == null ? "" : val).trim().toLowerCase();
    if (raw === "auto") return "auto";
    const n = parseInt(raw, 10);
    if (!isNaN(n)) return Math.max(5, Math.min(500, n));
    return 25;
  }

  function cleanTailnetHosts(value) {
    return String(value || "").split(",").map(h => h.trim()).filter(h => h && !/(^|\.)example\.com\.?$/i.test(h)).join(", ");
  }
  window.fwEngineEnv = { cleanTailnetHosts, restore(es, accept = () => true) {
    const tail = state.proEnv.tailscale, hosts = cleanTailnetHosts(es.tailscale_hosts), disk = $("settingsDiskGateInput");
    if (typeof es.tailscale_hosts === "string" && accept({settingsTailscaleHostsInput: hosts})) {
      tail.hosts = hosts; tail.hostsCleared = !hosts && tail.hostsCleared === true;
      if ($("settingsTailscaleHostsInput")) $("settingsTailscaleHostsInput").value = hosts;
    }
    if (typeof es.tailscale_enabled === "boolean" && accept({settingsTailscaleToggle: es.tailscale_enabled})) tail.enabled = es.tailscale_enabled;
    if (typeof es.phone_https_bridge === "boolean" && accept({settingsPhoneBridgeToggle: es.phone_https_bridge})) tail.phoneHttpsBridge = es.phone_https_bridge;
    let preserveDisk = false;
    if ("disk_free_gb" in es && disk) {
      const gb = normalizeDiskFreeGate(es.disk_free_gb ?? "auto"), value = gb === "auto" ? "" : String(gb);
      preserveDisk = !accept({settingsDiskGateInput: value});
      if (!preserveDisk) { state.proEnv.gates.diskFreeGateGb = gb; disk.value = value; }
    }
    if (es && es.limits && typeof es.limits === "object" && "max_open_prs" in es.limits) {
      const nextCap = es.limits.max_open_prs === null ? "unlimited" : normalizePrCap(es.limits.max_open_prs);
      if (accept({ settingsPrCapInput: nextCap === "unlimited" ? "" : String(nextCap) })) state.proEnv.gates.openPrCap = nextCap;
    }
    saveProEnv(); renderProEnvSettings(preserveDisk);
  } };
  function cloneProEnv(src) {
    const base = createDefaultProEnv();
    if (!src || typeof src !== "object") return base;
    if (src.hooks && typeof src.hooks === "object") {
      PRO_HOOK_DEFS.forEach((h) => {
        if (typeof src.hooks[h.key] === "boolean") base.hooks[h.key] = src.hooks[h.key];
      });
    }
    if (src.computeFleet && typeof src.computeFleet === "object") {
      PRO_COMPUTE_FLEET_DEFS.forEach((c) => {
        if (typeof src.computeFleet[c.key] === "boolean") base.computeFleet[c.key] = src.computeFleet[c.key];
      });
    }
    if (src.gates && typeof src.gates === "object") {
      base.gates.ramGatePct = normalizeRamGate(src.gates.ramGatePct);
      base.gates.cpuGatePct = normalizeCpuGate(src.gates.cpuGatePct);
      base.gates.maxHeavyJobs = normalizeHeavyJobs(src.gates.maxHeavyJobs);
      base.gates.openPrCap = normalizePrCap(src.gates.openPrCap);
      base.gates.diskFreeGateGb = normalizeDiskFreeGate(src.gates.diskFreeGateGb);
    }
    if (src.tailscale && typeof src.tailscale === "object") {
      if (typeof src.tailscale.enabled === "boolean") base.tailscale.enabled = src.tailscale.enabled;
      if (typeof src.tailscale.hosts === "string") base.tailscale.hosts = cleanTailnetHosts(src.tailscale.hosts);
      base.tailscale.hostsCleared = src.tailscale.hostsCleared === true;
      if (typeof src.tailscale.phoneHttpsBridge === "boolean") base.tailscale.phoneHttpsBridge = src.tailscale.phoneHttpsBridge;
    }
    return base;
  }

  function saveProEnv() {
    try {
      window.localStorage.setItem(PRO_ENV_STORAGE_KEY, JSON.stringify(state.proEnv));
    } catch (_) {
      // Ignore storage errors in sandboxed/private contexts
    }
  }

  function loadProEnv() {
    try {
      const raw = window.localStorage.getItem(PRO_ENV_STORAGE_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw);
      state.proEnv = cloneProEnv(parsed);
    } catch (_) {
      state.proEnv = createDefaultProEnv();
    }
  }

  function buildGranularHooksHtml(hooksObj, masterEnabled, dataAttr) {
    return PRO_HOOK_DEFS.map((h) => {
      const on = hooksObj[h.key] !== false;
      const dimmed = !masterEnabled;
      const involvesHtml = h.involves
        ? '<div class="pro-hook-involves"><span class="pro-hook-involves-lbl">Involves:</span>' + escapeHtml(h.involves) + '</div>'
        : "";
      return '<div class="pro-hook-row' + (dimmed ? " is-dimmed" : "") + '">' +
        '<div>' +
          '<div class="pro-hook-name">' + escapeHtml(h.label) + '</div>' +
          '<div class="pro-hook-sub">' + escapeHtml(h.sub) + '</div>' +
          involvesHtml +
        '</div>' +
        '<button class="hw-toggle" type="button" role="switch" aria-checked="' + String(on) + '" ' +
          dataAttr + '="' + escapeHtml(h.key) + '" aria-label="Toggle ' + escapeHtml(h.label) + '"></button>' +
      '</div>';
    }).join("");
  }

  function buildComputeFleetHtml(fleetObj, dataAttr) {
    return PRO_COMPUTE_FLEET_DEFS.map((c) => {
      const on = !!fleetObj[c.key];
      return '<button class="compute-chip-btn' + (on ? " is-active" : "") + '" type="button" ' +
        dataAttr + '="' + escapeHtml(c.key) + '" aria-pressed="' + String(on) + '">' +
        '<span class="led ' + (on ? "ok" : "") + '"></span>' +
        '<span>' + escapeHtml(c.label) + '</span>' +
        '<span class="compute-chip-status">' + escapeHtml(on ? c.status : "Off") + '</span>' +
      '</button>';
    }).join("");
  }

  function formatCpuGateLabel(val) {
    return val === "off" ? "Off" : val + "%";
  }

  function formatHeavyJobsLabel(val) {
    return val === "auto" ? "Auto" : val + (val === 1 ? " run" : " runs");
  }

  function formatPrCapLabel(val) {
    return val === "unlimited" ? "Unlimited" : val + " PRs";
  }

  function formatDiskFreeGateLabel(val) {
    return val === "auto" ? "Auto" : val + " GB min";
  }

  function formatDiskGateCompact(val) {
    return val === "auto" ? "Auto" : val + "GB";
  }

