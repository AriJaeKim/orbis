  function renderAgentRow(node, status, timers) {
    const row = document.createElement("li");
    row.className = "fw-agent-row fw-agent-row--" + status;
    const title = node.title || node.name || "Untitled agent";
    const open = document.createElement("button");
    open.type = "button";
    open.className = "fw-agent-open";
    open.setAttribute("aria-label", "Inspect " + title);
    open.addEventListener("click", () => loadDetail(node.thread_id));
    function span(className, value) {
      const element = document.createElement("span");
      element.className = className;
      element.textContent = value || "";
      return element;
    }
    const header = span("fw-agent-head");
    const dot = span("fw-subagent-status-dot");
    dot.setAttribute("aria-hidden", "true");
    const name = document.createElement("strong");
    name.className = "fw-agent-title";
    name.textContent = title;
    name.title = title;
    const timer = span("fw-agent-time", agentElapsed(node, status, Date.now()));
    if (status === "working") timers.push([timer, node]);
    const chevron = span("fw-agent-chevron", "›");
    chevron.setAttribute("aria-hidden", "true");
    header.append(dot, name, span("fw-agent-status", "· " + statusLabels[status]), timer, chevron);
    const provider = agentProviders.find(([pattern]) => pattern.test(node.provider || node.model || ""));
    const titleCase = (value) => value.charAt(0).toUpperCase() + value.slice(1);
    const model = String(node.model || "Unknown model")
      .replace(/^gpt-(\d+)\.(\d+)-([a-z]+)$/i, (_, major, minor, name) => major + "." + minor + " " + titleCase(name))
      .replace(/^claude-([a-z]+)-(\d+)-(\d+)$/i, (_, name, major, minor) => titleCase(name) + " " + major + "." + minor);
    const effort = deriveDelegateEffort(node);
    const badge = span("fw-agent-provider", provider ? provider[1] : "—");
    badge.setAttribute("aria-hidden", "true");
    const labelParts = [provider ? provider[2] : node.provider || "Unknown provider", model];
    if (effort) labelParts.push(titleCase(effort));
    const label = labelParts.join(" · ");
    const metadata = span("fw-agent-metadata", label);
    metadata.title = label;
    const metaRow = span("fw-agent-meta");
    metaRow.append(badge, metadata);
    const host = window.fwHost?.node(node);
    if (host) metaRow.append(host);
    open.append(header, metaRow);
    if (terminalAgentStates.has(status) && status !== "cancelled") {
      const messages = Array.isArray(node.messages) ? node.messages : [];
      const latest = messages.slice().reverse().find((message) => message.role === "assistant");
      const summary = redactAgentPreview(node.summary || (latest && (latest.content || latest.text)));
      if (summary) open.appendChild(span("fw-agent-summary", summary));
    }
    row.appendChild(open);
    if (status === "working" && node.delegate_id) {
      const stop = document.createElement("button");
      stop.type = "button";
      stop.className = "fw-agent-stop";
      stop.setAttribute("aria-label", "Stop " + title);
      stop.disabled = pendingStops.has(node.delegate_id);
      stop.innerHTML = '<svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true"><rect x="3" y="3" width="8" height="8" rx="1" fill="currentColor"/></svg>';
      stop.addEventListener("click", async () => {
        if (pendingStops.has(node.delegate_id) || !window.confirm("Stop " + title + "?")) return;
        pendingStops.add(node.delegate_id);
        stop.disabled = true;
        agentStopError = "";
        try {
          const response = await fetch("/v1/delegates/" + encodeURIComponent(node.delegate_id) + "/cancel", {
            method: "POST",
            credentials: "same-origin",
            headers: { "Content-Type": "application/json" },
            body: "{}"
          });
          if (!response.ok) throw new Error("Stop failed");
          fwPanelReadsInvalidate();
          const data = await response.json();
          if (!data.delegate || data.delegate.id !== node.delegate_id || agentStatus(data.delegate) === "working") {
            if (data.cancel_requested_at) {
              // Another daemon runs this agent. The request is saved and that daemon ends it.
              agentStopError = "Stop requested. The agent ends within about 15 seconds.";
              return;
            }
            throw new Error("Stop was not confirmed");
          }
          inspectorVersion = null;
          threadLoadSequence += 1;
          const latest = agents.find((agent) => agent.delegate_id === node.delegate_id) || node;
          Object.assign(latest, data.delegate, { status: agentStatus(data.delegate) });
        } catch (_) {
          agentStopError = "Could not stop the agent. Try again.";
        } finally {
          pendingStops.delete(node.delegate_id);
          if (dlg.open && body.querySelector(".fw-agent-list")) renderTree();
        }
      });
      row.appendChild(stop);
    }
    return row;
  }

  function stopAgentClock() {
    if (agentClock !== null) fwStopInterval(agentClock);
    agentClock = null;
  }

  function renderTree() {
    currentDetailId = null;
    detailLoadSequence += 1;
    stopAgentClock();
    if (filterBar) filterBar.style.display = "flex";
    body.replaceChildren();
    if (agentStopError) {
      const error = document.createElement("p");
      error.className = "fw-ti-agent-stop-error";
      error.setAttribute("role", "alert");
      error.textContent = agentStopError;
      body.appendChild(error);
    }
    const list = agents.map((node) => ({ node, status: agentStatus(node) }))
      .filter(({ node, status }) => currentFilter === "all"
        || (currentFilter === "scheduled" && isScheduledNode(node))
        || (currentFilter === "running" && status === "working")
        || (currentFilter === "completed" && terminalAgentStates.has(status)))
      .sort((a, b) => Number(b.status === "working") - Number(a.status === "working"));
    if (!list.length) {
      const empty = document.createElement("div");
      empty.className = "live-empty-note";
      empty.textContent = "No agents match this filter.";
      body.appendChild(empty);
      return;
    }
    const timers = [];
    const listElement = document.createElement("ul");
    listElement.className = "fw-agent-list";
    listElement.setAttribute("aria-label", "Agent runs");
    list.forEach(({ node, status }) => listElement.appendChild(renderAgentRow(node, status, timers)));
    body.appendChild(listElement);
    if (timers.length) {
      agentClock = fwVisibleInterval(() => {
        const now = Date.now();
        timers.forEach(([timer, node]) => { timer.textContent = agentElapsed(node, "working", now); });
      }, AGENT_CLOCK_MS);
    }
  }

  async function readActivityThread(threadId, fallbackThread) {
    const res = await fwReadThread(threadId, true);
    if (res.ok) {
      const output = await res.json();
      if (output?.ok) return output;
    }
    const fallback = await fwReadThread(threadId);
    if (fallback.ok) {
      const data = await fallback.json();
      const t = data.thread || data;
      return {
        ...t, ok: true, thread_id: t.thread_id || t.id || threadId,
        title: t.title || fallbackThread?.title || threadId,
        status: t.status || "unknown", children: t.children || [],
        messages: (data.messages || t.messages || []).map(m => ({
          role: m.role || "assistant", time: m.created_at || m.time || null, content: m.text || m.content || ""
        }))
      };
    }
    const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
    const delRes = await fetch(V1_ROUTES.getDelegatesId.replace("{id}", encodeURIComponent(threadId)), {
      credentials: "same-origin", cache: "no-store", signal: AbortSignal.timeout(4000)
    }).catch(() => null);
    if (!delRes || !delRes.ok) return null;
    const delData = await delRes.json();
    const d = delData.delegate || delData;
    const summary = delegatePreview(d.summary);
    return {
      ...d, ok: true, thread_id: d.id || threadId, delegate_id: d.id || threadId,
      parent_thread_id: d.parent_thread_id || fallbackThread?.parent_thread_id,
      title: d.title || d.role || fallbackThread?.title || d.id || threadId,
      status: agentStatus(d),
      summary,
      started_at: d.started_at || d.created_at || fallbackThread?.started_at,
      completed_at: d.updated_at || fallbackThread?.completed_at,
      children: [],
      messages: summary ? [{ role: "assistant", time: d.updated_at || null, content: summary }] : []
    };
  }

  async function openThreadInFullChatById(threadId, fallbackThread) {
    try {
      const data = await readActivityThread(threadId, fallbackThread);
      openThreadInFullChat(data && data.ok ? data : (fallbackThread || { thread_id: threadId, title: threadId, messages: [] }));
    } catch (_) {
      openThreadInFullChat(fallbackThread || { thread_id: threadId, title: threadId, messages: [] });
    }
  }

  function openThreadInFullChat(th) {
    try { if (dlg.open) dlg.close(); } catch (_) {}
    // Follow the same selection path as the rail. Painting a transcript alone leaves the
    // previous thread's draft, uploads and send/stop handlers active under a different title.
    const id = th.thread_id || th.id;
    if (id && typeof window.__fwLoadChatThread === "function") {
      const target = th.delegate_id && id === th.delegate_id && !id.startsWith("delegate:")
        ? "delegate:" + id : id;
      return window.__fwLoadChatThread(target);
    }
    const orchDlg = document.getElementById("orchPageOverlay");
    const orchOpen = document.getElementById("orchOpen");
    const stream = document.getElementById("orchStream");
    const titleEl = document.getElementById("orchPageTitle");
    if (orchDlg && !orchDlg.open) {
      if (orchOpen) orchOpen.click();
      else { try { orchDlg.showModal(); } catch (_) {} }
    }
    if (titleEl) {
      titleEl.textContent = th.title || th.thread_id || "Thread";
    }
    if (!stream) return;
    stream.replaceChildren();
    const banner = document.createElement("div");
    banner.className = "orch-entry is-system";
    banner.style.cssText = "display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;padding:8px 12px;border-radius:12px;" +
      "background:color-mix(in srgb, var(--bg-card) 72%, transparent);border:1px solid var(--line);margin-bottom:8px;";
    const bInfo = document.createElement("span");
    bInfo.className = "mono";
    bInfo.style.cssText = "font-size:11px;color:var(--ink-3);";
    banner.dataset.inspectedThread = th.thread_id || th.id || "";
    bInfo.textContent = "Loaded thread · " + [th.status || "completed", th.provider || "", th.model || ""].filter(Boolean).join(" · ");
    const bInspect = document.createElement("button");
    bInspect.type = "button";
    bInspect.className = "mini-btn";
    bInspect.textContent = "← All Threads";
    bInspect.addEventListener("click", () => {
      const openBtnEl = document.getElementById("openThreadInspectorBtn");
      if (openBtnEl) openBtnEl.click();
    });
    banner.append(bInfo, bInspect);
    stream.appendChild(banner);
    const msgs = Array.isArray(th.messages) ? th.messages : [];
    if (!msgs.length) {
      const empty = document.createElement("div");
      empty.className = "live-empty-note";
      empty.textContent = th.summary || "No transcript messages recorded for this thread yet.";
      stream.appendChild(empty);
    } else {
      msgs.forEach((m) => {
        const roleRaw = String(m.role || "assistant").toLowerCase();
        const isUser = roleRaw === "user" || roleRaw === "human";
        const entry = document.createElement("article");
        entry.className = "orch-entry " + (isUser ? "is-user" : "is-assistant");
        const metaRow = document.createElement("div");
        metaRow.className = "orch-entry-meta";
        const who = document.createElement("span");
        who.className = "orch-entry-role";
        who.textContent = isUser ? "You" : (th.model || th.provider || "Assistant");
        const when = document.createElement("span");
        when.className = "orch-entry-time mono";
        when.textContent = fmtTime(m.time || m.created_at) || "";
        metaRow.append(who, when);
        const bodyDiv = document.createElement("div");
        bodyDiv.className = "fw-md";
        const txt = String(m.content || m.text || "");
        entry.dataset.replyThread = th.thread_id || th.id || "";
        entry.dataset.replyId = m.id ?? m.message_id ?? "";
        entry.dataset.rawMessage = txt;
        entry.dataset.streaming = String(Boolean(m.streaming || m.status === "streaming" || m.status === "running"));
        if (typeof window.fwRenderRichText === "function") {
          try { window.fwRenderRichText(bodyDiv, txt); }
          catch (_) { bodyDiv.textContent = txt; }
        } else {
          bodyDiv.style.whiteSpace = "pre-wrap";
          bodyDiv.textContent = txt;
        }
        const msgRag = !isUser
          ? (m.rag_trace || (m.metadata && (m.metadata.rag_trace || m.metadata.rag)) || m.rag || null)
          : null;
        const msgRagCtx = !isUser
          ? (m.rag_context_preview || (m.metadata && m.metadata.rag_context_preview) || "")
          : "";
        const ragCard = msgRag && typeof window.fwCreateRagTraceCard === "function"
          ? window.fwCreateRagTraceCard(msgRag, msgRagCtx)
          : null;
        if (ragCard) entry.append(metaRow, ragCard, bodyDiv);
        else entry.append(metaRow, bodyDiv);
        stream.appendChild(entry);
      });
    }
    const kids = Array.isArray(th.children) ? th.children : [];
    if (kids.length) {
      const subCard = document.createElement("div");
      subCard.className = "fw-ti-node fw-subagents-card";
      subCard.style.marginTop = "8px";
      const subListWrap = document.createElement("div");
      subListWrap.className = "fw-subagents-list";
      const subBar = subThreadToggle(kids, subListWrap, "fw_subagents_minimized_v1");
      kids.forEach((k) => {
        const row = document.createElement("button");
        row.type = "button";
        row.className = "fw-ti-sub-row";
        row.innerHTML = '<span class="fw-ti-node-left"><span class="led ' + classifySubStatus(k).tone + '"></span><span class="fw-ti-node-title"></span></span><span class="tag mono"></span>';
        row.querySelector(".fw-ti-node-title").textContent = k.title || k.thread_id || "Subagent";
        const info = classifySubStatus(k);
        row.querySelector(".tag").classList.add(info.tone);
        row.querySelector(".tag").textContent = [k.model, info.label].filter(Boolean).join(" · ");
        row.addEventListener("click", () => openThreadInFullChatById(k.thread_id || k.subagent_id, k));
        subListWrap.appendChild(row);
      });

      subCard.append(subBar, subListWrap);
      subCard.classList.toggle("is-minimized", subListWrap.hidden);
      stream.appendChild(subCard);
    }
    stream.scrollTop = stream.scrollHeight;
  }

