  window.__fwReplyT3 = async (chat, message, attachments = [], mode = "auto") => {
    if (currentT3() !== chat || chat.removed || chat.sending || pendingT3Replies.has(chat.id) || (!message && !attachments.length)) return false;
    const uploadIds = attachments.map(item => item?.upload_id);
    if (uploadIds.some(id => !id)) {
      window.alert("T3 needs uploaded files. Remove the attachment and try a smaller PNG or JPEG.");
      return false;
    }
    if (!chat.snapshot) {
      window.alert("Wait for the T3 conversation to load before replying.");
      return false;
    }
    pendingT3Replies.add(chat.id);
    chat.sending = true;
    chat.deliveryLabel = "";
    chat.sourceLabel = "T3";
    if (srcTagEl) srcTagEl.textContent = "T3";
    let key, receipt, retry, label, sent;
    try {
      key = JSON.stringify([chat.id, mode, message, uploadIds]);
      // Reload may restore the words but lose the original uploads or send mode.
      // Retain the original receipt when explicitly sending a different version.
      let scope = JSON.stringify([chat.id, message]);
      if (typeof TextEncoder === "function" && crypto.subtle?.digest) {
        [key, scope] = await Promise.all([t3ReceiptDigest(key), t3ReceiptDigest(scope)]);
        if (currentT3() !== chat) return false;
        restoreT3Receipts();
      }
      retry = uncertainT3Replies.get(key);
      if (retry?.legacy) return checkUnconfirmedT3(key);
      if (!retry && [...uncertainT3Replies.values()].some(row => row.scope === scope)) {
        const notice = "A delivery with the same text and a different send mode or attachment is unconfirmed. Check T3 first.";
        if (typeof window.confirm !== "function") {
          window.alert(notice);
          return false;
        }
        if (!window.confirm(notice + " Send this version as a new message?") || currentT3() !== chat) return false;
      }
      if (!retry && uncertainT3Replies.size >= MAX_UNCERTAIN_T3_REPLIES) {
        window.alert("There are 32 unconfirmed T3 sends. Check an earlier draft before sending more.");
        return false;
      }
      receipt = retry || {
        id: crypto.randomUUID?.() || Array.from(crypto.getRandomValues(new Uint8Array(16)),
          byte => byte.toString(16).padStart(2, "0")).join(""),
        legacy: false, scope,
      };
      rememberT3Receipt(key, receipt);
      sent = window.fwT3Sent?.add(chat, message);
      paintT3Sent(chat);
      if (sent) { const stream = activeChatStream(); if (stream) stream.scrollTop = stream.scrollHeight; }
      const payload = uploadIds.length ? { message, upload_ids: uploadIds } : { message };
      const send = body => t3Request(chat.path + "/send", body, AbortSignal.timeout(T3_SEND_TIMEOUT_MS));
      let result;
      try {
        result = await send({ ...payload, mode, client_request_id: receipt.id, ...(retry ? { retry_only: true } : {}) });
      } catch (err) {
        // A legacy daemon rejects unknown fields before dispatch. It cannot
        // deduplicate an uncertain submission, including after a reload.
        if (mode !== "auto" || retry || err.status !== 400 || err.message !== "invalid_request") throw err;
        receipt.legacy = true;
        rememberT3Receipt(key, receipt);
        result = await send(payload);
      }
      label = t3DeliveryLabel(result, chat.id);
      if (!label) throw new Error("unconfirmed");
      rememberT3Receipt(key, null);
      if (sent) sent.label = label.replace("T3 · ", "");
    } catch (err) {
      if (sent) {
        window.fwT3Sent.remove(chat, sent);
        paintT3Sent(chat);
      }
      const badUpload = /^(attachment_not_found|invalid_attachment|uploads_forbidden|uploads_unavailable)$/.test(err?.message);
      const rejected = err?.status === 400 && err.message === "invalid_request";
      const refusal = {
        t3_runtime_restricted: "T3 declined this thread’s access level. Send from the thread in T3.",
        t3_thread_not_sendable: "T3 cannot accept this send mode right now. Check for a pending question, or choose Auto or Queue.",
        t3_interaction_required: "T3 is waiting for an answer in this thread. Answer it in T3 first. Not sent.",
        t3_send_unavailable: "T3 could not start the send. Check the local T3 connection and try again.",
        t3_local_runtime_unavailable: "The local T3 connection changed. Reconnect and try again.",
        t3_state_unavailable: "Orbis could not check for an open T3 question. Reconnect and try again.",
        t3_send_journal_unavailable: "Orbis could not record this send. Check local storage and T3 before retrying.",
        estop_active: "Emergency stop is on. Message not sent.",
        estop_unavailable: "Orbis could not check the emergency stop. Message not sent.",
        t3_request_conflict: "The saved request belongs to a different message. Check T3 before sending again.",
      };
      const reason = Object.hasOwn(refusal, err?.message) ? refusal[err.message] : "";
      if (!retry && receipt && (badUpload || rejected || reason)) rememberT3Receipt(key, null);
      if (currentT3() === chat) {
        if (retry && (err?.message === "t3_receipt_missing" || err?.message === "t3_delivery_unconfirmed"
            || err?.message === "t3_request_conflict" || rejected || badUpload)) return checkUnconfirmedT3(key);
        window.alert(reason || (badUpload
          ? "T3 couldn't access the upload. Remove and reattach the file before sending."
          : rejected ? "T3 rejected this request. Check the send mode and draft."
          : "Delivery unconfirmed. Check T3 before retrying."));
      }
      return false;
    } finally {
      pendingT3Replies.delete(chat.id);
      chat.sending = false;
    }
    if (currentT3() === chat && !chat.removed) {
      chat.deliveryLabel = label;
      if (srcTagEl) srcTagEl.textContent = label;
      paintT3Sent(chat);
      refreshNativeT3(chat);
      try { window.showToast?.(label); } catch { /* A display failure cannot undo acceptance. */ }
    }
    return true;
  };

  const adhocViewKey = (a) => [a.id, a.status, a.updated_at_ms || ""].join("|");
  function renderAdhocThread(tsDirect, aThr) {
    const aTitle = "Ad-Hoc: " + String(aThr.prompt_preview || aThr.id);
    if (titleEl) titleEl.textContent = aTitle;
    if (orchTitleEl) orchTitleEl.textContent = aTitle;
    if (srcTagEl) srcTagEl.textContent = [aThr.provider, aThr.model, aThr.status].filter(Boolean).join(" · ") || "Ad-Hoc";
    tsDirect.dataset.adhocKey = adhocViewKey(aThr);
    tsDirect.innerHTML = "";
    const row = (kind, head, text, md) => {
      const r = document.createElement("article");
      r.className = "orch-entry";
      r.dataset.kind = kind;
      const h = document.createElement("strong");
      h.textContent = head;
      const b = document.createElement("div");
      b.className = "fw-md";
      if (md && typeof window.fwRenderRichText === "function") window.fwRenderRichText(b, text);
      else b.textContent = text;
      r.append(h, b);
      tsDirect.appendChild(r);
      return r;
    };
    if (aThr.prompt_preview) row("user", "You", String(aThr.prompt_preview), false);
    const rText = aThr.status === "failed"
      ? "Ad-Hoc thread failed: " + (aThr.error || "unknown error")
      : String(aThr.reply || (aThr.status === "running" ? "Running…" : "(empty reply)"));
    // Failed-thread error text is untrusted: plain textContent only, never the rich-text renderer.
    const rRow = row("assistant", "Ad-Hoc · " + (aThr.model || aThr.provider || aThr.status || "Assistant"), rText, aThr.status !== "failed");
    rRow.dataset.streaming = String(aThr.status === "running");
    rRow.dataset.rawMessage = rText;
    if (aThr.status === "running") reattachWorkingTurn(tsDirect, aThr);
    tsDirect.scrollTop = tsDirect.scrollHeight;
  }
  async function loadThread(tid, bubbleReplies, t3Thread, opts) {
    if (!tid) return false;
    // Background selections must not change tabs.
    if (!(opts && opts.silent) && typeof window.switchTab === "function"
        && !document.getElementById("tab-overview")?.classList.contains("is-active")) {
      window.switchTab("chats");
    }
    // Live prompts may only exist in the original WebView. Use its bounded preview if the server has no transcript.
    if (Array.isArray(bubbleReplies) && bubbleReplies.length && !localThreadsCache.has(tid)) {
      localThreadsCache.set(tid, bubbleReplies.map(([model, content]) => ({ role: "assistant", model, content })));
    }
    const prevTid = activeThreadId;
    setDrawerOpen(false);
    const known = allThreads.find(t => (t.thread_id || t.id) === tid);
    if (!t3Thread && (String(tid).startsWith("t3:") || String(known?.source).toLowerCase() === "t3")) {
      const id = tid.replace(/^t3:/, "");
      t3Thread = t3Snapshot.find(t => t.id === id) || t3Page.find(t => t.id === id) || { ...known, id };
      tid = "t3:" + id;
    }
    const showBubble = (items) => {
      if (!Array.isArray(items) || !items.length || typeof window.__fwOrchAddEntry !== "function") return;
      const ts = (isDockedOrch && orchStream) ? orchStream : streamEl;
      const shown = new Set(Array.from(ts?.querySelectorAll('.orch-entry[data-kind="assistant"]') || []).map(el => el.dataset.rawMessage || ""));
      for (const [s, c] of items) {
        const t = String(c || "").trim();
        if (t && t !== "Tap to open Orbis" && !shown.has(t)) { shown.add(t); window.__fwOrchAddEntry("assistant", String(s || "Orbis"), t); }
      }
    };
    if (tid === MAIN_CONSOLE_ID && prevTid === MAIN_CONSOLE_ID) return showBubble(bubbleReplies);
    if (!prevTid || (tid !== MAIN_CONSOLE_ID && prevTid === MAIN_CONSOLE_ID)) {
      saveMainConsoleSnapshot();
    }
    const restore = clearThreadLoad(prevTid !== tid && !opts?.cursor);
    if (prevTid !== tid || !opts?.cursor) setActiveChatThread(tid);
    window.__fwSyncComposerButtons?.();
    window.chatContext?.select(known);
    if (tid === "subs-console") {
      if (titleEl) titleEl.textContent = "Subs";
      if (orchTitleEl) orchTitleEl.textContent = "Subs";
      if (srcTagEl) srcTagEl.textContent = "Subagents";
      const target = (isDockedOrch && orchStream) ? orchStream : streamEl;
      if (target && prevTid !== tid) target.textContent = "Loading subagents…";
      fwAfterPaint(() => {
        if (activeThreadId !== tid) return;
        void pollDelegateList(false);
        renderSubsConsoleStream(target);
        window.__fwFetchSubs?.();
        renderThreadList(allThreads, false);
      });
      return;
    }
    renderThreadList(allThreads);
    if (tid === MAIN_CONSOLE_ID) {
      const history = restoreMainConsoleView(true);
      showBubble(bubbleReplies);
      reattachWorkingTurn((isDockedOrch && orchStream) ? orchStream : streamEl);
      return history;
    }
    if (String(tid).startsWith("schedule:")) return openScheduleAsThread(tid.slice(9), opts?.schedule);
    const tsDirect = (isDockedOrch && orchStream) ? orchStream : streamEl;
    const ctrl = typeof AbortController === "function" ? new AbortController() : null;
    loadThread._abort = ctrl;
    if (ctrl) ctrl.restore = restore;
    if (t3Thread) {
      const title = t3Thread.title || t3Thread.id;
      nativeT3 = { tid, signal: ctrl?.signal, id: t3Thread.id, work: t3Thread, thread: { title, source: "T3", model: t3Thread.model, parent_thread_id: t3Thread.parent_thread_id },
        path: T3_THREADS + "/" + encodeURIComponent(t3Thread.id) };
      if (titleEl) titleEl.textContent = title;
      if (orchTitleEl) orchTitleEl.textContent = title;
      if (srcTagEl) srcTagEl.textContent = "T3";
      const cached = t3Transcripts.get(nativeT3.id);
      if (cached) {
        paintNativeT3(nativeT3, cached);
      } else {
        tsDirect.textContent = "Loading T3 conversation…";
        reattachWorkingTurn(tsDirect, nativeT3.work);
      }
      window.__fwSyncComposerButtons?.();
      const result = await refreshNativeT3(nativeT3);
      if (ctrl) delete ctrl.restore;
      return result === false && restore ? restore(tid, ctrl) : result;
    }
    if (String(tid).startsWith("adhoc_")) {
      let aThr = null, aErr = "";
      try {
        const aResp = await fetch("/v1/adhoc/" + encodeURIComponent(tid), { credentials: "same-origin", cache: "no-store", signal: ctrl?.signal });
        const aData = await aResp.json().catch(() => null);
        aThr = aResp.ok && aData && aData.ok !== false ? aData.thread : null;
        if (!aThr) aErr = adhocErrText(aData, aResp.status);
      } catch (err) { aErr = (err && err.message) || "network_error"; }
      if (ctrl?.signal.aborted || activeThreadId !== tid || !tsDirect) return false;
      if (ctrl) delete ctrl.restore;
      if (aThr) return renderAdhocThread(tsDirect, aThr);
      if (restore) return restore(tid, ctrl);
      tsDirect.dataset.adhocKey = "";
      const aTitle = "Ad-Hoc: " + tid;
      if (titleEl) titleEl.textContent = aTitle;
      if (orchTitleEl) orchTitleEl.textContent = aTitle;
      if (srcTagEl) srcTagEl.textContent = "Ad-Hoc · error";
      const eRow = document.createElement("div");
      eRow.className = "live-empty-note";
      eRow.setAttribute("role", "alert");
      eRow.textContent = "Ad-Hoc thread unavailable: " + aErr;
      tsDirect.replaceChildren(eRow);
      return false;
    }
    if (String(tid).startsWith("t3del_") || String(tid).startsWith("delegate:")) {
      const fastSub = findSubagentById(tid);
      const shown = fastSub && renderSubagentThreadFallback(fastSub, tsDirect);
      // List rows leave out the brief and long summaries. Show the row, then the whole run.
      const commitDelegate = () => { if (ctrl) delete ctrl.restore; };
      if (shown && (fastSub.task_packet || !fastSub.execution_role)) return commitDelegate();
      if (shown || String(tid).startsWith("delegate:")) {
        const delId = String(known?.delegate_id || String(tid).replace(/^delegate:/, "")).trim();
        if (delId) {
          try {
            const routes = await loadV1Routes();
            const delPath = routes?.getDelegatesId?.replace("{id}", encodeURIComponent(delId));
            if (delPath) {
              const delRes = await fetch(delPath, { credentials: "same-origin", cache: "no-store", signal: ctrl?.signal });
              if (delRes.ok) {
                const delData = await delRes.json().catch(() => null);
                const delObj = delData?.delegate || delData;
                if (activeThreadId !== tid || (ctrl && loadThread._abort !== ctrl)) return false;
                if (delObj && renderSubagentThreadFallback(delObj, tsDirect)) return commitDelegate();
              }
            }
          } catch (_) {}
          if (activeThreadId !== tid || (ctrl && loadThread._abort !== ctrl)) return false;
        }
        if (shown) return commitDelegate();
        if (known && renderSubagentThreadFallback(known, tsDirect)) return commitDelegate();
      }
    }
    let work = known, last = localThreadsCache.get(tid)?.at(-1) || known?.messages?.at(-1);
    const THREAD_LOAD_MAX_BYTES = 768 * 1024;
    const THREAD_LOAD_TIMEOUT_MS = 15_000;
    let cursor = opts && typeof opts.cursor === "string" && opts.cursor ? opts.cursor : null;
    const maxBytes = (opts && Number(opts.maxBytes) > 0) ? Math.floor(Number(opts.maxBytes)) : THREAD_LOAD_MAX_BYTES;
    const timeoutMs = (opts && Number(opts.timeoutMs) > 0) ? Number(opts.timeoutMs) : THREAD_LOAD_TIMEOUT_MS;
    if (prevTid !== tid) window.fwChatViewport?.reset(tsDirect);
    if (cursor) window.fwChatViewport?.reveal(tsDirect);
    if (!cursor && tsDirect && (prevTid !== tid || tsDirect.querySelector?.(".fw-thread-load-error"))) {
      tsDirect.textContent = "Loading conversation…";
    }
    reattachWorkingTurn(tsDirect, work, last);
    let timedOut = false;
    let timeoutId = null;
    if (ctrl) {
      if (typeof setTimeout === "function") {
        timeoutId = setTimeout(() => {
          timedOut = true;
          try { ctrl.abort("timeout"); } catch (_) {}
        }, timeoutMs);
      }
    }
    let changes = new Map();
    try {
      const tray = tsDirect?.querySelector?.(":scope > .fw-subthreads-tray");
      if (tsDirect && tray?.dataset?.threadId !== String(tid)) tsDirect._fwHistoryChanges = changes;
      const fetchInit = ctrl ? { credentials: "same-origin", signal: ctrl.signal } : { credentials: "same-origin" };
      const current = () => activeThreadId === tid && (!ctrl || loadThread._abort === ctrl);
      let data, superseded, snapshotAtMs;
      for (;;) {
        snapshotAtMs = Date.now();
        const delegateEpoch = tsDirect?._fwDelegateEpoch;
        const threadUrl = threadHistoryUrl(tid, maxBytes, cursor);
        let resp = await fetch(cursor ? threadUrl + "&include_delegates=0" : threadUrl, fetchInit);
        if (cursor && resp.status === 400) {
          // Older daemons reject unknown keys. Retry only that error with the same page and deadline.
          const problem = await resp.json().catch(() => null);
          if (!current()) return false;
          if (timedOut) throw new Error("timeout");
          if (problem?.error?.code === "unknown_query_parameter") resp = await fetch(threadUrl, fetchInit);
        }
        if (!current()) return false;
        if (timedOut) throw new Error("timeout");
        // Expired pagination is still the same view. Keep its recovery, signal and deadline.
        if (cursor && resp.status === 409) { cursor = null; continue; }
        if (!resp.ok) {
          const err = new Error(resp.status === 413 ? "Message exceeds page size limit (HTTP 413)" : ("HTTP " + resp.status));
          err.status = resp.status;
          throw err;
        }
        data = await resp.json();
        if (!current()) return false;
        if (timedOut) throw new Error("timeout");
        superseded = delegateEpoch !== tsDirect?._fwDelegateEpoch;
        break;
      }
      if (superseded && !(tray?.dataset?.threadId === String(tid) && tray.parentNode === tsDirect)) {
        // Reread at most once. Continuous child events must not starve the transcript.
        const firstChanges = changes, gapAtStart = tsDirect._fwDelegateGap;
        tsDirect._fwHistoryChanges = changes = new Map();
        cursor = null;
        const aborted = new Promise(resolve => ctrl?.signal.addEventListener("abort", () => resolve(null), { once: true }));
        snapshotAtMs = Date.now();
        const fresh = fetch(threadHistoryUrl(tid, maxBytes, cursor), fetchInit).then(r => r.ok ? r.json() : null);
        const latest = await Promise.race([fresh, aborted]).catch(() => null);
        if (!current()) return false;
        const valid = !timedOut && !latest?.error && Array.isArray(latest?.messages ?? latest?.thread?.messages);
        const gap = gapAtStart !== tsDirect._fwDelegateGap;
        if (valid) data = latest;
        if (!valid || gap || data.delegates_unavailable === true || data.subagents_unavailable === true) {
          // Keep the transcript. Only individually verified children survive an unavailable snapshot.
          data = { ...data, delegates_unavailable: true, subthread_total: null, subthread_running: null, subthreads_next_cursor: null };
          // onGap cleared the current map. Never restore earlier changes across that boundary.
          if (!gap) for (const [id, paint] of firstChanges) if (!changes.has(id)) changes.set(id, paint);
        }
        superseded = false;
      }
      const thread = data.thread || data;
      const serverMsgs = Array.isArray(data.messages) ? data.messages : (Array.isArray(thread.messages) ? thread.messages : []);
      window.chatContext?.refresh(thread);
      window.fwThreadMainModel?.show(thread);
      const cachedMsgs = localThreadsCache.get(String(tid)) || [];
      let msgs;
      if (cursor && Array.isArray(opts?.prependTo)) {
        const seenIds = new Set(opts.prependTo.map((m) => m && m.id).filter(Boolean));
        const older = serverMsgs.filter((m) => !m || !m.id || !seenIds.has(m.id));
        msgs = older.concat(opts.prependTo);
      } else {
        msgs = fwPickThreadMessages(serverMsgs, cachedMsgs, thread);
      }
      if (msgs !== cachedMsgs) fwSyncThreadCache(localThreadsCache, tid, msgs);
      if (msgs === serverMsgs || cursor) budgetConfirmedHistory(tid);
      if (Array.isArray(thread.clear_events) && thread.clear_events.length > 0) {
        const lastClear = thread.clear_events[thread.clear_events.length - 1];
        const marker = String(lastClear?.handoff_message_id || lastClear?.cleared_at || thread.clear_events.length);
        (window.__fwThreadClearEpoch = window.__fwThreadClearEpoch || new Map()).set(String(tid), marker);
        if (!msgs.length && known) { known.snippet = ""; known.preview = ""; }
      }
      const unavailable = data.delegates_unavailable === true || data.subagents_unavailable === true;
      const delegates = Array.isArray(data.delegates) ? data.delegates
        : Array.isArray(data.subagents) ? data.subagents : null;
      // A cursor page can omit the parent snapshot. An explicit [] is authoritative.
      const keepDelegates = prevTid === tid && tray?.dataset?.threadId === String(tid)
        && (unavailable || (!!opts?.cursor && !delegates));
      work = { ...(thread.status || thread.state ? thread : work), messages: msgs };
      last = msgs.at(-1);
      renderConversation(tid, thread, msgs, superseded || unavailable ? [] : delegates || [], false, data.traces || thread.traces,
        null, superseded ? { keepDelegates: true } : { keepDelegates, unavailable, total: data.subthread_total, running: data.subthread_running,
          next: data.subthreads_next_cursor,
          older: subCursor => fetchChatList(threadsRouteBase() + "/" + encodeURIComponent(tid)
            + "?preview=1&subthreads_limit=50&subthreads_cursor=" + encodeURIComponent(subCursor), null)
            .then(page => ({ agents: page.delegates, next: page.subthreads_next_cursor,
              total: page.subthread_total, running: page.subthread_running })) });
      // Only events verified during the read need its start time. Later events use the applied counts.
      for (const paint of changes.values()) paint(snapshotAtMs);
      if (!cursor && msgs === serverMsgs && current() && typeof document !== "undefined" && !document.hidden)
        window.FwT3TextThreads?.controller?.confirmSeen?.(String(tid), thread.updated_at || thread.created_at || known?.updated_at || known?.created_at || "");
      const olderCursor = data.has_more === true && typeof data.older_cursor === "string" && data.older_cursor ? data.older_cursor : null;
      if (olderCursor && tsDirect && typeof document !== "undefined" && typeof document.createElement === "function") {
        const olderBar = document.createElement("div");
        olderBar.className = "live-empty-note fw-thread-older-bar";
        const olderBtn = document.createElement("button");
        olderBtn.type = "button";
        olderBtn.className = "mini-btn fw-thread-older-btn";
        olderBtn.textContent = "Load older messages";
        olderBtn.addEventListener("click", () => {
          olderBtn.disabled = true;
          olderBtn.textContent = "Loading older messages…";
          void loadThread(tid, null, null, { cursor: olderCursor, prependTo: msgs, silent: true, maxBytes, timeoutMs });
        });
        olderBar.appendChild(olderBtn);
        if (typeof tsDirect.prepend === "function") tsDirect.prepend(olderBar);
        else if (typeof tsDirect.insertBefore === "function") tsDirect.insertBefore(olderBar, tsDirect.firstChild || null);
        else tsDirect.appendChild(olderBar);
      }
    } catch (e) {
      if (activeThreadId !== tid || (ctrl && loadThread._abort !== ctrl)) return false;
      if (tid === MAIN_CONSOLE_ID) { restoreMainConsoleView(); return; }
      const ts = (isDockedOrch && orchStream) ? orchStream : streamEl;
      if (!cursor && localThreadsCache.has(String(tid))) {
        const localThr = (allThreads || []).find((t) => String(t && (t.thread_id || t.id) || "") === String(tid));
        const localMsgs = localThreadsCache.get(String(tid)) || [];
        if (ts) renderConversation(tid, localThr || {}, localMsgs, [], false, localThr?.traces, null,
          { keepDelegates: prevTid === tid, unavailable: true });
        return;
      }
      if (!cursor) {
        const subMatch = typeof findSubagentById === "function" ? findSubagentById(tid) : null;
        if (subMatch && renderSubagentThreadFallback(subMatch, ts)) { work = subMatch; last = null; return; }
        const schedMatch = (allSchedules || []).find(
          (s) =>
            s &&
            (String(s.thread_id || "") === String(tid) ||
              String(s.output_thread_id || "") === String(tid) ||
              String(s.target_thread_id || "") === String(tid) ||
              String(s.id || "") === String(tid))
        );
        if (schedMatch) {
          return loadThread("schedule:" + (schedMatch.id || schedMatch.schedule_id || schedMatch.name || tid));
        }
      }
      const errMsg = timedOut
        ? "Timed out loading conversation. The request took too long."
        : ("Could not load conversation: " + String(e && e.message ? e.message : e));
      const knownThr = (allThreads || []).concat(typeof archivedThreads !== "undefined" && archivedThreads ? archivedThreads : []).find((t) => t && String(t.thread_id || t.id || "") === String(tid));
      if (knownThr && !cursor) {
        const kTitle = String(knownThr.title || knownThr.name || tid);
        if (titleEl) titleEl.textContent = kTitle;
        if (orchTitleEl) orchTitleEl.textContent = kTitle;
        if (srcTagEl) srcTagEl.textContent = formatThreadSource(knownThr);
      }
      if (ts) {
        if (typeof document !== "undefined" && typeof document.createElement === "function" && typeof ts.replaceChildren === "function") {
          const errBox = document.createElement("div");
          errBox.className = "live-empty-note fw-thread-load-error";
          errBox.setAttribute("role", "alert");
          const msgSpan = document.createElement("span");
          msgSpan.textContent = errMsg + " ";
          const retryBtn = document.createElement("button");
          retryBtn.type = "button";
          retryBtn.className = "mini-btn fw-thread-retry-btn";
          retryBtn.textContent = "Retry";
          retryBtn.addEventListener("click", () => {
            void loadThread(tid, null, null, cursor ? { cursor, prependTo: opts?.prependTo, silent: true, maxBytes, timeoutMs } : { maxBytes, timeoutMs });
          });
          errBox.append(msgSpan, retryBtn);
          if (restore) return restore(tid, ctrl, errBox);
          if (cursor) {
            ts.querySelector?.(".fw-thread-older-bar")?.remove?.();
            ts.querySelector?.(".fw-thread-load-error")?.remove?.();
            if (typeof ts.prepend === "function") ts.prepend(errBox);
            else if (typeof ts.insertBefore === "function") ts.insertBefore(errBox, ts.firstChild || null);
            else ts.appendChild(errBox);
          } else {
            const nodes = [errBox];
            if (knownThr && (knownThr.snippet || knownThr.preview)) {
              const row = document.createElement("article");
              row.className = "orch-entry";
              row.dataset.kind = "assistant";
              const h = document.createElement("strong");
              h.textContent = String(knownThr.title || knownThr.name || tid);
              const b = document.createElement("div");
              b.className = "fw-md";
              b.textContent = String(knownThr.snippet || knownThr.preview);
              row.append(h, b);
              nodes.push(row);
            }
            ts.replaceChildren(...nodes);
          }
        } else {
          const safeMsg = typeof esc === "function" ? esc(errMsg) : errMsg;
          ts.innerHTML = '<div class="live-empty-note fw-thread-load-error" role="alert">' + safeMsg + '</div>';
        }
      }
      return restore ? restore(tid, ctrl) : false;
    } finally {
      if (tsDirect?._fwHistoryChanges === changes) delete tsDirect._fwHistoryChanges;
      if (timeoutId !== null && typeof clearTimeout === "function") clearTimeout(timeoutId);
      if (ctrl && loadThread._abort === ctrl) loadThread._abort = null;
      if (activeThreadId === tid) reattachWorkingTurn(tsDirect, work, last);
    }
  }
