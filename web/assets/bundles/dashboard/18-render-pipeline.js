  function renderPipeline() {
    const workQueue = $("workCoreQueueList");
    const list = workQueue || $("pipelineLoopsList");
    const gq = liveData?.gate_queue || {};
    const gqAvail = Boolean(liveData?.gate_queue) && gq.available !== false;
    if (list) {
      list.innerHTML = "";
      if (!gqAvail && !state.loops.length) {
        list.innerHTML = '<div class="live-empty-note">CORE gate queue unavailable.</div>';
      } else if (state.loops.length === 0) {
        list.innerHTML = '<div class="live-empty-note">CORE gate queue is idle (0 running, 0 queued).</div>';
      } else {
        const CORE_BAR_MAX_PCT = 95;
        const CORE_BAR_MIN_PCT = 4;
        state.loops.forEach((loop) => {
          const cls = loop.state === "RUNNING" ? "accent" : (loop.state === "PASS" ? "ok" : (loop.state === "FAILED" ? "danger" : "amber"));
          const row = document.createElement("div");
          row.className = "list-row";
          const main = document.createElement("div");
          main.className = "list-row-main";
          const title = document.createElement("div");
          title.className = "list-row-title";
          const titleSpan = document.createElement("span");
          titleSpan.textContent = String(loop.name || "");
          title.appendChild(titleSpan);
          const sub = document.createElement("div");
          sub.className = "list-row-sub";
          const pctLabel = loop.state === "RUNNING" && typeof loop.progressPct === "number"
            ? (String(loop.pct || "") + " · ~" + loop.progressPct + "%")
            : String(loop.pct || "");
          sub.textContent = String(loop.worktree || "") + " · " + String(loop.model || "") + " · " + pctLabel;
          main.append(title, sub);
          if (loop.state === "RUNNING") {
            const pct = typeof loop.progressPct === "number"
              ? Math.max(CORE_BAR_MIN_PCT, Math.min(CORE_BAR_MAX_PCT, loop.progressPct))
              : CORE_BAR_MIN_PCT;
            const track = document.createElement("div");
            track.setAttribute("role", "progressbar");
            track.setAttribute("aria-label", String(loop.name || "CORE queue") + " progress");
            track.setAttribute("aria-valuemin", "0");
            track.setAttribute("aria-valuemax", "100");
            track.setAttribute("aria-valuenow", String(pct));
            track.style.cssText = "margin-top:6px;height:4px;border-radius:999px;background:rgba(255,255,255,0.08);overflow:hidden;width:100%;";
            const fill = document.createElement("div");
            fill.style.cssText = "height:100%;border-radius:999px;background:var(--accent,#5aa9ff);transition:none;width:" + pct + "%;";
            track.appendChild(fill);
            main.appendChild(track);
          }
          const tag = document.createElement("span");
          tag.className = "tag " + cls;
          tag.textContent = String(loop.state || "");
          row.append(main, tag);
          list.appendChild(row);
        });
      }
    }

    const count = $("nowCoreQueueCount");
    if (count) count.textContent = gqAvail ? (gq.running || []).length + " running · " + (gq.queued || []).length + " queued" : "Unknown";
    if ($("pipelineGateTag")) {
      if (!gqAvail) {
        $("pipelineGateTag").textContent = "UNAVAILABLE";
        $("pipelineGateTag").className = "tag amber";
      } else {
        const rLen = (gq.running || []).length;
        const qLen = (gq.queued || []).length;
        $("pipelineGateTag").textContent = rLen > 0 ? ("RUNNING · " + qLen + " Q") : ("IDLE · " + qLen + " Q");
        $("pipelineGateTag").className = "tag " + (rLen > 0 ? "accent" : "ok");
      }
    }
    const prHost = $("workOpenPrsList") || $("fleetOpenPrsList");
    const { visible: prs, summary } = openPrView(liveData?.open_prs);
    const snapshot = liveData?.open_prs;
    const prOk = snapshot?.ok === true && Array.isArray(snapshot.items) &&
      (snapshot.count === undefined || snapshot.count === snapshot.items.length);
    if ($("pipelinePrCountTag")) $("pipelinePrCountTag").textContent = prOk ? summary : "Unknown";
    if (prHost) {
      prHost.innerHTML = "";
      if (!prOk) {
        prHost.innerHTML = '<div class="live-empty-note">Open PRs unavailable (gh CLI pending or offline).</div>';
      } else if (prs.length === 0) {
        prHost.innerHTML = '<div class="live-empty-note">No open PRs with activity in the last 24 hours.</div>';
      } else {
        prs.forEach((pr) => {
          const m = String(pr.mergeable || "UNKNOWN").toUpperCase();
          const cls = m === "CONFLICTING" ? "danger" : (pr.isDraft ? "amber" : (m === "MERGEABLE" ? "ok" : ""));
          const row = document.createElement("div");
          row.className = "list-row";
          const prHref = escapeHtml(safeHttpUrl(pr.url));
          row.innerHTML =
            '<div class="list-row-main">' +
              '<div class="list-row-title"><a class="live-pr-link" href="' + prHref +
              '" target="_blank" rel="noopener noreferrer">#' + escapeHtml(pr.number) + ' ' + escapeHtml(pr.title || "") + '</a></div>' +
              '<div class="list-row-sub mono">HEAD ' + escapeHtml(pr.head_short || "—") + (pr.isDraft ? " · Draft" : " · Ready") + '</div>' +
            '</div>' +
            '<span class="tag ' + cls + '">' + escapeHtml(pr.isDraft && m !== "CONFLICTING" ? "DRAFT" : m) + '</span>';
          prHost.appendChild(row);
        });
      }
    }

    // Worktrees & Recent Collab
    const MAX_WORKTREES_SHOWN = 12;
    const MAX_COLLAB_SHOWN = 6;
    const wtInfo = fwNormalizeWorktrees(liveData && liveData.worktrees);
    const wts = wtInfo.items || [];
    const wtCount = worktreeCountLabel(wtInfo);
    const collabInfo = fwNormalizeCollab(liveData);
    const collab = collabInfo.items;
    const collabCount = collabInfo.count != null ? collabInfo.count : "?";
    if ($("pipelineWtCountTag")) $("pipelineWtCountTag").textContent = wtCount + " wt · " + collabCount + " collab";
    const wtHost = $("fleetWorktreesList");
    if (wtHost) {
      wtHost.replaceChildren();
      if (wts.length === 0) {
        const emptyWt = document.createElement("div");
        emptyWt.className = "live-empty-note";
        emptyWt.textContent = wtInfo.unavailable ? "Worktree status unavailable." : "No active worktrees.";
        wtHost.appendChild(emptyWt);
      } else {
        if (wtInfo.partial) {
          const warn = document.createElement("div");
          warn.className = "live-empty-note";
          warn.textContent = "Partial worktree scan — some roots could not be read.";
          wtHost.appendChild(warn);
        }
        const wrap = document.createElement("div");
        wrap.style.cssText = "display:flex;flex-wrap:wrap;gap:5px;";
        wts.slice(0, MAX_WORKTREES_SHOWN).forEach((w) => {
          const tag = document.createElement("span");
          tag.className = "tag mono";
          tag.textContent = (w && typeof w === "object") ? (w.name || w.branch || w.path || "worktree") : String(w || "");
          const stamp = w && typeof w === "object" ? (w.modified_at || w.updated_at) : null;
          if (stamp) tag.title = "Updated " + String(stamp);
          wrap.appendChild(tag);
        });
        wtHost.appendChild(wrap);
      }
    }
    const collabHost = $("fleetCollabList");
    if (collabHost) {
      collabHost.replaceChildren();
      if (collab.length === 0) {
        const emptyCollab = document.createElement("div");
        emptyCollab.className = "live-empty-note";
        emptyCollab.textContent = "No recent collab.md lines.";
        collabHost.appendChild(emptyCollab);
      } else {
        collab.slice(-MAX_COLLAB_SHOWN).reverse().forEach((entry) => {
          const lineEl = document.createElement("div");
          lineEl.className = "live-collab-line";
          if (entry && typeof entry === "object") {
            const headParts = [entry.timestamp, entry.agent, entry.type].filter(Boolean).map(String);
            const summary = entry.summary || entry.line || entry.message || "";
            if (headParts.length && summary) {
              const metaSpan = document.createElement("span");
              metaSpan.className = "mono";
              metaSpan.style.opacity = "0.78";
              metaSpan.textContent = headParts.join(" · ") + " — ";
              const sumSpan = document.createElement("span");
              sumSpan.textContent = String(summary);
              lineEl.append(metaSpan, sumSpan);
            } else {
              lineEl.textContent = summary ? String(summary) : headParts.join(" · ");
            }
          } else {
            lineEl.textContent = String(entry || "");
          }
          collabHost.appendChild(lineEl);
        });
      }
    }

    // Simple Fleet "What's Running" step cards
    const simpleRun = $("simpleFleetRunningMount");
    if (!workQueue && simpleRun && liveData) {
      const rArr = gq.running || [];
      const qArr = gq.queued || [];
      const doneArr = gq.recent_completed || [];
      const lastDone = doneArr.length > 0 ? doneArr[doneArr.length - 1] : null;
      if ($("simpleFleetQueueTag")) {
        $("simpleFleetQueueTag").textContent = rArr.length > 0 ? (rArr.length + " RUN · " + qArr.length + " Q") : ("IDLE · " + qArr.length + " Q");
        $("simpleFleetQueueTag").className = "tag mono " + (rArr.length > 0 ? "accent" : "ok");
      }
      if ($("simpleFleetQueueLed")) {
        $("simpleFleetQueueLed").className = "led " + (rArr.length > 0 ? "accent" : "ok");
      }
      simpleRun.innerHTML =
        '<div class="step-card">' +
          '<span class="step-num done">1</span>' +
          '<div>' +
            '<div class="switch-label">' + (lastDone ? ("Last CORE Gate: PR #" + escapeHtml(lastDone.pr) + " " + escapeHtml(String(lastDone.state || "").toUpperCase())) :
              "CORE Gate History") + '</div>' +
            '<div class="switch-sub">' + (lastDone ? (escapeHtml(lastDone.ran || 0) + " tests ran · " + escapeHtml(lastDone.failed || 0) + " failed · " + escapeHtml(fmtClockShort(
              lastDone.finished_at))) : "No recent completions") + '</div>' +
          '</div>' +
        '</div>' +
        '<div class="step-card">' +
          '<span class="step-num ' + (rArr.length > 0 ? "live" : "") + '">2</span>' +
          '<div>' +
            '<div class="switch-label">' + (rArr.length > 0 ? ("Running CORE Gate: PR #" + escapeHtml(rArr[0].pr)) : "CORE Gate Runner Idle") + '</div>' +
            '<div class="switch-sub">' + (rArr.length > 0 ? ("HEAD " + escapeHtml(rArr[0].head_short || "—") + " · Elapsed " + escapeHtml(fmtDurShort(rArr[0].elapsed_s))) :
              "No verification currently running") + '</div>' +
          '</div>' +
        '</div>' +
        '<div class="step-card">' +
          '<span class="step-num">3</span>' +
          '<div>' +
            '<div class="switch-label">' + qArr.length + ' Queued · ' + (prOk ? ('FW PRs · ' + escapeHtml(summary)) : 'PRs Unknown') + '</div>' +
            '<div class="switch-sub">' + (qArr.length > 0 ? ("Next up: " + qArr.slice(0, 3).map((x) => "#" + escapeHtml(x.pr)).join(", ")) : "Queue clear") + '</div>' +
          '</div>' +
        '</div>';
    }
  }

  const SAFETY_TO_HOOK_KEY = {
    protectFiles: "guard_paths",
    confirmLive: "guard_protected_branches",
    redactSecrets: "guard_commands",
    promptCacheGuard: "prompt_cache_guard",
    surgicalReadGuard: "surgical_read_guard",
    writeSecurityScan: "write_security_scan"
  };

  function guardModules(hooks) {
    if (hooks?.available !== true || !Array.isArray(hooks.modules)) return [];
    return hooks.modules.filter(m =>
      Object.values(SAFETY_TO_HOOK_KEY).includes(m?.key) &&
      typeof m.enabled === "boolean");
  }

  function guardSummary(hooks) {
    const guards = guardModules(hooks);
    if (!guards.length) return "Guard config unknown";
    const global = hooks.enabled === true ? "global on"
      : hooks.enabled === false ? "global off" : "global unknown";
    return guards.filter(m => m.enabled).length + "/" + guards.length +
      " guards selected · " + global;
  }

  const guardSaveErrors = new Map();
  function renderGuardSettings() {
    const hooks = liveFetchErr || liveUsingCachedSnapshot ? null : liveData?.hooks;
    const guards = guardModules(hooks);
    document.querySelectorAll("[data-safety-key]").forEach(btn => {
      const key = SAFETY_TO_HOOK_KEY[btn.getAttribute("data-safety-key")];
      const guard = guards.find(m => m.key === key);
      btn.disabled = !guard;
      btn.setAttribute("aria-checked", String(guard?.enabled === true));
    });
    for (const id of ["safetyRulesCountTag", "safetyGranularHooksTag",
                      "fwSafetyHooksMirrorPill"]) {
      if ($(id)) $(id).textContent = guardSummary(hooks);
    }
    const list = $("safetyGranularHooksList");
    if (list) list.innerHTML = guards.map(m =>
      '<div class="pro-hook-row">' +
        '<div class="pro-hook-copy">' +
          '<div class="pro-hook-name">' + escapeHtml(m.label) + '</div>' +
          '<div class="pro-hook-sub">' + escapeHtml(m.key) + '</div>' +
          (guardSaveErrors.has(m.key) ? '<div class="pro-hook-sub">' + escapeHtml(guardSaveErrors.get(m.key).message) +
            ' <button class="mini-btn" data-guard-retry="' + escapeHtml(m.key) + '" type="button">Retry</button></div>' : '') +
        '</div>' +
        '<button class="hw-toggle" type="button" role="switch" aria-checked="' +
          String(m.enabled) + '" data-hook-key="' + escapeHtml(m.key) +
          '" aria-label="Select ' + escapeHtml(m.label) + '"></button>' +
      '</div>'
    ).join("");
  }

  function renderSafety() {
    renderGuardSettings();
    const auditList = $("safetyAuditList");
    if (auditList) {
      auditList.replaceChildren();
      state.audit.forEach((ev) => {
        const cls = ev.action === "ALLOW" ? "ok" : ev.action === "REDACTED" ? "accent" : "amber";
        const row = document.createElement("div");
        row.className = "list-row";
        const main = document.createElement("div");
        main.className = "list-row-main";
        const title = document.createElement("div");
        title.className = "list-row-title";
        const ruleSpan = document.createElement("span");
        ruleSpan.className = "mono";
        ruleSpan.textContent = String(ev.rule ?? "");
        title.appendChild(ruleSpan);
        const sub = document.createElement("div");
        sub.className = "list-row-sub";
        sub.textContent = String(ev.ts ?? "") + " · " + String(ev.detail ?? "");
        main.append(title, sub);
        const tag = document.createElement("span");
        tag.className = "tag " + cls;
        tag.textContent = String(ev.action ?? "");
        row.append(main, tag);
        auditList.appendChild(row);
      });
    }
    if ($("auditCountTag")) {
      const hasAudit = Array.isArray(liveData?.audit_log);
      $("auditCountTag").textContent = (hasAudit || state.audit.length > 0)
        ? (state.audit.length + " live events")
        : "Audit log unknown";
    }
  }

  function buildMachineSwipeCard(m, opts) {
    const simple = !!(opts && opts.simple);
    const defaultPane = (opts && typeof opts.defaultPane === "number")
      ? opts.defaultPane
      : (isProLikeMode(state.mode) ? 1 : 0);
    const cls = m.status === "ONLINE" ? "ok" : m.status === "IDLE" ? "accent" : "";
    const titleText = simple ? (m.simpleName || m.name) : m.name;
    const sys = m.sys || {};
    const card = document.createElement("div");
    const minId = (simple ? "fleet-simple-machine-" : "fleet-machine-") + m.id;
    card.className = "machine-swipe-card";
    card.setAttribute("data-machine-card", m.id);
    card.setAttribute("data-min-id", minId);
    card.dataset.defaultPane = String(defaultPane);
    card.dataset.userSwiped = "0";
    card.innerHTML =
      '<div class="machine-min-head">' +
        '<div class="machine-min-head-left">' +
          '<span class="led ' + escapeHtml(cls) + '"></span>' +
          '<span class="machine-min-name ' + (simple ? '' : 'mono') + '">' + escapeHtml(titleText) + '</span>' +
          '<span class="fw-min-summary">' + escapeHtml(m.status + ' · ' + m.load) + '</span>' +
        '</div>' +
        '<button class="fw-min-btn" type="button" data-min-target="' + escapeHtml(minId) + '" aria-expanded="true" aria-label="Minimize ' + escapeHtml(titleText) +
          '" title="Minimize / Expand">&minus;</button>' +
      '</div>' +
      '<div class="machine-swipe-track" tabindex="0" aria-label="' + escapeHtml(titleText) + ' summary and system info">' +
        '<div class="machine-swipe-pane" data-pane="0">' +
          '<div class="machine-pane-top">' +
            '<div class="machine-pane-title"><span class="led ' + escapeHtml(cls) + '"></span><span class="' + (simple ? '' : 'mono') + '">' + escapeHtml(titleText) + '</span></div>' +
            '<button class="mini-btn" type="button" data-toggle-machine="' + escapeHtml(m.id) + '">' + escapeHtml(m.status === "STANDBY" ? "Wake" : m.status) + '</button>' +
          '</div>' +
          '<div class="machine-pane-sub">' + escapeHtml(m.role) + ' · ' + escapeHtml(m.load) + '</div>' +
        '</div>' +
        '<div class="machine-swipe-pane" data-pane="1">' +
          '<div class="machine-pane-top">' +
            '<div class="machine-pane-title"><span class="led ' + escapeHtml(cls) + '"></span><span class="mono">' + escapeHtml(m.name) + '</span></div>' +
            '<span class="tag mono">System Info</span>' +
          '</div>' +
          '<div class="machine-sys-grid">' +
            '<div class="machine-sys-item"><div class="machine-sys-lbl">CPU</div><div class="machine-sys-val" title="' + escapeHtml(sys.cpu) + '">' + escapeHtml(sys.cpu || "—") + '</div></div>' +
            '<div class="machine-sys-item"><div class="machine-sys-lbl">RAM</div><div class="machine-sys-val" title="' + escapeHtml(sys.ram) + '">' + escapeHtml(sys.ram || "—") + '</div></div>' +
            '<div class="machine-sys-item"><div class="machine-sys-lbl">Storage / Disk</div><div class="machine-sys-val" title="' + escapeHtml(sys.disk) + '">' + escapeHtml(
              sys.disk || "—") + '</div></div>' +
            '<div class="machine-sys-item"><div class="machine-sys-lbl">GPU</div><div class="machine-sys-val" title="' + escapeHtml(sys.gpu) + '">' + escapeHtml(sys.gpu || "—") + '</div></div>' +
            '<div class="machine-sys-item"><div class="machine-sys-lbl">OS</div><div class="machine-sys-val" title="' + escapeHtml(sys.os) + '">' + escapeHtml(sys.os || "—") + '</div></div>' +
            '<div class="machine-sys-item"><div class="machine-sys-lbl">Uptime</div><div class="machine-sys-val" title="' + escapeHtml(sys.uptime) + '">' + escapeHtml(sys.uptime ||
              "—") + '</div></div>' +
            '<div class="machine-sys-item is-full"><div class="machine-sys-lbl">Active Jobs</div><div class="machine-sys-val" title="' + escapeHtml(sys.jobs) + '">' + escapeHtml(
              sys.jobs || "—") + '</div></div>' +
          '</div>' +
        '</div>' +
      '</div>' +
      '<div class="machine-swipe-bar">' +
        '<div class="machine-swipe-tabs">' +
          '<button class="machine-swipe-tab' + (defaultPane === 0 ? ' is-active' : '') + '" type="button" data-swipe-to="0">Summary</button>' +
          '<button class="machine-swipe-tab' + (defaultPane === 1 ? ' is-active' : '') + '" type="button" data-swipe-to="1">System Info →</button>' +
        '</div>' +
        '<div class="machine-swipe-dots" aria-hidden="true">' +
          '<button class="machine-swipe-dot' + (defaultPane === 0 ? ' is-active' : '') + '" type="button" data-swipe-to="0" tabindex="-1"></button>' +
          '<button class="machine-swipe-dot' + (defaultPane === 1 ? ' is-active' : '') + '" type="button" data-swipe-to="1" tabindex="-1"></button>' +
        '</div>' +
      '</div>';

    const track = card.querySelector(".machine-swipe-track");
    const tabs = card.querySelectorAll(".machine-swipe-tab");
    const dots = card.querySelectorAll(".machine-swipe-dot");
    let isProgrammaticSnap = false;

    function setActivePane(idx) {
      tabs.forEach((t) => t.classList.toggle("is-active", Number(t.getAttribute("data-swipe-to")) === idx));
      dots.forEach((d) => d.classList.toggle("is-active", Number(d.getAttribute("data-swipe-to")) === idx));
    }

    card._snapToPane = function (idx, instant) {
      setActivePane(idx);
      const w = track.clientWidth;
      if (w > 0) {
        isProgrammaticSnap = true;
        if (instant) {
          const prevBehavior = track.style.scrollBehavior;
          track.style.scrollBehavior = "auto";
          track.scrollLeft = idx * w;
          track.style.scrollBehavior = prevBehavior;
        } else {
          track.scrollTo({ left: idx * w, behavior: "smooth" });
        }
        window.setTimeout(() => { isProgrammaticSnap = false; }, 120);
      }
    };

    card.querySelectorAll("[data-swipe-to]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const idx = Number(btn.getAttribute("data-swipe-to")) || 0;
        card.dataset.userSwiped = "1";
        card._snapToPane(idx, false);
      });
    });

    let scrollRaf = 0;
    track.addEventListener("scroll", () => {
      if (scrollRaf) return;
      scrollRaf = window.requestAnimationFrame(() => {
        scrollRaf = 0;
        const w = track.clientWidth;
        if (w <= 0) return;
        const idx = track.scrollLeft >= w * 0.45 ? 1 : 0;
        if (!isProgrammaticSnap) {
          card.dataset.userSwiped = "1";
        }
        setActivePane(idx);
      });
    }, { passive: true });

    window.requestAnimationFrame(() => {
      if (card.dataset.userSwiped !== "1") {
        card._snapToPane(Number(card.dataset.defaultPane || 0), true);
      }
    });

    return card;
  }

  function syncMachineCardDefaultPanes(forceReset) {
    const targetPane = isProLikeMode(state.mode) ? 1 : 0;
    document.querySelectorAll("#fleet-machines .machine-swipe-card, #simpleFleetMachines .machine-swipe-card").forEach((card) => {
      if (forceReset) {
        card.dataset.defaultPane = String(targetPane);
        card.dataset.userSwiped = "0";
      }
      if (card.dataset.userSwiped !== "1" && typeof card._snapToPane === "function") {
        card._snapToPane(Number(card.dataset.defaultPane || 0), true);
      }
    });
  }

  function wireMachineToggleButtons(rootEl) {
    if (!rootEl) return;
    rootEl.querySelectorAll("[data-toggle-machine]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const m = state.machines.find((x) => x.id === btn.getAttribute("data-toggle-machine"));
        if (!m) return;
        showToast(m.name + ": " + m.status + " (read-only Tailscale status · tap Refresh to re-probe)");
      });
    });
  }

