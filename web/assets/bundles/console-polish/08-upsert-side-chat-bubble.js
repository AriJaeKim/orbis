  function upsertSideChatBubble(info) {
    if (activeThreadId && activeThreadId !== MAIN_CONSOLE_ID) return null;
    const ts = (isDockedOrch && orchStream) ? orchStream : streamEl;
    if (!ts || !info) return null;
    const threadId = String(info.threadId || info.thread_id || info.id || "").trim();
    if (!threadId) return null;
    const title = String(info.title || threadId).trim();
    const prompt = String(info.prompt || info.snippet || "").trim();
    const reply = String(info.reply || "").trim();
    const rawStatus = String(info.status || "running").trim().toLowerCase();
    const running = isRunningStatus(rawStatus);
    const failed = rawStatus === "failed" || rawStatus === "error" || rawStatus === "errored";
    const statusLabel = running ? "Running" : (failed ? "Failed" : "Completed");
    let bubble = Array.from(ts.querySelectorAll(".orch-entry.is-side-chat-bubble"))
      .find((el) => el.dataset.sideChatId === threadId) || null;
    if (!bubble) {
      bubble = document.createElement("div");
      bubble.className = "orch-entry is-side-chat-bubble";
      bubble.dataset.sideChatId = threadId;
      bubble.setAttribute("role", "button");
      bubble.setAttribute("tabindex", "0");
      bubble.style.cssText = [
        "margin:6px 0;padding:10px 12px;border-radius:12px",
        "border:1px solid var(--line,rgba(148,163,184,0.22))",
        "background:var(--bg-inset,rgba(15,23,42,0.52))",
        "cursor:pointer;display:flex;flex-direction:column;gap:4px;",
      ].join(";");
      const openSide = () => {
        if (typeof loadThread === "function" && threadId !== "active-prompt") loadThread(threadId);
      };
      bubble.addEventListener("click", openSide);
      bubble.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter" || ev.key === " ") { ev.preventDefault(); openSide(); }
      });
      const liveFeedEl = ts.querySelector("#fwMainConsoleLiveFeed");
      if (liveFeedEl && liveFeedEl.parentNode === ts) ts.insertBefore(bubble, liveFeedEl);
      else ts.appendChild(bubble);
    }
    bubble.dataset.sideChatStatus = rawStatus;
    bubble.replaceChildren();
    const head = document.createElement("div");
    head.className = "orch-side-chat-bubble-head";
    head.style.cssText = "display:flex;align-items:center;gap:6px;font-size:12px;font-weight:600;color:var(--ink,#e6ebf5);";
    const dot = document.createElement("span");
    dot.className = "fw-gem-dot " + (running ? "is-working" : (failed ? "is-warn" : "is-idle"));
    dot.setAttribute("aria-hidden", "true");
    const label = document.createElement("span");
    label.className = "orch-side-chat-bubble-title";
    label.textContent = "Side Chat · " + title;
    const badge = document.createElement("span");
    badge.className = "mono orch-side-chat-bubble-status";
    badge.style.cssText = "margin-left:auto;font-size:11px;color:var(--muted,#9aa4b2);";
    badge.textContent = statusLabel;
    head.append(dot, label, badge);
    const body = document.createElement("div");
    body.className = "orch-side-chat-bubble-body";
    body.style.cssText = "font-size:12.5px;color:var(--muted,#cbd5e1);white-space:pre-wrap;word-break:break-word;";
    body.textContent = reply || prompt || "Side chat started…";
    bubble.append(head, body);
    return bubble;
  }
  function registerOptimisticSideChat(info) {
    if (!info) return null;
    const threadId = String(info.threadId || info.thread_id || info.id || "").trim();
    if (!threadId) return null;
    const title = String(info.title || threadId).trim();
    const prompt = String(info.prompt || info.snippet || "").trim();
    const entry = {
      id: threadId,
      thread_id: threadId,
      title,
      snippet: prompt.slice(0, 120),
      status: "running",
      source: "Side Chat",
      startedMs: Number(info.startedMs) || Date.now(),
      _isSideChat: true
    };
    optimisticSideChats.set(threadId, entry);
    upsertSideChatBubble({ threadId, title, prompt, status: "running" });
    try { renderMainConsoleLiveFeed(); } catch (_) {}
    return entry;
  }
  window.__fwUpsertSideChatBubble = upsertSideChatBubble;
  window.__fwRegisterOptimisticSideChat = registerOptimisticSideChat;

  // Remembers the newest completion per thread so Main Console can show what just finished.
  window.__fwRecordFinishedThread = function recordFinishedThread(info) {
    const threadId = String(info && info.threadId || "");
    const { text: reply, media } = feedExcerpt(info && info.reply, FINISHED_PREVIEW_CHARS);
    if (!threadId || !reply || threadId === MAIN_CONSOLE_ID || threadId === "subs-console") return null;
    let title = String(info.title || "").trim();
    if (!title && typeof allThreads !== "undefined") {
      const known = (allThreads || []).find((t) => String(t && (t.thread_id || t.id) || "") === threadId);
      title = String(known && known.title || "").trim();
    }
    const finishedAt = Number(info.finishedAt) > 0 ? Number(info.finishedAt) : Date.now();
    const entry = { threadId, title: title || threadId, model: String(info.model || ""), provider: String(info.provider || ""), reply, media, finishedAt };
    const hadOptimistic = optimisticSideChats.delete(threadId);
    const ts = (isDockedOrch && orchStream) ? orchStream : streamEl;
    const hasBubble = !!(ts && Array.from(ts.querySelectorAll(".orch-entry.is-side-chat-bubble"))
      .some((el) => el.dataset.sideChatId === threadId));
    if (hadOptimistic || hasBubble) {
      upsertSideChatBubble({ threadId, title: entry.title, status: "completed", reply });
    }
    const at = finishedThreads.findIndex((it) => it.threadId === threadId);
    if (at >= 0) finishedThreads.splice(at, 1);
    finishedThreads.unshift(entry);
    finishedThreads.length = Math.min(finishedThreads.length, FINISHED_THREADS_CAP);
    try { renderMainConsoleLiveFeed(); } catch (_) {}
    return entry;
  };
  window.__fwFinishedThreads = () => finishedThreads.slice();
  function collectFinishedItems(runningById) {
    const items = [];
    const seen = new Set();
    const add = (it) => {
      if (seen.has(it.threadId) || runningById.has(it.threadId)) return;
      seen.add(it.threadId);
      items.push(it);
    };
    finishedThreads.forEach(add);
    // Threads that finished in the background and arrived through the thread poll.
    const now = Date.now();
    const cache = typeof localThreadsCache !== "undefined" ? localThreadsCache : null;
    (typeof allThreads !== "undefined" ? (allThreads || []) : []).forEach((t) => {
      const threadId = String(t && (t.thread_id || t.id) || "");
      if (!threadId || threadId === MAIN_CONSOLE_ID || threadId === "subs-console" || t.archived) return;
      const st = String(t.status || t.state || "").trim().toLowerCase();
      if (isRunningStatus(st) || st === "failed" || st === "error" || st === "errored") return;
      const finishedAt = Date.parse(t.updated_at || t.completed_at || "") || 0;
      if (!finishedAt || now - finishedAt > FINISHED_RECENT_MS) return;
      const msgs = Array.isArray(t.messages) && t.messages.length ? t.messages : cache?.get(threadId);
      const last = msgs?.at(-1);
      if (last && (last.role !== "assistant" || last.partial || last.streaming || isRunningStatus(last.status))) return;
      const { text: reply, media } = feedExcerpt(last?.content || last?.text || t.reply || t.last_reply, FINISHED_PREVIEW_CHARS);
      if (!reply) return;
      add({ threadId, title: String(t.title || threadId), model: String(t.model || ""), provider: String(t.provider || ""), reply, media, finishedAt });
    });
    items.sort((a, b) => b.finishedAt - a.finishedAt);
    return items.slice(0, FINISHED_RENDER_CAP);
  }
  function collectLiveRuns() {
    const runningItems = collectRunningItems();
    const runningById = new Map(runningItems.flatMap(it => [[it.id, it], [it.thread_id, it]]));
    for (const item of runningItems) {
      const id = item.thread_id || item.id;
      if (typeof id === "string" && id.startsWith("t3:")) runningById.set(id.slice(3), item);
    }
    const t3RunningList = typeof t3RunningThreads === "function" ? t3RunningThreads() : [];
    for (const thread of t3RunningList) {
      if (!thread.id) continue;
      const existingRun = runningById.get(thread.id);
      if (existingRun) {
        existingRun._t3Thread = thread;
        continue;
      }
      const snip = (Array.isArray(thread.recent_outputs) ? thread.recent_outputs[0]?.text : thread.preview) || thread.status;
      const row = {
        id: thread.id, title: thread.title, model: thread.model, source: "T3",
        snippet: outputClip(snip), host_name: thread.host_name, _t3Thread: thread
      };
      runningById.set(thread.id, row);
      runningById.set("t3:" + thread.id, row);
      runningItems.push(row);
    }
    return { runningItems, runningById };
  }
  function mapFeedImages(value, previewToken) {
    let text = value;
    if (window.fwThreadMedia?.standalone && window.fwRenderRichText &&
        (/\.(?:png|jpe?g|gif|webp)\b/i.test(value) || value.includes("]("))) {
      const qualify = window.fwThreadMedia?.outputPaths?.();
      let fenced = false;
      text = value.split("\n").map(line => {
        if (line.trim().startsWith("```")) { fenced = !fenced; qualify?.(null); return line; }
        if (fenced || !line.trim()) return line;
        const content = line.replace(/^\s*(?:[-*\u2022]|\d+\.)\s+/, "");
        if (/^#{1,3}\s/.test(content)) qualify?.(null);
        const expanded = qualify ? qualify(content) : content;
        if (/\.(?:png|jpe?g|gif|webp)\s*$/i.test(expanded) && !previewToken(expanded, true)) return "";
        const copy = expanded.replace(/!?\[[^\[\]\n]*\]\([^)\n]+\)|`[^`\n]+`/g, token =>
          /\.(?:png|jpe?g|gif|webp)[)`]$/i.test(token) ||
          window.fwThreadMedia?.isT3Attachment?.(/\]\(([^)]+)\)$/.exec(token)?.[1])
            ? previewToken(token) : token);
        if (copy === expanded) return line;
        return copy.trim() ? line.slice(0, line.length - content.length) + copy : "";
      }).join("\n").trim();
    }
    return text;
  }
  const MAX_FEED_ATTACHMENTS = 16; // Match fwThreadMedia.t3Attachments per message.
  // The disclosure keeps a reference to its body. When the first image arrives,
  // move that same body outside the open-thread button, keeping its ID and state.
  const feedBodyBindings = new WeakMap();
  function bindFeedBody(item, row, details, open, body, it, key, prior) {
    const attachments = it.kind === "t3" ? it.attachments : null;
    const state = { key, update, cached: prior?.cached || new Map(), slots: new Map() };
    let previous, previousMedia, action, previews;
    function update(value, media) {
      const mediaSig = JSON.stringify(media);
      if (previous === value && previousMedia === mediaSig) return;
      previous = value;
      previousMedia = mediaSig;
      const cached = state.cached;
      const next = new Map();
      function previewToken(token, standalone = false) {
        if (next.has(token)) return "";
        let preview = cached.get(token);
        if (!preview) {
          preview = document.createElement("div");
          // Use the chat renderer's inline parser and authenticated local image controls.
          if (standalone === "managed") window.fwThreadMedia?.append?.(preview, token, "Image");
          else if (standalone) window.fwThreadMedia.standalone(preview, token);
          else window.fwRenderRichText(preview, token.startsWith("[") ? "!" + token : token);
          if (!preview.querySelector(".fw-media-thumb, .fw-media-retry, .fw-md-img")) return token;
        }
        next.set(token, preview);
        return "";
      }
      const text = mapFeedImages(value, previewToken);
      for (const [token, standalone] of media || []) previewToken(token, standalone);
      state.cached = next;
      if (!action) {
        if (!next.size && !attachments?.length) {
          if (details.textContent !== value) details.textContent = value;
          if (row.lastChild !== details) row.appendChild(details);
          return;
        }
        action = document.createElement("button");
        action.type = "button";
        action.className = details.className;
        action.style.cssText = details.style.cssText +
          "background:transparent;border:0;padding:0 6px;cursor:pointer;text-align:left;width:100%;";
        action.addEventListener("click", open);
        previews = document.createElement("div");
        details.className = "fw-md";
        details.style.cssText = "order:1;flex-basis:100%;min-width:0;";
        details.replaceChildren(action, previews);
        item.appendChild(details);
        // Each asynchronous attachment owns its mount. A late result for a
        // removed attachment can only populate its detached node.
        for (const attachment of attachments?.slice(0, MAX_FEED_ATTACHMENTS) || []) {
          const id = JSON.stringify([attachment?.type, attachment?.id, attachment?.name]);
          if (state.slots.has(id)) continue;
          let slot = prior?.slots.get(id);
          if (!slot) {
            slot = document.createElement("div");
            slot.className = "fw-md";
            window.fwThreadMedia?.t3Attachments?.(slot, [attachment])?.catch(() => {});
          }
          state.slots.set(id, slot);
          details.appendChild(slot);
        }
      }
      if (action.textContent !== text) action.textContent = text;
      action.hidden = !text;
      item.dataset.rawMessage = text || "Image";
      const nodes = [...next.values()];
      if (next.size !== cached.size || nodes.some((node, i) => previews.children[i] !== node)) {
        previews.replaceChildren(...nodes);
      }
    }
    feedBodyBindings.set(item, state);
    update(body, it.media);
    prior = null; // The update closure must not retain old row bindings.
  }
