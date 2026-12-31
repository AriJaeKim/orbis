(function () {
  "use strict";

  // 1. Unified Clarify pill with embedded Comprehensive / Quick mode badge when Clarify is ON
  function depthShortLabel() {
    const st = window.FW_CLARIFY_DEPTH ? window.FW_CLARIFY_DEPTH.get() : { mode: "comprehensive", count: 5 };
    if (st.mode === "quick") return "Quick";
    if (st.mode === "custom") return "Custom · " + (st.count || 5);
    return "Comprehensive";
  }

  function ensureInlineDepthBadge(btn) {
    if (!btn) return null;
    let badge = btn.querySelector("[data-clarify-depth-chip]");
    if (!badge) {
      badge = document.createElement("span");
      badge.className = "fw-clarify-mode-badge";
      badge.setAttribute("data-clarify-depth-chip", "1");
      badge.setAttribute("role", "button");
      badge.setAttribute("tabindex", "0");
      badge.title = "Switch between Comprehensive and Quick clarifying questions";
      btn.appendChild(badge);
    }
    return badge;
  }

  function syncClarifyPills() {
    const label = depthShortLabel();
    const compBtn = document.getElementById("composerClarifyToggle");
    if (compBtn) {
      const on = compBtn.getAttribute("aria-checked") === "true";
      const stEl = document.getElementById("composerClarifyState");
      if (stEl) stEl.style.display = on ? "none" : "";
      const badge = ensureInlineDepthBadge(compBtn);
      if (badge) {
        badge.textContent = label + " ⇄";
        badge.hidden = !on;
      }
    }
    const orchBtn = document.getElementById("orchClarify");
    if (orchBtn) {
      const on = orchBtn.getAttribute("aria-checked") === "true";
      let textNode = null;
      for (const n of Array.from(orchBtn.childNodes)) {
        if (n.nodeType === Node.TEXT_NODE) { textNode = n; break; }
      }
      if (!textNode) {
        textNode = document.createTextNode("");
        orchBtn.prepend(textNode);
      }
      textNode.nodeValue = on ? "Clarify " : "Clarify: OFF";
      const badge = ensureInlineDepthBadge(orchBtn);
      if (badge) {
        badge.textContent = label + " ⇄";
        badge.hidden = !on;
      }
    }
    const note = document.querySelector("#composerClarifyNote span:last-child");
    if (note && window.FW_CLARIFY_DEPTH) {
      const d = window.FW_CLARIFY_DEPTH.get();
      if (d.mode === "quick") note.textContent = "Clarify Quick: will ask 2–3 quick questions before executing";
      else if (d.mode === "custom") note.textContent = "Clarify Custom: will ask " + d.count + " questions before executing";
      else note.textContent = "Clarify Comprehensive: will ask all needed questions until clear";
    }
  }

  function toggleClarifyDepth() {
    if (!window.FW_CLARIFY_DEPTH) return;
    const cur = window.FW_CLARIFY_DEPTH.get();
    const next = cur.mode === "quick" ? "comprehensive" : "quick";
    window.FW_CLARIFY_DEPTH.set(next, cur.count);
    syncClarifyPills();
    if (typeof window.showToast === "function") {
      window.showToast("Clarify mode: " + (next === "quick" ? "Quick (2–3 Qs)" : "Comprehensive"));
    }
  }

  document.addEventListener("click", (e) => {
    const chip = e.target && e.target.closest ? e.target.closest("[data-clarify-depth-chip]") : null;
    if (!chip) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    toggleClarifyDepth();
  }, true);

  document.addEventListener("keydown", (e) => {
    const chip = e.target && e.target.closest ? e.target.closest("[data-clarify-depth-chip]") : null;
    if (!chip) return;
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      e.stopImmediatePropagation();
      toggleClarifyDepth();
    }
  }, true);

  let syncingClarifyPills = false;
  let clarifyPillsRaf = 0;
  function scheduleSyncClarifyPills() {
    if (syncingClarifyPills || clarifyPillsRaf) return;
    clarifyPillsRaf = requestAnimationFrame(() => {
      clarifyPillsRaf = 0;
      if (syncingClarifyPills) return;
      syncingClarifyPills = true;
      try { syncClarifyPills(); } finally { syncingClarifyPills = false; }
    });
  }
  ["composerClarifyToggle", "orchClarify"].forEach((id) => {
    const el = document.getElementById(id);
    if (!el) return;
    new MutationObserver(scheduleSyncClarifyPills).observe(el, {
      attributes: true,
      attributeFilter: ["aria-checked"],
      childList: true
    });
  });
  scheduleSyncClarifyPills();
  setTimeout(scheduleSyncClarifyPills, 500);

  // 2. Overview Prompter Suggest toggle (default OFF)
  const compSuggestBtn = document.getElementById("composerSuggestBtn");
  const goalStarters = document.getElementById("goalStarters");
  if (compSuggestBtn && goalStarters) {
    const initShow = localStorage.getItem("fw_suggest_open_v1") === "1";
    goalStarters.hidden = !initShow;
    compSuggestBtn.setAttribute("aria-expanded", String(initShow));
    compSuggestBtn.classList.toggle("is-active", initShow);
    compSuggestBtn.textContent = "Suggest: " + (initShow ? "ON" : "OFF");
    compSuggestBtn.addEventListener("click", () => {
      const show = goalStarters.hidden;
      try { localStorage.setItem("fw_suggest_open_v1", show ? "1" : "0"); } catch (_) {}
      goalStarters.hidden = !show;
      compSuggestBtn.setAttribute("aria-expanded", String(show));
      compSuggestBtn.classList.toggle("is-active", show);
      compSuggestBtn.textContent = "Suggest: " + (show ? "ON" : "OFF");
    });
    goalStarters.addEventListener("click", (e) => {
      if (e.target && e.target.closest && e.target.closest("[data-goal-starter]")) {
        goalStarters.hidden = true;
        compSuggestBtn.setAttribute("aria-expanded", "false");
        compSuggestBtn.classList.remove("is-active");
      }
    });
  }

  // 3. Attachments handled by fwSafeAttachMenuScript

  // 4. Real Web Speech API Mic in BOTH Full-Page Chat (#orchVoiceBtn) and Overview (#composerVoiceBtn)
  const SpeechRec = window.SpeechRecognition || window.webkitSpeechRecognition || null;
  let activeRec = null;
  let activeMicBtn = null;
  let activeTargetInput = null;
  let baseDraftText = "";

  function setMicVisual(listening) {
    ["composerVoiceBtn", "orchVoiceBtn"].forEach((id) => {
      const b = document.getElementById(id);
      if (!b) return;
      const isThis = listening && (!activeMicBtn || activeMicBtn === b);
      b.classList.toggle("is-listening", isThis);
      b.setAttribute("aria-pressed", String(isThis));
    });
    const lbl = document.getElementById("voiceBtnLabel");
    if (lbl) lbl.textContent = listening ? "Listening…" : "Voice";
  }

  function stopRealMic() {
    if (activeRec) {
      try { activeRec.stop(); } catch (_) {}
      activeRec = null;
    }
    activeMicBtn = null;
    setMicVisual(false);
  }

  function toggleRealMic(btn) {
    if (activeRec) {
      stopRealMic();
      if (typeof window.showToast === "function") window.showToast("Voice input stopped");
      return;
    }
    if (!SpeechRec) {
      if (typeof window.showToast === "function") {
        window.showToast("Voice dictation isn't supported in this browser — use keyboard mic or Chrome");
      }
      return;
    }
    const orchDlg = document.getElementById("orchPageOverlay");
    const orchPageEl = document.getElementById("orchPage");
    const inFullChat = !!(orchDlg && orchDlg.open) || !!(orchPageEl && orchPageEl.classList.contains("is-docked-main") && btn && btn.id === "orchVoiceBtn") || (btn && btn.id === "orchVoiceBtn");
    activeTargetInput = inFullChat
      ? (document.getElementById("orchDraft") || document.getElementById("composerTextarea"))
      : (document.getElementById("composerTextarea") || document.getElementById("orchDraft"));
    if (!activeTargetInput) return;

    baseDraftText = activeTargetInput.value || "";
    const sep = baseDraftText && !/\s$/.test(baseDraftText) ? " " : "";
    activeMicBtn = btn;

    try {
      const rec = new SpeechRec();
      rec.continuous = false;
      rec.interimResults = true;
      rec.lang = navigator.language || "en-US";
      let finalChunk = "";

      rec.onstart = () => {
        setMicVisual(true);
        if (typeof window.showToast === "function") window.showToast("Listening… tap mic to stop");
      };
      rec.onresult = (ev) => {
        let interim = "";
        for (let i = ev.resultIndex; i < ev.results.length; i++) {
          const piece = ev.results[i][0]?.transcript || "";
          if (ev.results[i].isFinal) finalChunk += piece;
          else interim += piece;
        }
        const combined = (finalChunk + interim).trim();
        if (activeTargetInput && combined) {
          activeTargetInput.value = baseDraftText + sep + combined;
          activeTargetInput.dispatchEvent(new Event("input", { bubbles: true }));
        }
      };
      rec.onerror = (ev) => {
        const err = ev && ev.error ? String(ev.error) : "error";
        if (err !== "aborted" && typeof window.showToast === "function") {
          const msg = err === "not-allowed"
            ? "Microphone permission blocked — allow mic for this site"
            : ("Mic error: " + err);
          window.showToast(msg);
        }
        stopRealMic();
      };
      rec.onend = () => {
        activeRec = null;
        activeMicBtn = null;
        setMicVisual(false);
      };
      activeRec = rec;
      rec.start();
    } catch (err) {
      stopRealMic();
      if (typeof window.showToast === "function") {
        window.showToast("Could not start microphone: " + (err && err.message ? err.message : "blocked"));
      }
    }
  }

  document.addEventListener("click", (e) => {
    const micBtn = e.target && e.target.closest ? e.target.closest("#composerVoiceBtn, #orchVoiceBtn") : null;
    if (!micBtn) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    toggleRealMic(micBtn);
  }, true);
})();
