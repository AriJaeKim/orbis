  function computePrioritizationPlan() {
    const days = Math.max(3, Math.min(30, Number(state.prioritization.targetDays) || 10));
    const agents = Math.max(1, Math.min(16, Number(state.prioritization.parallelAgents) || AUTO_EFFECTIVE_AGENTS));
    const capacity = days * agents;
    const pinnedSet = {};
    state.prioritization.pinnedIds.forEach((id) => { pinnedSet[id] = true; });

    // Rank order: user-pinned first, then core essentials by impact/cost, then non-core by impact/cost
    const ranked = LIVE_PRIO_ITEMS.slice().sort((a, b) => {
      const pa = pinnedSet[a.id] ? 1 : 0;
      const pb = pinnedSet[b.id] ? 1 : 0;
      if (pa !== pb) return pb - pa;
      if (a.coreEssential !== b.coreEssential) return a.coreEssential ? -1 : 1;
      return (b.impact / b.cost) - (a.impact / a.cost);
    });

    let used = 0;
    const inMvpIds = {};
    const inMvp = [];
    const deferred = [];

    ranked.forEach((item) => {
      const isPinned = !!pinnedSet[item.id];
      if (isPinned || (used + item.cost <= capacity)) {
        used += item.cost;
        inMvpIds[item.id] = true;
        inMvp.push(item);
      } else {
        deferred.push(item);
      }
    });

    const totalWeight = LIVE_PRIO_ITEMS.reduce((sum, it) => sum + it.viabilityWeight, 0);
    const earnedWeight = inMvp.reduce((sum, it) => sum + it.viabilityWeight, 0);
    const overCapacityPenalty = used > capacity ? Math.min(25, Math.round(((used - capacity) / Math.max(1, capacity)) * 40)) : 0;
    const viability = Math.max(0, Math.min(100, Math.round((earnedWeight / Math.max(1, totalWeight)) * 100) - overCapacityPenalty));

    const coreItems = LIVE_PRIO_ITEMS.filter((it) => it.coreEssential);
    const coreInMvp = coreItems.filter((it) => !!inMvpIds[it.id]);
    const cutCoreItems = coreItems.filter((it) => !inMvpIds[it.id]);

    const shipDate = new Date(Date.now() + days * 86400000);
    const shipDateLabel = shipDate.toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric" });

    let quotaText = "Quota: Comfortable · Cloud + Local headroom";
    if (used > capacity) {
      quotaText = "Quota: Overloaded (+" + (used - capacity) + " agent-days pinned over budget)";
    } else if (agents >= 12) {
      quotaText = "Quota: Heavy Fleet · Enable Local GPU + Max-Usage spillover";
    } else if (agents >= 7) {
      quotaText = "Quota: Tight · Auto-Spillover to Local 27B recommended";
    }

    return {
      days,
      agents,
      capacity,
      used,
      inMvp,
      deferred,
      inMvpIds,
      pinnedSet,
      viability,
      coreTotal: coreItems.length,
      coreIncluded: coreInMvp.length,
      cutCoreItems,
      shipDateLabel,
      quotaText
    };
  }

  function renderPrioritizationPanel() {
    const svg = $("prioGraphSvg");
    if (!svg) return;
    const plan = computePrioritizationPlan();

    if ($("prioDaysSlider")) $("prioDaysSlider").value = String(plan.days);
    if ($("prioDaysVal")) $("prioDaysVal").textContent = plan.days + (plan.days === 1 ? " day" : " days");
    if ($("prioAgentsSlider")) $("prioAgentsSlider").value = String(plan.agents);
    if ($("prioAgentsVal")) {
      const acMode = normalizeAgentCount(state.delegation.agentCount);
      $("prioAgentsVal").textContent = acMode === "auto"
        ? plan.agents + " agents (Auto)"
        : acMode === "unlimited"
          ? plan.agents + " agents (Unlimited)"
          : plan.agents + (plan.agents === 1 ? " agent" : " agents");
    }

    const statusTier = plan.viability >= 80
      ? { label: "Queue Ready", tagClass: "ok", ledClass: "ok" }
      : plan.viability >= 60
        ? { label: "At Risk", tagClass: "amber", ledClass: "amber" }
        : { label: "Critical Gap", tagClass: "danger", ledClass: "danger" };

    if ($("prioViabilityLed")) $("prioViabilityLed").className = "led " + statusTier.ledClass;
    if ($("prioViabilityBadge")) {
      $("prioViabilityBadge").className = "tag " + statusTier.tagClass;
      $("prioViabilityBadge").textContent = statusTier.label + " · " + plan.viability + "%";
    }
    if ($("prioScorePct")) $("prioScorePct").textContent = plan.viability + "%";
    if ($("prioScoreStatusTag")) {
      $("prioScoreStatusTag").className = "tag " + statusTier.tagClass;
      $("prioScoreStatusTag").textContent = statusTier.label;
    }
    if ($("prioCoreCoverage")) {
      $("prioCoreCoverage").textContent = plan.coreIncluded + " / " + plan.coreTotal + " core MVP essentials in scope";
    }
    if ($("prioCapacityVal")) {
      $("prioCapacityVal").textContent = plan.used + " / " + plan.capacity + " agent-days";
    }
    if ($("prioCountsSub")) {
      $("prioCountsSub").textContent = "In MVP (" + plan.inMvp.length + ") · Deferred to v1.1 (" + plan.deferred.length + ")";
    }
    if ($("prioShipDateVal")) $("prioShipDateVal").textContent = plan.shipDateLabel;
    if ($("prioQuotaFeasibility")) $("prioQuotaFeasibility").textContent = plan.quotaText;

    const alertEl = $("prioCriticalAlert");
    const alertText = $("prioCriticalAlertText");
    if (alertEl && alertText) {
      const conflictItems = LIVE_PRIO_ITEMS.filter((it) => it.mergeable === "CONFLICTING");
      if (conflictItems.length > 0) {
        alertText.textContent = conflictItems.length + " conflicting PR" + (conflictItems.length > 1 ? "s" : "") + ": " + conflictItems.map((it) => it.title).join(", ") +
          ". Rebase before running CORE gate.";
        alertEl.classList.add("is-visible");
      } else if (plan.viability < 60) {
        alertText.textContent = "Readiness at " + plan.viability + "%. Raise ship window or parallel workers to clear queue.";
        alertEl.classList.add("is-visible");
      } else {
        alertText.textContent = "";
        alertEl.classList.remove("is-visible");
      }
    }

    // Draw responsive 2D Prioritization SVG
    const W = 640, H = 340;
    const padL = 56, padR = 24, padT = 26, padB = 40;
    const plotW = W - padL - padR;
    const plotH = H - padT - padB;
    const midX = padL + plotW / 2;
    const midY = padT + plotH / 2;

    const toX = (effort) => padL + (Math.max(4, Math.min(96, effort)) / 100) * plotW;
    const toY = (impact) => padT + ((100 - Math.max(4, Math.min(96, impact))) / 100) * plotH;

    // Cut-line visual shifts smoothly with capacity (0..100+ agent-days)
    const capRatio = Math.max(0.15, Math.min(1, plan.capacity / 82));
    const cutX1 = padL + plotW * Math.min(0.95, 0.2 + capRatio * 0.75);
    const cutY1 = padT;
    const cutX2 = padL;
    const cutY2 = padT + plotH * Math.min(0.95, 0.25 + capRatio * 0.7);

    let markup = "";
    markup += '<rect x="' + padL + '" y="' + padT + '" width="' + plotW + '" height="' + plotH + '" rx="6" fill="var(--bg-card)" stroke="var(--line-strong)" stroke-width="1"/>';
    // Quadrant subtle fills & dividers
    markup += '<rect x="' + padL + '" y="' + padT + '" width="' + (plotW / 2) + '" height="' + (plotH / 2) + '" fill="var(--ok-soft)" opacity="0.45"/>';
    markup += '<rect x="' + midX + '" y="' + padT + '" width="' + (plotW / 2) + '" height="' + (plotH / 2) + '" fill="var(--accent-soft)" opacity="0.4"/>';
    markup += '<line x1="' + midX + '" y1="' + padT + '" x2="' + midX + '" y2="' + (padT + plotH) + '" stroke="var(--line-strong)" stroke-width="1" stroke-dasharray="4 4"/>';
    markup += '<line x1="' + padL + '" y1="' + midY + '" x2="' + (padL + plotW) + '" y2="' + midY + '" stroke="var(--line-strong)" stroke-width="1" stroke-dasharray="4 4"/>';

    // Quadrant labels
    markup += '<text x="' + (padL + 10) + '" y="' + (padT + 17) + '" fill="var(--ok)" font-family="var(--font-mono)" font-size="10" font-weight="700" letter-spacing="0.06em">QUICK WINS</text>';
    markup += '<text x="' + (padL + plotW - 10) + '" y="' + (padT + 17) +
      '" text-anchor="end" fill="var(--accent)" font-family="var(--font-mono)" font-size="10" font-weight="700" letter-spacing="0.06em">MVP CORE</text>';
    markup += '<text x="' + (padL + 10) + '" y="' + (padT + plotH - 9) + '" fill="var(--ink-3)" font-family="var(--font-mono)" font-size="10" font-weight="700" letter-spacing="0.06em">LATER</text>';
    markup += '<text x="' + (padL + plotW - 10) + '" y="' + (padT + plotH - 9) +
      '" text-anchor="end" fill="var(--amber)" font-family="var(--font-mono)" font-size="10" font-weight="700" letter-spacing="0.06em">STRATEGIC</text>';

    // Dynamic MVP Cut-line
    markup += '<line x1="' + cutX2.toFixed(1) + '" y1="' + cutY2.toFixed(1) + '" x2="' + cutX1.toFixed(1) + '" y2="' + cutY1.toFixed(1) +
      '" stroke="var(--amber)" stroke-width="1.6" stroke-dasharray="6 4" opacity="0.85"/>';
    markup += '<text x="' + (cutX1 - 6).toFixed(1) + '" y="' + (cutY1 + 31).toFixed(1) +
      '" text-anchor="end" fill="var(--amber)" font-family="var(--font-mono)" font-size="9.5" font-weight="700">MVP CUT-LINE (' + plan.capacity + 'd)</text>';

    // Axes labels
    markup += '<text x="' + (padL + plotW / 2) + '" y="' + (H - 10) + '" text-anchor="middle" fill="var(--ink-2)" font-family="var(--font-mono)" font-size="10.5">Effort / Time (Low → High)</text>';
    markup += '<text x="16" y="' + (padT + plotH / 2) + '" text-anchor="middle" fill="var(--ink-2)" font-family="var(--font-mono)" font-size="10.5" transform="rotate(-90 16 ' + (
      padT + plotH / 2) + ')">Product Impact / Viability (Low → High)</text>';

    // Interactive Nodes
    LIVE_PRIO_ITEMS.forEach((item) => {
      const cx = toX(item.effort);
      const cy = toY(item.impact);
      const isInMvp = !!plan.inMvpIds[item.id];
      const isPinned = !!plan.pinnedSet[item.id];
      const isSelected = state.prioritization.selectedId === item.id;
      const fillCol = isInMvp ? (item.coreEssential ? "var(--ok)" : "var(--accent)") : "var(--bg-card)";
      const strokeCol = isPinned ? "var(--amber)" : (isInMvp ? "var(--ink)" : (item.coreEssential ? "var(--danger)" : "var(--ink-2)"));
      const labelAnchor = item.effort > 68 ? "end" : "start";
      const labelDx = item.effort > 68 ? -14 : 14;
      const statusText = isInMvp ? "In MVP" : "Deferred to v1.1";

      markup += '<g class="prio-node" role="button" tabindex="0" data-prio-node="' + escapeHtml(item.id) + '" aria-label="' + escapeHtml(item.title + ' — ' + statusText +
        ', effort ' + item.cost + ' agent-days. Click to inspect or pin.') + '">';
      markup += '<circle class="prio-node-focus" cx="' + cx.toFixed(1) + '" cy="' + cy.toFixed(1) + '" r="16" fill="none" stroke="var(--accent)" stroke-width="1.8" opacity="' + (
        isSelected ? "0.95" : "0") + '"/>';

      if (isInMvp) {
        if (isPinned) {
          markup += '<circle cx="' + cx.toFixed(1) + '" cy="' + cy.toFixed(1) + '" r="13" fill="none" stroke="var(--amber)" stroke-width="1.6"/>';
        }
        markup += '<circle cx="' + cx.toFixed(1) + '" cy="' + cy.toFixed(1) + '" r="9.5" fill="' + fillCol + '" stroke="' + strokeCol + '" stroke-width="1.8"/>';
        markup += '<circle cx="' + cx.toFixed(1) + '" cy="' + cy.toFixed(1) + '" r="2.6" fill="var(--bg-well)"/>';
      } else {
        // Distinct shape + dashed border for Deferred to v1.1 (never color-only)
        const d = 10;
        const pts = cx.toFixed(1) + "," + (cy - d).toFixed(1) + " " +
          (cx + d).toFixed(1) + "," + cy.toFixed(1) + " " +
          cx.toFixed(1) + "," + (cy + d).toFixed(1) + " " +
          (cx - d).toFixed(1) + "," + cy.toFixed(1);
        markup += '<polygon points="' + pts + '" fill="' + fillCol + '" stroke="' + strokeCol + '" stroke-width="1.8" stroke-dasharray="3.5 2"/>';
        markup += '<line x1="' + (cx - 3.2).toFixed(1) + '" y1="' + (cy - 3.2).toFixed(1) + '" x2="' + (cx + 3.2).toFixed(1) + '" y2="' + (cy + 3.2).toFixed(1) + '" stroke="' +
          strokeCol + '" stroke-width="1.4"/>';
        markup += '<line x1="' + (cx + 3.2).toFixed(1) + '" y1="' + (cy - 3.2).toFixed(1) + '" x2="' + (cx - 3.2).toFixed(1) + '" y2="' + (cy + 3.2).toFixed(1) + '" stroke="' +
          strokeCol + '" stroke-width="1.4"/>';
      }

      markup += '<text class="prio-node-label' + (isInMvp ? "" : " is-deferred") + '" x="' + (cx + labelDx).toFixed(1) + '" y="' + (cy + 3.5).toFixed(1) + '" text-anchor="' +
        labelAnchor + '">' + escapeHtml(item.title) + (isPinned ? " [Pinned]" : "") + '</text>';
      markup += '</g>';
    });

    svg.innerHTML = markup;

    // Detail bar for selected node
    if (LIVE_PRIO_ITEMS.length === 0) {
      svg.innerHTML = '<text x="320" y="170" text-anchor="middle" fill="var(--ink-3)" font-family="var(--font-mono)" font-size="12">No open PRs loaded yet…</text>';
      if ($("prioDetailBar")) $("prioDetailBar").innerHTML = '<div>Waiting for live open PRs from /v1/live…</div>';
      if ($("prioInMvpList")) $("prioInMvpList").innerHTML = '';
      if ($("prioDeferredList")) $("prioDeferredList").innerHTML = '';
      return;
    }
    const selectedItem = LIVE_PRIO_ITEMS.find((it) => it.id === state.prioritization.selectedId) || LIVE_PRIO_ITEMS[0];
    const detailBar = $("prioDetailBar");
    if (detailBar && selectedItem) {
      const selInMvp = !!plan.inMvpIds[selectedItem.id];
      const selPinned = !!plan.pinnedSet[selectedItem.id];
      const selHref = escapeHtml(safeHttpUrl(selectedItem.url));
      const selTitle = escapeHtml(selectedItem.fullTitle || selectedItem.title);
      detailBar.innerHTML =
        '<div>' +
          '<strong>' + (selectedItem.url
            ? ('<a class="live-pr-link" href="' + selHref + '" target="_blank" rel="noopener noreferrer">' + selTitle + '</a>')
            : escapeHtml(selectedItem.title)) + '</strong>' +
          ' <span class="mono" style="color:var(--ink-3);">(' + escapeHtml(selectedItem.category) + ' · ' + selectedItem.cost + 'd · Impact ' + selectedItem.impact + ')</span>' +
          '<div style="color:var(--ink-2);margin-top:2px;">' + escapeHtml(selectedItem.summary) + '</div>' +
        '</div>' +
        '<div style="display:inline-flex;align-items:center;gap:6px;flex-shrink:0;">' +
          '<span class="tag ' + (selInMvp ? "ok" : "amber") + '">' + (selInMvp ? "In MVP" : "Deferred v1.1") + '</span>' +
          '<button class="mini-btn ' + (selPinned ? "is-accent" : "") + '" type="button" data-prio-pin="' + escapeHtml(selectedItem.id) + '">' + (selPinned ? "Unpin from MVP" :
            "Pin in MVP") + '</button>' +
        '</div>';
    }

    // Summary Lists: In MVP (N) vs Deferred to v1.1 (M)
    if ($("prioInMvpHead")) $("prioInMvpHead").textContent = "In MVP (" + plan.inMvp.length + ")";
    if ($("prioDeferredHead")) $("prioDeferredHead").textContent = "Deferred to v1.1 (" + plan.deferred.length + ")";

    const renderList = (host, items, isDeferred) => {
      if (!host) return;
      host.innerHTML = "";
      if (items.length === 0) {
        const empty = document.createElement("div");
        empty.style.cssText = "font-size:11px;color:var(--ink-3);padding:4px 2px;";
        empty.textContent = isDeferred ? "All items fit inside your MVP window." : "No items fit — increase days or agents.";
        host.appendChild(empty);
        return;
      }
      items.forEach((it) => {
        const isPinned = !!plan.pinnedSet[it.id];
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "prio-item-row" + (isDeferred ? " is-deferred" : "") + (state.prioritization.selectedId === it.id ? " is-selected" : "");
        btn.setAttribute("data-prio-list-item", it.id);
        btn.innerHTML =
          '<span>' + escapeHtml(it.title) + (isPinned ? ' <span class="tag accent mono" style="font-size:9.5px;padding:1px 5px;margin-left:4px;">Pinned</span>' : '') + '</span>' +
          '<span class="prio-item-meta">' +
            (it.coreEssential ? '<span class="prio-core-dot' + (isDeferred ? ' is-cut' : '') + '">CORE</span>' : '') +
            '<span>' + it.cost + 'd</span>' +
          '</span>';
        host.appendChild(btn);
      });
    };

    renderList($("prioInMvpList"), plan.inMvp, false);
    renderList($("prioDeferredList"), plan.deferred, true);
  }

  function togglePrioritizationPin(itemId) {
    const idx = state.prioritization.pinnedIds.indexOf(itemId);
    const item = LIVE_PRIO_ITEMS.find((it) => it.id === itemId);
    if (idx >= 0) {
      state.prioritization.pinnedIds.splice(idx, 1);
      if (item) showToast("Unpinned " + item.title);
    } else {
      state.prioritization.pinnedIds.push(itemId);
      if (item) showToast("Pinned " + item.title + " in MVP");
    }
    state.prioritization.selectedId = itemId;
    renderPrioritizationPanel();
  }

  function saveCustomization() {
    try {
      const payload = {
        defaultModel: state.defaultModel,
        overviewBlocks: state.overviewBlocks,
        providers: state.providers.map((p) => ({
          id: p.id,
          name: p.name,
          category: p.category || "Cloud",
          short: p.short || "Rolling window",
          pace: p.pace || "Auto",
          win5h: p.win5h,
          expected5h: p.expected5h,
          win7d: p.win7d,
          expected7d: p.expected7d,
          remainingText: p.remainingText || "Ready",
          simpleNote: p.simpleNote || "Connected compute source",
          resetText: p.resetText || "Live",
          color: p.color || "ok",
          proOnly: !!p.proOnly,
          custom: !!p.custom,
          enabledOnOverview: p.enabledOnOverview !== false
        }))
      };
      window.localStorage.setItem(CUSTOMIZE_STORAGE_KEY, JSON.stringify(payload));
    } catch (_) {
      // Ignore storage errors in sandboxed/private contexts
    }
    saveLivePrefs();
  }

  function loadCustomization() {
    try {
      const raw = window.localStorage.getItem(CUSTOMIZE_STORAGE_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed === "object") {
        if (typeof parsed.defaultModel === "string" && parsed.defaultModel.trim()) state.defaultModel = parsed.defaultModel;
        if (parsed.overviewBlocks && typeof parsed.overviewBlocks === "object") {
          OVERVIEW_BLOCK_DEFS.forEach((def) => {
            if (typeof parsed.overviewBlocks[def.key] === "boolean") {
              state.overviewBlocks[def.key] = parsed.overviewBlocks[def.key];
            }
          });
        }
        if (Array.isArray(parsed.providers) && parsed.providers.length > 0 && false) {
          const validColors = { ok: 1, accent: 1, amber: 1, violet: 1, danger: 1 };
          const loaded = [];
          const seenIds = {};
          parsed.providers.forEach((item) => {
            if (!item || typeof item.id !== "string" || !item.id || seenIds[item.id]) return;
            seenIds[item.id] = true;
            const builtin = DEFAULT_PROVIDERS_CATALOG.find((d) => d.id === item.id);
            const pct5 = Math.max(0, Math.min(100, Number(item.win5h) || 0));
            const pct7 = Math.max(0, Math.min(100, Number(item.win7d) || pct5));
            loaded.push(Object.assign(
              {},
              builtin || {},
              {
                id: item.id,
                name: String(item.name || (builtin ? builtin.name : "Custom Provider")).slice(0, 40),
                category: String(item.category || (builtin ? builtin.category : "Cloud")).slice(0, 20),
                short: String(item.short || (builtin ? builtin.short : "Rolling")).slice(0, 28),
                pace: PACE_MODES.includes(paceName(item.pace)) ? paceName(item.pace) : "Auto",
                win5h: pct5,
                expected5h: Math.max(0, Math.min(100, Number(item.expected5h) || (builtin ? builtin.expected5h : 40))),
                win7d: pct7,
                expected7d: Math.max(0, Math.min(100, Number(item.expected7d) || (builtin ? builtin.expected7d : 40))),
                remainingText: String(item.remainingText || (builtin ? builtin.remainingText : "Ready")).slice(0, 36),
                simpleNote: String(item.simpleNote || (builtin ? builtin.simpleNote : "Custom connected source")).slice(0, 80),
                resetText: String(item.resetText || (builtin ? builtin.resetText : "Active")).slice(0, 40),
                color: validColors[item.color] ? item.color : "ok",
                proOnly: builtin ? !!builtin.proOnly : false,
                custom: builtin ? false : true,
                enabledOnOverview: item.enabledOnOverview !== false
              }
            ));
          });
          // Ensure any newly introduced built-ins are appended if missing
          DEFAULT_PROVIDERS_CATALOG.forEach((def) => {
            if (!seenIds[def.id]) {
              loaded.push(Object.assign({}, def));
            }
          });
          if (loaded.length > 0) {
            state.providers = loaded;
          }
        }
      }
    } catch (_) {
      // Ignore corrupt or unavailable localStorage
    }
  }

  function applySavedProviderCustomization(liveProvs) {
    const base = Array.isArray(liveProvs) ? liveProvs : [];
    try {
      const raw = window.localStorage.getItem(CUSTOMIZE_STORAGE_KEY);
      if (!raw) return base;
      const parsed = JSON.parse(raw);
      if (!parsed || !Array.isArray(parsed.providers) || !parsed.providers.length) return base;
      const validColors = { ok: 1, accent: 1, amber: 1, violet: 1, danger: 1 };
      const liveById = {};
      base.forEach((p) => { liveById[p.id] = p; });
      const merged = [];
      const seen = {};
      parsed.providers.forEach((item) => {
        if (!item || typeof item.id !== "string" || !item.id || seen[item.id]) return;
        if (liveById[item.id]) {
          seen[item.id] = true;
          merged.push(Object.assign({}, liveById[item.id], {
            enabledOnOverview: item.enabledOnOverview !== false
          }));
        } else if (item.custom) {
          seen[item.id] = true;
          const pct5 = Math.max(0, Math.min(100, Number(item.win5h) || 0));
          const pct7 = Math.max(0, Math.min(100, Number(item.win7d) || pct5));
          merged.push({
            id: item.id,
            name: String(item.name || "Custom Provider").slice(0, 40),
            category: String(item.category || "Cloud").slice(0, 20),
            short: String(item.short || "Rolling").slice(0, 28),
            pace: PACE_MODES.includes(paceName(item.pace)) ? paceName(item.pace) : "Auto",
            win5h: pct5,
            expected5h: Math.max(0, Math.min(100, Number(item.expected5h) || 40)),
            win7d: pct7,
            expected7d: Math.max(0, Math.min(100, Number(item.expected7d) || 40)),
            remainingText: String(item.remainingText || "Ready").slice(0, 36),
            simpleNote: String(item.simpleNote || "Custom connected source").slice(0, 80),
            resetText: String(item.resetText || "Active").slice(0, 40),
            color: validColors[item.color] ? item.color : "ok",
            proOnly: false,
            custom: true,
            enabledOnOverview: item.enabledOnOverview !== false
          });
        }
      });
      base.forEach((p) => {
        if (!seen[p.id]) merged.push(p);
      });
      return merged;
    } catch (_) {
      return base;
    }
  }

  function applyOverviewBlockVisibility() {
    document.querySelectorAll("[data-overview-block]").forEach((el) => {
      const key = el.getAttribute("data-overview-block");
      if (Object.prototype.hasOwnProperty.call(state.overviewBlocks, key)) {
        el.classList.toggle("overview-block-hidden", !state.overviewBlocks[key]);
      }
    });
  }

