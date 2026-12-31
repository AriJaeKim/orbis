  /* ──────────────────────────────────────────────────────────
     LIVE EXECUTION CONSOLE (Subagents, Thinking & Stream Log)
     ────────────────────────────────────────────────────────── */
  const promptConsoleState = {
    open: false,
    filter: "all",
    startedAtMs: 0,
    finishedAtMs: 0,
    phase: "READY",
    clockTimer: null,
    stepTimers: [],
    runId: 0,
    lastPrompt: "",
    lastEnv: "Local Host",
    lastSel: null,
    lastHandled: false,
    lastChanges: [],
    lastClarify: false,
    lastDelSum: null,
    lastLiveSig: "",
    entries: []
  };

  function pcFormatClock(d) {
    const dt = d instanceof Date ? d : new Date();
    const pad = (n) => (n < 10 ? "0" + n : String(n));
    return pad(dt.getHours()) + ":" + pad(dt.getMinutes()) + ":" + pad(dt.getSeconds());
  }

  function pcClearTimers() {
    if (promptConsoleState.clockTimer) {
      fwStopInterval(promptConsoleState.clockTimer);
      promptConsoleState.clockTimer = null;
    }
    promptConsoleState.stepTimers.forEach((id) => window.clearTimeout(id));
    promptConsoleState.stepTimers = [];
  }

  function pcUpdateElapsed() {
    const el = $("pcElapsed");
    if (!promptConsoleState.startedAtMs) return;
    const endMs = promptConsoleState.finishedAtMs || Date.now();
    const sec = Math.max(0, (endMs - promptConsoleState.startedAtMs) / 1000);
    const label = sec.toFixed(1) + "s";
    if (el) el.textContent = label;
    const minSum = $("pcMinSummary");
    if (minSum) {
      const sel = promptConsoleState.lastSel;
      const modelTxt = sel ? sel.resolvedModel : "Auto";
      minSum.textContent = promptConsoleState.phase + " · " + label + " · " + modelTxt;
    }
  }

  function pcSetPhase(phase) {
    promptConsoleState.phase = phase;
    const badge = $("pcPhaseBadge");
    const led = $("pcStatusLed");
    if (badge) {
      badge.textContent = phase;
      badge.className = "pc-phase-badge mono " + (
        phase === "THINKING" ? "is-thinking" :
        phase === "SUBAGENTS" ? "is-subagents" :
        phase === "LIVE SYNC" ? "is-sync" :
        phase === "READY" ? "is-ready" : "is-routing"
      );
    }
    if (led) {
      led.className = "led " + (phase === "READY" ? "ok" : (phase === "SUBAGENTS" ? "amber" : "accent"));
    }
    pcUpdateElapsed();
  }

  function pcUpdateLogCount() {
    const countEl = $("pcLogCount");
    const logEl = $("promptConsoleLog");
    if (!countEl || !logEl) return;
    const total = promptConsoleState.entries.length;
    const viewBadge = $("pcViewBadge");
    if (viewBadge) viewBadge.textContent = pcIsThinkingOnlyMode() ? "Thinking" : "Full log";
    if (pcIsThinkingOnlyMode()) {
      const clean = logEl.querySelectorAll('.pc-log-line[data-pc-clean="1"]').length;
      countEl.textContent = clean + (clean === 1 ? " thinking line" : " thinking lines");
      return;
    }
    if (promptConsoleState.filter === "all") {
      countEl.textContent = total + (total === 1 ? " line" : " lines");
    } else {
      const visible = logEl.querySelectorAll(".pc-log-line:not(.is-filtered-out)").length;
      countEl.textContent = visible + "/" + total + " lines";
    }
  }

  function pcApplyFilter(nextFilter) {
    const valid = nextFilter === "subagents" || nextFilter === "thinking" || nextFilter === "events" ? nextFilter : "all";
    promptConsoleState.filter = valid;
    const wrap = $("pcFilterChips");
    if (wrap) {
      wrap.querySelectorAll("[data-pc-filter]").forEach((btn) => {
        const active = btn.getAttribute("data-pc-filter") === valid;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-pressed", String(active));
      });
    }
    const logEl = $("promptConsoleLog");
    if (logEl) {
      logEl.querySelectorAll(".pc-log-line").forEach((line) => {
        const cat = line.getAttribute("data-pc-cat") || "events";
        const hide = valid !== "all" && cat !== valid;
        line.classList.toggle("is-filtered-out", hide);
      });
    }
    pcUpdateLogCount();
  }

  /* Default mode keeps the Live Console to thinking/reasoning/status lines; other modes show everything. */
  const PC_THINKING_ONLY_MODE = "default";
  const PC_THINKING_TAGS = new Set(["THINK", "THINKING", "REASON", "PLAN", "STATUS", "DONE", "READY", "ERROR", "WARN"]);
  const PC_NOISE_RE = new RegExp(
    "^\\s*[\\[{]|```|\"[\\w-]+\"\\s*:|(^|\\s)\\$\\s|\\b(tool_use|tool_result|tool_call|function_call|stdout|stderr|exit code)\\b|\\b(Bash|" +
    "Read|Edit|Write|Grep|Glob)\\(|\\b(curl|npm|npx|pnpm|git|python|node|powershell|pwsh|bash)\\s+-?\\w",
    "i");

  function pcIsThinkingOnlyMode() {
    return document.documentElement.getAttribute("data-mode") === PC_THINKING_ONLY_MODE;
  }

  function pcIsCleanThinkingEntry(entry) {
    const tag = String(entry.tag || "").toUpperCase();
    if (entry.cat !== "thinking" && !PC_THINKING_TAGS.has(tag)) return false;
    return !PC_NOISE_RE.test(String(entry.msg || ""));
  }

  function pcAppendLiveLine(msg) {
    const feed = $("promptConsoleLiveFeed");
    if (!feed) return;
    const empty = feed.querySelector(".pc-trace-empty");
    if (empty) empty.remove();
    const ts = pcFormatClock(new Date());
    const row = document.createElement("div");
    row.className = "pc-log-line pc-live-line";
    const tsSpan = document.createElement("span");
    tsSpan.className = "pc-log-ts";
    tsSpan.textContent = "[" + ts + "]";
    const tagSpan = document.createElement("span");
    tagSpan.className = "pc-log-tag is-live";
    tagSpan.textContent = "[LIVE]";
    const msgSpan = document.createElement("span");
    msgSpan.className = "pc-log-msg";
    msgSpan.textContent = String(msg || "");
    row.appendChild(tsSpan);
    row.appendChild(tagSpan);
    row.appendChild(msgSpan);
    feed.appendChild(row);
    while (feed.childElementCount > 20 && feed.firstChild) {
      feed.removeChild(feed.firstChild);
    }
    feed.scrollTop = feed.scrollHeight;
  }

  function pcAppendLog(tag, cat, msg) {
    if (String(tag || "").toUpperCase() === "LIVE") {
      pcAppendLiveLine(msg);
      return;
    }
    const logEl = $("promptConsoleLog");
    if (!logEl) return;
    const ts = pcFormatClock(new Date());
    const entry = { ts, tag: String(tag || "LIVE"), cat: String(cat || "events"), msg: String(msg || "") };
    promptConsoleState.entries.push(entry);

    const row = document.createElement("div");
    row.className = "pc-log-line";
    row.setAttribute("data-pc-cat", entry.cat);
    row.setAttribute("data-pc-clean", pcIsCleanThinkingEntry(entry) ? "1" : "0");
    if (promptConsoleState.filter !== "all" && promptConsoleState.filter !== entry.cat) {
      row.classList.add("is-filtered-out");
    }

    const tsSpan = document.createElement("span");
    tsSpan.className = "pc-log-ts";
    tsSpan.textContent = "[" + entry.ts + "]";

    const tagSpan = document.createElement("span");
    tagSpan.className = "pc-log-tag is-" + entry.tag.toLowerCase();
    tagSpan.textContent = "[" + entry.tag + "]";

    const msgSpan = document.createElement("span");
    msgSpan.className = "pc-log-msg";
    msgSpan.textContent = entry.msg;

    row.appendChild(tsSpan);
    row.appendChild(tagSpan);
    row.appendChild(msgSpan);
    logEl.appendChild(row);

    while (promptConsoleState.entries.length > 80 && logEl.firstChild) {
      promptConsoleState.entries.shift();
      logEl.removeChild(logEl.firstChild);
    }
    logEl.scrollTop = logEl.scrollHeight;
    pcUpdateLogCount();
  }

  function pcCreateAgentCard(role, meta, isRunning) {
    const card = document.createElement("div");
    card.className = "pc-agent-card" + (isRunning ? " is-running" : "");

    const top = document.createElement("div");
    top.className = "pc-agent-top";

    const led = document.createElement("span");
    led.className = "led " + (isRunning ? "accent" : "ok");

    const roleEl = document.createElement("span");
    roleEl.className = "pc-agent-role";
    roleEl.textContent = role;

    const stateEl = document.createElement("span");
    stateEl.className = "pc-agent-state mono " + (isRunning ? "is-running" : "is-done");
    stateEl.textContent = isRunning ? "running" : "done";

    top.appendChild(led);
    top.appendChild(roleEl);
    top.appendChild(stateEl);

    const metaEl = document.createElement("div");
    metaEl.className = "pc-agent-meta mono";
    metaEl.textContent = meta;

    card.appendChild(top);
    card.appendChild(metaEl);
    return card;
  }

  function pcRenderSubagents(data) {
    const host = $("promptConsoleSubagents");
    if (!host) return;
    host.textContent = "";

    const sel = promptConsoleState.lastSel || resolveComposerSelection();
    const delSum = promptConsoleState.lastDelSum || getDelegationSummary();
    const isActivePhase = promptConsoleState.phase !== "READY";
    const d = data || liveData || {};
    const gq = d.gate_queue || {};
    const running = Array.isArray(gq.running) ? gq.running : [];
    const queued = Array.isArray(gq.queued) ? gq.queued : [];
    const wtInfo = fwNormalizeWorktrees(d.worktrees);
    const wts = wtInfo.items || [];
    const hooks = d.hooks || {};

    // 1. Primary Router / Orchestrator worker
    const primaryRole = promptConsoleState.lastHandled ? "UI Config Applier" : "Primary Router";
    const primaryMeta = sel.resolvedFamily + " · " + sel.resolvedModel + " (" + sel.resolvedEffort + ")";
    host.appendChild(pcCreateAgentCard(primaryRole, primaryMeta, isActivePhase));

    // 2. Delegation pool or Safety Hook Guard
    if (state.delegation && state.delegation.enabled && state.delegation.mode !== "off") {
      host.appendChild(pcCreateAgentCard(
        "Subagent Pool",
        delSum.meta.short + " · " + promptConsoleState.lastEnv,
        isActivePhase && !promptConsoleState.lastHandled
      ));
    } else {
      const hkActive = guardSummary(hooks);
      host.appendChild(pcCreateAgentCard("Safety Guard", hkActive, false));
    }

    // 3. Real /v1/live CORE Gate runner(s)
    if (running.length > 0) {
      running.slice(0, 2).forEach((r) => {
        const elap = Number.isFinite(r.elapsed_s) && r.elapsed_s >= 0
          ? ((secs) => Math.floor(secs / 60) + "m " + (secs % 60) + "s")(Math.round(r.elapsed_s))
          : "active";
        host.appendChild(pcCreateAgentCard(
          "CORE Gate #" + String(r.pr || "?"),
          (r.runner_host || "local") + " · " + (r.head_short || "head") + " · " + elap,
          true
        ));
      });
    } else {
      host.appendChild(pcCreateAgentCard("CORE Gate", "Idle · 0 running · " + queued.length + " queued", false));
    }

    // 4. Real /v1/live Worktrees & Queue
    const wtLabel = worktreeCountLabel(wtInfo);
    const latestWt = wtInfo.unavailable ? "unavailable" : (wts.length > 0 && wts[0] && wts[0].name ? wts[0].name : "clean");
    host.appendChild(pcCreateAgentCard("Worktrees (" + wtLabel + ")", queued.length + " queued · " + latestWt, queued.length > 0));
  }

  function pcBuildLiveHeadroomText(data) {
    const d = data || liveData || {};
    const provs = d.providers || {};
    const hw = d.hardware || {};
    const parts = [];
    if (provs.claude && provs.claude.ok) {
      const s5 = provs.claude.session_pct != null ? Math.round(provs.claude.session_pct) + "%" : "?";
      const w7 = provs.claude.weekly_pct != null ? Math.round(provs.claude.weekly_pct) + "%" : "?";
      parts.push("Claude " + s5 + " 5h / " + w7 + " 7d");
    } else {
      parts.push("Claude unknown");
    }
    if (provs.codex && provs.codex.ok) {
      const cw = provs.codex.weekly_pct != null ? Math.round(provs.codex.weekly_pct) + "%" : "?";
      parts.push("Codex " + cw + " 7d");
    }
    if (hw.ram && hw.ram.used_pct != null) {
      parts.push("RAM " + Math.round(hw.ram.used_pct) + "% (commit " + Math.round(hw.ram.commit_pct || 0) + "%)");
    }
    if (provs.level) {
      parts.push("Pace: " + String(provs.level));
    }
    return parts.join(" · ");
  }

  const PC_SECTIONS_KEY = "fw_pc_sections_v1";
  const pcSectionsState = (() => {
    const def = { live: true, subagents: true, thinking: true, events: true };
    try {
      const saved = JSON.parse(localStorage.getItem(PC_SECTIONS_KEY) || "null");
      if (saved && typeof saved === "object") {
        ["live", "subagents", "thinking", "events"].forEach((k) => {
          if (typeof saved[k] === "boolean") def[k] = saved[k];
        });
      }
    } catch (_) {}
    return def;
  })();

  function pcApplySectionVisibility() {
    const map = {
      live: $("pcSecLive"),
      subagents: $("pcSecSubagents"),
      thinking: $("pcSecThinking"),
      events: $("pcSecEvents")
    };
    Object.keys(map).forEach((k) => {
      if (map[k]) map[k].hidden = !pcSectionsState[k];
    });
    const wrap = $("pcSectionToggles");
    if (wrap) {
      wrap.querySelectorAll("[data-pc-sec]").forEach((btn) => {
        const key = btn.getAttribute("data-pc-sec");
        const on = !!pcSectionsState[key];
        btn.classList.toggle("is-on", on);
        btn.setAttribute("aria-pressed", String(on));
      });
    }
  }

  (function initPcSectionToggles() {
    const wrap = $("pcSectionToggles");
    if (wrap) {
      wrap.addEventListener("click", (e) => {
        const btn = e.target.closest("[data-pc-sec]");
        if (!btn) return;
        e.stopPropagation();
        const key = btn.getAttribute("data-pc-sec");
        if (!key || !(key in pcSectionsState)) return;
        pcSectionsState[key] = !pcSectionsState[key];
        try { localStorage.setItem(PC_SECTIONS_KEY, JSON.stringify(pcSectionsState)); } catch (_) {}
        pcApplySectionVisibility();
      });
    }
    pcApplySectionVisibility();
  })();

  function pcRenderThinking(data) {
    const body = $("promptConsoleThinkingBody");
    const meta = $("pcThinkingMeta");
    if (!body) return;
    body.textContent = "";

    const d = data || liveData || {};
    const traces = Array.isArray(d.thinking_traces) ? d.thinking_traces : [];

    if (meta) {
      meta.textContent = traces.length > 0
        ? (traces.length + (traces.length === 1 ? " active trace" : " active traces"))
        : "Idle";
    }

    if (traces.length === 0) {
      const empty = document.createElement("div");
      empty.className = "pc-trace-empty";
      empty.textContent = "No active thinking traces";
      body.appendChild(empty);
      return;
    }

    const kindLabel = (k) => {
      const low = String(k || "").toLowerCase();
      if (low === "reasoning") return "THINK";
      if (low === "command_execution") return "CMD";
      if (low === "dynamic_tool" || low === "mcp_tool_call") return "TOOL";
      if (low === "file_change") return "EDIT";
      if (low === "subagent") return "AGENT";
      return low.toUpperCase().slice(0, 6) || "STEP";
    };

    const list = document.createElement("div");
    list.className = "pc-trace-list";
    traces.slice(0, 12).forEach((t) => {
      const row = document.createElement("div");
      row.className = "pc-trace-row";

      const badge = document.createElement("span");
      const k = kindLabel(t.kind);
      badge.className = "pc-trace-badge mono is-" + k.toLowerCase();
      badge.textContent = k;

      const prov = document.createElement("span");
      prov.className = "pc-trace-prov mono";
      prov.textContent = String(t.provider || "agent");

      const text = document.createElement("span");
      text.className = "pc-trace-summary";
      text.textContent = String(t.summary || "");

      const st = document.createElement("span");
      st.className = "pc-trace-status mono" + (t.status === "running" ? " is-running" : "");
      st.textContent = String(t.status || "active");

      row.appendChild(badge);
      row.appendChild(prov);
      row.appendChild(text);
      row.appendChild(st);
      list.appendChild(row);
    });
    body.appendChild(list);
  }

  function pcComputeLiveSig(data) {
    if (!data) return "";
    const gq = data.gate_queue || {};
    const running = Array.isArray(gq.running) ? gq.running : [];
    const queued = Array.isArray(gq.queued) ? gq.queued : [];
    const provs = data.providers || {};
    const hw = data.hardware || {};
    return [
      data.generated_at || "",
      running.map((r) => r.pr + ":" + Math.floor((r.elapsed_s || 0) / 30)).join(","),
      queued.length,
      provs.claude && provs.claude.weekly_pct,
      provs.codex && provs.codex.weekly_pct,
      hw.ram && Math.round(hw.ram.used_pct || 0)
    ].join("|");
  }

