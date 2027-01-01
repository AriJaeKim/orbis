  const HOME_ACTIVE_DELEGATE_STATES = new Set(["starting", "queued", "running", "working", "pending", "in_progress"]);
  const HOME_TERMINAL_DELEGATE_STATES = new Set(["completed", "blocked", "no_change", "failed", "cancelled", "continued"]);
  function fwHomeCount(v) { return Array.isArray(v) ? v.length : (Number.isInteger(v) && v >= 0 ? v : null); }
  function fwHomeActiveDelegates(value) {
    if (!Array.isArray(value)) return typeof value === "number" && Number.isFinite(value) ? value : null;
    let count = 0;
    for (const entry of value) {
      const raw = entry && typeof entry === "object" ? (entry.state ?? entry.status) : null;
      const st = typeof raw === "string" ? raw.trim().toLowerCase() : "";
      if (HOME_ACTIVE_DELEGATE_STATES.has(st)) count += 1;
      else if (!HOME_TERMINAL_DELEGATE_STATES.has(st)) return null;
    }
    return count;
  }
  function fwHomePct(v) { return typeof v === "number" && Number.isFinite(v) ? Math.round(v * 10) / 10 : null; }
  function fwHomeReset(iso, leftS) {
    if (leftS != null && Number.isFinite(Number(leftS))) return "Resets in " + fmtDurShort(Math.max(0, Math.round(Number(leftS))));
    const ms = iso ? Date.parse(iso) : NaN;
    if (!Number.isFinite(ms)) return "Reset unknown";
    const diff = Math.max(0, Math.round((ms - Date.now()) / 1000));
    return diff > 0 ? "Resets in " + fmtDurShort(diff) : "Resetting now";
  }
  function fwHomePace(row, globalLevel) {
    if (!row || !row.ok) return { label: "Unknown", tone: "unknown" };
    const lv = String(row.level || globalLevel || "").toUpperCase();
    const s = fwHomePct(row.session_pct), w = fwHomePct(row.weekly_pct), exp = fwHomePct(row.weekly_elapsed_pct);
    if (lv === "STOP" || (s != null && s >= 95)) return { label: "STOP", tone: "danger" };
    if (lv === "WARN" || lv === "SLOW" || (s != null && s >= 80) || (w != null && exp != null && w - exp >= 5)) return { label: "SLOW", tone: "warn" };
    return s != null || w != null ? { label: "ON PACE", tone: "ok" } : { label: "Unknown", tone: "unknown" };
  }
  function fwHomeCockpitModel(live, aux, connected) {
    const liveAux = connected && aux && typeof aux === "object" ? aux : null;
    const liveColabRt = connected ? window.__fwColabRuntime || null : null;
    const provs = connected && live && live.providers ? live.providers : {};
    const providers = [["claude", "Claude"], ["codex", "Codex"], ["gemini", "Gemini"]].map(([id, label]) => {
      const row = provs[id] && typeof provs[id] === "object" ? provs[id] : null, ok = Boolean(connected && row && row.ok);
      const sPct = ok ? fwHomePct(row.session_pct) : null, wPct = ok ? fwHomePct(row.weekly_pct) : null;
      const hasAny = sPct != null || wPct != null, pace = fwHomePace(row, id === "claude" ? provs.level : null);
      const valText = !ok || !hasAny ? "Unknown" : [sPct != null ? "5h " + sPct + "%" : null, wPct != null ? "7d " + wPct + "%" : null].filter(Boolean).join(" · ");
      const resetText = ok ? fwHomeReset(row.session_resets_at || row.weekly_resets_at, row.session_left_s ?? row.weekly_left_s) : "Unavailable";
      return { id, label, ok: ok && hasAny, primaryPct: sPct ?? wPct, valText, pace: pace.label, tone: pace.tone, resetText };
    });
    const hw = connected && live && live.hardware ? live.hardware : {};
    const ramPct = hw.ram && Number.isFinite(Number(hw.ram.used_pct)) ? fwHomePct(Number(hw.ram.used_pct)) : null;
    const cpuPct = hw.cpu_pct != null && Number.isFinite(Number(hw.cpu_pct)) ? fwHomePct(Number(hw.cpu_pct)) : null;
    const pData = liveAux && liveAux.peers, peerList = pData && Array.isArray(pData.peers) ? pData.peers : null;
    const peersOnline = peerList ? peerList.filter((p) => p && p.status === "online").length : null;
    const syncRaw = pData && pData.config_sync && typeof pData.config_sync.status === "string" ? pData.config_sync.status : null;
    const syncMap = { in_sync: "In sync", fallback_active: "Fallback", stale: "Stale", unconfigured: "Not set up", offline: "Offline", refused: "Refused" };
    const tailNodes = connected && live && live.fleet && Array.isArray(live.fleet.nodes) ? live.fleet.nodes : null;
    const tailOnline = tailNodes ? tailNodes.filter((n) => n && n.online).length : null;
    const peersText = peerList ? peersOnline + "/" + peerList.length + " linked" : (tailNodes ? tailOnline + "/" + tailNodes.length + " tailnet" : "Unavailable");
    const hostTone = (ramPct != null && ramPct >= 90) || (cpuPct != null && cpuPct >= 95) ? "danger"
      : (ramPct != null && ramPct >= 80) || (cpuPct != null && cpuPct >= 85) ? "warn" : (ramPct != null || cpuPct != null ? "ok" : "unknown");
    const gq = connected && live && live.gate_queue && typeof live.gate_queue === "object" ? live.gate_queue : null;
    const gqAvail = Boolean(gq && gq.available !== false && (Array.isArray(gq.running) || Array.isArray(gq.queued)));
    const gateRun = gqAvail ? (Array.isArray(gq.running) ? gq.running.length : 0) : null;
    const gateQ = gqAvail ? (Array.isArray(gq.queued) ? gq.queued.length : 0) : null;
    const activePrompts = connected && live ? fwHomeCount(live.active_prompts) : null;
    const liveDelRaw = connected && live && live.delegates != null ? live.delegates : null, auxDelObj = liveAux && liveAux.delegates;
    const auxDelRaw = auxDelObj != null ? (Array.isArray(auxDelObj.delegates) ? auxDelObj.delegates : auxDelObj) : null;
    const delegates = liveDelRaw != null ? fwHomeActiveDelegates(liveDelRaw) : (auxDelRaw != null ? fwHomeActiveDelegates(auxDelRaw) : null);
    const appData = liveAux && liveAux.approvals && typeof liveAux.approvals === "object" ? liveAux.approvals : null;
    const reqs = appData && Array.isArray(appData.requests) ? appData.requests : null;
    const baseApprovals = reqs ? reqs.filter((r) => r && r.state === "waiting_for_input").length : null;
    const secretsList = connected && typeof window.__fwGetPendingSecrets === "function"
      ? window.__fwGetPendingSecrets() : (appData && Array.isArray(appData.secrets) ? appData.secrets : null);
    const secretsCount = Array.isArray(secretsList) ? secretsList.length : null;
    const t3Sec = appData && appData.t3 && typeof appData.t3 === "object" ? appData.t3 : null;
    const t3Unknown = Boolean(t3Sec && t3Sec.status !== "ok");
    const t3Count = t3Sec && t3Sec.status === "ok" && Array.isArray(t3Sec.items) ? t3Sec.items.length : null;
    const hasAppSrc = baseApprovals != null || secretsCount != null || t3Count != null;
    const approvals = t3Unknown || !hasAppSrc ? null : (baseApprovals || 0) + (secretsCount || 0) + (t3Count || 0);
    const prSnap = connected && live && live.open_prs && typeof live.open_prs === "object" ? live.open_prs : null;
    const prOk = Boolean(prSnap && prSnap.ok === true && Array.isArray(prSnap.items)), prView = prOk ? openPrView(prSnap) : null;
    const prConflicts = prOk ? prView.conflicts.length : null, prDrafts = prOk ? prView.recent.filter((p) => p && p.isDraft).length : null;
    const colabRt = (liveAux && liveAux.colab) || liveColabRt || null;
    const colabSt = colabRt && typeof colabRt.status === "string" ? colabRt.status.trim().toLowerCase() : "";
    const colabEntry = { running: ["Running", "ok"], starting: ["Starting", "warn"], stopping: ["Stopping", "warn"], stopped: ["Stopped", "unknown"], idle: ["Idle", "unknown"] }[colabSt];
    const colabTier = colabRt && colabRt.gpu_tier ? " · " + String(colabRt.gpu_tier).toUpperCase() : "";
    const llm = liveAux && liveAux.localLlm && typeof liveAux.localLlm === "object" ? liveAux.localLlm : null;
    const llmSt = llm && typeof llm.status === "string" ? llm.status.trim().toLowerCase() : "";
    const llmEntry = { running: ["Running", "ok"], starting: ["Starting", "warn"], stopped: ["Stopped", "unknown"] }[llmSt];
    const doc = liveAux && liveAux.doctor && typeof liveAux.doctor === "object" ? liveAux.doctor : null;
    const docLevels = doc ? ["memory", "disk"].map((k) => doc[k] && doc[k].level).filter(Boolean) : [];
    const docTone = docLevels.includes("critical") ? "danger" : docLevels.includes("warning") ? "warn" : (doc ? "ok" : "unknown");
    return {
      providers,
      fleet: {
        ramText: ramPct != null ? ramPct + "%" + (hw.ram.used_gb != null && hw.ram.total_gb != null ? " (" + hw.ram.used_gb + "/" + hw.ram.total_gb + "G)" : "") : "Unknown",
        cpuText: cpuPct != null ? cpuPct + "%" : "Unknown", peersText, syncText: syncRaw ? (syncMap[syncRaw] || syncRaw) : "Unknown", tone: hostTone,
        peersTone: peerList ? (peersOnline > 0 ? "ok" : "unknown") : (tailNodes ? (tailOnline > 0 ? "ok" : "unknown") : "unknown"),
      },
      workers: {
        activePrompts, delegates, approvals, promptsText: activePrompts != null ? String(activePrompts) : "Unknown",
        delegatesText: delegates != null ? String(delegates) : "Unknown", approvalsText: approvals != null ? String(approvals) : "Unknown",
      },
      prsGate: {
        prText: prOk ? prView.label + " open" : "Unavailable", prSub: prOk ? prConflicts + " conflicts · " + prDrafts + " drafts" : "PR telemetry unavailable",
        prTone: !prOk ? "unknown" : (prConflicts > 0 ? "danger" : "ok"), gateText: gqAvail ? gateRun + " running · " + gateQ + " queued" : "Unavailable",
        gateSub: gqAvail && gq.counts && typeof gq.counts.passed === "number" ? gq.counts.passed + " passed" : (gqAvail ? "Queue reachable" : "CORE gate unavailable"),
        gateTone: !gqAvail ? "unknown" : (gateRun > 0 ? "accent" : (gateQ > 0 ? "warn" : "ok")),
      },
      compute: {
        colabText: colabEntry ? (colabEntry[0] + (colabSt === "running" ? colabTier : "")) : "Unavailable", colabTone: colabEntry ? colabEntry[1] : "unknown",
        llmText: llmEntry ? (llmEntry[0] + (llm.model_name ? " · " + llm.model_name : "")) : "Unavailable", llmTone: llmEntry ? llmEntry[1] : "unknown",
        docText: docTone === "danger" ? "Critical pressure" : docTone === "warn" ? "Pressure warning" : (doc ? "Ready" : "Unavailable"), docTone,
      },
    };
  }
  function fwHomeEl(tag, cls, text) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text != null) el.textContent = String(text);
    return el;
  }
  function fwHomeIcon(d) {
    const ns = "http://www.w3.org/2000/svg", svg = document.createElementNS(ns, "svg"), p = document.createElementNS(ns, "path");
    const attrs = { viewBox: "0 0 24 24", width: "16", height: "16", fill: "none", stroke: "currentColor", "stroke-width": "1.8", "stroke-linecap": "round", "stroke-linejoin": "round" };
    Object.entries(attrs).forEach(([k, v]) => svg.setAttribute(k, v));
    svg.setAttribute("aria-hidden", "true"); p.setAttribute("d", d); svg.appendChild(p); return svg;
  }
  function fwHomeBadge(text, tone) { return fwHomeEl("span", "fw-hc-badge mono is-" + (tone || "unknown"), text); }
  function fwHomeRow(label, value, tone) {
    const row = fwHomeEl("div", "fw-hc-kv");
    row.append(fwHomeEl("span", "fw-hc-k", label), fwHomeEl("span", "fw-hc-v mono is-" + (tone || "neutral"), value));
    return row;
  }
  function fwHomeCard(title, sub, bodyNodes) {
    const card = fwHomeEl("article", "panel fw-hc-card"), head = fwHomeEl("div", "fw-hc-card-head");
    head.append(fwHomeEl("h2", "fw-hc-card-title", title));
    if (sub) head.append(fwHomeEl("span", "fw-hc-card-sub mono", sub));
    card.append(head, ...bodyNodes); return card;
  }
  const homeCockpitFingerprints = new WeakMap();
  function renderHomeCockpit(data) {
    const root = $("homeCockpit");
    if (!root || state.tab !== "home") return;
    const connected = Boolean(data && !liveFetchErr && !liveUsingCachedSnapshot && !fwDemoActive());
    const model = fwHomeCockpitModel(data, connected ? homeAuxState : null, connected), updated = $("homeCockpitUpdated");
    if (updated) {
      updated.textContent = fwDemoActive() ? "Demo mode" : liveFetchErr ? "Offline · retry pending"
        : (connected && data.generated_at ? "Updated " + fmtClockShort(data.generated_at) : "Waiting for live data");
    }
    // The model includes the quick-access approval count. Keep the timestamp outside this check.
    const fingerprint = JSON.stringify(model);
    if (homeCockpitFingerprints.get(root) === fingerprint) return;
    const quickSec = fwHomeEl("section", "fw-hc-section"), quickGrid = fwHomeEl("div", "fw-hc-quick-grid");
    quickSec.setAttribute("aria-label", "Quick access");
    const quickItems = typeof HOME_QUICK_ACCESS !== "undefined" && Array.isArray(HOME_QUICK_ACCESS) ? HOME_QUICK_ACCESS : [];
    const navHome = typeof navigateHomeTarget === "function" ? navigateHomeTarget : () => false;
    quickItems.forEach((item) => {
      const btn = fwHomeEl("button", "fw-hc-quick-btn"), ico = fwHomeEl("span", "fw-hc-quick-ico"), copy = fwHomeEl("span", "fw-hc-quick-copy");
      btn.type = "button"; btn.setAttribute("data-home-nav", item.id); ico.appendChild(fwHomeIcon(item.icon));
      copy.append(fwHomeEl("span", "fw-hc-quick-label", item.label), fwHomeEl("span", "fw-hc-quick-desc", item.desc));
      btn.append(ico, copy);
      if (item.id === "approvals" && model.workers.approvals > 0) btn.appendChild(fwHomeBadge(String(model.workers.approvals), "warn"));
      btn.addEventListener("click", () => navHome(item.id)); quickGrid.appendChild(btn);
    });
    quickSec.append(fwHomeEl("h2", "fw-hc-section-title", "Quick access"), quickGrid);
    const provBody = model.providers.map((p) => {
      const wrap = fwHomeEl("div", "fw-hc-meter"), top = fwHomeEl("div", "fw-hc-meter-top");
      const track = fwHomeEl("div", "fw-hc-track"), fill = fwHomeEl("div", "fw-hc-fill is-" + p.tone), meta = fwHomeEl("div", "fw-hc-meter-meta mono");
      top.append(fwHomeEl("span", "fw-hc-meter-name", p.label), fwHomeBadge(p.pace, p.tone));
      fill.style.width = p.primaryPct != null ? Math.max(2, Math.min(100, p.primaryPct)) + "%" : "0%"; track.appendChild(fill);
      meta.append(fwHomeEl("span", "", p.valText), fwHomeEl("span", "", p.resetText)); wrap.append(top, track, meta); return wrap;
    });
    const pulseGrid = fwHomeEl("section", "fw-hc-pulse-grid"); pulseGrid.setAttribute("aria-label", "Operational pulse");
    pulseGrid.append(
      fwHomeCard("Provider meters", "5h / 7d", provBody),
      fwHomeCard("Fleet & peer sync", "Hosts", [
        fwHomeRow("Host RAM", model.fleet.ramText, model.fleet.tone), fwHomeRow("Host CPU", model.fleet.cpuText, model.fleet.tone),
        fwHomeRow("Peers", model.fleet.peersText, model.fleet.peersTone), fwHomeRow("Config sync", model.fleet.syncText, model.fleet.peersTone),
      ]),
      fwHomeCard("Workers & approvals", "Live", [
        fwHomeRow("Active prompts", model.workers.promptsText, model.workers.activePrompts > 0 ? "accent" : (model.workers.activePrompts === 0 ? "neutral" : "unknown")),
        fwHomeRow("Delegates", model.workers.delegatesText, model.workers.delegates > 0 ? "accent" : (model.workers.delegates === 0 ? "neutral" : "unknown")),
        fwHomeRow("Pending approvals", model.workers.approvalsText, model.workers.approvals > 0 ? "warn" : (model.workers.approvals === 0 ? "ok" : "unknown")),
      ]),
      fwHomeCard("PRs & CORE gate", "Queue", [
        fwHomeRow("Open PRs", model.prsGate.prText, model.prsGate.prTone), fwHomeRow("PR health", model.prsGate.prSub, model.prsGate.prTone),
        fwHomeRow("CORE gate", model.prsGate.gateText, model.prsGate.gateTone), fwHomeRow("Gate summary", model.prsGate.gateSub, model.prsGate.gateTone),
      ]),
      fwHomeCard("Colab & local LLM", "Compute", [
        fwHomeRow("Colab GPU", model.compute.colabText, model.compute.colabTone),
        fwHomeRow("Local LLM", model.compute.llmText, model.compute.llmTone), fwHomeRow("Host Doctor", model.compute.docText, model.compute.docTone),
      ]),
    );
    root.replaceChildren(quickSec, pulseGrid);
    homeCockpitFingerprints.set(root, fingerprint);
  }
