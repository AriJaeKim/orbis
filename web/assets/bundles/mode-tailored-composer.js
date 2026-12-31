
(() => {
  "use strict";
  const COPY = {
    default: {
      overviewPh: "What's your goal? Describe the outcome you want in plain English…",
      orchPh: "What's your goal? Describe what 'done' looks like…",
      tag: "Plain-English",
      focus: "outcome questions"
    },
    vibe: {
      overviewPh: "Describe the vibe, look & feel, or user flow you want to build…",
      orchPh: "Describe the look, feel, or flow you want…",
      tag: "Vibe",
      focus: "look-and-feel & flow questions"
    },
    power: {
      overviewPh: "Specify architecture, contracts, edge cases, or verification targets…",
      orchPh: "Specify architecture, contracts, or edge cases…",
      tag: "Power",
      focus: "architecture, contract & edge-case questions"
    }
  };

  function resolveModeBucket() {
    const m = (document.documentElement.getAttribute("data-mode") || "default").toLowerCase();
    if (m === "vibe") return COPY.vibe;
    if (m === "engineer" || m === "complex" || m === "power") return COPY.power;
    return COPY.default;
  }

  function syncModeComposerCopy() {
    const cfg = resolveModeBucket();
    const ovTa = document.getElementById("composerTextarea");
    if (ovTa) ovTa.placeholder = cfg.overviewPh;
    const orchTa = document.getElementById("orchDraft");
    if (orchTa) orchTa.placeholder = cfg.orchPh;
    const note = document.querySelector("#composerClarifyNote span:last-child");
    if (note) {
      const d = window.FW_CLARIFY_DEPTH && typeof window.FW_CLARIFY_DEPTH.get === "function"
        ? window.FW_CLARIFY_DEPTH.get()
        : { mode: "comprehensive", count: 5 };
      if (d.mode === "quick") {
        note.textContent = "Clarify Quick · " + cfg.tag + ": will ask 2–3 " + cfg.focus + " before executing";
      } else if (d.mode === "custom") {
        note.textContent = "Clarify Custom · " + cfg.tag + ": will ask " + d.count + " " + cfg.focus + " before executing";
      } else {
        note.textContent = "Clarify Comprehensive · " + cfg.tag + ": will ask all needed " + cfg.focus + " until clear";
      }
    }
  }

  let modeCopyRaf = 0;
  function scheduleSyncModeComposerCopy() {
    if (modeCopyRaf) return;
    modeCopyRaf = requestAnimationFrame(() => {
      modeCopyRaf = 0;
      syncModeComposerCopy();
    });
  }
  new MutationObserver(scheduleSyncModeComposerCopy).observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-mode"]
  });
  document.addEventListener("click", (ev) => {
    if (ev.target && ev.target.closest && ev.target.closest("[data-clarify-depth-chip], #composerClarifyToggle, #orchClarify, [data-mode-btn]")) {
      window.setTimeout(syncModeComposerCopy, 20);
    }
  }, true);
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", syncModeComposerCopy, { once: true });
  } else {
    syncModeComposerCopy();
  }
  window.setTimeout(syncModeComposerCopy, 150);
})();
