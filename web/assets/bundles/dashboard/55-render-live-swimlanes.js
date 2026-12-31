  function renderLiveSwimlanes(data) {
    const host = $("liveSwimlaneLanes");
    const axis = $("liveSwimlaneAxis");
    const guides = $("liveSwimlaneGuides");
    if (!data) return;

    syncSwimlaneGroupToggleUi();

    const nowEpoch = Date.now() / 1000;
    const winPastS = 7200;   // -2h
    const winFutureS = 14400; // +4h
    const totalSpanS = winPastS + winFutureS; // 6h total -> NOW is at 33.33%
    const nowPct = (winPastS / totalSpanS) * 100;
    const toPct = (epoch) => Math.max(0, Math.min(100, ((epoch - (nowEpoch - winPastS)) / totalSpanS) * 100));

    const provs = data.providers || {};
    const claude = provs.claude || {};
    const codex = provs.codex || {};
    const gemini = provs.gemini || {};
    const gq = data.gate_queue || {};
    const gqRunList = Array.isArray(gq.running) ? gq.running : [];
    const gqQList = Array.isArray(gq.queued) ? gq.queued : [];
    const te = data.timeline_estimates || {};
    const teRunList = Array.isArray(te.running) ? te.running : [];
    const teQList = Array.isArray(te.queued) ? te.queued : [];
    const effRunList = teRunList.length > 0 ? teRunList : gqRunList;
    const effQList = teQList.length > 0 ? teQList : gqQList;
    const gqAvailable = gq.available !== false || effRunList.length > 0 || effQList.length > 0;
    const teDrain = te.queue_drain || {};
    const teRunByPr = {};
    const teQByPr = {};
    teRunList.forEach((x) => { teRunByPr[String(x.pr)] = x; });
    teQList.forEach((x) => { teQByPr[String(x.pr)] = x; });

    // Update Timeline header summary chip (Queue drain ETA + Calibrated/Est.)
    const summaryChip = $("swimlaneEtaSummaryChip");
    if (summaryChip) {
      const runCnt = teDrain.running_count != null ? teDrain.running_count : effRunList.length;
      const qCnt = teDrain.queued_count != null ? teDrain.queued_count : effQList.length;
      const hasWork = runCnt > 0 || qCnt > 0;
      const drainConf = teDrain.calibrated && teDrain.n > 0
        ? ('<span class="eta-conf-pill is-cal">Calibrated (n=' + escapeHtml(teDrain.n) + ')</span>')
        : '<span class="eta-conf-pill is-est">Est.</span>';
      if (hasWork && teDrain.total_p50_s > 0) {
        const drainRange = fmtEtaRange(teDrain.total_p50_s, teDrain.total_p80_s);
        const drainClock = (teDrain.drain_p50_ts && teDrain.drain_p80_ts)
          ? (" · ETA " + fmtEtaClockRange(teDrain.drain_p50_ts, teDrain.drain_p80_ts))
          : "";
        summaryChip.innerHTML =
          '<span>Queue drain: <strong>' + escapeHtml(drainRange) + '</strong>' + escapeHtml(drainClock) + '</span>' +
          drainConf;
      } else if (hasWork) {
        summaryChip.innerHTML =
          '<span>Queue drain: <strong>' + escapeHtml(runCnt + " running · " + qCnt + " queued") + '</strong></span>' +
          '<span class="eta-conf-pill is-est">Live</span>';
      } else if (!gqAvailable) {
        summaryChip.innerHTML =
          '<span>Queue drain: <strong>Unknown</strong></span>' +
          '<span class="eta-conf-pill is-est">Unavailable</span>';
      } else {
        const fc = (te.classes && (te.classes.full_core || te.classes.all_core)) || null;
        const typ = fc ? fmtEtaRange(fc.p50_s, fc.p80_s) : "~6–10m";
        summaryChip.innerHTML =
          '<span>Queue drain: Idle · CORE P50–P80 <strong>' + escapeHtml(typ) + '</strong></span>' +
          drainConf;
      }
    }

    // Populate compact Empirical CORE Queue ETA strip (visible in both By Project & By Provider)
    const etaStrip = $("liveSwimlaneEtaStrip");
    const etaBody = $("liveSwimlaneEtaBody");
    if (etaStrip && etaBody && !$("workCoreQueueList")) {
      const rows = [];
      effRunList.forEach((rEst) => {
        const hasRem = rEst.rem_p50_s != null && rEst.rem_p80_s != null;
        const elTxt = rEst.elapsed_s != null ? (fmtEtaMins(rEst.elapsed_s) + " elapsed") : "running";
        const detailTxt = hasRem
          ? (elTxt + " · " + fmtEtaRange(rEst.rem_p50_s, rEst.rem_p80_s) + " left (P50–P80)" +
            ((rEst.eta_p50_ts && rEst.eta_p80_ts) ? (" · ETA " + fmtEtaClockRange(rEst.eta_p50_ts, rEst.eta_p80_ts)) : ""))
          : [elTxt, rEst.head_short ? ("HEAD " + rEst.head_short) : "", rEst.runner_host || ""].filter(Boolean).join(" · ");
        rows.push(
          '<div class="swimlane-eta-row is-running">' +
            '<div class="swimlane-eta-row-main">' +
              '<span class="led accent"></span>' +
              '<span class="swimlane-eta-pr mono">PR #' + escapeHtml(rEst.pr) + '</span>' +
              '<span class="swimlane-eta-detail mono">' + escapeHtml(detailTxt) + '</span>' +
            '</div>' +
            (hasRem ? fmtEtaConfPill(rEst) : '<span class="eta-conf-pill is-est">LIVE</span>') +
          '</div>'
        );
      });
      effQList.slice(0, 5).forEach((qEst, idx) => {
        const hasDur = qEst.dur_p50_s != null && qEst.dur_p80_s != null;
        const pos = qEst.position != null ? qEst.position : (idx + 1);
        const detailTxt = hasDur
          ? (fmtEtaRange(qEst.dur_p50_s, qEst.dur_p80_s) + " · ETA " + fmtEtaClockRange(qEst.finish_p50_ts, qEst.finish_p80_ts))
          : [qEst.head_short ? ("HEAD " + qEst.head_short) : "", qEst.slot ? ("slot:" + qEst.slot) : "waiting"].filter(Boolean).join(" · ");
        rows.push(
          '<div class="swimlane-eta-row">' +
            '<div class="swimlane-eta-row-main">' +
              '<span class="swimlane-eta-pr mono">Q#' + escapeHtml(pos) + ' · PR #' + escapeHtml(qEst.pr) + '</span>' +
              '<span class="swimlane-eta-detail mono">' + escapeHtml(detailTxt) + '</span>' +
            '</div>' +
            (hasDur ? fmtEtaConfPill(qEst) : '<span class="eta-conf-pill is-est">QUEUED</span>') +
          '</div>'
        );
      });
      if (effQList.length > 5) {
        const lastQ = effQList[effQList.length - 1];
        const finalEta = (lastQ.finish_p50_ts && lastQ.finish_p80_ts)
          ? (" ETA " + fmtEtaClockRange(lastQ.finish_p50_ts, lastQ.finish_p80_ts))
          : "";
        rows.push(
          '<div class="swimlane-eta-more mono">+' + escapeHtml(effQList.length - 5) + ' more queued · Final PR #' + escapeHtml(lastQ.pr) + escapeHtml(finalEta) + '</div>'
        );
      }
      etaBody.innerHTML = rows.length > 0
        ? rows.join("")
        : ('<div class="live-empty-note" style="padding:6px 8px;">' +
          (gqAvailable ? 'CORE gate queue is idle (0 running, 0 queued).' : 'CORE gate queue status unavailable.') + '</div>');

      const rCnt = effRunList.length;
      const qCnt = effQList.length;
      if ($("liveSwimlaneEtaLed")) {
        $("liveSwimlaneEtaLed").className = "led " + (!gqAvailable ? "" : (rCnt > 0 ? "accent" : "ok"));
      }
      if ($("liveSwimlaneEtaPill")) {
        $("liveSwimlaneEtaPill").textContent = !gqAvailable
          ? "UNKNOWN"
          : (rCnt > 0 ? (rCnt + " RUN · " + qCnt + " Q") : ("IDLE · " + qCnt + " Q"));
        $("liveSwimlaneEtaPill").className = "tag mono " + (!gqAvailable ? "" : (rCnt > 0 ? "accent" : "ok"));
      }
      if ($("liveSwimlaneEtaSummary")) {
        if (!gqAvailable) {
          $("liveSwimlaneEtaSummary").textContent = "CORE gate queue unknown";
        } else if (rCnt > 0) {
          const r0 = effRunList[0];
          const rem0 = (r0.rem_p50_s != null && r0.rem_p80_s != null)
            ? (fmtEtaRange(r0.rem_p50_s, r0.rem_p80_s) + " left")
            : (r0.elapsed_s != null ? (fmtEtaMins(r0.elapsed_s) + " elapsed") : "running");
          $("liveSwimlaneEtaSummary").textContent = "PR #" + r0.pr + " · " + rem0 + (qCnt > 0 ? (" · " + qCnt + " queued") : "");
        } else if (qCnt > 0) {
          const q0 = effQList[0];
          $("liveSwimlaneEtaSummary").textContent = qCnt + " queued · Next PR #" + q0.pr;
        } else {
          $("liveSwimlaneEtaSummary").textContent = "Idle · 0 running · 0 queued";
        }
      }
    }
    if (!host) return;

    const svcs = data.services || {};
    const fleetNodes = (data.fleet && Array.isArray(data.fleet.nodes)) ? data.fleet.nodes : [];

    // Compute real Claude 5h reset marker if within [-2h, +4h]
    let cResetPct = null;
    let cResetLabel = "";
    if (claude.ok && claude.session_left_s != null && claude.session_left_s >= 0 && claude.session_left_s <= winFutureS) {
      cResetPct = ((winPastS + claude.session_left_s) / totalSpanS) * 100;
      cResetLabel = "5h Reset (" + fmtClockShort(claude.session_resets_at) + ")";
    }

    if (axis) {
      axis.innerHTML =
        '<span class="swimlane-tick is-start" style="left:0%;">-2h</span>' +
        '<span class="swimlane-tick" style="left:16.7%;">-1h</span>' +
        '<span class="swimlane-tick is-now" style="left:' + nowPct.toFixed(1) + '%;">NOW (' + escapeHtml(fmtClockShort(data.generated_at)) + ')</span>' +
        '<span class="swimlane-tick" style="left:50%;">+1h</span>' +
        '<span class="swimlane-tick" style="left:66.7%;">+2h</span>' +
        (cResetPct != null ? '<span class="swimlane-tick is-reset" style="left:' + cResetPct.toFixed(1) + '%;">' + escapeHtml(cResetLabel) + '</span>' : '') +
        '<span class="swimlane-tick" style="left:83.3%;">+3h</span>' +
        '<span class="swimlane-tick is-end" style="left:100%;">+4h</span>';
    }

    if (guides) {
      guides.innerHTML =
        '<div class="swimlane-now-line" style="left:' + nowPct.toFixed(1) + '%;"></div>' +
        (cResetPct != null
          ? '<div class="swimlane-reset-line" style="left:' + cResetPct.toFixed(1) + '%;" title="' + escapeHtml(cResetLabel) + '"><span class="swimlane-reset-tag">' + escapeHtml(
            cResetLabel) + '</span></div>'
          : '');
    }

    // Build real CORE Gate bars (shared between By Project and By Provider)
    const gateBars = [];
    const doneList = (gq.recent_completed || []).slice(-5);
    doneList.forEach((d, idx) => {
      const sEp = d.started_epoch || (nowEpoch - 3600 + idx * 600);
      const fEp = d.finished_epoch || (sEp + (d.duration_s || 480));
      const left = toPct(sEp);
      const right = toPct(fEp);
      const width = Math.max(5.5, right - left);
      if (right > 0.5 && left < nowPct) {
        const cls = d.state === "failed" ? "is-fail" : "is-done";
        const lbl = "PR #" + d.pr + " " + (d.state === "failed" ? "FAIL" : "PASS");
        gateBars.push('<div class="swimlane-bar ' + cls + '" style="left:' + left.toFixed(1) + '%;width:' + Math.min(width, Math.max(5.5, nowPct - left)).toFixed(1) +
          '%;" title="' + escapeHtml(lbl + " (" + (d.ran || 0) + " ran, " + (d.failed || 0) + " failed, " + fmtDurShort(d.duration_s) + ")") +
            '"><span class="swimlane-bar-dot"></span><span class="swimlane-bar-label">' + escapeHtml(lbl) + '</span><span class="swimlane-chip is-core">CORE</span></div>');
      }
    });
    const runList = gq.running || [];
    let lastBarEndPct = nowPct;
    runList.forEach((r) => {
      const rEst = teRunByPr[String(r.pr)] || null;
      const sEp = r.started_epoch || (nowEpoch - (r.elapsed_s || 120));
      const left = Math.min(nowPct - 1.5, toPct(sEp));
      const estEndPct = (rEst && rEst.eta_p50_epoch)
        ? Math.max(nowPct + 4, Math.min(92, toPct(rEst.eta_p50_epoch)))
        : Math.min(nowPct + 8, 95);
      const width = Math.max(9, estEndPct - left);
      lastBarEndPct = Math.max(lastBarEndPct, left + width);
      const remPart = rEst ? (" · " + fmtEtaRange(rEst.rem_p50_s, rEst.rem_p80_s) + " left") : "";
      const lbl = "PR #" + r.pr + " · " + fmtEtaMins(r.elapsed_s) + remPart;
      const tip = rEst
        ? ("Running PR #" + r.pr + ": " + fmtEtaMins(rEst.elapsed_s) + " elapsed · " + fmtEtaRange(rEst.rem_p50_s, rEst.rem_p80_s) + " left (P50–P80) · ETA " + fmtEtaClockRange(
          rEst.eta_p50_ts, rEst.eta_p80_ts) + " · " + rEst.confidence + (rEst.n > 0 ? (" n=" + rEst.n) : ""))
        : ("Running: " + lbl);
      gateBars.push('<div class="swimlane-bar is-active" style="left:' + left.toFixed(1) + '%;width:' + width.toFixed(1) + '%;" title="' + escapeHtml(tip) +
        '"><span class="swimlane-bar-dot"></span><span class="swimlane-bar-label">' + escapeHtml(lbl) + '</span><span class="swimlane-chip is-core">' + escapeHtml(rEst &&
          rEst.calibrated ? ("n=" + rEst.n) : "CORE") + '</span></div>');
    });
    const qList = gq.queued || [];
    qList.slice(0, 5).forEach((q, idx) => {
      const qEst = teQByPr[String(q.pr)] || null;
      const idealLeft = (qEst && qEst.start_p50_epoch) ? toPct(qEst.start_p50_epoch) : (nowPct + 9 + idx * 11);
      const left = Math.min(90, Math.max(lastBarEndPct + 0.8, idealLeft));
      const idealEnd = (qEst && qEst.finish_p50_epoch) ? toPct(qEst.finish_p50_epoch) : (left + 10);
      const width = Math.min(Math.max(8, idealEnd - left), 99 - left);
      if (width >= 4) {
        lastBarEndPct = left + width;
        const qLbl = qEst ? ("#" + q.pr + " " + fmtEtaRange(qEst.dur_p50_s, qEst.dur_p80_s)) : ("#" + q.pr);
        const qTip = qEst
          ? ("Queued #" + qEst.position + " PR #" + q.pr + ": " + fmtEtaRange(qEst.dur_p50_s, qEst.dur_p80_s) + " · ETA " + fmtEtaClockRange(qEst.finish_p50_ts,
            qEst.finish_p80_ts) + " (" + qEst.confidence + ")")
          : ("Queued: PR #" + q.pr + " (" + (q.head_short || "") + ")");
        gateBars.push('<div class="swimlane-bar is-queued" style="left:' + left.toFixed(1) + '%;width:' + width.toFixed(1) + '%;" title="' + escapeHtml(qTip) +
          '"><span class="swimlane-bar-dot"></span><span class="swimlane-bar-label">' + escapeHtml(qLbl) + '</span></div>');
      }
    });
    if (gateBars.length === 0) {
      gateBars.push('<div class="swimlane-bar is-queued" style="left:34%;width:22%;"><span class="swimlane-bar-dot"></span><span class="swimlane-bar-label">CORE Gate Idle</span></div>');
    }

    const laneHtml = (led, name, sub, bars, trackStyle, extraTrackCls) =>
      '<div class="swimlane-row">' +
        '<div class="swimlane-agent">' +
          '<div class="swimlane-agent-name"><span class="led ' + escapeHtml(led) + '"></span><span>' + escapeHtml(name) + '</span></div>' +
          '<div class="swimlane-agent-sub">' + escapeHtml(sub) + '</div>' +
        '</div>' +
        '<div class="swimlane-track' + (extraTrackCls ? (" " + extraTrackCls) : "") + '"' + (trackStyle ? (' style="' + trackStyle + '"') : '') + '>' + bars + '</div>' +
      '</div>';

    if (normalizeSwimlaneGroupMode(swimlaneGroupMode) === "project") {
      const prs = (data.open_prs && Array.isArray(data.open_prs.items)) ? data.open_prs.items : [];
      const wtInfo = fwNormalizeWorktrees(data.worktrees);
      const worktrees = wtInfo.items || [];
      const activity = fwNormalizeCollab(data).items;
      const runPrSet = {};
      const qPrSet = {};
      runList.forEach((r) => { runPrSet[String(r.pr)] = r; });
      qList.forEach((q, i) => { qPrSet[String(q.pr)] = i + 1; });

      const laneOrder = ["Desktop UI", "Daemon & Core", "Mobile / PWA", "Apps & Services"];
      const buckets = {
        "Desktop UI": [],
        "Daemon & Core": [],
        "Mobile / PWA": [],
        "Apps & Services": []
      };

      prs.forEach((pr) => {
        const proj = classifySwimlaneProject(pr.title);
        const prKey = String(pr.number);
        const isRun = !!runPrSet[prKey];
        const qPos = qPrSet[prKey] || 0;
        const mergeable = String(pr.mergeable || "UNKNOWN").toUpperCase();
        const isConflict = mergeable === "CONFLICTING";
        const barCls = isRun ? "is-active" : (isConflict ? "is-fail" : (qPos > 0 ? "is-queued" : "is-done"));
        const statusHint = isConflict ? "conflict" : (isRun ? "core_run" : (qPos > 0 ? "core_queue" : ""));
        const chip = inferSwimlaneChip(pr.title, statusHint);
        const rEst = isRun ? (teRunByPr[prKey] || null) : null;
        const qEst = qPos > 0 ? (teQByPr[prKey] || null) : null;
        const etaSuffix = rEst
          ? (" · " + fmtEtaRange(rEst.rem_p50_s, rEst.rem_p80_s) + " left")
          : (qEst ? (" · ETA " + fmtEtaClockRange(qEst.finish_p50_ts, qEst.finish_p80_ts)) : "");
        const shortName = "#" + pr.number + " " + shortSwimlanePrTitle(pr.title) + etaSuffix;
        buckets[proj].push({
          cls: barCls,
          label: shortName,
          chip: chip,
          priority: isRun ? 0 : (isConflict ? 1 : (qPos > 0 ? 2 : 3)),
          title: "PR #" + pr.number + " (" + mergeable + (isRun ? (", RUNNING" + (rEst ? (" · " + fmtEtaRange(rEst.rem_p50_s, rEst.rem_p80_s) + " left") : "")) : (qPos > 0 ? (
            ", QUEUED #" + qPos + (qEst ? (" · " + fmtEtaRange(qEst.dur_p50_s, qEst.dur_p80_s) + " · ETA " + fmtEtaClockRange(qEst.finish_p50_ts, qEst.finish_p80_ts)) : "")) :
              "")) + "): " + (pr.title || "")
        });
      });

      worktrees.slice(0, 8).forEach((wt) => {
        const name = String(wt.name || "");
        if (!name) return;
        const proj = classifySwimlaneProject(name);
        if (buckets[proj].length >= 6) return;
        const chip = inferSwimlaneChip(name, "");
        buckets[proj].push({
          cls: "is-queued",
          label: "wt/" + name.replace(/^target-/, ""),
          chip: chip,
          priority: 4,
          title: "Worktree: " + name + ((wt.modified_at || wt.updated_at) ? (" (updated " + fmtClockShort(wt.modified_at || wt.updated_at) + ")") : "")
        });
      });

      activity.forEach((entry) => {
        const s = (entry && typeof entry === "object")
          ? String(entry.summary || entry.line || entry.message || [entry.agent, entry.type].filter(Boolean).join(" ") || "")
          : String(entry || "");
        if (/\b(web-app|api-service|integration|plugin|worker)\b/i.test(s) && buckets["Apps & Services"].length < 4) {
          const clean = s.replace(/^#+\s*/, "").slice(0, 48);
          buckets["Apps & Services"].push({
            cls: "is-done",
            label: clean,
            chip: inferSwimlaneChip(s, ""),
            priority: 5,
            title: s
          });
        }
      });

      const projectRows = [];
      const gateActive = runList.length > 0 || qList.length > 0 || doneList.length > 0;
      if (gateActive) {
        const drainSub = (teDrain.total_p50_s > 0)
          ? (runList.length + " run · " + qList.length + " q · drain " + fmtEtaRange(teDrain.total_p50_s, teDrain.total_p80_s))
          : (runList.length + " run · " + qList.length + " q · " + (gq.counts ? gq.counts.passed + " pass" : ""));
        projectRows.push(
          laneHtml(
            runList.length > 0 ? "accent" : "ok",
            "CORE Gate Queue",
            drainSub,
            gateBars.join("")
          )
        );
      }

      laneOrder.forEach((projName) => {
        const items = buckets[projName];
        if (!items || items.length === 0) return;
        items.sort((a, b) => a.priority - b.priority);
        const visible = items.slice(0, 9);
        const perRow = 3;
        const rowCount = Math.ceil(visible.length / perRow);
        const trackHeight = rowCount * 28 + 8;
        const activeCnt = visible.filter((x) => x.cls === "is-active").length;
        const failCnt = visible.filter((x) => x.cls === "is-fail").length;
        const led = failCnt > 0 ? "danger" : (activeCnt > 0 ? "accent" : "ok");
        const sub = items.length + (items.length === 1 ? " item" : " items") +
          (activeCnt > 0 ? (" · " + activeCnt + " run") : "") +
          (failCnt > 0 ? (" · " + failCnt + " conflict") : "");

        const barsHtml = visible.map((it, idx) => {
          const rowIdx = Math.floor(idx / perRow);
          const colIdx = idx % perRow;
          const colsInRow = Math.min(perRow, visible.length - rowIdx * perRow);
          const slotW = colsInRow === 1 ? 58 : (colsInRow === 2 ? 46 : 31);
          const leftPct = 1.5 + colIdx * (slotW + 1.5);
          const topPx = 5 + rowIdx * 28;
          return '<div class="swimlane-bar is-stacked ' + it.cls + '" style="left:' + leftPct.toFixed(1) + '%;width:' + slotW.toFixed(1) + '%;top:' + topPx + 'px;" title="' +
            escapeHtml(it.title) + '">' +
            '<span class="swimlane-bar-dot"></span>' +
            '<span class="swimlane-bar-label">' + escapeHtml(it.label) + '</span>' +
            '<span class="swimlane-chip ' + escapeHtml(it.chip.cls) + '">' + escapeHtml(it.chip.label) + '</span>' +
          '</div>';
        }).join("");

        projectRows.push(
          laneHtml(led, projName, sub, barsHtml, "height:" + trackHeight + "px;", "is-multi")
        );
      });

      const scanNote = wtInfo.unavailable ? "Worktree scan unavailable." : wtInfo.partial ? "Partial worktree scan." : "";
      if (scanNote) projectRows.push('<div class="live-empty-note">' + scanNote + '</div>');
      host.innerHTML = projectRows.length > 0
        ? projectRows.join("")
        : '<div class="live-empty-note">No active project PRs, gate runs, or worktrees reported by /v1/live.</div>';
      return;
    }

    // By Provider mode (preserves existing provider-grouped swimlanes)
    const cLed = !claude.ok ? "" : (String(claude.level || "").toUpperCase() === "STOP" ? "danger" : "ok");
    const cSub = claude.ok
      ? ("5h " + fmtPctOrUnknown(claude.session_pct) + " · 7d " + fmtPctOrUnknown(claude.weekly_pct) + " · " + String(claude.level || "OK"))
      : "Unknown (" + (claude.error || "unavailable") + ")";
    const cBar = claude.ok
      ? ('<div class="swimlane-bar ' + (String(claude.level || "").toUpperCase() === "STOP" ? "is-fail" : "is-active") + '" style="left:6%;width:' + Math.max(12, Math.min(60,
        nowPct - 4 + (cResetPct != null ? (cResetPct - nowPct) : 20))).toFixed(1) + '%;" title="' + escapeHtml(provs.pace_line || cSub) +
          '"><span class="swimlane-bar-dot"></span><span>' + escapeHtml("5h " + fmtPctOrUnknown(claude.session_pct) + " (" + (claude.session_window || "live") + ") · " + String(
            claude.level || "")) + '</span></div>')
      : '<div class="swimlane-bar is-unknown" style="left:20%;width:32%;"><span class="swimlane-bar-dot"></span><span>Claude: Unknown</span></div>';

    const xLed = !codex.ok ? "" : (codex.weekly_pct >= 85 ? "amber" : "accent");
    const xSub = codex.ok
      ? ("7d " + fmtPctOrUnknown(codex.weekly_pct) + " · " + (codex.plan_type || "live"))
      : "Unknown (" + (codex.error || "unavailable") + ")";
    const xBar = codex.ok
      ? '<div class="swimlane-bar is-active" style="left:12%;width:44%;" title="' + escapeHtml(xSub) + '"><span class="swimlane-bar-dot"></span><span>Codex 7d: ' + escapeHtml(
        fmtPctOrUnknown(codex.weekly_pct)) + ' · Resets ' + escapeHtml(fmtDateTimeShort(codex.weekly_resets_at)) + '</span></div>'
      : '<div class="swimlane-bar is-unknown" style="left:20%;width:32%;"><span class="swimlane-bar-dot"></span><span>Codex: Unknown</span></div>';

    const gLed = gemini.ok ? "ok" : "";
    const gSub = gemini.ok ? ("Live · " + fmtPctOrUnknown(gemini.weekly_pct)) : ("Unknown (" + (gemini.error || "unverified") + ")");
    const gBar = gemini.ok
      ? '<div class="swimlane-bar is-active" style="left:16%;width:34%;"><span class="swimlane-bar-dot"></span><span>Gemini: ' + escapeHtml(fmtPctOrUnknown(gemini.weekly_pct)) + '</span></div>'
      : '<div class="swimlane-bar is-unknown" style="left:18%;width:40%;" title="Unknown ≠ 0% enforced"><span class="swimlane-bar-dot"></span><span>Gemini: Unknown (' + escapeHtml(
        gemini.error || "account_unverified") + ')</span></div>';

    const bUp = !!(svcs.bonsai && svcs.bonsai.up);
    const bSub = bUp ? ("UP :8089 · " + svcs.bonsai.latency_ms + "ms") : "OFFLINE :8089";
    const bBar = bUp
      ? '<div class="swimlane-bar is-done" style="left:10%;width:45%;"><span class="swimlane-bar-dot"></span><span>Bonsai 27B Ready (' + escapeHtml(svcs.bonsai.latency_ms + "ms") + ')</span></div>'
      : '<div class="swimlane-bar is-unknown" style="left:26%;width:28%;"><span class="swimlane-bar-dot"></span><span>Bonsai :8089 Offline</span></div>';

    const onlinePeers = fleetNodes.filter((n) => n.online).length;
    const t3Up = !!(svcs.t3_code && svcs.t3_code.up);
    const flSub = onlinePeers + "/" + fleetNodes.length + " tailnet · T3 " + (t3Up ? "UP" : "OFF");
    const flBar = '<div class="swimlane-bar ' + (t3Up ? "is-done" : "is-fail") + '" style="left:8%;width:52%;"><span class="swimlane-bar-dot"></span><span>Tailnet ' + onlinePeers +
      '/' + fleetNodes.length + ' Online · T3 Code ' + (t3Up ? ("UP " + svcs.t3_code.latency_ms + "ms") : "OFF") + '</span></div>';

    const provGateSub = (teDrain.total_p50_s > 0)
      ? (runList.length + " run · " + qList.length + " q · drain " + fmtEtaRange(teDrain.total_p50_s, teDrain.total_p80_s))
      : (runList.length + " run · " + qList.length + " q · " + (gq.counts ? gq.counts.passed + " pass" : ""));
    host.innerHTML =
      laneHtml(runList.length > 0 ? "accent" : "ok", "CORE Gate", provGateSub, gateBars.join("")) +
      laneHtml(cLed, "Claude", cSub, cBar) +
      laneHtml(xLed, "Codex", xSub, xBar) +
      laneHtml(gLed, "Gemini", gSub, gBar) +
      laneHtml(bUp ? "ok" : "", "Local Bonsai", bSub, bBar) +
      laneHtml(t3Up ? "ok" : "amber", "Tailnet & T3", flSub, flBar);
  }

  function updateLivePrioritizationItems(data) {
    const prs = openPrView(data?.open_prs).visible;
    const gq = (data && data.gate_queue) || {};
    const runMap = {};
    const qMap = {};
    (gq.running || []).forEach((r) => { runMap[String(r.pr)] = r; });
    (gq.queued || []).forEach((q, i) => { qMap[String(q.pr)] = i + 1; });

    LIVE_PRIO_ITEMS = prs.map((pr, idx) => {
      const m = String(pr.mergeable || "UNKNOWN").toUpperCase();
      const isRun = !!runMap[String(pr.number)];
      const qPos = qMap[String(pr.number)] || 0;
      const isConflict = m === "CONFLICTING";
      const isDraft = !!pr.isDraft;
      const coreEssential = isRun || (m === "MERGEABLE" && !isDraft);
      const effort = isRun ? 16 : (qPos > 0 ? Math.min(72, 22 + qPos * 8) : (isConflict ? 78 : (isDraft ? 68 : 42)));
      const impact = isRun ? 95 : (isConflict ? 86 : (coreEssential ? Math.max(70, 90 - idx * 3) : (isDraft ? 44 : 64)));
      const cost = isRun ? 1 : (isConflict ? 3 : (isDraft ? 3 : 2));
      const cat = isRun ? "CORE RUNNING" : (qPos > 0 ? ("QUEUE #" + qPos) : (isConflict ? "CONFLICT" : (isDraft ? "DRAFT" : m)));
      return {
        id: "pr-" + pr.number,
        prNumber: pr.number,
        url: pr.url || "",
        headShort: pr.head_short || "—",
        mergeable: m,
        isDraft: isDraft,
        title: "#" + pr.number + " " + String(pr.title || "PR").slice(0, 34),
        fullTitle: "#" + pr.number + " " + String(pr.title || ""),
        category: cat,
        coreEssential: coreEssential,
        viabilityWeight: coreEssential ? 16 : 6,
        effort: effort,
        impact: impact,
        cost: cost,
        summary: "HEAD " + (pr.head_short || "—") + " · Mergeable: " + m + (isDraft ? " · Draft" : " · Ready") + (isRun ? " · Currently running CORE gate" : (qPos > 0 ?
          " · Position #" + qPos + " in CORE queue" : ""))
      };
    });

    if (LIVE_PRIO_ITEMS.length > 0 && !LIVE_PRIO_ITEMS.some((it) => it.id === state.prioritization.selectedId)) {
      state.prioritization.selectedId = LIVE_PRIO_ITEMS[0].id;
    }
  }

