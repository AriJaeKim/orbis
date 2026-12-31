  function renderLiveTailscaleStatus(statusData) {
    const summaryTag = $("settingsTailscaleSummaryTag");
    const liveTag = $("settingsTailscaleLiveStatus");
    const hostEl = $("settingsTailscaleLiveHost");
    const portsEl = $("settingsTailscaleServePorts");
    if (!statusData || statusData.available !== true) {
      const reason = (statusData && statusData._error) ? String(statusData._error) : "Unavailable";
      if (summaryTag) {
        summaryTag.textContent = reason;
        summaryTag.className = "tag mono warn";
      }
      if (liveTag) {
        liveTag.textContent = reason;
        liveTag.className = "tag mono warn";
      }
      if (hostEl) {
        hostEl.textContent = "Tailscale telemetry unavailable (fail-closed; counts not coerced to 0).";
      }
      if (portsEl) {
        portsEl.innerHTML = "";
      }
      return;
    }

    const field = $("settingsTailscaleHostsInput");
    if (field && !field.value.trim() && document.activeElement !== field && !state.proEnv.tailscale.hosts && !state.proEnv.tailscale.hostsCleared) {
      field.value = cleanTailnetHosts(statusData.self_dns_name || statusData.self_host).replace(/\.$/, "");
      window.fwUx5Engine?.prefillHost(field.value);
    }
    const backendState = statusData.backend_state ? String(statusData.backend_state) : "Unknown";
    const hasPeerCounts = typeof statusData.online_peers === "number" && typeof statusData.total_peers === "number";
    const peersLabel = hasPeerCounts
      ? (statusData.online_peers + "/" + statusData.total_peers + " peers")
      : "peers unknown";
    const servePorts = Array.isArray(statusData.serve_ports) ? statusData.serve_ports : null;
    const portsLabel = servePorts !== null
      ? (servePorts.length + (servePorts.length === 1 ? " port" : " ports"))
      : "ports unknown";
    const badgeText = backendState + " · " + peersLabel + " · " + portsLabel;
    const tagTone = backendState === "Running" ? "ok" : "warn";

    if (summaryTag) {
      summaryTag.textContent = badgeText;
      summaryTag.className = "tag mono " + tagTone;
    }
    if (liveTag) {
      liveTag.textContent = backendState;
      liveTag.className = "tag mono " + tagTone;
    }
    if (hostEl) {
      const hostParts = [];
      if (statusData.self_host) hostParts.push(String(statusData.self_host));
      if (statusData.self_dns_name) hostParts.push(String(statusData.self_dns_name));
      hostParts.push(peersLabel);
      hostEl.textContent = hostParts.join(" · ");
    }
    if (portsEl) {
      portsEl.innerHTML = "";
      if (servePorts && servePorts.length > 0) {
        servePorts.forEach((entry) => {
          const pill = document.createElement("span");
          pill.className = "tag mono";
          pill.textContent = String(entry);
          portsEl.appendChild(pill);
        });
      } else if (servePorts !== null) {
        const emptyPill = document.createElement("span");
        emptyPill.className = "tag mono";
        emptyPill.textContent = "No active Serve ports";
        portsEl.appendChild(emptyPill);
      }
    }
  }

  async function fetchLiveTailscaleStatus() {
    if (liveTailscaleInFlight) return;
    liveTailscaleInFlight = true;
    try {
      const res = await fetch("/v1/tailscale/status", buildAuxFetchInit());
      if (res.status === HTTP_STATUS_UNAUTHORIZED) {
        liveTailscaleStatus = { available: false, _error: "Auth required" };
        renderLiveTailscaleStatus(liveTailscaleStatus);
        return;
      }
      if (!res.ok) {
        liveTailscaleStatus = { available: false, _error: "HTTP " + res.status };
        renderLiveTailscaleStatus(liveTailscaleStatus);
        return;
      }
      const data = await res.json();
      liveTailscaleStatus = (data && typeof data === "object") ? data : { available: false, _error: "Invalid JSON" };
      if (liveTailscaleStatus.available === true && liveData) {
        saveLiveSnapshotCache(liveData, liveTailscaleStatus);
      }
      renderLiveTailscaleStatus(liveTailscaleStatus);
    } catch (_) {
      if (!liveTailscaleStatus || liveTailscaleStatus.available !== true) {
        liveTailscaleStatus = { available: false, _error: "Reconnecting" };
        renderLiveTailscaleStatus(liveTailscaleStatus);
      }
    } finally {
      liveTailscaleInFlight = false;
    }
  }

  function renderLiveRegressionSummary(summaryData) {
    const led = $("regressionReceiptsLed");
    const minSummary = $("regressionReceiptsMinSummary");
    const tag = $("regressionReceiptsSummaryTag");
    const meta = $("regressionReceiptsMeta");
    const pills = $("regressionReceiptsPills");
    if (!tag && !pills) return;

    if (!summaryData || summaryData.available !== true || summaryData.ok !== true) {
      const reason = (summaryData && summaryData._error) ? String(summaryData._error) : "Unavailable";
      if (led) led.className = "led warn";
      if (tag) {
        tag.textContent = reason;
        tag.className = "tag mono warn";
      }
      if (minSummary) minSummary.textContent = reason;
      if (meta) meta.textContent = "Regression gate receipts unavailable (fail-closed; counts not coerced to 0).";
      if (pills) {
        pills.innerHTML = "";
        const note = document.createElement("span");
        note.className = "tag mono";
        note.textContent = "No live receipt data";
        pills.appendChild(note);
      }
      return;
    }

    const counts = (summaryData.counts && typeof summaryData.counts === "object") ? summaryData.counts : null;
    const passed = (counts && typeof counts.passed === "number") ? counts.passed : null;
    const failed = (counts && typeof counts.failed === "number") ? counts.failed : null;
    const total = (counts && typeof counts.total === "number") ? counts.total : null;
    const corrupt = (counts && typeof counts.skipped_corrupt === "number") ? counts.skipped_corrupt : null;

    const passStr = passed !== null ? String(passed) : "—";
    const failStr = failed !== null ? String(failed) : "—";
    const totalStr = total !== null ? String(total) : "—";
    const summaryText = passStr + " pass · " + failStr + " fail · " + totalStr + " total";
    const isHealthy = failed === 0 && passed !== null && passed > 0;
    const hasFailures = failed !== null && failed > 0;
    const toneClass = hasFailures ? "warn" : (isHealthy ? "ok" : "");

    if (led) led.className = "led" + (toneClass ? (" " + toneClass) : "");
    if (tag) {
      tag.textContent = summaryText;
      tag.className = "tag mono" + (toneClass ? (" " + toneClass) : "");
    }
    if (minSummary) minSummary.textContent = summaryText;
    if (meta) {
      const metaParts = [
        "Passed: " + passStr,
        "Failed: " + failStr,
        "Total: " + totalStr
      ];
      if (corrupt !== null && corrupt > 0) {
        metaParts.push("Skipped corrupt: " + corrupt);
      }
      const lanes = (summaryData.lanes && typeof summaryData.lanes === "object" && !Array.isArray(summaryData.lanes)) ? summaryData.lanes : {};
      Object.keys(lanes).sort().forEach((lane) => {
        const row = lanes[lane] || {};
        const lanePassed = typeof row.passed === "number" ? row.passed : "—";
        const laneFailed = typeof row.failed === "number" ? row.failed : "—";
        metaParts.push(lane + ": " + lanePassed + " pass / " + laneFailed + " fail");
      });
      metaParts.push("Showing latest " + REGRESSION_RECEIPT_DISPLAY_CAP + " receipts");
      meta.textContent = metaParts.join(" · ");
    }

    if (pills) {
      pills.innerHTML = "";
      const receipts = Array.isArray(summaryData.receipts)
        ? summaryData.receipts.slice(0, REGRESSION_RECEIPT_DISPLAY_CAP)
        : [];
      if (receipts.length === 0) {
        const empty = document.createElement("span");
        empty.className = "tag mono";
        empty.textContent = "No gate receipts recorded";
        pills.appendChild(empty);
        return;
      }
      receipts.forEach((rec) => {
        const pill = document.createElement("span");
        const status = rec && rec.status ? String(rec.status).toLowerCase() : "unknown";
        const pillTone = status === "passed" ? "ok" : (status === "failed" ? "warn" : "");
        const icon = status === "passed" ? "✓ " : (status === "failed" ? "✕ " : "• ");
        const fileName = rec && rec.file ? String(rec.file) : "";
        const prMatch = /^pr(\d+)-/i.exec(fileName);
        const prLabel = prMatch ? ("PR #" + prMatch[1] + " · ") : "";
        const headFull = rec && rec.head ? String(rec.head) : "";
        const headShort = headFull ? headFull.slice(0, REGRESSION_HEAD_SHORT_LEN) : "unknown";
        const lane = rec && rec.core_lane ? String(rec.core_lane) : "unknown";
        pill.className = "tag mono" + (pillTone ? (" " + pillTone) : "");
        pill.textContent = icon + prLabel + headShort + " · " + lane;
        const coreSuite = rec && rec.suites && rec.suites.core ? rec.suites.core : null;
        const suiteInfo = coreSuite
          ? (" | ran=" + coreSuite.ran + " fail=" + coreSuite.failed + " skip=" + coreSuite.skipped)
          : "";
        pill.title = (fileName || "receipt") + " | status=" + status + " | head=" + (headFull || "unknown") + " | lane=" + lane + suiteInfo;
        pills.appendChild(pill);
      });
    }
  }

  async function fetchLiveRegressionSummary() {
    if (liveRegressionInFlight) return;
    liveRegressionInFlight = true;
    try {
      const res = await fetch("/v1/regression/summary", buildAuxFetchInit());
      if (res.status === HTTP_STATUS_UNAUTHORIZED) {
        liveRegressionSummary = { available: false, ok: false, _error: "Auth required" };
        renderLiveRegressionSummary(liveRegressionSummary);
        return;
      }
      if (!res.ok) {
        liveRegressionSummary = { available: false, ok: false, _error: "HTTP " + res.status };
        renderLiveRegressionSummary(liveRegressionSummary);
        return;
      }
      const data = await res.json();
      liveRegressionSummary = (data && typeof data === "object") ? data : { available: false, ok: false, _error: "Invalid JSON" };
      renderLiveRegressionSummary(liveRegressionSummary);
    } catch (_) {
      liveRegressionSummary = { available: false, ok: false, _error: "Unavailable" };
      renderLiveRegressionSummary(liveRegressionSummary);
    } finally {
      liveRegressionInFlight = false;
    }
  }

  /* ──────────────────────────────────────────────────────────
     BOOT (PERSONAL LIVE: 100% /v1/live + 5s POLL + PINCH-ZOOM)
     ────────────────────────────────────────────────────────── */
  function wireLiveExtras() {
    if ($("fwStatusRefresh")) {
      $("fwStatusRefresh").addEventListener("click", () => {
        fetchLive(true);
        fetchLiveTailscaleStatus();
        fetchLiveRegressionSummary();
      });
    }
    initPromptConsoleUi();
    if ($("swimlaneZoomInBtn")) {
      $("swimlaneZoomInBtn").addEventListener("click", () => applySwimlaneZoom(swimlaneZoom + 0.3));
    }
    if ($("swimlaneZoomOutBtn")) {
      $("swimlaneZoomOutBtn").addEventListener("click", () => applySwimlaneZoom(swimlaneZoom - 0.3));
    }
    if ($("swimlaneZoomResetBtn")) {
      $("swimlaneZoomResetBtn").addEventListener("click", () => applySwimlaneZoom(1.0));
    }
    document.querySelectorAll("[data-swimlane-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const mode = btn.getAttribute("data-swimlane-mode");
        setSwimlaneGroupMode(mode);
      });
    });
    const sc = $("liveSwimlaneScroll");
    if (sc) {
      sc.addEventListener("touchstart", (ev) => {
        if (ev.touches && ev.touches.length === 2) {
          const dx = ev.touches[0].clientX - ev.touches[1].clientX;
          const dy = ev.touches[0].clientY - ev.touches[1].clientY;
          pinchStartDist = Math.hypot(dx, dy) || 1;
          pinchStartZoom = swimlaneZoom;
        }
      }, { passive: true });
      sc.addEventListener("touchmove", (ev) => {
        if (ev.touches && ev.touches.length === 2 && pinchStartDist > 0) {
          const dx = ev.touches[0].clientX - ev.touches[1].clientX;
          const dy = ev.touches[0].clientY - ev.touches[1].clientY;
          const dist = Math.hypot(dx, dy);
          if (dist > 0) {
            ev.preventDefault();
            applySwimlaneZoom(pinchStartZoom * (dist / pinchStartDist));
          }
        }
      }, { passive: false });
      sc.addEventListener("touchend", () => { pinchStartDist = 0; }, { passive: true });
      sc.addEventListener("wheel", (ev) => {
        if (ev.ctrlKey || ev.metaKey) {
          ev.preventDefault();
          applySwimlaneZoom(swimlaneZoom + (ev.deltaY < 0 ? 0.18 : -0.18));
        }
      }, { passive: false });
    }
  }


  /* ──────────────────────────────────────────────────────────
     PASS #13: CALM ORBIS DENSITY, PLAIN-ENGLISH LABELS,
     TAPPABLE ? TOOLTIPS, QUICK GLOSSARY & LIVE DEFAULT FLEET HUB
     ────────────────────────────────────────────────────────── */
  const FW_GLOSSARY_TIPS = {
    orbis: {
      title: "Orbis · Live Map",
      body: "An interactive map of your connected devices, safety checks, and AI providers. Calm mode hides noisy idle labels for an at-a-glance view; tap any node to inspect its full details."
    },
    gate: {
      title: "Quality Checks (Gate)",
      body: "Automated Auto-Tests and safety checks that verify every AI edit before it is ready to approve or merge."
    },
    waveMatrix: {
      title: "Parallel Tasks (Wave Matrix)",
      body: "Shows which AI tasks can safely run at the same time in parallel waves versus which tasks should wait in sequence."
    },
    reviews: {
      title: "Pending Reviews (Open PRs)",
      body: "Finished AI changes waiting for your review or inspection, with live Auto-Test status attached."
    },
    liveQuota: {
      title: "How to Use Providers",
      body: "1) Press & hold any provider card to view live work, " +
        "turn on Always Active (auto-picks a project), or launch a task. " +
        "2) Use each card's pace dropdown to control burn rate. " +
        "3) Tap Customize to reorder, toggle, or add providers. " +
        "Missing readings always show Unknown — never guessed as 0%."
    },
    liveConsole: {
      title: "Live Execution Console",
      body: "Streams active subagents, reasoning steps, and real-time progress events right below your prompt box whenever you send a goal."
    },
    agentBrain: {
      title: "Agent Brain (Orchestrator)",
      body: "The coordinator that picks the best AI model, routes tasks across your devices, and enforces safety guardrails."
    },
    devices: {
      title: "Devices, Agents & Reviews",
      body: "Your live at-a-glance command center: monitor connected tailnet devices, running AI sessions, and open reviews in one calm card."
    }
  };

  let activeTipTrigger = null;

  const DEFAULT_VISIBLE_DEVICES = 4;
  const hubMarkup = new WeakMap();
  function updateHubList(host, markup) {
    if (host.firstChild && hubMarkup.get(host) === markup) return;
    host.innerHTML = markup;
    hubMarkup.set(host, markup);
  }
