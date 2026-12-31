  function renderMainConsoleLiveFeed() {
    const ts = (isDockedOrch && orchStream) ? orchStream : streamEl;
    if (!ts) return;
    const isMain = !activeThreadId || activeThreadId === MAIN_CONSOLE_ID;
    const existing = ts.querySelector("#fwMainConsoleLiveFeed");
    if (!isMain) {
      if (existing) existing.remove();
      lastMainFeedSig = "";
      return;
    }
    const { runningItems, runningById } = collectLiveRuns();
    const orchItems = collectOrchestratorOutputItems();
    const finishedItems = collectFinishedItems(runningById).filter(it => !orchItems.some(out =>
      (out.kind === "t3" ? "t3:" + out.id : out.id) === it.threadId && finishedClip(out.text) === it.reply));
    const finMeta = (it) => ["completed", it.provider, it.model, finishedAgo(it.finishedAt)].filter(Boolean).join(" \u00b7 ");
    if (!runningItems.length && !orchItems.length && !finishedItems.length) {
      if (existing) existing.remove();
      lastMainFeedSig = "";
      return;
    }
    const runMeta = (it) => [it.model, it.source].filter(Boolean).join(" \u00b7 ");
    const sig = JSON.stringify([
      runningItems.map((it) => [it._t3Thread?.id, it.startedMs, it.id || it.thread_id || "", it.title || "", it.model || "", it.source || "", it.snippet || "", window.fwHost?.name(it)]),
      orchItems.map((it) => [it.kind, it.id, it.outputId, it.title, it.status, it.meta, it.text, it.ts, it.attachments, it.media]),
      finishedItems.map((it) => [it.threadId, it.title, finMeta(it), it.reply, it.media])
    ]);
    if (existing && sig === lastMainFeedSig) {
      if (ts.lastChild !== existing) ts.appendChild(existing);
      return;
    }
    // Only text changed (streaming snippet/output): patch the same nodes so the pulsing dots,
    // rows and focus are never destroyed and recreated while a turn is working.
    const structSig = JSON.stringify([
      runningItems.map((it) => [it._t3Thread?.id, it.startedMs, it.id || it.thread_id || "", it.title || "", window.fwHost?.name(it)]),
      orchItems.map((it) => [it.kind, it.id, it.outputId, it.title, it.status, it.attachments]),
      finishedItems.map((it) => [it.threadId, it.title])
    ]);
    if (existing && structSig === lastMainFeedStructSig) {
      const setText = (el, value) => { if (el && el.textContent !== value) el.textContent = value; };
      const runRows = existing.querySelectorAll(".orch-feed-run");
      const outRows = existing.querySelectorAll(".orch-feed-output");
      const finRows = existing.querySelectorAll(".orch-feed-finished");
      if (runRows.length === runningItems.length && outRows.length === orchItems.length && finRows.length === finishedItems.length) {
        runningItems.forEach((it, i) => {
          setText(runRows[i].querySelector(".orch-feed-run-meta"), runMeta(it));
          setText(runRows[i].querySelector(".orch-feed-run-snip"), it.snippet ? ("\u2014 " + String(it.snippet)) : "");
        });
        orchItems.forEach((it, i) => {
          outRows[i].dataset.replyId = JSON.stringify([it.kind, it.outputId || it.id, it.ts]);
          setText(outRows[i].querySelector(".orch-feed-meta"), it.meta);
          const binding = feedBodyBindings.get(outRows[i]);
          if (binding) binding.update(it.text, it.media);
          else setText(outRows[i].querySelector(".orch-feed-body"), it.text);
        });
        finishedItems.forEach((it, i) => {
          setText(finRows[i].querySelector(".orch-feed-fin-meta"), finMeta(it));
          const binding = feedBodyBindings.get(finRows[i]);
          if (binding) binding.update(it.reply, it.media);
          else setText(finRows[i].querySelector(".orch-feed-fin-body"), it.reply);
        });
        lastMainFeedSig = sig;
        if (ts.lastChild !== existing) ts.appendChild(existing);
        return;
      }
    }
    lastMainFeedSig = sig;
    lastMainFeedStructSig = structSig;
    const box = existing || document.createElement("section");
    box.id = "fwMainConsoleLiveFeed";
    box.setAttribute("aria-label", "Main Orchestrator live activity and output");
    box.style.cssText = "margin:4px 0 8px;padding:10px 12px;border-radius:10px;border:1px solid var(--line,rgba(148,163,184,0.18));" +
      "background:var(--bg-inset,rgba(15,23,42,0.42));display:flex;flex-direction:column;gap:8px;";
    const restoreToggleFocus = box.querySelector(".orch-outputs-header > :focus") !== null;
    // Reuse media only from mounted rows of this feed, scoped to the exact
    // thread and output. Rebuild headers and click handlers from fresh data.
    const priorBodies = new Map();
    if (existing) {
      for (const selector of [".orch-feed-output", ".orch-feed-finished"]) {
        for (const card of existing.querySelectorAll(selector)) {
          const binding = feedBodyBindings.get(card);
          if (binding) priorBodies.set(binding.key, binding);
        }
      }
    }
    box.replaceChildren();
    box.setAttribute("data-collapsed", mainFeedExpanded ? "0" : "1");

    // One-line summary bar (visible only in Default/Vibe via CSS); tapping it folds/unfolds the whole feed.
    const summary = document.createElement("button");
    summary.type = "button";
    summary.className = "orch-feed-summary";
    summary.setAttribute("aria-controls", "fwMainConsoleLiveFeed");
    const sumDot = document.createElement("span");
    sumDot.className = "fw-gem-dot " + (runningItems.length ? "is-working" : "is-idle");
    sumDot.setAttribute("aria-hidden", "true");
    const sumText = document.createElement("span");
    sumText.className = "orch-feed-summary-text";
    sumText.textContent = [
      runningItems.length ? (runningItems.length + " running") : "",
      finishedItems.length ? (finishedItems.length + " finished") : "",
      orchItems.length ? (orchItems.length + (orchItems.length === 1 ? " output" : " outputs")) : ""
    ].filter(Boolean).join(" \u00b7 ");
    const sumAction = document.createElement("span");
    sumAction.className = "orch-feed-summary-action";
    const syncSummary = () => {
      summary.setAttribute("aria-expanded", String(mainFeedExpanded));
      summary.setAttribute("aria-label", (mainFeedExpanded ? "Hide" : "Show") + " live activity");
      sumAction.textContent = mainFeedExpanded ? "Hide \u25be" : "Show \u25b8";
      box.setAttribute("data-collapsed", mainFeedExpanded ? "0" : "1");
    };
    summary.addEventListener("click", () => {
      mainFeedExpanded = !mainFeedExpanded;
      syncSummary();
      try { localStorage.setItem(MAIN_FEED_EXPANDED_KEY, mainFeedExpanded ? "1" : "0"); } catch (_) {}
    });
    syncSummary();
    summary.append(sumDot, sumText, sumAction);

    if (runningItems.length) {
      const runHead = document.createElement("div");
      runHead.style.cssText = "display:flex;align-items:center;justify-content:space-between;font-size:11px;font-weight:600;letter-spacing:0.02em;color:var(--muted,#9aa4b2);text-transform:uppercase;";
      runHead.textContent = "Running now (" + runningItems.length + ")";
      box.appendChild(runHead);
      runningItems.forEach((it) => {
        const row = document.createElement("button");
        row.type = "button";
        row.className = "orch-feed-run";
        row.style.cssText = "display:flex;align-items:baseline;gap:8px;width:100%;text-align:left;padding:4px 6px;border:0;border-radius:6px;" +
          "background:transparent;color:var(--ink,#e6ebf5);font-size:12.5px;line-height:1.35;cursor:pointer;";
        const dot = document.createElement("span");
        dot.className = "fw-gem-dot is-working";
        dot.setAttribute("aria-hidden", "true");
        dot.style.flexShrink = "0";
        const titleSpan = document.createElement("span");
        titleSpan.style.fontWeight = "600";
        titleSpan.textContent = String(it.title || it.id || "Task");
        const metaSpan = document.createElement("span");
        metaSpan.className = "mono";
        metaSpan.style.cssText = "font-size:11px;color:var(--muted,#9aa4b2);flex-shrink:0;";
        metaSpan.className += " orch-feed-run-meta";
        metaSpan.textContent = runMeta(it);
        const snipSpan = document.createElement("span");
        snipSpan.style.cssText = "color:var(--muted,#9aa4b2);font-size:12px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-width:0;flex:1;";
        snipSpan.className = "orch-feed-run-snip";
        snipSpan.textContent = it.snippet ? ("— " + String(it.snippet)) : "";
        row.append(dot, titleSpan, ...[window.fwHost?.node(it)].filter(Boolean), metaSpan);
        if (it.startedMs) appendWorkClock(row, it.startedMs, "");
        row.appendChild(snipSpan);
        row.addEventListener("click", () => {
          if (it._t3Thread) {
            loadThread("t3:" + it._t3Thread.id, null, it._t3Thread);
          } else if (it.thread_id || it.id) {
            const targetId = String(it.thread_id || it.id);
            if (targetId && targetId !== "active-prompt") loadThread(targetId);
          }
        });
        box.appendChild(row);
      });
    }

    function outputCard(finished, title, meta, body, warning, open, it) {
      const item = document.createElement("article");
      item.className = finished ? "orch-feed-finished" : "orch-feed-output";
      const row = document.createElement(open ? "button" : "div");
      if (open) { row.type = "button"; row.addEventListener("click", open); }
      row.style.cssText = "display:flex;flex-direction:column;gap:2px;min-width:0;width:100%;flex:1;text-align:left;"
        + "padding:5px 6px;border:0;border-radius:6px;background:transparent;color:var(--ink,#e6ebf5);"
        + "font-size:12.5px;line-height:1.4;cursor:" + (open ? "pointer" : "default");
      const top = document.createElement("div");
      top.style.cssText = "display:flex;align-items:center;gap:6px;flex-wrap:wrap;overflow-wrap:anywhere;";
      const dot = document.createElement("span");
      dot.className = "fw-gem-dot " + (warning ? "is-warn" : "is-idle");
      dot.setAttribute("aria-hidden", "true");
      const label = document.createElement("span");
      label.style.fontWeight = "600";
      label.textContent = title;
      const info = document.createElement("span");
      info.className = finished ? "mono orch-feed-fin-meta" : "mono orch-feed-meta";
      info.style.cssText = "font-size:11px;color:var(--muted,#9aa4b2);";
      info.textContent = meta;
      top.append(dot, label, info);
      const text = document.createElement("div");
      text.className = finished ? "orch-feed-fin-body" : "orch-feed-body";
      text.style.cssText = "color:var(--muted,#cbd5e1);font-size:12px;white-space:pre-wrap;word-break:break-word;";
      row.appendChild(top);
      item.appendChild(row);
      if (open && (finished || it.kind === "t3" || it.kind === "thread")) {
        const key = JSON.stringify(finished ? ["finished", it.threadId] : [it.kind, it.id, it.outputId]);
        bindFeedBody(item, row, text, open, body, it, key, priorBodies.get(key));
        priorBodies.delete(key);
      } else {
        text.textContent = body;
        row.appendChild(text);
      }
      return item;
    }
    if (finishedItems.length) {
      const finHead = document.createElement("div");
      finHead.style.cssText =
        "display:flex;align-items:center;justify-content:space-between;font-size:11px;font-weight:600;letter-spacing:0.02em;color:var(--muted,#9aa4b2);text-transform:uppercase;" +
          (runningItems.length ? "padding-top:6px;border-top:1px solid var(--line,rgba(148,163,184,0.12));" : "");
      finHead.className = "orch-finished-header";
      finHead.textContent = "Recently finished (" + finishedItems.length + ")";
      box.appendChild(finHead);
      finishedItems.forEach((it) => {
        const item = outputCard(true, it.title, finMeta(it), it.reply, false, () => loadThread(it.threadId), it);
        item.dataset.threadId = it.threadId;
        box.appendChild(item);
      });
    }

    if (orchItems.length) {
      const orchHead = document.createElement("div");
      orchHead.style.cssText =
        "display:flex;align-items:center;justify-content:space-between;font-size:11px;font-weight:600;letter-spacing:0.02em;color:var(--muted,#9aa4b2);text-transform:uppercase;" +
          ((runningItems.length || finishedItems.length) ? "padding-top:6px;border-top:1px solid var(--line,rgba(148,163,184,0.12));" : "");
      orchHead.textContent = "Orchestrator Outputs (" + orchItems.length + ")";
      orchHead.className = "orch-outputs-header";
      const outputs = document.createElement("div");
      outputs.id = "fwOrchOutputs";
      const toggle = document.createElement("button");
      toggle.type = "button";
      toggle.className = "reply-toggle";
      toggle.setAttribute("aria-controls", outputs.id);
      function syncOutputs() {
        outputs.hidden = orchOutputsCollapsed;
        toggle.setAttribute("aria-expanded", String(!orchOutputsCollapsed));
        toggle.setAttribute("aria-label", (orchOutputsCollapsed ? "Expand" : "Collapse") + " Orchestrator Outputs");
        toggle.textContent = orchOutputsCollapsed ? "\u25b8 Expand" : "\u25be Collapse";
      }
      toggle.addEventListener("click", () => {
        orchOutputsCollapsed = !orchOutputsCollapsed;
        syncOutputs();
        try { localStorage.setItem(ORCH_OUTPUTS_COLLAPSED_KEY, orchOutputsCollapsed ? "1" : "0"); } catch (_) {}
      });
      syncOutputs();
      orchHead.appendChild(toggle);
      box.append(orchHead, outputs);
      if (restoreToggleFocus) toggle.focus({ preventScroll: true });
      orchItems.forEach((it) => {
        const open = it.kind === "t3" ? () => loadThread("t3:" + it.id, null, t3Snapshot.find(t => t.id === it.id) || it.thread) : () => loadThread(it.id);
        const item = outputCard(false, it.title, it.meta, it.text, ["failed", "error"].includes(it.status), it.id && open, it);
        item.dataset.replyThread = "main-feed";
        item.dataset.replyId = JSON.stringify([it.kind, it.outputId || it.id, it.ts]);
        item.dataset.streaming = String(isRunningStatus(it.status));
        outputs.appendChild(item);
      });
    }

    // Appended last so existing row order is unchanged; CSS `order:-1` shows it first in Default/Vibe.
    box.appendChild(summary);
    if (ts.lastChild !== box) ts.appendChild(box);
  }
  window.addEventListener("fw:orch-prompt-finished", (ev) => {
    const d = ev && ev.detail;
    if (d && d.ok && !d.partial && d.threadId && d.reply) {
      try {
        window.__fwRecordFinishedThread({ threadId: d.threadId, model: d.model, provider: d.provider, reply: d.reply, finishedAt: Date.now() });
      } catch (_) {}
      const tid = String(d.threadId);
      if (activeThreadId === tid && !tid.startsWith("t3:") && !tid.startsWith("schedule:")
          && !tid.startsWith("adhoc_") && !tid.startsWith("t3del_") && !tid.startsWith("delegate:")
          && tid !== "subs-console") {
        try {
          if (tid === MAIN_CONSOLE_ID) {
            const ts = (isDockedOrch && orchStream) ? orchStream : streamEl;
            if (ts && typeof loadMainHistory === "function") void loadMainHistory(ts);
          } else if (typeof loadThread === "function") {
            void loadThread(tid, null, null, { silent: true });
          }
        } catch (_) {}
      }
    }
    try { renderMainConsoleLiveFeed(); } catch (_) {}
  });

  function restoreMainConsoleView(loadHistory = false) {
    if (titleEl) titleEl.textContent = MAIN_CONSOLE_TITLE;
    if (orchTitleEl) orchTitleEl.textContent = MAIN_CONSOLE_TITLE;
    if (srcTagEl) srcTagEl.textContent = "Native";
    const ts = (isDockedOrch && orchStream) ? orchStream : streamEl;
    if (!ts) return;
    const saved = window.__fwSavedMainConsoleHtml;
    if (Array.isArray(saved) && saved.length) {
      ts.replaceChildren(...saved);
      renderMainConsoleLiveFeed();
      ts.scrollTop = ts.scrollHeight;
    } else {
      ts.replaceChildren();
      renderGeminiEmptyState();
      renderMainConsoleLiveFeed();
    }
    if (loadHistory) return loadMainHistory(ts);
  }

  let nativeT3 = null;
  // Selection and timeout both cover the response body. Ignore stale completions
  // even on WebViews where abort does not interrupt an in-progress read.
  function readHistory(signal, read) {
    const timeoutMs = 15_000;
    if (typeof fwTimedRequest !== "function") return read(signal || AbortSignal.timeout(timeoutMs));
    return fwTimedRequest(timeoutMs, deadline => {
      if (!signal) return read(deadline);
      if (typeof AbortSignal.any === "function") return read(AbortSignal.any([signal, deadline]));
      const controller = new AbortController();
      const abort = () => controller.abort();
      signal.addEventListener("abort", abort, { once: true });
      deadline.addEventListener("abort", abort, { once: true });
      if (signal.aborted) abort();
      return read(controller.signal).finally(() => signal.removeEventListener("abort", abort));
    });
  }

  function historyBar(stream, load, retry = false, beforeRow = null) {
    stream.querySelector(".fw-thread-older-bar")?.remove();
    if (!load) return;
    const bar = document.createElement("div"), button = document.createElement("button");
    bar.className = "live-empty-note fw-thread-older-bar";
    button.className = "mini-btn fw-thread-older-btn";
    button.type = "button";
    button.textContent = retry ? "Retry loading history" : "Load older messages";
    button.addEventListener("click", async () => {
      if (button.disabled) return;
      button.disabled = true;
      button.textContent = "Loading history...";
      try {
        await load();
        button.textContent = "Load older messages";
      }
      catch { button.textContent = "Retry loading history"; }
      finally { button.disabled = false; }
    });
    bar.appendChild(button);
    if (beforeRow) stream.insertBefore(bar, beforeRow);
    else stream.prepend(bar);
  }

  function preserveHistoryScroll(stream, prepend) {
    const top = stream.scrollTop, height = stream.scrollHeight;
    const follow = !prepend && top + stream.clientHeight >= height - 1;
    const edge = stream.getBoundingClientRect?.().top;
    const anchor = !follow && Array.from(stream.children).find(row =>
      row.matches?.(".orch-entry") && row.getBoundingClientRect().bottom > edge);
    const offset = anchor && anchor.getBoundingClientRect().top;
    return () => {
      if (anchor?.parentNode === stream) stream.scrollTop += anchor.getBoundingClientRect().top - offset;
      else stream.scrollTop = follow ? stream.scrollHeight : top + (prepend ? stream.scrollHeight - height : 0);
    };
  }

  const historyId = m => String(m?.id ?? m?.message_id ?? "");
  function joinHistory(older, newer) {
    const seen = new Set(newer.map(historyId).filter(Boolean));
    return older.filter(m => !seen.has(historyId(m))).concat(newer);
  }

  function paintMainHistory(stream, messages) {
    const projected = window.fwThreadTranscript.project(messages, [], false);
    // Re-read mounted live nodes after the await. They own send receipts, working
    // controls and blob URLs, and may have arrived after the request started.
    const live = Array.from(stream.children).filter(el =>
      !el.matches("[data-main-history], .fw-gemini-empty, .fw-thread-older-bar, .fw-chat-window-bar"));
    const mounted = live.filter(el => el.matches(".orch-entry[data-kind]"));
    const byId = new Map(mounted.filter(el => el.dataset.replyId).map(el => [el.dataset.replyId, el]));
    // Passive user log entries have no ID in the composer. Match only the
    // contiguous boundary, never every occurrence of a repeated prompt.
    let overlap = Math.min(projected.length, mounted.length);
    for (; overlap; overlap--) {
      if (mounted.slice(0, overlap).every((el, i) => {
        const m = projected[projected.length - overlap + i];
        return el.dataset.kind === fwThreadMessageKind(m.role) && (el.dataset.replyId
          ? el.dataset.replyId === historyId(m)
          : el.dataset.rawMessage === m.content && !m.metadata?.upload_ids?.length);
      })) break;
    }
    for (let i = 0; i < overlap; i++) {
      const id = historyId(projected[projected.length - overlap + i]);
      if (id) byId.set(id, mounted[i]);
    }
    const rows = window.fwThreadTranscript.reconcile(stream, MAIN_CONSOLE_ID);
    renderTranscriptRows(rows, stream, MAIN_CONSOLE_ID, {}, projected, true, false, null, byId);
    for (const el of live) if (!el.dataset.mainHistory) rows.add(el);
    rows.finish();
    if (!projected.length && !mounted.length) renderGeminiEmptyState();
  }

  function threadHistoryUrl(id, maxBytes, cursor) {
    return "/v1/threads/" + encodeURIComponent(id) + "?max_bytes=" + maxBytes
      + (cursor ? "&cursor=" + encodeURIComponent(cursor) : "");
  }

  async function loadMainHistory(stream, cursor = null, tail = []) {
    if (activeThreadId !== MAIN_CONSOLE_ID || stream !== activeChatStream()) return;
    const ctrl = new AbortController();
    loadThread._abort?.abort();
    loadThread._abort = ctrl;
    const current = () => activeThreadId === MAIN_CONSOLE_ID && loadThread._abort === ctrl
      && !ctrl.signal.aborted && stream === activeChatStream();
    const retry = () => loadMainHistory(stream, cursor, tail);
    try {
      const url = threadHistoryUrl(MAIN_CONSOLE_ID, 768 * 1024, cursor);
      const data = await readHistory(ctrl.signal, async signal => {
        const response = await fetch(url, { credentials: "same-origin", cache: "no-store", signal });
        if (cursor && response.status === 409) return null;
        if (!response.ok) throw new Error("History unavailable");
        return response.json();
      });
      if (!current()) return;
      if (cursor && data === null) return loadMainHistory(stream);
      const thread = data.thread || data;
      window.fwThreadMainModel?.show(thread);
      const page = data.messages ?? thread.messages;
      const id = thread.id ?? thread.thread_id;
      if (!Array.isArray(page) || (id != null && id !== MAIN_CONSOLE_ID)) throw new Error("Invalid history");
      const messages = joinHistory(page, tail);
      const next = data.has_more && typeof data.older_cursor === "string" && data.older_cursor !== cursor && data.older_cursor;
      if (cursor) window.fwChatViewport?.reveal(stream);
      const restore = preserveHistoryScroll(stream, !!cursor);
      const reopen = window.fwThreadTranscript.captureOpen(stream);
      const clear = thread.clear_events?.at(-1);
      const marker = clear && String(clear.handoff_message_id || clear.cleared_at || thread.clear_events.length);
      const epochs = window.__fwThreadClearEpoch ??= new Map();
      paintMainHistory(stream, messages);
      if (marker) epochs.set(MAIN_CONSOLE_ID, marker);
      historyBar(stream, next && (() => loadMainHistory(stream, next, messages)));
      reopen();
      restore();
    } catch {
      if (current()) historyBar(stream, retry, true);
    } finally {
      if (loadThread._abort === ctrl) loadThread._abort = null;
    }
  }

  function currentT3() {
    return nativeT3 && activeThreadId === nativeT3.tid ? nativeT3 : null;
  }

