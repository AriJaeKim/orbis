// Model sources, provider status and projection of a selection into the composers.
const fwSheetCatalog = (() => {
  "use strict";
  function isProviderGroupEnabled(group) {
    try {
      const list = (typeof state !== "undefined" && Array.isArray(state.providers)) ? state.providers : [];
      if (!list.length) return true;
      const g = String(group || "").toLowerCase();
      const mapId = (id) => {
        const s = String(id || "").toLowerCase();
        if (s === "gemini" || s === "antigravity") return "gemini";
        if (s === "codex" || s === "openai") return "codex";
        if (s === "claude" || s === "anthropic") return "claude";
        if (s === "bonsai") return "bonsai";
        if (s === "local" || s === "qwen4") return "qwen4";
        if (s === "colab") return "colab";
        if (s === "ollama") return "ollama";
        return s;
      };
      const target = mapId(g);
      if (target === "qwen4") {
        const qRow = list.find((p) => mapId(p.id) === "qwen4");
        const cRow = list.find((p) => mapId(p.id) === "colab");
        if (qRow || cRow) return Boolean((qRow && qRow.enabledOnOverview !== false) || (cRow && cRow.enabledOnOverview !== false));
        return true;
      }
      const match = list.find((p) => mapId(p.id) === target || String(p.name || "").toLowerCase() === g);
      if (match) return match.enabledOnOverview !== false;
    } catch (_) {}
    return true;
  }

  function getCatalog() {
    const base = (window.FW_T3_MODEL_CATALOG || []).filter((m) =>
      !/^(codex api key|codex_api|codex_2)/i.test(m.provider || ""));
    for (const [provider, id] of window.fwHarnessTargets || []) {
      base.push({id, label:id, provider, provider_group:provider, efforts:["auto"], badge:"CLI"});
    }
    for (const [name, profile] of window.fwCodexApiProfiles || []) {
      for (const id of profile.models) {
        if (id === "Auto") continue;
        const source = window.FW_T3_MODEL_CATALOG?.find(m => m.provider === name && m.id === id)
          || base.find((m) => m.provider === "Codex" && m.id === id);
        base.push({ ...source, id, label: source?.label || id, provider: name, provider_group: name,
          efforts: source?.efforts || ["auto"], favorite: false, badge: "API key" });
      }
    }
    const seen = new Set(base.map((m) => (m.provider_group || m.provider || "") + "::" + m.id));
    // Ensure Local Qwen4 and Colab Qwen4 appear under separate Local and Colab providers
    [
      { id: "qwen4-35b-abliterated-ud-iq4_xs", provider: "Local", provider_group: "Local",
        label: "Qwen4 35B Abliterated (Local :8096)", favorite: true, efforts: ["auto"], default_effort: "auto", badge: "Local" },
      { id: "qwen4-35b-abliterated-ud-iq2-xs", provider: "Colab", provider_group: "Colab",
        label: "Qwen4 35B Abliterated (Colab T4)", favorite: true, efforts: ["auto"], default_effort: "auto", badge: "Colab T4" },
      { id: "qwen4-35b-abliterated-ud-iq4-xs", provider: "Colab", provider_group: "Colab",
        label: "Qwen4 35B Abliterated (Colab L4)", favorite: true, efforts: ["auto"], default_effort: "auto", badge: "Colab L4" }
    ].forEach((entry) => {
      const k = entry.provider_group + "::" + entry.id;
      if (!seen.has(k)) {
        base.push(entry);
        seen.add(k);
      }
    });
    // Include custom providers & models added in Settings -> Providers
    try {
      const provs = (typeof state !== "undefined" && Array.isArray(state.providers)) ? state.providers : [];
      provs.forEach((p) => {
        if (!p || p.enabledOnOverview === false) return;
        const pModels = Array.isArray(p.models) ? p.models : [];
        if (p.custom && pModels.length) {
          const grp = String(p.name || p.id || "Custom");
          pModels.forEach((mid) => {
            const idStr = String(mid || "").trim();
            if (!idStr) return;
            const k = grp + "::" + idStr;
            if (!seen.has(k)) {
              base.push({
                id: idStr,
                provider: grp,
                provider_group: grp,
                label: idStr,
                favorite: false,
                efforts: ["auto"],
                default_effort: "auto",
                badge: "Custom"
              });
              seen.add(k);
            }
          });
        }
      });
    } catch (_) {}
    return base.filter((m) => m && typeof m.id === "string" && m.id && typeof m.provider === "string"
      && m.provider && isProviderGroupEnabled(m.provider_group || m.provider));
  }

  function fmtEff(raw) {
    return typeof window.fwFormatEffortLabel === "function"
      ? window.fwFormatEffortLabel(raw)
      : (raw ? String(raw).charAt(0).toUpperCase() + String(raw).slice(1) : "Auto");
  }

  function getLiveStatusForGroup(group, defaultBadge) {
    try {
      const ld = window.liveData || null;
      const svcs = ld && ld.services ? ld.services : {};
      if (group === "Bonsai") {
        return svcs.bonsai && svcs.bonsai.up
          ? { text: "$0 local", cls: "is-local" }
          : { text: "Offline :8089", cls: "is-warn" };
      }
      if (group === "Local") {
        return svcs.qwen4_local && svcs.qwen4_local.up
          ? { text: "Live :8096", cls: "is-local" }
          : { text: "Offline :8096", cls: "is-warn" };
      }
      if (group === "Colab") {
        const clb = ld && ld.providers ? ld.providers.colab : null;
        if (clb && Number(clb.active_runtimes) > 0) return { text: "Live GPU", cls: "is-local" };
        return { text: defaultBadge || "Colab", cls: "" };
      }
      const provs = ld && ld.providers ? ld.providers : null;
      if (provs) {
        const key = group === "Gemini" ? "gemini" : (group === "Codex" ? "codex" : (group === "Claude" ? "claude" : ""));
        const row = key && provs[key] ? provs[key] : null;
        if (row && (row.exhausted || row.status === "exhausted" || Number(row.weekly_pct) >= 100 || Number(row.session_pct) >= 100)) {
          return { text: "Waiting reset", cls: "is-warn" };
        }
      }
    } catch (_) {}
    return { text: defaultBadge || "Live", cls: "" };
  }

  function syncOrchTargetFromSheet(selProvider, selModel, selEffort, selAccess) {
    const oFam = document.getElementById("orchTargetFamily");
    const oMod = document.getElementById("orchTargetModel");
    const oEff = document.getElementById("orchTargetEffortSel");
    const oAcc = document.getElementById("orchTargetAccess");
    const oLbl = document.getElementById("orchTargetLabel");
    const oEffBadge = document.getElementById("orchTargetEffort");
    if (oFam && Array.from(oFam.options).some((o) => o.value === selProvider)) {
      oFam.value = selProvider;
      oFam.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (oMod) {
      if (selModel && !Array.from(oMod.options).some((o) => o.value === selModel)) {
        oMod.appendChild(new Option(selModel, selModel));
      }
      oMod.value = selModel || "Auto";
      oMod.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (oEff) {
      const ev = selEffort || "Auto";
      if (!Array.from(oEff.options).some((o) => o.value === ev)) {
        oEff.appendChild(new Option(ev, ev));
      }
      oEff.value = ev;
      oEff.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (oAcc && selAccess) {
      const m = Array.from(oAcc.options).find((o) => o.value.toLowerCase().includes(selAccess.toLowerCase()));
      if (m) { oAcc.value = m.value; oAcc.dispatchEvent(new Event("change", { bubbles: true })); }
    }
    if (oLbl) {
      const disp = (window.MODEL_DISPLAY_LABELS && window.MODEL_DISPLAY_LABELS[selModel]) || (selModel && selModel !== "Auto" ? selModel : selProvider || "Auto");
      oLbl.textContent = disp;
    }
    if (oEffBadge) {
      const showEff = selEffort && selEffort !== "Auto";
      oEffBadge.textContent = selEffort || "Auto";
      oEffBadge.style.display = showEff ? "" : "none";
    }
    const orbFam = document.getElementById("orbitFamily");
    const orbMod = document.getElementById("orbitModel");
    const orbEff = document.getElementById("orbitEffort");
    const orbLbl = document.getElementById("orbitModelSheetLabel");
    if (orbFam && Array.from(orbFam.options).some((o) => o.value === selProvider)) {
      orbFam.value = selProvider;
      orbFam.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (orbMod) {
      if (selModel && !Array.from(orbMod.options).some((o) => o.value === selModel)) {
        orbMod.appendChild(new Option(selModel, selModel));
      }
      orbMod.value = selModel || "Auto";
      orbMod.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (orbEff) {
      const ev = selEffort || "Auto";
      if (!Array.from(orbEff.options).some((o) => o.value === ev)) {
        orbEff.appendChild(new Option(ev, ev));
      }
      orbEff.value = ev;
      orbEff.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (orbLbl) {
      const disp = (window.MODEL_DISPLAY_LABELS && window.MODEL_DISPLAY_LABELS[selModel]) || (selModel && selModel !== "Auto" ? selModel : selProvider || "Auto");
      orbLbl.textContent = selEffort && selEffort !== "Auto" && disp !== "Auto" ? (disp + " · " + selEffort) : disp;
    }
  }
  return { getCatalog, fmtEff, getLiveStatusForGroup, syncOrchTargetFromSheet };
})();
