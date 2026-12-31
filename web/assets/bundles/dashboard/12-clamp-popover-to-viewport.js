  function clampPopoverToViewport(menuEl) {
    if (!menuEl || !menuEl.classList.contains("is-open")) return;
    const pad = 12;
    menuEl.style.left = "0px";
    menuEl.style.right = "auto";
    menuEl.style.bottom = "33px";
    menuEl.style.top = "auto";
    menuEl.style.transform = "translateX(0px)";

    const rect = menuEl.getBoundingClientRect();
    const vw = window.innerWidth || document.documentElement.clientWidth || 390;

    let shiftX = 0;
    if (rect.right > vw - pad) {
      shiftX = (vw - pad) - rect.right;
    }
    if (rect.left + shiftX < pad) {
      shiftX = pad - rect.left;
    }
    if (shiftX !== 0) {
      menuEl.style.transform = "translateX(" + Math.round(shiftX) + "px)";
    }

    if (rect.top < pad) {
      menuEl.style.bottom = "auto";
      menuEl.style.top = "33px";
    }
  }

  function isProviderLiveOnline(p) {
    if (!p || typeof p !== "object") return false;
    if (typeof p.liveOnline === "boolean") return p.liveOnline;
    if (p.unknown) return false;
    const rem = String(p.remainingText || "");
    if (/\boffline\b|\bunknown\b|\bstopped\b/i.test(rem)) return false;
    return true;
  }

  function renderOverviewProviders() {
    const grid = $("overviewProvidersGrid");
    const countTag = $("overviewProvidersCount");
    if (!grid) return;

    const live = !fwDemoActive();
    const stale = live && (liveFetchErr || liveUsingCachedSnapshot);
    if (live && !liveData) {
      const label = liveFetchErr ? "Telemetry unavailable" : "Connecting…";
      if (countTag) { countTag.textContent = label; countTag.classList.remove("ok","danger","amber"); }
      if (grid.dataset.loadState !== label) {
        grid.dataset.loadState = label;
        grid.textContent = label;
        if (liveFetchErr) {
          const retry = document.createElement("button");
          retry.className = "mini-btn";
          retry.textContent = "Retry";
          retry.onclick = () => fetchLive(true);
          grid.append(retry);
        }
      }
      return;
    }
    delete grid.dataset.loadState;
    const visible = state.providers.filter((p) => p.enabledOnOverview !== false);
    const liveCount = visible.filter((p) => isProviderLiveOnline(p)).length;
    if (countTag) {
      countTag.textContent = stale ? (liveLastOkMs || liveCachedSavedAtMs ? formatCachedAgeLabel(liveLastOkMs || liveCachedSavedAtMs) : "Cached")
        : !visible.length ? (state.providers.length ? "All hidden" : "None configured") : liveCount + "/" + visible.length + " LIVE";
      countTag.classList.remove("ok", "amber", "danger");
      if (stale) countTag.classList.add("amber");
      else if (visible.length > 0 && liveCount === visible.length) {
        countTag.classList.add("ok");
      } else if (liveCount > 0) {
        countTag.classList.add("amber");
      } else if (visible.length > 0) {
        countTag.classList.add("danger");
      }
    }
    grid.innerHTML = "";

    if (visible.length === 0) {
      const empty = document.createElement("div");
      empty.className = "overview-prov-empty";
      empty.style.gridColumn = "1 / -1";
      empty.innerHTML =
        '<span>' + (stale ? "Provider status unavailable." : state.providers.length ? "All providers are hidden on Overview." : "No providers configured.") + '</span>' +
        '<button class="mini-btn is-accent" type="button" id="overviewEmptyCustomizeBtn">Enable or Add Providers</button>';
      grid.appendChild(empty);
      const btn = $("overviewEmptyCustomizeBtn");
      if (btn) btn.addEventListener("click", () => openCustomizeFw("providers"));
      return;
    }

    const isPro = isProLikeMode(state.mode);

    visible.forEach((p) => {
      const card = document.createElement("div");
      card.className = "overview-prov-card";
      card.setAttribute("data-overview-provider", p.id);
      const ledColor = isPro
        ? (p.pace === "Hold" ? "danger" : p.pace === "Burn" ? "amber" : (p.color || "ok"))
        : (p.color || "ok");
      const catLabel = p.custom ? (p.category || "Custom") : (p.category || "Cloud");
      const isLocal = p.category === "Local" || p.id === "bonsai" || p.id === "ollama";
      const has5 = p.win5h != null && isFinite(Number(p.win5h));
      const has7 = p.win7d != null && isFinite(Number(p.win7d));
      const isUnk = !!p.unknown || (!!p.custom && !has5 && !has7);
      const fill5 = !has5 ? "is-unknown" : (p.win5h >= 95 ? "danger" : (p.win5h > 80 ? "amber" : (p.color || "ok")));
      const fill7 = !has7 ? "is-unknown" : (p.win7d >= 95 ? "danger" : (p.win7d > 75 ? "amber" : (p.color || "ok")));
      const isDrain = String(p.category || "").toLowerCase() === "cloud";
      const disp5 = has5 ? (isDrain ? Math.round(Math.max(0, Math.min(100, 100 - Number(p.win5h))) * 10) / 10 : Number(p.win5h)) : null;
      const disp7 = has7 ? (isDrain ? Math.round(Math.max(0, Math.min(100, 100 - Number(p.win7d))) * 10) / 10 : Number(p.win7d)) : null;
      const exp5 = p.expected5h != null ? (isDrain ? Math.round(Math.max(0, Math.min(100, 100 - Number(p.expected5h))) * 10) / 10 : Number(p.expected5h)) : null;
      const exp7 = p.expected7d != null ? (isDrain ? Math.round(Math.max(0, Math.min(100, 100 - Number(p.expected7d))) * 10) / 10 : Number(p.expected7d)) : null;
      const pct5 = has5 ? Math.max(3, Math.min(100, disp5)) : 100;
      const pct7 = has7 ? Math.max(3, Math.min(100, disp7)) : 100;
      const suffix = isDrain ? " left" : "";
      const hasGap5 = has5 && p.expected5h != null;
      const hasGap7 = has7 && p.expected7d != null;
      const gapVal = hasGap7 ? Math.round((p.win7d - p.expected7d) * 10) / 10 : (hasGap5 ? Math.round((p.win5h - p.expected5h) * 10) / 10 : null);
      const gapStr = isUnk ? "Unknown ≠ 0%" : (gapVal == null ? (p.custom ? "Manual" : "Live") : ((gapVal >= 0 ? "+" : "") + gapVal + " pts"));
      const gapClass = isUnk ? "" : (gapVal != null && gapVal > 10 ? "danger" : (gapVal != null && gapVal > 1 ? "amber" : (gapVal != null && gapVal < -2 ? "ok" : "")));

      const bar1Label = escapeHtml(p.short || "5h / Rolling");
      const bar2Label = escapeHtml(p.bar2Label || "7d Weekly");

      const bar1Nums = !has5
        ? escapeHtml(p.bar1NaText || "Unknown")
        : (isPro && exp5 != null
            ? (escapeHtml(fmtPctOrUnknown(disp5)) + suffix + ' <span style="color:var(--ink-3);">/ exp ' + escapeHtml(fmtPctOrUnknown(exp5)) + '</span>')
            : (escapeHtml(fmtPctOrUnknown(disp5)) + suffix));
      const bar2Nums = !has7
        ? "Unknown"
        : (isPro && exp7 != null
            ? (escapeHtml(fmtPctOrUnknown(disp7)) + suffix + ' <span style="color:var(--ink-3);">/ exp ' + escapeHtml(fmtPctOrUnknown(exp7)) + '</span>')
            : (escapeHtml(fmtPctOrUnknown(disp7)) + suffix));
      const tick1 = (isPro && has5 && exp5 != null) ? '<span class="meter-tick" style="left:' + escapeHtml(exp5) + '%" title="Expected remaining"></span>' : '';
      const tick2 = (isPro && has7 && exp7 != null) ? '<span class="meter-tick" style="left:' + escapeHtml(exp7) + '%" title="Expected weekly remaining"></span>' : '';

      const curPace = paceName(p.pace);
      const isAutoPace = p.paceIsAuto === true || (p.paceIsAuto !== false && curPace === "Auto");
      const paceOptionsHtml = (PACE_MODES.includes(curPace) ? PACE_MODES : [...PACE_MODES, curPace]).map((m) => {
        const isSel = curPace === m;
        const optLabel = (isAutoPace && isSel)
          ? (m === "Auto" ? "Normal (auto)" : (m + " (auto)"))
          : m;
        return '<option value="' + escapeHtml(m) + '"' + (isSel ? " selected" : "") + '>' + escapeHtml(optLabel) + '</option>';
      }).join("");
      const paceSelectHtml =
        '<select class="tool-select quota-pace-select overview-pace-select' + (isAutoPace ? " is-auto-mode" : "") + '" data-overview-pace-provider="' + escapeHtml(p.id) +
          '" aria-label="' + escapeHtml(p.name) +
            ' pace mode" style="min-height:24px;height:24px;padding:0 18px 0 8px;border-radius:999px;font-size:11px;font-family:var(--font-mono,monospace);line-height:1;">' +
          paceOptionsHtml +
        '</select>';
      const footRight = isPro
        ? ('<span class="tag ' + gapClass + '">' + escapeHtml(gapStr) + '</span>' + paceSelectHtml)
        : ('<span class="overview-prov-short">' + escapeHtml(p.resetText || p.remainingText) + '</span>' + paceSelectHtml);

      card.innerHTML =
        '<div class="overview-prov-top">' +
          '<div class="overview-prov-id">' +
            '<span class="led ' + escapeHtml(ledColor) + '"></span>' +
            '<span class="overview-prov-name">' + escapeHtml(p.name) + '</span>' +
          '</div>' +
          '<span class="overview-prov-cat">' + escapeHtml(catLabel) + '</span>' +
        '</div>' +
        '<div class="overview-prov-bars">' +
          '<div class="overview-prov-meter">' +
            '<div class="meter-meta"><span class="meter-label">' + bar1Label + '</span><span class="meter-nums">' + bar1Nums + '</span></div>' +
            '<div class="meter-track"><div class="meter-fill ' + escapeHtml(fill5) + '" style="width:' + pct5 + '%"></div>' + tick1 + '</div>' +
          '</div>' +
          '<div class="overview-prov-meter">' +
            '<div class="meter-meta"><span class="meter-label">' + bar2Label + '</span><span class="meter-nums">' + bar2Nums + '</span></div>' +
            '<div class="meter-track"><div class="meter-fill ' + escapeHtml(fill7) + '" style="width:' + pct7 + '%"></div>' + tick2 + '</div>' +
          '</div>' +
        '</div>' +
        '<div class="overview-prov-foot">' +
          '<span>' + escapeHtml(p.remainingText) + '</span>' +
          '<div style="display:inline-flex;align-items:center;gap:4px;min-width:0;">' + footRight + '</div>' +
        '</div>' +
        (p.id === "colab" && typeof window.__fwRenderColabControlsHtml === "function" ? window.__fwRenderColabControlsHtml() : '');
      grid.appendChild(card);
    });

    if (typeof window.__fwBindColabControls === "function") {
      window.__fwBindColabControls(grid);
    }

    grid.querySelectorAll("[data-overview-pace-provider]").forEach((sel) => {
      sel.addEventListener("change", async (e) => {
        const pid = e.target.getAttribute("data-overview-pace-provider");
        const prov = state.providers.find((x) => x.id === pid);
        if (!prov) return;
        const prevPace = prov.pace || "Auto";
        const prevIsAuto = prov.paceIsAuto;
        const nextPace = e.target.value;
        prov.pace = nextPace;
        prov.paceIsAuto = nextPace === "Auto";
        e.target.classList.toggle("is-auto-mode", prov.paceIsAuto);
        const burnKeyMap = { claude: "anthropic", codex: "openai", gemini: "gemini" };
        const apiMode = window.ORBIS_PACING_MODES.find((m) => m.label === nextPace)?.wire || nextPace;
        const body = {};
        if (["claude", "codex", "gemini", "colab", "bonsai", "ollama"].includes(pid)) {
          body.provider_pacing = { [pid]: { mode: apiMode } };
        }
        if (burnKeyMap[pid]) {
          body.burn_mode = { [burnKeyMap[pid]]: apiMode === "burn" };
        }
        try {
          const res = await fetch("/v1/toggles", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(body)
          });
          const data = await res.json().catch(() => ({}));
          if (res.ok && data.ok) {
            showToast(prov.name + " mode set to " + nextPace + " (live)");
            if (typeof fetchLive === "function") fetchLive(true);
          } else {
            prov.pace = prevPace;
            prov.paceIsAuto = prevIsAuto;
            e.target.value = paceName(prevPace);
            e.target.classList.toggle("is-auto-mode", prevIsAuto === true || (prevIsAuto !== false && e.target.value === "Auto"));
            const err = data.error || ("HTTP " + res.status);
            showToast(err === "loopback_only"
              ? (prov.name + " write blocked over Tailscale (fw-daemon loopback-only write guard)")
              : ("Could not update " + prov.name + " mode (" + err + ")"));
          }
        } catch (err) {
          prov.pace = prevPace;
          prov.paceIsAuto = prevIsAuto;
          e.target.value = paceName(prevPace);
          e.target.classList.toggle("is-auto-mode", prevIsAuto === true || (prevIsAuto !== false && e.target.value === "Auto"));
          showToast("Could not reach /v1/toggles for " + prov.name);
        }
      });
    });
  }

  function renderOverviewBlocksIntoHost(blocksHost, includeGuideRow, idPrefix) {
    if (!blocksHost) return;
    const pfx = idPrefix || "cfw";
    blocksHost.innerHTML = "";
    OVERVIEW_BLOCK_DEFS.forEach((def) => {
      const isOn = !!state.overviewBlocks[def.key];
      const row = document.createElement("div");
      row.className = "setting-row";
      row.innerHTML =
        '<div>' +
          '<div class="setting-name">' + escapeHtml(def.label) + '</div>' +
          '<div class="setting-desc">' + escapeHtml(def.desc) + '</div>' +
        '</div>' +
        '<button class="hw-toggle" type="button" role="switch" aria-checked="' + String(isOn) + '" data-cfw-block="' + escapeHtml(def.key) + '" aria-label="Toggle ' + escapeHtml(
          def.label) + '"></button>';
      blocksHost.appendChild(row);
    });

    if (includeGuideRow) {
      const guideDismissed = isGuideDismissed();
      const restoreRow = document.createElement("div");
      restoreRow.className = "setting-row";
      restoreRow.innerHTML =
        '<div>' +
          '<div class="setting-name">Pro Guide Banner</div>' +
          '<div class="setting-desc">' + (guideDismissed ? "Currently dismissed from Overview. Restore it above Live Telemetry." : "Visible above Live Telemetry (dismiss anytime via ×).") + '</div>' +
        '</div>' +
        (guideDismissed
          ? '<button class="mini-btn is-accent" type="button" id="' + pfx + 'RestoreGuideBtn" data-cfw-guide-restore="1">Restore Guide</button>'
          : '<button class="hw-toggle" type="button" role="switch" aria-checked="true" id="' + pfx + 'GuideBannerToggle" data-cfw-guide-toggle="1" aria-label="Show Pro Guide Banner"></button>');
      blocksHost.appendChild(restoreRow);
    }
  }

  function renderCustomizeProvidersIntoHost(provHost) {
    if (!provHost) return;
    provHost.innerHTML = "";
    state.providers.forEach((p, idx) => {
      const enabled = p.enabledOnOverview !== false;
      const row = document.createElement("div");
      row.className = "customize-prov-row" + (enabled ? "" : " is-disabled");
      row.innerHTML =
        '<div class="customize-prov-info">' +
          '<div class="customize-prov-title">' +
            '<span class="led ' + escapeHtml(p.color || "ok") + '"></span>' +
            '<span class="name-txt">' + escapeHtml(p.name) + '</span>' +
            '<span class="overview-prov-cat">' + escapeHtml(p.category || "Cloud") + '</span>' +
          '</div>' +
          '<div class="customize-prov-sub">' + escapeHtml(p.short) + ' · ' + (p.win5h != null ? (escapeHtml(p.win5h) + '%') : (p.win7d != null ? (escapeHtml(p.win7d) + '% 7d') :
            escapeHtml(p.bar1NaText || 'N/A'))) + ' · ' + escapeHtml(p.remainingText) + '</div>' +
        '</div>' +
        '<div class="customize-prov-actions">' +
          '<button class="customize-icon-btn" type="button" data-cfw-prov-up="' + escapeHtml(p.id) + '" title="Move up" aria-label="Move ' + escapeHtml(p.name) + ' up"' + (idx ===
            0 ? " disabled" : "") + '>↑</button>' +
          '<button class="customize-icon-btn" type="button" data-cfw-prov-down="' + escapeHtml(p.id) + '" title="Move down" aria-label="Move ' + escapeHtml(p.name) + ' down"' + (
            idx === state.providers.length - 1 ? " disabled" : "") + '>↓</button>' +
          (p.custom && p.unsynced
            ? '<button class="customize-icon-btn" type="button" style="width:auto;padding:0 8px;" data-cfw-prov-sync="' + escapeHtml(p.id) +
              '" title="Saved in this browser only" aria-label="Retry saving ' + escapeHtml(p.name) + ' to the daemon">Retry</button>'
            : "") +
          (p.custom
            ? '<button class="customize-icon-btn is-danger" type="button" data-cfw-prov-del="' + escapeHtml(p.id) + '" title="Remove custom provider" aria-label="Remove ' +
              escapeHtml(p.name) + '">×</button>'
            : "") +
          '<button class="hw-toggle" type="button" role="switch" aria-checked="' + String(enabled) + '" data-cfw-prov-toggle="' + escapeHtml(p.id) + '" aria-label="Toggle ' +
            escapeHtml(p.name) + ' on Overview"></button>' +
        '</div>';
      provHost.appendChild(row);
    });
  }

  const customizeVersions = new WeakMap();
  function renderCustomizeModal(opening = false) {
    const customize = opening || $("customizeFwBackdrop")?.classList.contains("is-open");
    const settings = $("settingsBackdrop")?.classList.contains("is-open");
    if (!customize && !settings) return;
    const blocks = JSON.stringify([state.overviewBlocks, isGuideDismissed()]);
    const providers = JSON.stringify(state.providers.map(p =>
      [p.id, p.name, p.category, p.color, p.enabledOnOverview, p.custom, !!p.unsynced, p.short,
        p.win5h, p.win7d, p.bar1NaText, p.remainingText]));
    function refresh(blockHost, providerHost, prefix) {
      if (blockHost && customizeVersions.get(blockHost) !== blocks) {
        renderOverviewBlocksIntoHost(blockHost, true, prefix);
        customizeVersions.set(blockHost, blocks);
      }
      if (providerHost && customizeVersions.get(providerHost) !== providers) {
        renderCustomizeProvidersIntoHost(providerHost);
        customizeVersions.set(providerHost, providers);
      }
    }
    if (customize) refresh($("customizeBlocksList"), $("customizeProvidersList"), "cfw");
    if (settings) refresh($("settingsOverviewBlocksList"), $("settingsOverviewProvidersList"), "settingsCfw");
  }

  function openCustomizeFw(focusSection) {
    const providers = focusSection === "providers";
    const target = $(providers ? "settingsOverviewProvidersList" : "settingsOverviewBlocksList");
    const page = target?.closest?.("[data-settings-page-panel]")?.dataset.settingsPagePanel;
    if ($("settingsBackdrop") && typeof window.fwOpenSettings === "function") {
      window.fwOpenSettings(page || (providers ? "providers" : "appearance"));
      if (target) {
        const fold = target.closest?.("details");
        if (fold) fold.open = true;
        window.requestAnimationFrame(() => target.scrollIntoView?.({ block: "start" }));
      }
    }
  }

  function closeCustomizeFw() {
    const bd = $("customizeFwBackdrop");
    if (bd) bd.classList.remove("is-open");
    const form = $("addProviderForm");
    if (form) form.classList.remove("is-open");
  }

  function resetCustomizationToDefaults() {
    state.overviewBlocks = Object.assign({}, DEFAULT_OVERVIEW_BLOCKS);
    state.providers = [];
    state.providers = liveData ? buildLiveProviders(liveData) : [];
    try {
      window.localStorage.removeItem(CUSTOMIZE_STORAGE_KEY);
    } catch (_) {
      // Ignore storage errors
    }
    saveLivePrefs();
    setGuideDismissed(false);
    applyOverviewBlockVisibility();
    renderOverviewStatus();
    renderQuotas();
    renderCustomizeModal();
    showToast("Customize FW reset to defaults");
  }

  function closeComposerDelegateMenu() {
    $("composerDelegateMenu")?.classList.remove("is-open");
    $("composerDelegatePill")?.setAttribute("aria-expanded", "false");
  }

  function closeComposerTargetMenu() {
    $("composerTargetMenu")?.classList.remove("is-open");
    $("composerTargetPill")?.setAttribute("aria-expanded", "false");
  }

  function dismissOnEscape(event, layer) {
    if (event.key !== "Escape" || event.defaultPrevented || event.isComposing ||
        !layer?.classList.contains("is-open") || window.__fwLayerOccluded?.(layer)) return false;
    event.preventDefault();
    return true;
  }

  function closeTransientMenus() {
    closeHeaderModeMenu();
    closeComposerDelegateMenu();
    closeComposerTargetMenu();
    closeFwTip();
  }

  document.addEventListener("keydown", (event) => {
    if (!dismissOnEscape(event, $("fwTipPopover"))) return;
    event.stopImmediatePropagation();
    const trigger = activeTipTrigger;
    closeFwTip();
    trigger?.focus();
  }, true);

  let activeDrawer;
  function openExclusiveDrawer(drawer, close) {
    closeTransientMenus();
    if (activeDrawer && activeDrawer.drawer !== drawer && activeDrawer.drawer.classList.contains("is-open")) {
      activeDrawer.close();
    }
    activeDrawer = { drawer, close };
    drawer.classList.add("is-open");
  }

  // Native accordion groups are unique to each parent, including nested drawers.
  const overviewDrawerGroups = new Map();
  document.querySelectorAll("#tab-overview details").forEach((drawer) => {
    const parent = drawer.parentElement;
    if (!overviewDrawerGroups.has(parent)) {
      overviewDrawerGroups.set(parent, "fw-overview-drawers-" + overviewDrawerGroups.size);
    }
    drawer.name = overviewDrawerGroups.get(parent);
  });

  function closeHeaderModeMenu() {
    const menu = $("headerModeMenu");
    const btn = $("headerModeBtn");
    if (menu) menu.classList.remove("is-open");
    if (btn) btn.setAttribute("aria-expanded", "false");
  }

