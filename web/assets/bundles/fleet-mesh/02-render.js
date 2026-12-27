  function render() {
    const mount = document.getElementById(MOUNT_ID);
    if (!mount) return;

    const card = document.createElement("div");
    card.className = "fwm-card";

    // Header
    const head = document.createElement("div");
    head.className = "fwm-head";

    const headLeft = document.createElement("div");
    headLeft.className = "fwm-head-left";

    const title = document.createElement("span");
    title.className = "fwm-title";
    title.textContent = "Fleet Mesh Sharing";

    const summaryPill = document.createElement("span");
    const enabledCount = countEnabledDefaults();
    const overrideCount = countPeerOverrides();
    summaryPill.className = "tag mono " + (state.error ? "warn" : "ok");
    if (!state.confirmed || state.error) {
      summaryPill.textContent = state.error || "Checking sharing settings…";
    } else {
      const baseText = enabledCount + "/" + CAPABILITIES.length + " defaults ON";
      summaryPill.textContent = overrideCount > 0
        ? (baseText + " · " + overrideCount + " overrides")
        : baseText;
    }

    headLeft.append(title, summaryPill);

    const actions = document.createElement("div");
    actions.className = "fwm-actions";

    if (state.fallbackMode) {
      const fbTag = document.createElement("span");
      fbTag.className = "tag mono";
      fbTag.textContent = "Fallback";
      fbTag.title = "/v1/fleet/peers returned 404; using /v1/tailscale/status + /v1/toggles";
      actions.appendChild(fbTag);
    }

    const refreshBtn = document.createElement("button");
    refreshBtn.type = "button";
    refreshBtn.className = "fwm-btn";
    refreshBtn.textContent = state.loading ? "Refreshing…" : "Refresh";
    refreshBtn.disabled = state.loading;
    refreshBtn.addEventListener("click", refreshMesh);
    actions.appendChild(refreshBtn);

    head.append(headLeft, actions);
    card.appendChild(head);
    if (!state.confirmed) { mount.replaceChildren(card); return; }

    // Matrix
    const matrix = document.createElement("div");
    matrix.className = "fwm-matrix";

    // Column Header Row
    const colHead = document.createElement("div");
    colHead.className = "fwm-row is-head";
    const leftHead = document.createElement("div");
    leftHead.className = "fwm-col-label is-left";
    leftHead.textContent = "Peer / Scope";
    colHead.appendChild(leftHead);
    CAPABILITIES.forEach((cap) => {
      const col = document.createElement("div");
      col.className = "fwm-col-label";
      col.textContent = cap.label;
      colHead.appendChild(col);
    });
    matrix.appendChild(colHead);

    // Global Defaults Row
    const globalRow = document.createElement("div");
    globalRow.className = "fwm-row is-global";
    const globalMeta = document.createElement("div");
    globalMeta.className = "fwm-peer-meta";
    const globalName = document.createElement("div");
    globalName.className = "fwm-peer-name";
    globalName.textContent = "All Peers (Default)";
    const globalSub = document.createElement("div");
    globalSub.className = "fwm-note";
    globalSub.textContent = "Applies unless a machine overrides";
    globalMeta.append(globalName, globalSub);
    globalRow.appendChild(globalMeta);

    CAPABILITIES.forEach((cap) => {
      const cell = document.createElement("div");
      cell.className = "fwm-cell";
      const sw = createToggleSwitch(
        Boolean(state.sharing[cap.key]),
        "Toggle global default for " + cap.label,
        () => toggleGlobalCapability(cap.key)
      );
      cell.appendChild(sw);
      globalRow.appendChild(cell);
    });
    matrix.appendChild(globalRow);

    // Per-Machine Peer Rows
    if (state.peers.length === 0) {
      const emptyNote = document.createElement("div");
      emptyNote.className = "fwm-note";
      emptyNote.textContent = state.loading
        ? "Loading Tailscale fleet peers…"
        : "No Tailscale peers reported yet.";
      matrix.appendChild(emptyNote);
    } else {
      state.peers.forEach((peer) => {
        const row = document.createElement("div");
        row.className = "fwm-row";

        const peerKey = normalizePeerKey(peer);
        const hostLabel = String(peer.host || peer.dns_name || peer.node_id || "unknown-peer");

        const meta = document.createElement("div");
        meta.className = "fwm-peer-meta";

        const top = document.createElement("div");
        top.className = "fwm-peer-top";

        const led = document.createElement("span");
        led.className = "fwm-led" + (peer.online ? " is-online" : "");
        led.title = peer.online ? "Online" : "Offline";

        const nameEl = document.createElement("span");
        nameEl.className = "fwm-peer-name";
        nameEl.textContent = hostLabel;
        if (peer.dns_name) {
          nameEl.title = String(peer.dns_name);
        }
        top.append(led, nameEl);

        const badges = document.createElement("div");
        badges.className = "fwm-badges";

        if (peer.is_self) {
          const selfPill = document.createElement("span");
          selfPill.className = "fwm-pill mono is-self";
          selfPill.textContent = "self";
          badges.appendChild(selfPill);
        }
        if (peer.os) {
          const osPill = document.createElement("span");
          osPill.className = "fwm-pill mono";
          osPill.textContent = String(peer.os);
          badges.appendChild(osPill);
        }
        const cgnatIp = extractCgnatIp(peer);
        if (cgnatIp) {
          const ipPill = document.createElement("span");
          ipPill.className = "fwm-pill mono";
          ipPill.textContent = cgnatIp;
          badges.appendChild(ipPill);
        }

        const llmBadges = extractLocalLlmBadges(peer);
        llmBadges.forEach((b) => {
          const llmPill = document.createElement("span");
          llmPill.className = "fwm-pill mono " + (b.available ? "is-llm" : "is-llm-off");
          llmPill.textContent = b.label;
          badges.appendChild(llmPill);
        });

        meta.append(top, badges);
        row.appendChild(meta);

        CAPABILITIES.forEach((cap) => {
          const cell = document.createElement("div");
          cell.className = "fwm-cell";

          const overrideVal = getPeerOverride(peerKey, cap.key);
          const isOverride = typeof overrideVal === "boolean";
          const effectiveVal = isOverride ? overrideVal : Boolean(state.sharing[cap.key]);

          const wrap = document.createElement("div");
          wrap.className = "fwm-switch-wrap" + (isOverride ? " is-override" : "");
          if (isOverride) {
            wrap.title = "Custom override (double-click or click reset to inherit)";
            wrap.addEventListener("dblclick", () => resetPeerCapability(peerKey, cap.key));
          }

          const sw = createToggleSwitch(
            effectiveVal,
            "Toggle " + cap.label + " for " + hostLabel,
            () => togglePeerCapability(peerKey, cap.key)
          );
          wrap.appendChild(sw);
          cell.appendChild(wrap);

          if (isOverride) {
            const resetBtn = document.createElement("button");
            resetBtn.type = "button";
            resetBtn.className = "fwm-reset mono";
            resetBtn.textContent = "reset";
            resetBtn.disabled = state.saving;
            resetBtn.setAttribute("aria-label", "Reset " + cap.label + " override for " + hostLabel);
            resetBtn.addEventListener("click", () => resetPeerCapability(peerKey, cap.key));
            cell.appendChild(resetBtn);
          }

          row.appendChild(cell);
        });

        matrix.appendChild(row);
      });
    }

    card.appendChild(matrix);
    mount.replaceChildren(card);
  }

  function init() {
    const detailsEl = document.getElementById(DETAILS_ID);
    if (detailsEl) {
      detailsEl.addEventListener("toggle", () => {
        if (detailsEl.open) {
          refreshMesh();
        }
      });
    }
    render();
    refreshMesh();
    fwVisibleInterval(() => {
      if (!document.hidden) refreshMesh(true);
    }, POLL_INTERVAL_MS, 60000);
  }

  init();
})();
