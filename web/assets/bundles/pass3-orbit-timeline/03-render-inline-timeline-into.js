  function renderInlineTimelineInto(host, snap, delegateSnapshot) {
    if (!host) return;
    const openKeys = new Set();
    host.querySelectorAll("details.fw-p3-row[open][data-row-key]").forEach((el) => {
      openKeys.add(el.getAttribute("data-row-key"));
    });

    // Compare the actual display fields, keeping each unchanged row and its focus.
    const rows = [];
    const oldRows = new Map(Array.from(host.children, row => [row.dataset.rowKey, row]));
    function timelineRow(opts) {
      const old = oldRows.get(opts.key);
      oldRows.delete(opts.key);
      const saved = old?._fwRow;
      if (saved && Object.keys(opts).every(k => k === "openKeys" || opts[k] === saved[k])) return old;
      const row = buildCollapsibleRow(opts);
      row._fwRow = { ...opts, openKeys: null };
      return row;
    }

    /* 0. Offline Pending-Connection row */
    if (snap && (snap.pending_connection === true || snap.status === "pending_connection")) {
      const det = timelineRow({
        key: "pending_connection",
        cls: "is-pending-conn",
        icon: "clock",
        title: "Pending send · waiting for connection",
        pillText: "Offline queued",
        pillCls: "is-amber",
        detail: snap.prompt
          ? ("Queued prompt will send automatically when Tailscale /v1/live reconnects:\n" + snap.prompt)
          : "Queued prompt will send automatically when Tailscale /v1/live reconnects.",
        openKeys: openKeys
      });
      rows.push(det);
    }

    /* 1. Collapsible Thinking / Reasoning summary rows (strictly real events/telemetry) */
    const rawEvents = Array.isArray(snap && snap.events) ? snap.events : [];
    const thinkingEvents = rawEvents.filter((e) => {
      const k = String((e && e.kind) || "").toLowerCase();
      return k === "thinking" || k === "reasoning";
    });
    const seenThink = new Set();

    thinkingEvents.forEach((ev, idx) => {
      const text = String(ev.detail || ev.title || "").trim();
      if (!text) return;
      const sig = text.slice(0, 60).toLowerCase();
      if (seenThink.has(sig)) return;
      seenThink.add(sig);
      const summaryLine = summarizeOneLine(
        ev.title && !/^thinking$/i.test(ev.title) ? ev.title : text,
        82
      );
      rows.push(timelineRow({
        key: "think-ev-" + (ev.id || idx),
        cls: "is-thinking",
        icon: "thinking",
        title: summaryLine,
        pillText: ev.status === "running" ? "thinking" : "",
        pillCls: ev.status === "running" ? "is-running" : "",
        detail: text,
        openKeys: openKeys
      }));
    });

    if (snap && snap.liveThinking) {
      const sig = snap.liveThinking.slice(0, 60).toLowerCase();
      if (!seenThink.has(sig)) {
        seenThink.add(sig);
        rows.push(timelineRow({
          key: "think-live",
          cls: "is-thinking",
          icon: "thinking",
          title: summarizeOneLine(snap.liveThinking, 82),
          pillText: !snap.done ? "live" : "",
          pillCls: !snap.done ? "is-running" : "",
          detail: snap.liveThinking,
          openKeys: openKeys
        }));
      }
    }

    const liveTraces = Array.isArray(snap && snap.liveData && snap.liveData.thinking_traces)
      ? snap.liveData.thinking_traces
      : [];
    liveTraces.slice(0, 3).forEach((t, idx) => {
      const txt = String((t && (t.summary || t.thought || t.stage)) || "").trim();
      if (!txt) return;
      const sig = txt.slice(0, 60).toLowerCase();
      if (seenThink.has(sig)) return;
      seenThink.add(sig);
      rows.push(timelineRow({
        key: "think-trace-" + idx,
        cls: "is-thinking",
        icon: "thinking",
        title: summarizeOneLine((t.agent ? (t.agent + ": ") : "") + txt, 82),
        pillText: t.status === "running" ? "active" : "",
        pillCls: t.status === "running" ? "is-running" : "",
        detail: txt,
        openKeys: openKeys
      }));
    });

    /* 2. Collapsible Live Tool-Call & RAG rows (strictly real events) */
    const toolEvents = rawEvents.filter((e) => {
      const k = String((e && e.kind) || "").toLowerCase();
      return k === "tool_call" || k === "tool_result" || k === "error" || (k === "status" && e.title);
    });
    const seenToolKeys = new Set();

    toolEvents.forEach((ev, idx) => {
      const meta = classifyToolRow(ev);
      const st = String(ev.status || "ok").toLowerCase();
      const isErr = st === "error" || st === "failed" || String(ev.kind || "").toLowerCase() === "error";
      const isRun = !snap.done && (st === "running" || st === "active");
      const k = ev.toolKey ? "trace-tool-" + ev.toolKey : "tool-" + (ev.id || idx);
      seenToolKeys.add(meta.label.toLowerCase());
      rows.push(timelineRow({
        key: k,
        cls: isErr ? "is-error" : "is-tool",
        icon: meta.icon,
        title: meta.label,
        pillText: st === "unknown" ? "unknown" : isErr ? "error" : (isRun ? "running" : (st !== "done" && typeof ev.elapsed_ms === "number" ? formatDurationShort(ev.elapsed_ms) : "done")),
        pillCls: isErr ? "is-error" : (isRun ? "is-running" : "is-done"),
        detail: ev.detail || (ev.provider ? ("Provider: " + ev.provider) : "Completed with no extra output."),
        openKeys: openKeys
      }));
    });

    if (snap && snap.rag && typeof snap.rag === "object") {
      const ragHits = typeof snap.rag.hits === "number" ? snap.rag.hits : null;
      const ragLabel = "Querying RAG" + (ragHits != null ? (" (" + ragHits + " hits)") : "");
      if (!seenToolKeys.has(ragLabel.toLowerCase())) {
        const ragDetailParts = [];
        if (snap.rag.backend) ragDetailParts.push("Backend: " + snap.rag.backend);
        if (ragHits != null) ragDetailParts.push("Hits: " + ragHits);
        if (typeof snap.rag.latency_ms === "number") ragDetailParts.push("Latency: " + Math.round(snap.rag.latency_ms) + "ms");
        if (Array.isArray(snap.rag.sources) && snap.rag.sources.length) {
          ragDetailParts.push("Sources: " + snap.rag.sources.slice(0, 6).join(", "));
        }
        rows.push(timelineRow({
          key: "rag-stage",
          cls: "is-tool",
          icon: "rag",
          title: ragLabel,
          pillText: snap.rag.status || (ragHits != null ? (ragHits + " hits") : "done"),
          pillCls: snap.rag.status === "running" ? "is-running" : "is-done",
          detail: ragDetailParts.join("\n") || "Dynamic RAG stage executed.",
          openKeys: openKeys
        }));
      }
    }

    /* Include real prompt_trace.steps from /v1/live if no SSE tool rows arrived yet */
    const ptSteps = snap && snap.liveData && snap.liveData.prompt_trace && Array.isArray(snap.liveData.prompt_trace.steps)
      ? snap.liveData.prompt_trace.steps
      : [];
    if (toolEvents.length === 0 && ptSteps.length > 0) {
      ptSteps.forEach((step, idx) => {
        if (!step || !step.stage) return;
        const meta = classifyToolRow({ kind: "tool_call", title: step.stage, detail: step.detail || "" });
        const st = String(step.status || "done").toLowerCase();
        rows.push(timelineRow({
          key: "pt-step-" + idx,
          cls: st === "failed" || st === "error" ? "is-error" : "is-tool",
          icon: meta.icon,
          title: meta.label,
          pillText: st === "running" ? "running" : (st === "failed" ? "error" : "done"),
          pillCls: st === "running" ? "is-running" : (st === "failed" ? "is-error" : "is-done"),
          detail: step.detail || step.stage,
          openKeys: openKeys
        }));
      });
    }

    /* 3. Inline Delegate Milestone rows & active subagent cards (strictly real __fwOrchSubagents + /v1/adhoc) */
    const delegates = [];
    const seenDelIds = new Set();
    const pushDel = (rec, src) => {
      if (!rec || typeof rec !== "object") return;
      const id = String(rec.thread_id || rec.subagent_id || rec.id || "");
      if (!id || seenDelIds.has(id)) return;
      seenDelIds.add(id);
      const rawStatus = String(rec.status || rec.state || "").toLowerCase();
      const isRun = rawStatus === "running" || rawStatus === "working" || rawStatus === "active" || rawStatus === "starting";
      const isDone = rawStatus === "done" || rawStatus === "completed" || rawStatus === "ok" || rawStatus === "finished";
      delegates.push({
        id: id,
        title: delegateTitle(rec, id),
        providerModel: [rec.provider, rec.model].filter(Boolean).join(" / "),
        summary: String(rec.summary || rec.reply || rec.detail || "").trim(),
        isRunning: isRun,
        isDone: isDone,
        createdAtMs: delegateStampMs(rec.created_at_ms ?? rec.created_at),
        startedAtMs: delegateStampMs(rec.started_at_ms ?? rec.started_at),
        elapsedMs: typeof rec.elapsed_ms === "number"
          ? rec.elapsed_ms
          : (typeof rec.duration_ms === "number"
            ? rec.duration_ms
            : (typeof rec.elapsed_s === "number" ? rec.elapsed_s * 1000 : null)),
        src: src
      });
    };

    const subsList = (delegateSnapshot && Array.isArray(delegateSnapshot.subs))
      ? delegateSnapshot.subs
      : (Array.isArray(snap && snap.subagents) ? snap.subagents : []);
    subsList.forEach((s) => pushDel(s, "subagent"));
    const adhocList = Array.isArray(snap && snap.adhoc) ? snap.adhoc : [];
    adhocList.forEach((a) => pushDel(a, "adhoc"));

    /* Active delegates -> T3-style "Working 39s >" card */
    delegates.filter((d) => d.isRunning).slice(0, 4).forEach((d) => {
      const dur = d.elapsedMs != null
        ? formatDurationShort(d.elapsedMs)
        : ((d.startedAtMs ?? d.createdAtMs) != null ? formatDurationShort(Math.max(0, Date.now() - (d.startedAtMs ?? d.createdAtMs))) : "live");
      const old = host.children[rows.length];
      if (old?._fwDelegateId === d.id && old._fwTitle === d.title) {
        const label = old.querySelector(".fw-p3-delegate-right span");
        if (label.textContent !== "Working " + dur) label.textContent = "Working " + dur;
        rows.push(old);
        return;
      }
      const btn = document.createElement("button");
      btn._fwDelegateId = d.id;
      btn._fwTitle = d.title;
      btn.type = "button";
      btn.className = "fw-p3-delegate-card";

      const left = document.createElement("span");
      left.className = "fw-p3-delegate-left";
      const ic = document.createElement("span");
      ic.className = "fw-p3-row-icon";
      ic.appendChild(makeSvg("delegate"));
      const ttl = document.createElement("span");
      ttl.className = "fw-p3-delegate-title";
      ttl.textContent = d.title;
      left.append(ic, ttl);

      const right = document.createElement("span");
      right.className = "fw-p3-delegate-right";
      const durTxt = document.createElement("span");
      durTxt.textContent = "Working " + dur;
      const ch = document.createElement("span");
      ch.className = "fw-p3-chev";
      ch.appendChild(makeSvg("chevronRight"));
      right.append(durTxt, ch);

      btn.append(left, right);
      btn.addEventListener("click", () => {
        if (typeof window.__fwOpenSubagentInspector === "function") {
          window.__fwOpenSubagentInspector(d.id);
        }
      });
      rows.push(btn);
    });

    /* Recently finished delegates during this turn -> inline milestone rows */
    const turnStart = snap && typeof snap.started_at_ms === "number" ? snap.started_at_ms : 0;
    delegates.filter((d) => d.isDone && (!turnStart || !d.createdAtMs || d.createdAtMs >= turnStart - 60000)).slice(0, 3).forEach((d) => {
      rows.push(timelineRow({
        key: "del-done-" + d.id,
        cls: "is-delegate-done",
        icon: "check",
        title: d.title,
        pillText: d.providerModel || "finished",
        pillCls: "is-done",
        detail: d.summary || ("Thread " + d.id + " completed."),
        openKeys: openKeys
      }));
    });

    /* Honest fallback row when turn is live and waiting on first SSE event */
    if (!rows.length && snap && !snap.done) {
      const mLabel = [snap.provider, snap.model].filter(Boolean).join(" / ") || "Auto-Route";
      rows.push(timelineRow({
        key: "live-awaiting",
        cls: "is-tool",
        icon: "terminal",
        title: "Running " + mLabel,
        pillText: "live",
        pillCls: "is-running",
        detail: snap.prompt ? ("Prompt: " + snap.prompt) : "Connected to live prompt trace stream.",
        openKeys: openKeys
      }));
    }

    let cursor = host.firstChild;
    for (const node of rows) {
      if (node === cursor) cursor = cursor.nextSibling;
      else host.insertBefore(node, cursor);
    }
    while (cursor) { const next = cursor.nextSibling; cursor.remove(); cursor = next; }
  }

  function buildCollapsibleRow(opts) {
    const det = document.createElement("details");
    det.className = "fw-p3-row " + (opts.cls || "");
    det.setAttribute("data-row-key", opts.key || "");
    if (opts.openKeys && opts.openKeys.has(opts.key)) {
      det.open = true;
    }

    const sum = document.createElement("summary");
    sum.className = "fw-p3-row-sum";

    const left = document.createElement("span");
    left.className = "fw-p3-row-left";
    const iconWrap = document.createElement("span");
    iconWrap.className = "fw-p3-row-icon";
    iconWrap.appendChild(makeSvg(opts.icon || "terminal"));
    const titleEl = document.createElement("span");
    titleEl.className = "fw-p3-row-title";
    titleEl.textContent = opts.title || "";
    left.append(iconWrap, titleEl);

    const right = document.createElement("span");
    right.className = "fw-p3-row-right";
    if (opts.pillText) {
      const pill = document.createElement("span");
      pill.className = "fw-p3-row-pill " + (opts.pillCls || "");
      pill.textContent = opts.pillText;
      right.appendChild(pill);
    }
    const chev = document.createElement("span");
    chev.className = "fw-p3-chev";
    chev.appendChild(makeSvg("chevronDown"));
    right.appendChild(chev);

    sum.append(left, right);

    const body = document.createElement("div");
    body.className = "fw-p3-row-detail";
    body.textContent = opts.detail || "No additional detail reported.";

    det.append(sum, body);
    return det;
  }

  /* ── Mount Unified Stage (3D Orbit <-> Inline Timeline) inside a bubble ─ */

