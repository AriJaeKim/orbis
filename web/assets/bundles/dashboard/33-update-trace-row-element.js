    function updateTraceRowElement(det, ev) {
      if (!det || !ev) return det;
      const kind = String(ev.kind || "status").toLowerCase();
      const status = String(ev.status || "ok").toLowerCase();
      const title = String(ev.title || ev.kind || "Step").trim();
      const detail = ev.detail == null ? "" : String(ev.detail);
      det.dataset.kind = kind;
      det.dataset.status = status;
      det.classList.toggle("is-running", status === "running");
      det.classList.toggle("is-error", status === "error" || kind === "error");

      const meta = getTraceIconMeta(ev);
      const iconEl = det.querySelector(".fw-trace-icon");
      if (iconEl) {
        iconEl.className = "fw-trace-icon " + meta.cls;
        iconEl.innerHTML = meta.svg;
      }
      const titleEl = det.querySelector(".fw-trace-title");
      if (titleEl) {
        titleEl.textContent = ev.preview ? title + " · " + ev.preview : title;
        if (ev.preview || ev.childThreadId) {
          titleEl.style.whiteSpace = "normal";
          titleEl.style.overflowWrap = "anywhere";
        }
      }

      const badgeEl = det.querySelector(".fw-trace-badge");
      if (badgeEl) {
        badgeEl.hidden = status === "ok" || status === "done";
        badgeEl.textContent = status;
        badgeEl.className = "fw-trace-badge mono is-" + status;
      }

      const detailEl = det.querySelector(".fw-trace-row-detail");
      if (detailEl) {
        detailEl.textContent = detail.trim() ? detail : "No additional detail.";
        detailEl.classList.toggle("is-muted", !detail.trim());
      }
      return det;
    }

    const TRACE_COPY_FEEDBACK_MS = 1600;
    function fwCopyTextToClipboard(text, btn, idleLabel) {
      const payload = String(text || "");
      const markCopied = () => {
        if (btn) {
          btn.textContent = "Copied";
          window.setTimeout(() => { btn.textContent = idleLabel || "Copy"; }, TRACE_COPY_FEEDBACK_MS);
        }
      };
      if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
        navigator.clipboard.writeText(payload).then(markCopied).catch(() => {
          try {
            const ta = document.createElement("textarea");
            ta.value = payload;
            ta.setAttribute("readonly", "");
            ta.style.position = "fixed";
            ta.style.opacity = "0";
            document.body.appendChild(ta);
            ta.select();
            document.execCommand("copy");
            ta.remove();
            markCopied();
          } catch (_) {}
        });
        return;
      }
      try {
        const ta = document.createElement("textarea");
        ta.value = payload;
        ta.setAttribute("readonly", "");
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        document.execCommand("copy");
        ta.remove();
        markCopied();
      } catch (_) {}
    }
    window.fwCopyTextToClipboard = fwCopyTextToClipboard;

    const boundEngCopyBtns = typeof WeakSet === "function" ? new WeakSet() : null;
    function createEngCopyButton(label, ariaLabel, getTextFn) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "fw-eng-copy-btn";
      btn.textContent = label;
      btn.setAttribute("aria-label", ariaLabel);
      if (boundEngCopyBtns) boundEngCopyBtns.add(btn);
      btn.addEventListener("click", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        const text = typeof getTextFn === "function" ? getTextFn() : "";
        fwCopyTextToClipboard(text, btn, label);
      });
      return btn;
    }

    if (!window.__fwEngCopyDelegated) {
      window.__fwEngCopyDelegated = true;
      document.addEventListener("click", (ev) => {
        const btn = ev.target && ev.target.closest ? ev.target.closest(".fw-eng-copy-btn, .fw-rag-trace-copy") : null;
        if (!btn) return;
        if (boundEngCopyBtns && boundEngCopyBtns.has(btn)) return;
        ev.preventDefault();
        ev.stopPropagation();
        const row = btn.closest(".fw-trace-row");
        if (row) {
          fwCopyTextToClipboard(formatTraceRowForCopy(row), btn, btn.textContent || "Copy");
          return;
        }
        const scope = btn.closest(".fw-reply-subblock, .fw-reply-activity, .fw-rag-trace-card, .fw-work-card, .fw-working-bubble, .fw-gem-activity-card, #promptConsoleThinking");
        if (scope) {
          const clone = scope.cloneNode(true);
          clone.querySelectorAll(".fw-eng-copy-btn, .fw-rag-trace-copy").forEach((n) => n.remove());
          fwCopyTextToClipboard((clone.innerText || clone.textContent || "").trim(), btn, btn.textContent || "Copy");
        }
      });
    }

    function formatTraceRowForCopy(det) {
      if (!det) return "";
      const kind = det.dataset.kind || "step";
      const status = det.dataset.status || "ok";
      const title = (det.querySelector(".fw-trace-title") || {}).textContent || "";
      const detail = (det.querySelector(".fw-trace-row-detail") || {}).textContent || "";
      const header = "[" + kind + " | " + status + "] " + title.trim();
      return detail && detail !== "No additional detail." ? (header + "\n" + detail) : header;
    }

    function buildTraceRowElement(ev) {
      const det = document.createElement("details");
      det.className = "fw-trace-row";

      const sum = document.createElement("summary");
      sum.className = "fw-trace-row-sum";

      const left = document.createElement("span");
      left.className = "fw-trace-row-left";
      const icon = document.createElement("span");
      icon.className = "fw-trace-icon";
      const title = document.createElement("span");
      title.className = "fw-trace-title";
      left.append(icon, title);

      const right = document.createElement("span");
      right.className = "fw-trace-row-right";
      const badge = document.createElement("span");
      badge.className = "fw-trace-badge mono";
      badge.hidden = true;
      const copyBtn = createEngCopyButton("Copy", "Copy trace step", () => formatTraceRowForCopy(det));
      const chev = document.createElement("span");
      chev.className = "fw-trace-chev";
      chev.setAttribute("aria-hidden", "true");
      chev.textContent = "⌄";
      right.append(badge, copyBtn, chev);

      sum.append(left, right);

      const body = document.createElement("div");
      body.className = "fw-trace-row-detail mono";

      det.append(sum, body);
      if (ev.childThreadId) {
        const link = document.createElement("button");
        link.type = "button";
        link.className = "orch-starter-chip";
        link.textContent = "Open child thread →";
        link.addEventListener("click", () => window.__fwLoadChatThread("t3:" + ev.childThreadId));
        det.appendChild(link);
      }
      return updateTraceRowElement(det, ev);
    }

    function createReplyActivityDetails(snap, meta) {
      if (!snap && !(meta && (meta.thinking || meta.reasoning))) return null;
      const s = snap || {};
      const finalElapsed = s.transcript ? "" : (meta && Number.isFinite(Number(meta.latency_ms)) && Number(meta.latency_ms) > 0)
        ? (Number(meta.latency_ms) < 10000 ? (Number(meta.latency_ms) / 1000).toFixed(1) + "s" : fmtTraceDuration(Number(meta.latency_ms)))
        : (s.elapsedText || fmtTraceDuration(s.startedAt ? Date.now() - s.startedAt : 0));
      const provModel = meta && (meta.provider || meta.model)
        ? [meta.provider, meta.model].filter(Boolean).join(" · ")
        : (s.modelChip || "");

      const traceEvents = Array.isArray(s.traceEvents)
        ? s.traceEvents.map((ev) => s.transcript ? ev : Object.assign({}, ev, {
            status: ev.kind === "error" ? "error" : ev.status === "running" ? (ev.ambiguous ? "unknown" : "ok") : ev.status
          }))
        : [];

      const tasks = Array.isArray(s.tasks) && s.tasks.length
        ? s.tasks.map(t => t.background ? t : {
            ...t, detail: t.label.startsWith("Model execution (") ? "" : t.detail,
            status: ["failed", "error"].includes(t.status) ? "failed" : "done"
          })
        : s.transcript ? [] : [{ label: "Prompt routed & completed", detail: provModel || s.routeChip || "", status: "done" }];

      const thinkingLines = fwApplyRouteToTelemetryLines(
        Array.isArray(s.thinkingLines) ? s.thinkingLines.slice() : [],
        meta && (meta.provider || meta.model) ? fwResolvedRouteLabel(meta.provider, meta.model, !!s.routedFromAuto) : ""
      );
      const extraThink = meta && (meta.thinking || meta.reasoning);
      if (extraThink && !thinkingLines.some((line) => line.includes(String(extraThink).slice(0, 48)))) {
        thinkingLines.unshift(String(extraThink).trim());
      }

      const details = document.createElement("details");
      details.className = "fw-reply-activity";

      const summary = document.createElement("summary");
      summary.className = "fw-reply-activity-sum";

      const sumLeft = document.createElement("span");
      sumLeft.className = "fw-reply-activity-left";
      const okDot = document.createElement("span");
      const tone = traceEvents.some(ev => ev.status === "error") ? "failed"
        : traceEvents.some(ev => ev.status === "running") ? "active" : "done";
      okDot.className = "fw-task-dot is-" + tone;
      okDot.setAttribute("aria-hidden", "true");
      okDot.textContent = tone === "failed" ? "!" : tone === "active" ? "" : "✓";
      okDot.hidden = s.transcript && traceEvents.some(ev => !["done", "ok", "error", "running"].includes(ev.status));
      const sumTitle = document.createElement("span");
      sumTitle.textContent = traceEvents.length ? "Execution trace & tasks" : "Thinking & tasks";
      sumLeft.append(okDot, sumTitle);

      const sumRight = document.createElement("span");
      sumRight.className = "fw-reply-activity-right";
      if (provModel) {
        const modPill = document.createElement("span");
        modPill.className = "fw-work-chip is-accent";
        modPill.textContent = provModel;
        sumRight.appendChild(modPill);
      }
      const countNum = traceEvents.length || tasks.length;
      const stepPill = document.createElement("span");
      stepPill.className = "fw-work-chip";
      stepPill.textContent = traceEvents.length
        ? (countNum + " " + (countNum === 1 ? "event" : "events"))
        : (countNum + " " + (countNum === 1 ? "step" : "steps"));
      const timePill = document.createElement("span");
      timePill.className = "fw-work-chip mono";
      timePill.textContent = finalElapsed;
      const formatTraceEventsText = () => traceEvents.map((ev) => {
        const k = String(ev.kind || "step").toLowerCase();
        const st = String(ev.status || "ok").toLowerCase();
        const t = String(ev.title || ev.kind || "Step").trim();
        const d = ev.detail == null ? "" : String(ev.detail).trim();
        return d ? ("[" + k + " | " + st + "] " + t + "\n" + d) : ("[" + k + " | " + st + "] " + t);
      }).join("\n\n");
      const formatTasksText = () => tasks.map((tk) => (
        "[" + (tk.status || "done") + "] " + tk.label + (tk.detail ? (" — " + tk.detail) : "")
      )).join("\n");
      const formatAllActivityText = () => {
        const parts = [];
        if (provModel || finalElapsed) parts.push("Run: " + [provModel, finalElapsed].filter(Boolean).join(" · "));
        if (traceEvents.length) parts.push("## Execution Trace\n" + formatTraceEventsText());
        if (thinkingLines.length) parts.push("## Thinking & Telemetry\n" + thinkingLines.join("\n"));
        if (tasks.length) parts.push("## Tasks & Tools\n" + formatTasksText());
        return parts.join("\n\n");
      };
      const copyAllBtn = createEngCopyButton("Copy All", "Copy full execution trace, thinking, and tool calls", formatAllActivityText);
      sumRight.append(stepPill, ...(finalElapsed ? [timePill] : []), copyAllBtn);

      summary.append(sumLeft, sumRight);
      details.appendChild(summary);

      const body = document.createElement("div");
      body.className = "fw-reply-activity-body";

      if (traceEvents.length) {
        const trBlock = document.createElement("div");
        trBlock.className = "fw-reply-subblock";
        const trRow = document.createElement("div");
        trRow.className = "fw-reply-sublabel-row";
        const trLbl = document.createElement("div");
        trLbl.className = "fw-reply-sublabel";
        trLbl.textContent = "Execution Trace";
        trRow.append(trLbl, createEngCopyButton("Copy", "Copy execution trace", formatTraceEventsText));
        const trFeed = document.createElement("div");
        trFeed.className = "fw-trace-feed";
        traceEvents.forEach((ev) => {
          const step = buildTraceRowElement(ev);
          if (s.transcript) step.dataset.traceId = ev.id;
          trFeed.appendChild(step);
        });
        trBlock.append(trRow, trFeed);
        body.appendChild(trBlock);
      }

      if (thinkingLines.length) {
        const thBlock = document.createElement("div");
        thBlock.className = "fw-reply-subblock";
        const thRow = document.createElement("div");
        thRow.className = "fw-reply-sublabel-row";
        const thLbl = document.createElement("div");
        thLbl.className = "fw-reply-sublabel";
        thLbl.textContent = "Thinking & Telemetry";
        thRow.append(thLbl, createEngCopyButton("Copy", "Copy thinking and telemetry", () => thinkingLines.join("\n")));
        const thPre = document.createElement("div");
        thPre.className = "fw-work-thinking-body";
        thPre.textContent = thinkingLines.join("\n");
        thBlock.append(thRow, thPre);
        body.appendChild(thBlock);
      }

      const tkBlock = document.createElement("div");
      tkBlock.className = "fw-reply-subblock";
      const tkRow = document.createElement("div");
      tkRow.className = "fw-reply-sublabel-row";
      const tkLbl = document.createElement("div");
      tkLbl.className = "fw-reply-sublabel";
      tkLbl.textContent = "Tasks & Tools";
      tkRow.append(tkLbl, createEngCopyButton("Copy", "Copy tasks and tools", formatTasksText));
      const tkList = document.createElement("div");
      tkList.className = "fw-work-tasks-list";
      tasks.forEach((tk) => {
        const row = document.createElement("div");
        row.className = "fw-task-row";
        const dot = document.createElement("span");
        dot.className = "fw-task-dot is-" + tk.status;
        dot.setAttribute("aria-hidden", "true");
        dot.textContent = tk.status === "failed" ? "!" : tk.status === "active" ? "" : "✓";
        const lbl = document.createElement("span");
        lbl.className = "fw-task-label";
        lbl.textContent = tk.label;
        row.append(dot, lbl);
        if (tk.detail) {
          const det = document.createElement("span");
          det.className = "fw-task-detail mono";
          det.textContent = tk.detail;
          row.appendChild(det);
        }
        tkList.appendChild(row);
      });
      tkBlock.append(tkRow, tkList);
      if (tasks.length) body.appendChild(tkBlock);

      details.appendChild(body);
      return details;
    }

