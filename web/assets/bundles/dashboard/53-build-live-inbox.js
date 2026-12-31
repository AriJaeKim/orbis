    const freshList = [
      {
        id: "claude",
        name: "Claude",
        category: "Cloud",
        short: "5h Session",
        bar2Label: "7d Weekly",
        bar1NaText: cNoOpen5h ? "Idle (no open 5h window)" : null,
        pace: cLevel === "STOP" || cUnknown || claude.stale ? "Hold" : paceFromGate("anthropic", c7, c7Exp, cLevel === "WARN" ? "Slow" : "Auto"),
        win5h: c5,
        expected5h: c5Exp,
        win7d: c7,
        expected7d: c7Exp,
        unknown: cUnknown,
        stale: Boolean(claude.stale || claude.last_error?.error),
        cached: Boolean(claude.cached),
        liveOnline: !cUnknown,
        remainingText: cUnknown
          ? ("Unknown (" + (claude.error || "no reading") + ")")
          : (claude.session_left_s != null
              ? ("5h resets in " + fmtDurShort(claude.session_left_s))
              : (cNoOpen5h
                  ? "5h idle · next message opens window"
                  : ("Reset " + fmtClockShort(claude.session_resets_at)))),
        simpleNote: meterNote(claude, cUnknown, cUnknown
          ? "Meter unavailable — Unknown ≠ 0% enforced"
          : (cLevel === "STOP"
              ? ("STOP — 5h window at " + fmtPctOrUnknown(c5) + ", resets " + fmtClockShort(claude.session_resets_at))
              : ("Live " + (claude.source || "meter") + " · 7d " + fmtPctOrUnknown(c7)))),
        resetText: cUnknown
          ? "Unknown"
          : ((c5 != null ? ("5h " + (claude.session_window || fmtClockShort(claude.session_resets_at)) + " · ") : "") + "7d " + fmtDateTimeShort(claude.weekly_resets_at)),
        color: cColor,
        liveLevel: cLevel,
        enabledOnOverview: true
      },
      {
        id: "codex",
        name: "Codex",
        category: "Cloud",
        short: xWeeklyOnly ? "Session (7d plan)" : "5h Session",
        bar2Label: "7d Weekly",
        bar1NaText: xWeeklyOnly ? "N/A (7d plan)" : null,
        pace: xUnknown || codex.stale ? "Hold" : paceFromGate("openai", x7, x7Exp, "Auto"),
        win5h: x5,
        expected5h: x5Exp,
        win7d: x7,
        expected7d: x7Exp,
        unknown: xUnknown,
        stale: Boolean(codex.stale || codex.last_error?.error),
        cached: Boolean(codex.cached),
        liveOnline: !xUnknown,
        remainingText: xUnknown
          ? ("Unknown (" + (codex.error || "no reading") + ")")
          : (codex.session_left_s != null
              ? ("5h resets in " + fmtDurShort(codex.session_left_s))
              : (codex.weekly_left_s != null
                  ? ("7d resets in " + fmtDurShort(codex.weekly_left_s))
                  : (codex.weekly_resets_at ? ("Reset " + fmtDateTimeShort(codex.weekly_resets_at)) : "Live meter OK"))),
        simpleNote: meterNote(codex, xUnknown, xUnknown
          ? "Codex meter unavailable — Unknown ≠ 0%"
          : ("Plan: " + (codex.plan_type || "live") + " · Source: " + (codex.source || "app-server"))),
        resetText: xUnknown
          ? "Unknown"
          : ([
              x5 != null && codex.session_resets_at ? ("5h " + fmtClockShort(codex.session_resets_at)) : "",
              x7 != null && codex.weekly_resets_at ? ("7d " + fmtDateTimeShort(codex.weekly_resets_at)) : ""
            ].filter(Boolean).join(" · ") || "Unknown"),
        color: xColor,
        enabledOnOverview: true
      },
      {
        id: "gemini",
        name: "Gemini",
        category: "Cloud",
        short: "5h / Rolling",
        bar2Label: "7d Weekly",
        pace: gUnknown || gemini.stale ? "Hold" : paceFromGate("gemini", g7, g7Exp, "Auto"),
        win5h: g5,
        expected5h: g5Exp,
        win7d: g7,
        expected7d: g7Exp,
        unknown: gUnknown,
        stale: Boolean(gemini.stale || gemini.last_error?.error),
        cached: Boolean(gemini.cached),
        liveOnline: !gUnknown,
        remainingText: gUnknown
          ? ("Unknown (" + (gemini.error || "unverified") + ")")
          : (gemini.session_left_s != null ? ("5h resets in " + fmtDurShort(gemini.session_left_s)) : "Live meter OK"),
        simpleNote: meterNote(gemini, gUnknown, gUnknown
          ? "Unknown ≠ 0% — telemetry unverified (" + (gemini.error || "unknown") + ")"
          : ("Live " + (gemini.source || "agy_cli") + " · 7d " + fmtPctOrUnknown(g7))),
        resetText: gUnknown ? ("Checked " + fmtClockShort(gemini.checked_at)) : ("5h " + fmtClockShort(gemini.session_resets_at) + " · 7d " + fmtDateTimeShort(gemini.weekly_resets_at)),
        color: gColor,
        enabledOnOverview: true
      },
      (() => {
        const clb = provs.colab || {};
        const clbOk = !!clb.ok && clb.used_pct != null;
        const clbDailyPct = clbOk && clb.daily_used_pct != null ? Number(clb.daily_used_pct) : null;
        const clbDayExpPct = clbOk && clb.day_elapsed_pct != null ? Number(clb.day_elapsed_pct) : null;
        const clbUsedPct = clbOk ? Number(clb.used_pct) : null;
        const clbExpPct = clbOk && clb.month_elapsed_pct != null ? Number(clb.month_elapsed_pct) : null;
        const clbLevel = String(clb.pace_level || "unknown");
        const clbPace = !clbOk ? "Hold"
          : (clbLevel === "at_cap" ? "Hold"
          : (clbLevel === "under_pace" ? "Catch Up"
          : (clbLevel === "over_pace" ? "Step Down" : "Auto")));
        const clbColor = !clbOk ? "amber"
          : (clbLevel === "at_cap" ? "danger"
          : (clbLevel === "over_pace" ? "amber" : "ok"));
        const clbTotal = clb.ok && clb.coverage_complete !== false
          ? ("Remaining CUs: " + (clb.remaining_cu ?? clb.banked_cu ?? "?") + " / Total CUs: " + (clb.total_cu ?? clb.banked_cu ?? "?"))
          : "Total CUs: unknown";
        const clbDaily = clbOk
          ? ("~" + Math.round(Number(clb.daily_target_cu || 0)) + " CU/day · " + Math.round(Number(clb.days_remaining || 0)) + "d left")
          : "Check Colab ledger";
        return {
          id: "colab",
          name: "Colab (CLB)",
          category: "Cloud",
          short: "Daily CUs",
          bar2Label: "Monthly Pace (Google AI Plan)",
          pace: clbPace,
          win5h: clbDailyPct,
          expected5h: clbDayExpPct,
          win7d: clbUsedPct,
          expected7d: clbExpPct,
          unknown: !clbOk,
          liveOnline: clbOk,
          remainingText: clbTotal,
          simpleNote: clbOk ? (clbTotal + " · " + (clb.recommended_action || clbDaily)) : "Colab CU telemetry unavailable",
          resetText: clbDaily,
          color: clbColor,
          enabledOnOverview: true
        };
      })(),
      {
        id: "bonsai",
        name: "Local Bonsai",
        category: "Local",
        short: "Host RAM",
        bar2Label: "Commit RAM",
        pace: bonsaiUp ? "Auto" : "Hold",
        win5h: ramPct,
        expected5h: 90,
        win7d: commitPct,
        expected7d: 90,
        unknown: ramPct == null,
        liveOnline: bonsaiUp,
        remainingText: bonsaiUp ? ("UP :8089 · " + bonsaiLat) : "OFFLINE :8089",
        simpleNote: bonsaiUp
          ? ("Local 27B server online (" + bonsaiLat + ") · RAM " + fmtPctOrUnknown(ramPct))
          : ("Bonsai :8089 stopped · Host RAM " + (hw.ram ? hw.ram.used_gb + "/" + hw.ram.total_gb + " GB" : "Unknown")),
        resetText: hw.ram ? ("RAM " + hw.ram.used_gb + " / " + hw.ram.total_gb + " GB") : "Host RAM unknown",
        color: bonsaiUp ? "ok" : "amber",
        proOnly: true,
        enabledOnOverview: true
      },
      (() => {
        const q4 = svcs.qwen4_local || {};
        const q4Up = !!q4.up;
        const q4Lat = q4.latency_ms != null ? (q4.latency_ms + "ms") : "0ms";
        return {
          id: "qwen4",
          name: "Local Qwen4",
          category: "Local",
          short: "Host RAM",
          bar2Label: "Commit RAM",
          bar1NaText: q4Up ? "UP" : "OFFLINE",
          pace: q4Up ? "Auto" : "Hold",
          win5h: ramPct,
          expected5h: 90,
          win7d: commitPct,
          expected7d: 90,
          unknown: ramPct == null,
          liveOnline: q4Up,
          remainingText: q4Up ? ("UP :8096 · " + q4Lat) : "OFFLINE :8096",
          simpleNote: q4Up
            ? ("Qwen4 35B Abliterated online (" + q4Lat + ") · RAM " + fmtPctOrUnknown(ramPct))
            : ("Qwen4 :8096 stopped · Host RAM " + (hw.ram ? hw.ram.used_gb + "/" + hw.ram.total_gb + " GB" : "Unknown")),
          resetText: hw.ram ? ("RAM " + hw.ram.used_gb + " / " + hw.ram.total_gb + " GB") : "Host RAM unknown",
          color: q4Up ? "ok" : "amber",
          proOnly: true,
          enabledOnOverview: true
        };
      })(),
      {
        id: "t3-code",
        name: "T3 Code Host",
        category: "Harness",
        short: "Host CPU",
        bar2Label: "Disk C: Used",
        pace: t3Up ? "Auto" : "Hold",
        win5h: cpuPct,
        expected5h: 85,
        win7d: diskPct,
        expected7d: 90,
        unknown: cpuPct == null && diskPct == null,
        liveOnline: t3Up,
        remainingText: t3Up ? ("UP :3773 · " + t3Lat) : "OFFLINE :3773",
        simpleNote: (t3Up ? "T3 Code bridge online" : "T3 Code :3773 offline") + (hw.disk_c ? (" · " + hw.disk_c.free_gb + " GB free") : ""),
        resetText: hw.disk_c ? (hw.disk_c.free_gb + " GB free on C:") : "Disk unknown",
        color: t3Up ? "violet" : "amber",
        proOnly: true,
        enabledOnOverview: false
      },
      {
        id: "ollama",
        name: "Ollama Local",
        category: "Local",
        short: "Port :11434",
        bar2Label: "Host RAM",
        bar1NaText: ollamaUp ? "UP" : "OFFLINE",
        pace: ollamaUp ? "Auto" : "Hold",
        win5h: null,
        expected5h: null,
        win7d: ramPct,
        expected7d: 90,
        unknown: !ollamaUp,
        liveOnline: ollamaUp,
        remainingText: ollamaUp ? ("UP :11434 · " + (svcs.ollama.latency_ms || 0) + "ms") : "OFFLINE :11434",
        simpleNote: ollamaUp ? "Ollama local runtime reachable" : "Not running on 127.0.0.1:11434",
        resetText: ollamaUp ? "Local TCP OK" : "TCP closed",
        color: ollamaUp ? "ok" : "muted",
        proOnly: true,
        enabledOnOverview: false
      }
    ];

    const refillStatus = document.getElementById("fwxRefillStatus"), refillState = data?.slot_refill;
    if (refillStatus && refillState) {
      const refillSummary = refillState.summary && typeof refillState.summary === "object" ? refillState.summary : refillState;
      const refillEnabled = refillSummary.enabled ?? refillState.enabled;
      const refillSource = refillSummary.source ?? refillState.source;
      const refillActive = refillSummary.active_slots ?? refillState.active_slots ?? "unknown";
      const refillTarget = refillSummary.min_active_streams ?? refillState.min_active_streams ?? "unknown";
      const refillEffective = refillSummary.effective_slots ?? refillSummary.effective_target_slots ?? refillState.effective_slots ?? refillState.effective_target_slots;
      const refillTargetLabel = Number.isFinite(refillEffective)
        ? (refillEffective + " effective (base " + refillTarget + ")")
        : (refillTarget + " target");
      const refillOpen = refillSummary.open_slots ?? refillState.open_slots ?? "unknown";
      const refillPlanned = refillSummary.planned_refills ?? refillState.planned_refills ?? "unknown";
      const refillDispatch = refillSummary.dispatch_status ?? refillState.dispatch_status ?? "unknown";
      const refillConfigError = refillSource === "config_error" || refillDispatch === "config_error";
      refillStatus.textContent = refillConfigError
        ? "Refill config_error (invalid or unreadable slot-refill config)"
        : refillEnabled === true
        ? (refillSource === "external_input" ? "External input" : "Daemon") + " | " +
          refillActive + " active / " + refillTargetLabel + " | " +
          refillOpen + " open | " + refillPlanned + " planned | " + refillDispatch +
          (refillSummary.burn_active === true ? " | burn: " + (refillEffective ?? "unknown") + " parallel (floor " +
            (refillSummary.burn_mode_floor ?? "unknown") + ")" : "")
        : refillEnabled === false
        ? "Refill disabled"
        : "Refill status unknown";
    }

    // Apply explicit persisted provider_pacing overrides from /v1/toggles
    const savedPacing = (data && data.toggles && data.toggles.provider_pacing && typeof data.toggles.provider_pacing === "object")
      ? data.toggles.provider_pacing
      : {};
    const paceOverrideLabel = Object.fromEntries(window.ORBIS_PACING_MODES.map((m) => [m.wire, m.label]));
    // Preserve user visibility & ordering from state.providers
    const prevById = {};
    state.providers.forEach((p, idx) => { prevById[p.id] = { enabled: p.enabledOnOverview, order: idx }; });
    const customProvs = state.providers.filter((p) => p.custom);
    const merged = freshList.map((fp, idx) => {
      const savedRow = savedPacing[fp.id];
      const savedMode = savedRow && typeof savedRow.mode === "string" ? savedRow.mode.trim().toLowerCase() : "";
      if (savedMode && savedMode !== "auto" && savedMode !== "normal") {
        fp.pace = paceOverrideLabel[savedMode] || savedMode;
        fp.paceIsAuto = false;
      } else {
        fp.paceIsAuto = true;
      }
      const prev = prevById[fp.id];
      if (prev) {
        fp.enabledOnOverview = prev.enabled;
        fp._ord = prev.order;
      } else {
        fp._ord = 100 + idx;
      }
      return fp;
    });
    merged.sort((a, b) => a._ord - b._ord);
    merged.forEach((m) => { delete m._ord; });
    return merged.concat(customProvs);
  }

  function buildLiveInbox(data) {
    const items = [];
    const provs = (data && data.providers) || {};
    const claude = provs.claude || {};
    const gemini = provs.gemini || {};
    const gq = (data && data.gate_queue) || {};
    const tg = (data && data.team_gate) || {};
    const hw = (data && data.hardware) || {};
    const nowTime = fmtClockShort(data && data.generated_at);

    if (String(provs.level || "").toUpperCase() === "STOP" || (claude.ok && claude.session_pct >= 95)) {
      items.push({
        id: "live-claude-stop-" + (claude.session_resets_at || provs.pace_line || claude.session_pct),
        kind: "blocker",
        kindLabel: "Quota STOP",
        title: "Claude 5h Window at " + fmtPctOrUnknown(claude.session_pct) + " — Resets " + fmtClockShort(claude.session_resets_at),
        body: provs.pace_line || "Session quota at ceiling. Hold new Claude launches until reset.",
        time: nowTime,
        unread: true,
        status: "pending"
      });
    }

    const { conflicts } = openPrView(data?.open_prs);
    if (conflicts.length > 0) {
      items.push({
        id: "live-pr-conflicts-" + JSON.stringify(conflicts.map((p) => [
          p.repo, p.number, p.headRefOid || p.head_sha || p.head || p.head_short || p.updatedAt || p.updated_at, p.mergeable
        ]).sort()),
        kind: "decision",
        needs_response: true,
        kindLabel: "Rebase Needed",
        title: conflicts.length + " Open FW PR" + (conflicts.length > 1 ? "s" : "") + " Conflicting",
        body: conflicts.map((p) => "#" + p.number + " " + p.title).join(" · "),
        time: fmtClockShort(data?.open_prs?.fetched_at),
        unread: true,
        status: "pending"
      });
    }

    const recentFailed = (gq.recent_completed || []).filter((e) => e.state === "failed");
    if (recentFailed.length > 0) {
      const latest = recentFailed[recentFailed.length - 1];
      items.push({
        id: "live-gate-fail-" + JSON.stringify([latest.id, latest.pr, latest.head || latest.head_short, latest.finished_at]),
        kind: "blocker",
        kindLabel: "CORE Fail",
        title: "CORE Gate Failed on PR #" + latest.pr + " (" + (latest.head_short || "—") + ")",
        body: (latest.reason || (latest.failed + " test failures")) + " · Finished " + fmtClockShort(latest.finished_at),
        time: fmtClockShort(latest.finished_at),
        unread: true,
        status: "pending"
      });
    }

    const heldPools = (tg.pools || []).filter((pl) => pl.state === "hold");
    if (heldPools.length > 0) {
      items.push({
        id: "live-team-gate-hold-" + JSON.stringify(heldPools.map((p) => [p.name, p.reason, p.held_at]).sort()),
        kind: "decision",
        needs_response: true,
        kindLabel: "Team Gate Hold",
        title: heldPools.length + " Pool" + (heldPools.length > 1 ? "s" : "") + " Held by Team Gate",
        body: heldPools.map((pl) => pl.name + " (" + pl.reason + (pl.gap_pts != null ? ", gap " + pl.gap_pts + " pts" : "") + ")").join(" · "),
        time: fmtClockShort(tg.observed_at),
        unread: false,
        status: "pending"
      });
    }

    if (!gemini.ok) {
      items.push({
        id: "live-gemini-unknown-" + (gemini.error || "unknown"),
        kind: "digest",
        kindLabel: "Unknown ≠ 0%",
        title: "Gemini Telemetry Unverified (" + (gemini.error || "unknown") + ")",
        body: "Fleet Watch enforces Unknown ≠ 0%: Gemini quota is displayed as Unknown until verified by agy_cli.",
        time: fmtClockShort(gemini.checked_at),
        unread: false,
        status: "none"
      });
    }

    if (hw.disk_c && hw.disk_c.used_pct != null && hw.disk_c.used_pct >= 90) {
      items.push({
        id: "live-disk-high-" + hw.disk_c.used_pct,
        kind: "digest",
        kindLabel: "Disk Watch",
        title: "Disk C: at " + hw.disk_c.used_pct + "% (" + hw.disk_c.free_gb + " GB free)",
        body: hw.disk_c.used_gb + " GB used of " + hw.disk_c.total_gb + " GB total on this host.",
        time: nowTime,
        unread: false,
        status: "none"
      });
    }

    if ((gq.running || []).length > 0) {
      const r = gq.running[0];
      items.push({
        id: "live-gate-running-" + JSON.stringify([r.id, r.pr, r.head || r.head_short, r.started_at]),
        kind: "milestone",
        kindLabel: "CORE Active",
        title: "CORE Gate Running PR #" + r.pr + " (" + (r.head_short || "—") + ")",
        body: "Running on " + (r.runner_host || "local") + " · Elapsed " + fmtDurShort(r.elapsed_s) + " · " + (gq.queued || []).length + " queued behind it.",
        time: fmtClockShort(r.started_at),
        unread: false,
        status: "none"
      });
    }

    (Array.isArray(state.wakeInboxEvents) ? state.wakeInboxEvents : []).slice(-15).reverse().forEach((ev) => {
      if (!ev || typeof ev !== "object") return;
      const kindStr = String(ev.kind || "event");
      const needsDec = /approval|decision|conflict|failed|error/i.test(kindStr);
      items.push({
        id: "wake-" + (ev.emitted_at || (ev.sequence == null && ev.id == null)
          ? JSON.stringify([ev.sequence, ev.id, ev.thread_id, kindStr, ev.emitted_at || ev.timestamp || ev.created_at_ms, ev.summary])
          : String(ev.sequence ?? ev.id)),
        kind: needsDec ? "decision" : "milestone",
        needs_response: false,
        kindLabel: "Wake · " + kindStr,
        title: String(ev.summary || ev.title || (kindStr + (ev.thread_id ? " · " + ev.thread_id : ""))),
        body: (ev.thread_id ? "Thread " + ev.thread_id + " · " : "") + "Wake sequence #" + (ev.sequence ?? "?"),
        time: fmtClockShort(ev.emitted_at || ev.created_at_ms || ev.timestamp || (data && data.generated_at)),
        unread: true,
        status: "pending"
      });
    });
    // Preserve local read/ack flags by ID (in-memory + persisted acks)
    const savedById = Object.assign({}, state.inboxAcks || {});
    state.inboxItems.forEach((it) => { if (it && it.id) savedById[it.id] = it; });
    return items.map((it) => {
      const prev = savedById[it.id];
      if (!prev) return it;
      return Object.assign({}, it, {
        unread: typeof prev.unread === "boolean" ? prev.unread : it.unread,
        status: prev.status || it.status
      });
    });
  }

