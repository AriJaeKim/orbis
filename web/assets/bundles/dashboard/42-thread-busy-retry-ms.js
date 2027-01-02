    try {
      const attachmentsPayload = sentAttachments.map((item) => {
        if (typeof item === "string") return { name: item, type: "text/plain", size: 0, content: "", binary: false };
        return {
          name: String(item.name || "file"),
          type: String(item.type || "application/octet-stream"),
          size: Number(item.size || 0),
          content: typeof item.content === "string" ? item.content.slice(0, 4000) : "",
          ...(typeof item.upload_id === "string" && item.upload_id
            ? { upload_id: item.upload_id }
            : (typeof item.data_url === "string" && item.data_url.startsWith("data:") ? { data_url: item.data_url } : {})),
          truncated: Boolean(item.truncated),
          binary: Boolean(item.binary),
        };
      });
      const historyPayload = submitOpts?.history ?? (() => {
        if (!ownsView()) return [];
        try {
          const rows = Array.from(document.querySelectorAll("#orchStream .orch-entry"));
          const turns = [];
          // Keep JSON valid when an emoji straddles the UTF-16 history limit.
          const preview = text => text.slice(0, 1400).replace(/[\uD800-\uDBFF]$/, "");
          for (const el of rows) {
            if (el.querySelector(".orch-send-state button")) continue;
            // Only real turns go back to the model: system rows (failure/stop notes) never do.
            const k = el.dataset && el.dataset.kind;
            if (k !== "user" && k !== "assistant") continue;
            const raw = (el.dataset && el.dataset.rawMessage) || el.querySelector(".fw-md")?.textContent || "";
            const txt = String(raw).trim();
            if (!txt) continue;
            turns.push({ role: k, content: preview(txt) });
          }
          const current = String(prompt || "").trim();
          const shown = submitOpts?.displayText ?? current;
          const last = turns.at(-1);
          if (last?.role === "user" && last.content === preview(shown)) {
            turns.pop();
          }
          return turns.slice(-10);
        } catch (_) {
          return [];
        }
      })();
      window.chatContext?.begin(activePromptId);
      const activeMode = (document.documentElement.getAttribute("data-mode") || "default").trim();
      const outboundPrompt = window.fwComplexTechSpecFirst
        ? window.fwComplexTechSpecFirst.applyPrefix(prompt, activeMode)
        : prompt;
      let promptThreadId = submitOpts?.livePrompt && replyThreadId ? replyThreadId : "";
      // Orbit reuses the visible transcript. The daemon needs its native ID to apply clear boundaries.
      if (fromOrbit && !promptThreadId && !project?.mainThreadId && ownsView()) {
        const id = String(replyThreadId || "").replace(/^orbis:/, "");
        if (!/^(?:adhoc_|t3del_|subs-console$)/.test(id) && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(id)) {
          promptThreadId = id;
        }
      }
      const savingEffort = window.fwThreadMainModel?.pendingEffort?.(promptThreadId);
      if (savingEffort) await savingEffort;
      const threadEffort = !project?.mainThreadId && window.fwThreadMainModel?.promptEffort?.(promptThreadId, sel.effort)
        || { effort: sel.effort, saved: false };
      const promptPayload = {
          prompt_id: activePromptId,
          ...(promptThreadId ? { thread_id: promptThreadId } : {}),
          prompt: outboundPrompt,
          history: historyPayload,
          provider: (() => {
            if (sel.provider === "Auto") return "auto";
            const rawProv = sel.routed ? sel.resolvedFamily : sel.provider;
            if (window.fwHarnessTargets?.has(rawProv)) return rawProv;
            const api = apiProfiles.get(rawProv);
            if (api) return api.id;
            if (instanceIds.has(rawProv)) return instanceIds.get(rawProv);
            const low = String(rawProv || "").toLowerCase();
            if (low.startsWith("codex api key") || low.startsWith("codex_api") || low === "codex_2") return low;
            if (low === "local" || low.includes("qwen4")) return "qwen4";
            if (low.includes("colab")) return "colab";
            if (low.includes("bonsai")) return "bonsai";
            if (low.includes("ollama")) return "ollama";
            if (low.includes("antigravity") || low.includes("gemini") || low === "agy") return "gemini";
            if (low.includes("claude")) return "claude";
            if (low.includes("codex")) return "codex";
            return low || "auto";
          })(),
          model: (() => {
            if (sel.provider === "Auto" && state.delegation?.always && state.delegation.enabled && sel.model === "Auto") return "";
            const raw = sel.model && sel.model !== "Auto" ? sel.model : (sel.savedDefaultModel || (sel.routed && sel.resolvedModel !== "Default" ? sel.resolvedModel : ""));
            const s = String(raw || "").trim();
            if (!s || s === "Auto" || s === "Default") return "";
            return /\s/.test(s) ? "" : s;
          })(),
          // resolved_model may be a display label ("Claude Sonnet 5.5"); only send model ids.
          resolved_model: (() => {
            if (sel.provider === "Auto" && state.delegation?.always && state.delegation.enabled && sel.model === "Auto") return "";
            if (window.fwHarnessTargets?.has(sel.provider)) return "";
            if (apiProfiles.has(sel.provider) && sel.model === "Auto") return "";
            const s = String(sel.resolvedModel || "").trim();
            return /\s/.test(s) ? "" : s;
          })(),
          effort: threadEffort.effort && threadEffort.effort !== "Auto" ? threadEffort.effort
            : sel.provider === "Auto" && sel.model === "Auto" && state.delegation?.always && state.delegation.enabled
              ? undefined : (sel.routed && !threadEffort.saved ? sel.resolvedEffort : "Auto"),
          mode: (document.documentElement.getAttribute("data-mode") || "default").trim(),
          env,
          clarify: clarifyOn,
          ...((() => {
            // Tools popover -> Project (Create | Existing | Auto RAG | No Project) & Ad-Hoc routing.
            try {
              const extra = {};
              const r = window.__fwPromptRouting;
              const pm = (r && typeof r.projectMode === "string")
                ? r.projectMode
                : (localStorage.getItem("fw_orch_project_mode_v1"));
              const existingProj = (r && typeof r.existingProject === "string")
                ? r.existingProject
                : (localStorage.getItem("fw_orch_existing_project_v1") || "");
              const am = (r && typeof r.adhocMode === "string")
                ? r.adhocMode
                : (localStorage.getItem("fw_orch_adhoc_mode_v1") || "auto");
              const stateDel = (typeof state !== "undefined" && state && state.delegation) ? state.delegation : null;
              const dm = (stateDel && typeof stateDel.mode === "string")
                ? (stateDel.enabled === false ? "off" : stateDel.mode)
                : ((r && typeof r.delegateMode === "string")
                  ? r.delegateMode
                  : (localStorage.getItem("fw_orch_delegate_mode_v1") || "full"));
              const rawMa = (stateDel && (typeof stateDel.agentCount === "string" || typeof stateDel.agentCount === "number"))
                ? String(stateDel.agentCount).trim().toLowerCase()
                : ((r && (typeof r.maxAgents === "string" || typeof r.maxAgents === "number"))
                  ? String(r.maxAgents).trim().toLowerCase()
                  : String(localStorage.getItem("fw_orch_delegate_agents_v1") || "unlimited").trim().toLowerCase());
              const maNum = /^\d+$/.test(rawMa) ? parseInt(rawMa, 10) : NaN;
              const ma = (rawMa === "auto" || rawMa === "unlimited")
                ? rawMa
                : (Number.isFinite(maNum) ? String(Math.max(1, Math.min(256, maNum))) : "unlimited");
              if (pm === "existing" && existingProj.trim()) {
                extra.project = existingProj.trim();
                routedProject = extra.project;
              } else if (pm === "auto_rag") {
                extra.rag_auto_inject = true;
              } else if (pm === "create" || pm === "none") {
                extra.rag_auto_inject = false;
              }
              if (window.__fwSaveBacklogOn) {
                extra.save_to_backlog = true;
              } else if (am === "adhoc") {
                extra.ad_hoc = true;
              }
              if (dm && dm.trim()) {
                extra.delegate_mode = dm.trim();
              }
              if (ma && ma.trim()) {
                extra.max_agents = ma.trim();
              }
              Object.assign(extra, window.userCores?.selection?.("chat", dm));
              return extra;
            } catch (_) { return {}; }
          })()),
          ...(adhocDispatch ? { ad_hoc: true } : {}),
          ...(project?.mainThreadId ? { project: project.ragProjectId || project.id, thread_id: project.mainThreadId,
            record_in_thread: true, ad_hoc: false } : {}),
          // Ordinary chats: the daemon saves the prompt and its reply or error in the thread.
          ...(submitOpts?.livePrompt && replyThreadId && !project?.mainThreadId && !submitOpts?.sideChat
            ? { log_in_thread: true } : {}),
          ...(submitOpts?.sideChat || submitOpts?.followUp ? { ad_hoc: false, save_to_backlog: false } : {}),
          attachments: attachmentsPayload,
        };
      // The first prompt of a new chat also creates its thread. Kept until a send succeeds,
      // so a retry repeats the same thread ID.
      const newThread = submitOpts?.livePrompt && replyThreadId ? window.__fwPendingThreadCreates?.get(replyThreadId) : null;
      let newThreadSaveTried = false;
      const saveNewThread = async () => {
        newThreadSaveTried = true;
        const created = await newThread.create();
        // 409: an earlier attempt already created it.
        if (created.ok || created.status === 409) {
          newThread.created();
          return "";
        }
        const reason = (await created.json().catch(() => null))?.error;
        return String(reason?.message || reason?.code || reason || "HTTP " + created.status);
      };
      if (newThread && promptPayload.log_in_thread && !promptPayload.ad_hoc && !promptPayload.save_to_backlog) {
        delete promptPayload.thread_id;
        promptPayload.create_thread = newThread.body;
        if (liveTurn && !newThread.sent) {
          // Nothing to read back: this thread does not exist yet.
          liveTurn.priorMessageCount = 0;
          delete liveTurn.snapshotHistory;
        }
      } else if (newThread) {
        // Ad-hoc, backlog and side prompts run elsewhere: save this chat first.
        const reason = await saveNewThread();
        if (reason) return { ok: false, error: reason };
      }
      if (!promptPayload.thread_id) delete promptPayload.history;
      if (liveTurn) {
        const { provider, model, effort } = promptPayload;
        liveTurn.sentTarget = { provider, model, effort: effort === "Auto" ? "" : effort };
        if (liveTurn.snapshot) liveTurn.snapshot.routedFromAuto = provider === "auto";
      }
      // Auto previews are informational. Only a saved custom route or saved model preference pins the preview.
      if (sel.provider === "Auto" && sel.model === "Auto" && sel.routed?.source !== "custom" && !sel.savedDefaultModel) {
        delete promptPayload.model;
        delete promptPayload.resolved_model;
        if (sel.effort === "Auto") delete promptPayload.effort;
      }
      // Claude-only permission mode: omitted for ad-hoc, backlog and explicit non-Claude sends.
      let promptBody = JSON.stringify({
        ...promptPayload,
        ...(liveTurn?.recoverReply && liveTurn.threadId === replyThreadId && liveTurn.promptId === activePromptId
          && (promptPayload.log_in_thread || promptPayload.record_in_thread)
          && !promptPayload.ad_hoc && !promptPayload.save_to_backlog ? { async: true } : {}),
        ...(window.fwClaudePermissionMode ? window.fwClaudePermissionMode.promptFields({
          provider: promptPayload.provider,
          adHoc: promptPayload.ad_hoc === true,
          backlog: promptPayload.save_to_backlog === true
        }) : {})
      });
      const postBody = (body) => newThread ? postNewThread(body) : postRequest(body);
      const needsBearer = window.fwHarnessTargets?.has(promptPayload.provider)
        || window.fwIsCustomProvider?.(promptPayload.provider) || window.userCores?.needsBearer?.(promptBody);
      const postRequest = async (body) => {
        // An empty bearer gets a 401 and a misleading login prompt. Refuse here with the way to fix it.
        if (needsBearer && !window.fwPrivateFetch?.hasBearer()) {
          return Response.json({ ok: false, error: { code: "private_bearer_required",
            message: "This provider needs the private daemon bearer. On the host computer, open Orbis at 127.0.0.1, "
              + "then use Settings > Custom CLI Harnesses > Connect for this tab." } }, { status: 401 });
        }
        return fetch("/v1/prompt", {
          method: "POST",
          credentials: "same-origin",
          ...(needsBearer ? { redirect: "error" } : {}),
          headers: needsBearer ? harnessHeaders() : { "Content-Type": "application/json" },
          signal: ac.signal,
          body,
        });
      };
      const postNewThread = async (body) => {
        const { create_thread: create, ...rest } = JSON.parse(body);
        if (!create) return postRequest(body);
        const existing = JSON.stringify({ ...rest, thread_id: create.id });
        if (!window.__fwPendingThreadCreates.has(create.id)) return postRequest(existing);
        newThread.sent = true;
        const resp = await postRequest(body);
        if (resp.ok) newThread.created();
        if (resp.status !== 400 && resp.status !== 409) return resp;
        const err = (await resp.clone().json().catch(() => null))?.error;
        if (resp.status === 409) {
          if (err?.code !== "create_thread_exists") return resp;
          // An earlier send, under another prompt ID, already created this chat.
          newThread.created();
          return postRequest(existing);
        }
        // Older daemons reject unknown `create_thread` with 400 invalid_request: create the thread first.
        if ((err?.code ?? err) !== "invalid_request" || await saveNewThread()) return resp;
        return postRequest(existing);
      };
      // Older daemons reject unknown `permission_mode` with 400 invalid_request: retry without it.
      const post = () => window.fwClaudePermissionMode
        ? window.fwClaudePermissionMode.postWithFallback(postBody, promptBody, (hint) => showToast(hint))
        : postBody(promptBody);
      const recover = async (err, accepted) => {
        if (ac.signal.aborted || !replyThreadId || liveTurn?.threadId !== replyThreadId
            || liveTurn.promptId !== activePromptId || !liveTurn.recoverReply) throw err;
        if (accepted) {
          if (accepted.prompt_id !== activePromptId || accepted.thread_id !== replyThreadId) throw new Error("Unexpected turn receipt");
          liveTurn.accepted = true;
        }
        const data = await liveTurn.recoverReply(prompt, ac.signal, submitOpts?.receipt);
        if (ac.signal.aborted) throw ac.signal.reason;
        return { resp: { ok: data.ok }, data };
      };
      if (replyThreadId && liveTurn?.threadId === replyThreadId && liveTurn.promptId === activePromptId) {
        await liveTurn.snapshotHistory?.(ac.signal);
        if (ac.signal.aborted) throw ac.signal.reason;
      }
      const { resp, data } = await sendThreadPrompt(post, submitOpts?.receipt || $("composerOutputBody"), ac, () => {
        // Explicit consent is scoped to this request. Do not approve a worker
        // exception, change the user's default or re-read the current composer.
        promptBody = inlinePromptBody(promptBody);
      }, recover);
      if ((data?.ok || liveTurn?.savedByDaemon) && window.__fwPendingThreadCreates?.has(replyThreadId)) {
        // The response was lost, but the daemon has the turn, so it has the thread too.
        newThread?.created();
      }
      if (data?.ok === false && data.aborted === true) return stoppedResult();
      if (!resp.ok || !data.ok) {
        const rawErr = data && data.error;
        const errMsg = (rawErr && typeof rawErr === "object")
          ? (rawErr.message || rawErr.code || JSON.stringify(rawErr))
          : (rawErr || ("HTTP " + resp.status));
        if (newThread && !newThreadSaveTried && window.__fwPendingThreadCreates.has(replyThreadId)) {
          // A refused prompt leaves no thread. Save the chat, so a reload keeps what was typed.
          await saveNewThread().catch(() => "");
        }
        if (ownsView()) {
          $("composerOutputMeta").textContent = "Live Prompter · Error";
          $("composerOutputBody").textContent = "Could not complete prompt: " + errMsg;
          showToast("Prompt failed: " + errMsg);
        }
        if (typeof pcAppendLog === "function") pcAppendLog("ERROR", "events", "Live prompt failed: " + errMsg);
        return { ok: false, error: errMsg };
      }

      if (sentAttachments.length && !submitOpts?.livePrompt) removeAttachments(sentAttachments);
      if (!data.ad_hoc && !data.detached) window.chatContext?.finish(activePromptId, data);
      if (data && data.ok && (data.ad_hoc || data.detached)) {
        const ahId = String(data.thread_id || (data.thread && data.thread.id) || "");
        if (!adhocDispatch && ahId) {
          window.__fwRegisterAdhocThread?.(data.thread || { id: ahId, prompt_preview: prompt, status: data.status }, clarifyOn);
          window.__fwShowDestination?.(ahId, "Open new thread \u00b7 " + prompt.slice(0, 48));
        }
        $("composerOutputMeta").textContent = "Ad-Hoc Thread · " + (data.thread?.status || data.status || "unknown");
        $("composerOutputBody").textContent = ahId
          ? ("Started separate Ad-Hoc thread (" + ahId + ").")
          : "Started separate Ad-Hoc thread.";
        showToast("Ad-Hoc thread created");
        return Object.assign({}, data, { ad_hoc: true, prompt_id: data.prompt_id || activePromptId });
      }

      const sec = data.latency_ms ? (data.latency_ms / 1000).toFixed(1) + "s" : "ok";
      if (project && data.provider) window.FW_PROJECTS_API?.resolved?.(project, data.provider);
      const metaParts = ["Live Prompter", window.fwChatExecution?.label(data) || data.model || data.provider || "local", sec];
      if (data.fallback_note) metaParts.push(data.fallback_note);
      if (ownsView()) $("composerOutputMeta").textContent = metaParts.join(" · ");
      const outBody = ownsView() && $("composerOutputBody");
      if (outBody) {
        const outParent = outBody.parentElement;
        if (outParent) {
          outParent.querySelectorAll(":scope > .fw-rag-trace-card").forEach((el) => el.remove());
          const inlineRag = data.rag_trace || data.rag || null;
          if (inlineRag && typeof window.fwCreateRagTraceCard === "function") {
            const card = window.fwCreateRagTraceCard(inlineRag, data.rag_context_preview || "");
            if (card) outParent.insertBefore(card, outBody);
          }
        }
        outBody.classList.add("fw-md");
        if (typeof window.fwRenderRichText === "function") {
          window.fwRenderRichText(outBody, data.reply || "(empty reply)");
        } else {
          outBody.textContent = data.reply || "(empty reply)";
        }
      }
      const replyId = replyThreadId || data.thread_id;
      const replyProjectId = project?.id || window.fwReplySettings.projectFor(replyId, routedProject ? { project: routedProject } : undefined)
        || window.fwReplySettings.projectFor(replyId, data);
      window.fwReplySettings.notify(replyId, replyProjectId, "Reply from " + (data.model || data.provider || "local") + " (" + sec + ")");

      if (fromOrbit) {
        const orbRecTxt = $("orbitPromptReceiptText");
        if (orbRecTxt) orbRecTxt.textContent = $("composerOutputMeta").textContent + " — " + $("composerOutputBody").textContent;
      }
      if (typeof pcAppendLog === "function") {
        pcAppendLog("REPLY", "events", (data.model || data.provider) + " (" + sec + "): " + (data.reply || "").slice(0, 240));
      }
      return Object.assign({}, data, { prompt_id: data.prompt_id || activePromptId, replyProjectId,
        routedFromAuto: promptPayload.provider === "auto" });
    } catch (err) {
      if (err?.name === "AbortError" && ac.signal.aborted) return stoppedResult();
      const msg = err && err.message ? err.message : "network_error";
      if (ownsView()) {
        $("composerOutputMeta").textContent = "Live Prompter · Offline";
        $("composerOutputBody").textContent = "Network error contacting /v1/prompt: " + msg;
        showToast("Delivery unknown. Check the thread before retrying.");
      }
      return { ok: false, networkError: true, error: msg };
    } finally {
      window.chatContext?.finish(activePromptId, {});
      if (activePromptAbort === ac) activePromptAbort = null;
      // Leave Stop showing when the thread on screen is running a different turn than the one that just ended.
      const viewedTurn = window.__fwWorkingTurn;
      if (sendBtn && ownsView() && (!viewedTurn || viewedTurn === liveTurn)) {
        sendBtn.classList.remove("is-stop");
        sendBtn.setAttribute("aria-label", "Send prompt");
        sendBtn.innerHTML = '<span class="fw-send-glyph" aria-hidden="true">&#8593;</span>';
        sendBtn.disabled = false;
      }
    }
  }

  /* ──────────────────────────────────────────────────────────
     FIRST-RUN EXPERIENCE-LEVEL ONBOARDING MODAL (PASS #4)
     ────────────────────────────────────────────────────────── */
  const THREAD_BUSY_RETRY_MS = 5000;
  // Keep the original serialized request (including thread, prompt ID and attachments).
  // Only a definite rejection before execution is safe to retry automatically.
  function inlinePromptBody(body) {
    return JSON.stringify({ ...JSON.parse(body), delegate_mode: "off" });
  }
  async function sendThreadPrompt(send, receipt, controller, confirmInline, recover) {
    const { signal } = controller;
    for (;;) {
      if (signal?.aborted) { const err = new Error("Aborted"); err.name = "AbortError"; throw err; }
      let resp, data;
      try {
        resp = await send();
        data = await resp.json();
      } catch (err) {
        // An interrupted POST or success body may already have executed. Only read back.
        if (signal?.aborted) throw signal.reason || err;
        if (recover && (!resp || resp.ok)) return recover(err);
        if (!resp) throw err;
        data = { ok: false, error: resp.ok ? "invalid_response" : ("HTTP " + resp.status) };
      }
      if (resp.status === 202 && data.ok && data.accepted && recover) {
        // The daemon has saved the prompt. The work card shows the turn from here.
        if (receipt?.classList?.contains("orch-send-state")) receipt.textContent = "Sent";
        return recover(null, data);
      }
      const code = data.error?.code ?? data.error;
      if (resp.status === 409 && code === "auto_delegate_requires_confirmation" && confirmInline) {
        await new Promise(resolve => {
          receipt.textContent = "Automatic delegation was blocked. Send in this chat without starting a worker? ";
          let settled = false;
          const finish = () => {
            if (settled) return;
            settled = true;
            signal.removeEventListener("abort", finish);
            receipt.textContent = signal.aborted ? "Stopped" : "Working\u2026";
            resolve();
          };
          signal.addEventListener("abort", finish, { once: true });
          for (const label of ["Confirm", "Cancel"]) {
            const button = document.createElement("button");
            button.type = "button";
            button.className = "mini-btn";
            button.textContent = label;
            button.addEventListener("click", () => {
              if (settled) return;
              if (label === "Cancel") controller.abort();
              else finish();
            }, { once: true });
            receipt.append(button);
          }
          if (signal.aborted) finish();
        });
        if (!signal.aborted) confirmInline();
        confirmInline = null;
        continue;
      }
      if (resp.status !== 409 || code !== "thread_prompt_already_running") {
        return { resp, data };
      }
      await new Promise(resolve => {
        receipt.textContent = "Previous turn still running — queued to send next. ";
        const resume = () => {
          if (timer && typeof clearTimeout === "function") clearTimeout(timer);
          signal.removeEventListener("abort", resume);
          receipt.textContent = "Working…";
          resolve();
        };
        const timer = setTimeout(resume, THREAD_BUSY_RETRY_MS);
        signal.addEventListener("abort", resume, { once: true });
        for (const [label, action] of [["Retry now", resume], ["Cancel", () => controller.abort()]]) {
          const button = document.createElement("button");
          button.type = "button";
          button.className = "mini-btn";
          button.textContent = label;
          button.addEventListener("click", action, { once: true });
          receipt.append(button);
        }
        if (signal.aborted) resume();
      });
    }
  }


  const onboardingDraft = {
    step: 1,
    mode: "simple",
    vibeAutoApprove: false,
    vibeClarify: false,
    vibeProvider: "Auto",
    proStreams: "4",
    proAgents: "auto",
    proHooks: true,
    proEnc: "keychain",
    proProviders: {},
    proEnv: createDefaultProEnv()
  };

