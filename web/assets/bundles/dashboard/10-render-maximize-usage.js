  function renderMaximizeUsage() {
    const mu = state.maximizeUsage;
    const proj = computeMaxUsageProjection();
    const liveCopy = getMaximizeUsageLiveCopy(proj);

    const masterToggle = $("maxuMasterToggle");
    const settingsToggle = $("settingsMaxUsageToggle");
    const ovToggle = $("ovMaxTokenToggle");
    if (masterToggle) masterToggle.setAttribute("aria-checked", String(mu.enabled));
    if (settingsToggle) settingsToggle.setAttribute("aria-checked", String(mu.enabled));
    if (ovToggle) ovToggle.setAttribute("aria-checked", String(mu.enabled));

    // Render per-provider live status grids on BOTH Overview and Timeline
    renderMaxTokenProviderChips($("ovMaxTokenProvidersGrid"), proj.providers);
    renderMaxTokenProviderChips($("maxuProviderChips"), proj.providers);

    // Overview Maximize Token Mode card
    const ovCard = $("overviewMaxTokenSection");
    if (ovCard) ovCard.classList.toggle("is-paused", !proj.enabled || proj.activeCount === 0);
    const ovLed = $("ovMaxTokenLed");
    const ovTag = $("ovMaxTokenStateTag");
    const ovSub = $("ovMaxTokenSub");
    const ovFootRight = $("ovMaxTokenFootRight");
    if (proj.telemetryUnknown) {
      if (ovLed) ovLed.className = "led amber";
      if (ovTag) { ovTag.textContent = "HOLD · UNKNOWN"; ovTag.className = "tag amber mono"; }
      if (ovSub) ovSub.textContent = "All cloud telemetry unknown (≠ 0%) — automated escalation paused fail-closed.";
    } else if (!proj.enabled || proj.activeCount === 0) {
      if (ovLed) ovLed.className = "led";
      if (ovTag) { ovTag.textContent = "OFF · ~40%"; ovTag.className = "tag mono"; }
      if (ovSub) {
        ovSub.textContent = "Paused (standard pacing) · Toggle ON to maximize known live providers" +
          (proj.partialUnknown ? (" while keeping " + proj.unknownProviders.map((p) => p.name).join(", ") + " on HOLD.") : ".");
      }
    } else {
      const isPeak = proj.projected >= 90;
      if (ovLed) ovLed.className = "led " + (isPeak ? "ok" : "accent");
      if (ovTag) {
        ovTag.textContent = "ON · ~" + proj.projected + "%";
        ovTag.className = "tag " + (isPeak ? "ok" : "accent") + " mono";
      }
      if (ovSub) {
        const activeNames = proj.eligibleProviders.map((p) => p.name).join(" & ");
        const waitingNames = proj.providers.filter((p) => p.tone === "danger" && !p.unknown).map((p) => p.name).join(", ");
        const holdNames = proj.unknownProviders.map((p) => p.name).join(", ");
        const parts = [];
        parts.push((activeNames ? ("Active on " + activeNames) : "Armed on known live providers") + " (" + proj.activeCount + "/" + proj.total + " levers)");
        if (waitingNames) parts.push(waitingNames + " waiting on reset");
        if (holdNames) parts.push(holdNames + " locked HOLD (Unknown ≠ 0%)");
        else if (!waitingNames) parts.push("All cloud readings verified");
        ovSub.textContent = parts.join(" · ") + ".";
      }
    }
    if (ovFootRight) {
      ovFootRight.textContent = proj.partialUnknown
        ? (proj.unknownProviders.map((p) => p.name).join("/") + " HOLD · Unknown ≠ 0%")
        : "Unknown ≠ 0% fail-closed";
    }

    const led = $("maxuMasterLed");
    const masterTag = $("maxuMasterTag");
    const readout = $("maxuReadout");
    const bigVal = $("maxuProjectedVal");
    const deltaBadge = $("maxuDeltaBadge");
    const statusBadge = $("maxuStatusBadge");
    const fill = $("maxuProgressFill");
    const summary = $("maxuReadoutSummary");
    const modList = $("maxuModulesList");

    if (modList) modList.classList.toggle("is-muted", !mu.enabled);

    if (readout) readout.classList.toggle("is-unknown", proj.telemetryUnknown);

    if (proj.telemetryUnknown) {
      if (led) led.className = "led amber";
      if (masterTag) { masterTag.textContent = "ALL UNKNOWN ≠ 0%"; masterTag.className = "tag amber"; }
      if (bigVal) { bigVal.textContent = "HOLD (≠ 0%)"; bigVal.className = "maxu-big-val is-unknown"; }
      if (deltaBadge) { deltaBadge.textContent = "All probes stale · not 0%"; deltaBadge.className = "tag amber mono"; }
      if (statusBadge) { statusBadge.textContent = "Global Escalation Held"; statusBadge.className = "tag amber"; }
      if (fill) { fill.className = "maxu-fill is-unknown"; fill.style.width = "100%"; }
      if (summary) {
        summary.textContent = "All cloud readings unknown — never coerced to 0%. " + proj.activeCount + " / " + proj.total + " levers armed once verified.";
      }
    } else if (!proj.enabled || proj.activeCount === 0) {
      if (led) led.className = "led";
      if (masterTag) { masterTag.textContent = "OFF · ~40% avg"; masterTag.className = "tag"; }
      if (bigVal) { bigVal.textContent = "~40%"; bigVal.className = "maxu-big-val is-baseline"; }
      if (deltaBadge) { deltaBadge.textContent = "+0% vs ~40% avg"; deltaBadge.className = "tag mono"; }
      if (statusBadge) {
        statusBadge.textContent = proj.partialUnknown
          ? ("Paused · " + proj.unknownProviders.length + " Provider HOLD")
          : "Baseline · Unoptimized";
        statusBadge.className = "tag" + (proj.partialUnknown ? " amber" : "");
      }
      if (fill) { fill.className = "maxu-fill is-baseline"; fill.style.width = "40%"; }
      if (summary) {
        summary.textContent = (proj.enabled ? "0" : "Paused · " + proj.activeCount) + " / " + proj.total + " levers active · Toggle ON for known live providers";
      }
    } else {
      const isPeak = proj.projected >= 90;
      const wallRisk = mu.modules.spillover ? "0 Mid-Day Walls" : "Watch 85% Cap";
      if (led) led.className = "led " + (isPeak ? "ok" : "accent");
      if (masterTag) {
        masterTag.textContent = "~40% → ~" + proj.projected + "%";
        masterTag.className = "tag " + (isPeak ? "ok" : "accent");
      }
      if (bigVal) {
        bigVal.textContent = "~" + proj.projected + "%";
        bigVal.className = "maxu-big-val" + (isPeak ? "" : " is-partial");
      }
      if (deltaBadge) {
        deltaBadge.textContent = "+" + proj.gain + "% vs ~40% avg";
        deltaBadge.className = "tag mono " + (isPeak ? "ok" : "accent");
      }
      if (statusBadge) {
        statusBadge.textContent = proj.partialUnknown
          ? ("Known Live · " + proj.unknownProviders.map((p) => p.name).join("/") + " HOLD")
          : (isPeak ? ("Peak Value · " + wallRisk) : ("Optimized · " + proj.activeCount + "/5 levers"));
        statusBadge.className = "tag " + (isPeak ? "ok" : "accent");
      }
      if (fill) {
        fill.className = "maxu-fill";
        fill.style.width = proj.projected + "%";
      }
      if (summary) {
        summary.textContent = proj.activeCount + " / " + proj.total + " levers ON · " +
          (proj.partialUnknown ? (proj.unknownProviders.map((p) => p.name).join("/") + " held fail-closed (Unknown ≠ 0%)") : "Unknown ≠ 0% enforced per provider");
      }
    }

    // Update 5 modular switches in Timeline + quick chips in Settings
    MAX_USAGE_LEVERS.forEach((lv) => {
      const isOn = !!mu.modules[lv.key];
      const sw = $("maxuSwitch-" + lv.key);
      const gainEl = $("maxuGain-" + lv.key);
      if (sw) sw.setAttribute("aria-checked", String(isOn));
      if (gainEl) {
        gainEl.classList.toggle("is-off", !isOn || !mu.enabled);
        gainEl.textContent = (isOn && mu.enabled) ? ("+" + lv.gain + "%") : ("+" + lv.gain + "% off");
      }
    });

    document.querySelectorAll("#settingsMaxUsageChips [data-maxu-mod]").forEach((chip) => {
      const k = chip.getAttribute("data-maxu-mod");
      const active = !!mu.modules[k] && mu.enabled;
      chip.classList.toggle("is-on", active);
      chip.setAttribute("aria-pressed", String(!!mu.modules[k]));
      const chipLed = chip.querySelector(".led");
      if (chipLed) chipLed.className = "led " + (active ? "ok" : "");
    });

    if (typeof window.syncUsageEffLevers === "function") {
      window.syncUsageEffLevers(liveData, mu);
    }

    // Settings summary copy
    if ($("settingsMaxUsageDesc")) {
      if (proj.telemetryUnknown) {
        $("settingsMaxUsageDesc").textContent = "ALL UNKNOWN (≠ 0%) — holding automated escalation until a cloud meter recovers";
      } else if (!proj.enabled) {
        $("settingsMaxUsageDesc").textContent = "Off · ~40% baseline (" + proj.activeCount + "/5 levers armed)";
      } else {
        $("settingsMaxUsageDesc").textContent = "Projected ~" + proj.projected + "% on known live providers · " + proj.activeCount + "/5 levers" +
          (proj.partialUnknown ? (" · " + proj.unknownProviders.map((p) => p.name).join("/") + " HOLD") : "");
      }
    }
    if ($("settingsMaxUsageNote")) {
      $("settingsMaxUsageNote").textContent = proj.telemetryUnknown
        ? "All cloud readings stale · Unknown ≠ 0% enforced"
        : ("~40% → ~" + proj.projected + "% · Unknown ≠ 0% per provider");
    }

    // Live status pill inside Maximize Token Mode card + Timeline summary header + New-mode hint
    const livePill = $("maxuLiveStatusPill");
    if (livePill) livePill.className = liveCopy.pillClass;
    const livePillLed = $("maxuLivePillLed");
    if (livePillLed) livePillLed.className = liveCopy.ledClass;
    const livePillText = $("maxuLivePillText");
    if (livePillText) livePillText.textContent = liveCopy.liveText;
    const maxuCard = $("maximizeUsageCard");
    if (maxuCard) maxuCard.classList.toggle("is-paused", !proj.enabled || proj.activeCount === 0);
    const newAdvHint = $("newAdvancedQuotasHint");
    if (newAdvHint) {
      newAdvHint.textContent = liveCopy.badgeText + " · per-provider levers";
    }
    syncTimelineQuotaSummary();
  }

  function mountOverviewProviders() {
    const sec = $("overviewProvidersSection");
    if (sec) {
      const target = isProLikeMode(state.mode) ? $("overviewProvidersSlotPro") : $("overviewProvidersSlotSimple");
      if (target) target.appendChild(sec);
    }
    const maxTok = $("overviewMaxTokenSection");
    if (maxTok) {
      maxTok.hidden = true;
      maxTok.style.display = "none";
    }
  }

  function mountComposer() {
    const composer = $("promptComposer");
    const out = $("composerOutput");
    const consolePanel = $("promptConsolePanel");
    const proMode = isProLikeMode(state.mode);
    const target = proMode ? $("composerSlotPro") : $("composerSlotSimple");
    const fleetHub = $("defaultFleetHubPanel");
    if (fleetHub) $(proMode ? "fleetHubSlotPro" : "fleetHubSlotSimple").after(fleetHub);
    target.appendChild(composer);
    target.appendChild(out);
    if (consolePanel) target.appendChild(consolePanel);
    mountOverviewProviders();
  }

  /* ──────────────────────────────────────────────────────────
     PASS #5: IMPORTANT-ONLY INBOX (fw_live_inbox_v1)
     ────────────────────────────────────────────────────────── */
  function cloneDefaultInbox() {
    return DEFAULT_INBOX_ITEMS.map((item) => Object.assign({}, item));
  }

  function fwNormalizeWorktrees(raw) {
    if (Array.isArray(raw)) return { items: raw, total: raw.length, partial: false, unavailable: false };
    if (raw && typeof raw === "object" && Array.isArray(raw.items)) {
      const partial = raw.ok === false && raw.items.length > 0;
      const unavailable = raw.ok === false && raw.items.length === 0;
      const total = unavailable ? null : (Number.isSafeInteger(raw.total_count) ? Math.max(raw.total_count, raw.items.length) : raw.items.length);
      return { items: unavailable ? null : raw.items, total, partial, unavailable };
    }
    return { items: null, total: null, partial: false, unavailable: true };
  }
  window.fwNormalizeWorktrees = fwNormalizeWorktrees;
  function worktreeCountLabel(wt) {
    return wt.total == null ? "?" : wt.total + (wt.partial ? "+" : "");
  }

  function fwNormalizeCollab(rawOrData) {
    const raw = (rawOrData && typeof rawOrData === "object" && !Array.isArray(rawOrData) &&
      ("collab" in rawOrData || "recent_activity" in rawOrData))
      ? (rawOrData.collab != null ? rawOrData.collab : rawOrData.recent_activity)
      : rawOrData;
    if (Array.isArray(raw)) {
      return { available: true, items: raw, count: raw.length };
    }
    if (raw && typeof raw === "object") {
      const hasContainer = "available" in raw || Array.isArray(raw.items) || Array.isArray(raw.entries) ||
        typeof raw.count === "number" || typeof raw.total_count === "number";
      if (!hasContainer) {
        return { available: false, items: [], count: null };
      }
      const items = Array.isArray(raw.items)
        ? raw.items
        : (Array.isArray(raw.entries) ? raw.entries : []);
      const available = raw.available !== false || items.length > 0;
      const count = (typeof raw.total_count === "number" && isFinite(raw.total_count))
        ? raw.total_count
        : ((typeof raw.count === "number" && isFinite(raw.count)) ? raw.count : items.length);
      return { available, items, count: available ? count : null };
    }
    return { available: false, items: [], count: null };
  }
  window.fwNormalizeCollab = fwNormalizeCollab;

  function saveInbox() {
    try {
      const acks = Object.assign({}, state.inboxAcks || {});
      state.inboxItems.forEach((it) => { if (it && it.id) acks[it.id] = { unread: !!it.unread, status: it.status || "none" }; });
      state.inboxAcks = acks;
      window.localStorage.setItem(INBOX_STORAGE_KEY, JSON.stringify({ filter: state.inboxFilter, acks }));
    } catch (_) { /* Ignore storage errors in sandboxed/private contexts */ }
  }

  function loadInbox() {
    try {
      const raw = window.localStorage.getItem(INBOX_STORAGE_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return;
      if (parsed.filter === "all" || parsed.filter === "decision" || parsed.filter === "unread") state.inboxFilter = parsed.filter;
      const acks = {};
      if (parsed.acks && typeof parsed.acks === "object") Object.assign(acks, parsed.acks);
      if (Array.isArray(parsed.items)) parsed.items.forEach((it) => { if (it && typeof it.id === "string") acks[it.id] = { unread: !!it.unread, status: it.status || "none" }; });
      state.inboxAcks = acks;
    } catch (_) { /* Ignore corrupt localStorage */ }
  }

  function getInboxUnreadCount() {
    return state.inboxItems.reduce((acc, it) => acc + (it.unread ? 1 : 0), 0);
  }

  function renderInbox() {
    const unreadCount = getInboxUnreadCount();
    const headerBadge = $("inboxUnreadBadge");
    const drawerBadge = $("inboxDrawerBadge");
    const openBtn = $("openInboxBtn");
    if (headerBadge) {
      headerBadge.textContent = String(unreadCount);
      headerBadge.classList.toggle("is-zero", unreadCount === 0);
    }
    if (drawerBadge) {
      drawerBadge.textContent = String(unreadCount);
      drawerBadge.classList.toggle("is-zero", unreadCount === 0);
    }
    if (openBtn) {
      openBtn.setAttribute("aria-label", "Open Important Inbox (" + unreadCount + " unread)");
    }

    document.querySelectorAll("[data-inbox-filter]").forEach((btn) => {
      const active = btn.getAttribute("data-inbox-filter") === state.inboxFilter;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    const list = $("inboxList");
    if (!list) return;
    const filtered = state.inboxItems.filter((it) => {
      if (state.inboxFilter === "decision") return it.kind === "decision";
      if (state.inboxFilter === "unread") return !!it.unread;
      return true;
    });

    list.innerHTML = "";
    if (state.wakeInboxError) {
      const warning = document.createElement("div");
      warning.className = "inbox-empty";
      warning.setAttribute("role", "alert");
      warning.textContent = "Wake inbox refresh failed (" + state.wakeInboxError + "). Events may be missing or out of date.";
      list.appendChild(warning);
      if (!filtered.length) return;
    }
    if (filtered.length === 0) {
      const empty = document.createElement("div");
      empty.className = "inbox-empty";
      empty.textContent = state.inboxFilter === "unread"
        ? "All caught up — zero unread founder items."
        : "No items match this filter.";
      list.appendChild(empty);
      return;
    }

    filtered.forEach((it) => {
      const card = document.createElement("article");
      card.className = "inbox-item" + (it.unread ? " is-unread" : "");
      card.setAttribute("data-inbox-id", it.id);

      const statusPill = it.status === "approved"
        ? '<span class="inbox-state-pill is-approved">Approved</span>'
        : it.status === "denied"
          ? '<span class="inbox-state-pill is-denied">Denied</span>'
          : it.status === "recommended"
            ? '<span class="inbox-state-pill is-recommended">Recommended</span>'
            : (it.unread ? '<span class="inbox-state-pill">Unread</span>' : "");

      const decisionBtns = it.needs_response === true
        ? ["Approve", "Deny", "Recommended"].map(label =>
            '<button class="mini-btn" type="button" data-inbox-action="' + label.toLowerCase() +
            '" data-inbox-id="' + escapeHtml(it.id) + '">' + label + '</button>').join("")
        : "";

      card.innerHTML =
        '<div class="inbox-item-top">' +
          '<div class="inbox-item-badges">' +
            '<span class="inbox-type-tag is-' + escapeHtml(it.kind) + '">' + escapeHtml(it.kindLabel) + '</span>' +
            statusPill +
          '</div>' +
          '<span class="inbox-item-time">' + escapeHtml(it.time) + '</span>' +
        '</div>' +
        '<div class="inbox-item-title">' + escapeHtml(it.title) + '</div>' +
        '<div class="inbox-item-body">' + escapeHtml(it.body) + '</div>' +
        '<div class="inbox-item-actions">' +
          decisionBtns +
          '<button class="mini-btn" type="button" data-inbox-action="toggle-read" data-inbox-id="' + escapeHtml(it.id) + '">' + (it.unread ? "Mark Read" : "Mark Unread") + '</button>' +
        '</div>';

      list.appendChild(card);
    });
  }

  async function refreshWakeInbox() {
    if (fwDemoActive()) return;
    try {
      const send = typeof window.fwPrivateFetch === "function" ? window.fwPrivateFetch : fetch;
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      // The daemon retains 512 events. Bound the loop even if producers never stop.
      let since = 0, events = [];
      for (let page = 0; page < 16; page++) {
        const url = V1_ROUTES.getWakeInbox + "?limit=200&since=" + since;
        const res = await send(url, { credentials: "same-origin", redirect: "error", cache: "no-store" });
        if (!res.ok) { state.wakeInboxError = "HTTP " + res.status; return; }
        const inbox = (await res.json().catch(() => null))?.inbox;
        if (!Array.isArray(inbox?.events)) { state.wakeInboxError = "invalid_payload"; return; }
        events = events.concat(inbox.events).slice(-15);
        if (!inbox.has_more) {
          state.wakeInboxEvents = events;
          state.wakeInboxError = null;
          return;
        }
        if (!Number.isSafeInteger(inbox.next_since) || inbox.next_since <= since) {
          state.wakeInboxError = "invalid_cursor";
          return;
        }
        since = inbox.next_since;
      }
      state.wakeInboxError = "pagination_limit";
    } catch (_) { state.wakeInboxError = "unreachable"; }
  }
  async function refreshInboxDrawer(force) {
    const btn = $("inboxResetBtn");
    if (btn) btn.disabled = true;
    try {
      const jobs = [refreshWakeInbox()];
      if (force || !liveData) jobs.push(fetchLive(!!force));
      await Promise.allSettled(jobs);
      state.inboxItems = buildLiveInbox(liveData || {});
      renderInbox();
    } finally { if (btn) btn.disabled = false; }
  }
  window.__fwRefreshInbox = refreshInboxDrawer;
  let inboxLauncher;
  function openInbox() {
    renderInbox();
    const bd = $("inboxBackdrop");
    if (!bd) return;
    if (!bd.classList.contains("is-open")) inboxLauncher = document.activeElement;
    bd.inert = false;
    openExclusiveDrawer(bd, closeInbox);
    refreshInboxDrawer(false);
    if ($("closeInboxBtn")) $("closeInboxBtn").focus();
  }

  function closeInbox() {
    const bd = $("inboxBackdrop");
    if (bd) bd.classList.remove("is-open");
    if (bd) bd.inert = true;
    const launcher = [inboxLauncher, $("orchRightDrawerBtn"), $("fwRightDrawerEdgeHandle"), $("openInboxBtn")]
      .find(el => el && el !== document.body && el.getClientRects().length && !el.closest("[inert]"));
    launcher?.focus();
    inboxLauncher = null;
  }

  /* ──────────────────────────────────────────────────────────
     PASS #5: PRIORITIZATION GRAPH & TIMELINE / MVP VIABILITY
     ────────────────────────────────────────────────────────── */
  function syncPrioritizationAgentsFromDelegation() {
    state.prioritization.parallelAgents = getEffectiveAgentCount(state.delegation.agentCount);
  }

