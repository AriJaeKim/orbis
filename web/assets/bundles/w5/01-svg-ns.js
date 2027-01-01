/* Inlined: wave5-visualizers-pro.js (window.FW_VISUALIZERS_PRO) */
// Fleet Watch Wave 5 Visualizers Pro
// Self-contained, zero-dependency browser module exporting window.FW_VISUALIZERS_PRO.
// Provides:
//   1. mountAbstractPulse(container, getTelemetry)
//   2. attachObsidianPanZoom(svgOrWrapEl, viewportGroupEl)
//   3. mountRagDirectory(container, ragData)
(() => {
  "use strict";

  const SVG_NS = "http://www.w3.org/2000/svg";
  const STYLE_ID = "fw-visualizers-pro-styles";

  const el = (tag, className, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
    ? window.fwElClassText(tag, className, text)
    : Object.assign(document.createElement(tag), className ? { className } : null, text != null ? { textContent: String(text) } : null);

  function svgEl(tag, attrs) {
    const node = document.createElementNS(SVG_NS, tag);
    if (attrs) {
      const entries = Object.entries(attrs);
      for (let i = 0; i < entries.length; i += 1) {
        node.setAttribute(entries[i][0], String(entries[i][1]));
      }
    }
    return node;
  }

  function finiteNumber(value) {
    if (typeof value === "number" && Number.isFinite(value)) return value;
    return null;
  }

  function nonNegativeNumber(value) {
    const n = finiteNumber(value);
    return n !== null && n >= 0 ? n : null;
  }

  function clamp(value, min, max) {
    return value < min ? min : value > max ? max : value;
  }

  function lerp(a, b, t) {
    return a + (b - a) * t;
  }

  function formatCount(value) {
    const n = nonNegativeNumber(value);
    if (n === null) return "\u2014";
    return n.toLocaleString(undefined, { maximumFractionDigits: 0 });
  }

  function formatPct(value) {
    const n = finiteNumber(value);
    if (n === null) return "\u2014";
    return clamp(n, 0, 100).toLocaleString(undefined, { maximumFractionDigits: 1 }) + "%";
  }

  function formatTimestamp(raw) {
    if (typeof raw !== "string" || !raw.trim()) return "\u2014";
    const parsed = new Date(raw);
    if (Number.isNaN(parsed.getTime())) return raw.trim();
    try {
      return parsed.toLocaleString(undefined, {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit"
      });
    } catch {
      return raw.trim();
    }
  }

  function sanitizeRelativePath(raw) {
    if (typeof raw !== "string") return "";
    let cleaned = raw.replace(/\\/g, "/").trim();
    cleaned = cleaned.replace(/^[a-zA-Z]:\//, "");
    cleaned = cleaned.replace(/^\/+/, "");
    cleaned = cleaned.replace(/^\.\//, "");
    cleaned = cleaned.replace(/\/+/g, "/");
    cleaned = cleaned.replace(/\/$/, "");
    return cleaned;
  }

  function injectStyles() {
    if (typeof document === "undefined" || !document.head) return;
    if (document.getElementById(STYLE_ID)) return;
    const style = document.createElement("style");
    style.id = STYLE_ID;
    style.textContent = [
      /* Abstract Pulse Visualizer */
      ".fw-vp-pulse-root {",
      "  position: relative; width: 100%; height: 100%; min-height: 240px;",
      "  overflow: hidden; border-radius: 14px;",
      "  background: radial-gradient(circle at 50% 45%, #0c1324 0%, #060913 62%, #03050a 100%);",
      "  border: 1px solid var(--line, rgba(148, 163, 184, 0.16));",
      "  user-select: none;",
      "}",
      ".fw-vp-pulse-canvas {",
      "  display: block; width: 100%; height: 100%;",
      "}",
      ".fw-vp-pulse-hud {",
      "  position: absolute; left: 12px; bottom: 12px; z-index: 2;",
      "  display: inline-flex; flex-wrap: wrap; align-items: center; gap: 10px;",
      "  padding: 6px 11px; border-radius: 999px;",
      "  background: rgba(8, 12, 24, 0.62);",
      "  border: 1px solid rgba(148, 163, 184, 0.18);",
      "  backdrop-filter: blur(10px); -webkit-backdrop-filter: blur(10px);",
      "  color: var(--ink, #e2e8f0); font-size: 11px; line-height: 1.2;",
      "  font-family: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif;",
      "  letter-spacing: 0.01em; pointer-events: none; max-width: calc(100% - 24px);",
      "}",
      ".fw-vp-pulse-dot {",
      "  width: 7px; height: 7px; border-radius: 999px; flex: 0 0 auto;",
      "  background: #38bdf8; box-shadow: 0 0 8px rgba(56, 189, 248, 0.75);",
      "}",
      ".fw-vp-pulse-dot[data-state='burn'] { background: #f97316; box-shadow: 0 0 10px rgba(249, 115, 22, 0.85); }",
      ".fw-vp-pulse-dot[data-state='emerald'] { background: #34d399; box-shadow: 0 0 9px rgba(52, 211, 153, 0.8); }",
      ".fw-vp-pulse-dot[data-state='idle'] { background: #818cf8; box-shadow: 0 0 7px rgba(129, 140, 248, 0.6); }",
      ".fw-vp-pulse-dot[data-state='unavailable'] { background: #64748b; box-shadow: none; }",
      ".fw-vp-pulse-metric { display: inline-flex; align-items: center; gap: 4px; white-space: nowrap; }",
      ".fw-vp-pulse-label { color: rgba(148, 163, 184, 0.85); }",
      ".fw-vp-pulse-val { color: #f8fafc; font-weight: 600; font-variant-numeric: tabular-nums; }",
      ".fw-vp-pulse-sep { width: 1px; height: 11px; background: rgba(148, 163, 184, 0.22); }",

      /* Pan/Zoom helper states */
      ".fw-vp-pz-host { touch-action: none; cursor: grab; }",
      ".fw-vp-pz-host[data-pz-panning='1'] { cursor: grabbing; }",
      ".fw-vp-pz-host [data-viz-node] { cursor: pointer; }",
      ".fw-vp-pz-host [data-viz-node][data-pz-dragging='1'] { cursor: grabbing; }",

      /* RAG Directory Explorer */
      ".fw-vp-rag-root {",
      "  display: flex; flex-direction: column; gap: 10px; width: 100%; min-width: 0;",
      "  color: var(--ink, #e2e8f0);",
      "  font-family: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif;",
      "  font-size: 12.5px; line-height: 1.4;",
      "}",
      ".fw-vp-rag-header {",
      "  display: flex; flex-wrap: wrap; align-items: center; gap: 8px 12px;",
      "  padding: 9px 12px; border-radius: 10px;",
      "  background: var(--orb-bg-inset, rgba(11, 18, 32, 0.85));",
      "  border: 1px solid var(--line, rgba(148, 163, 184, 0.18));",
      "}",
      ".fw-vp-rag-status {",
      "  display: inline-flex; align-items: center; gap: 6px; padding: 2px 9px;",
      "  border-radius: 999px; font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em;",
      "  border: 1px solid rgba(148, 163, 184, 0.22); background: rgba(100, 116, 139, 0.16); color: #cbd5e1;",
      "}",
      ".fw-vp-rag-status::before {",
      "  content: ''; width: 6px; height: 6px; border-radius: 999px; background: currentColor;",
      "}",
      ".fw-vp-rag-status[data-status='online'] { color: #34d399; border-color: rgba(52, 211, 153, 0.35); background: rgba(16, 185, 129, 0.14); }",
      ".fw-vp-rag-status[data-status='idle'] { color: #38bdf8; border-color: rgba(56, 189, 248, 0.35); background: rgba(56, 189, 248, 0.12); }",
      ".fw-vp-rag-status[data-status='degraded'] { color: #fbbf24; border-color: rgba(251, 191, 36, 0.35); background: rgba(245, 158, 11, 0.14); }",
      ".fw-vp-rag-status[data-status='offline'] { color: #fb7185; border-color: rgba(251, 113, 133, 0.35); background: rgba(244, 63, 94, 0.14); }",
      ".fw-vp-rag-stat { display: inline-flex; align-items: baseline; gap: 4px; font-size: 11.5px; }",
      ".fw-vp-rag-stat-k { color: rgba(148, 163, 184, 0.85); }",
      ".fw-vp-rag-stat-v { color: #f8fafc; font-weight: 600; font-variant-numeric: tabular-nums; }",
      ".fw-vp-rag-toolbar {",
      "  display: flex; align-items: center; gap: 8px; flex-wrap: wrap;",
      "}",
      ".fw-vp-rag-search-wrap {",
      "  position: relative; flex: 1 1 180px; min-width: 140px; display: flex; align-items: center;",
      "}",
      ".fw-vp-rag-search {",
      "  width: 100%; padding: 7px 28px 7px 30px; border-radius: 8px;",
      "  border: 1px solid var(--line, rgba(148, 163, 184, 0.22));",
      "  background: rgba(6, 10, 20, 0.78); color: #f8fafc; font: inherit; outline: none;",
      "}",
      ".fw-vp-rag-search:focus { border-color: rgba(56, 189, 248, 0.65); box-shadow: 0 0 0 2px rgba(56, 189, 248, 0.16); }",
      ".fw-vp-rag-search-ico {",
      "  position: absolute; left: 9px; width: 14px; height: 14px; color: rgba(148, 163, 184, 0.78); pointer-events: none;",
      "}",
      ".fw-vp-rag-clear {",
      "  position: absolute; right: 6px; width: 20px; height: 20px; border: 0; border-radius: 5px;",
      "  background: transparent; color: rgba(148, 163, 184, 0.85); cursor: pointer; display: inline-flex; align-items: center; justify-content: center;",
      "}",
      ".fw-vp-rag-clear:hover { background: rgba(148, 163, 184, 0.15); color: #f8fafc; }",
      ".fw-vp-rag-btn {",
      "  padding: 6px 9px; border-radius: 7px; font-size: 11px; font-weight: 500; cursor: pointer;",
      "  border: 1px solid var(--line, rgba(148, 163, 184, 0.2));",
      "  background: rgba(15, 23, 42, 0.72); color: var(--ink, #cbd5e1);",
      "}",
      ".fw-vp-rag-btn:hover { border-color: rgba(56, 189, 248, 0.45); color: #f8fafc; }",
      ".fw-vp-rag-tree {",
      "  display: flex; flex-direction: column; gap: 3px; max-height: 360px; overflow-y: auto;",
      "  padding: 6px; border-radius: 10px;",
      "  background: rgba(6, 10, 20, 0.65);",
      "  border: 1px solid var(--line, rgba(148, 163, 184, 0.15));",
      "}",
      ".fw-vp-rag-folder { display: flex; flex-direction: column; }",
      ".fw-vp-rag-folder-btn {",
      "  display: flex; align-items: center; gap: 7px; width: 100%; padding: 6px 8px;",
      "  border: 0; border-radius: 7px; background: transparent; color: inherit;",
      "  font: inherit; text-align: left; cursor: pointer;",
      "}",
      ".fw-vp-rag-folder-btn:hover { background: rgba(56, 189, 248, 0.09); }",
      ".fw-vp-rag-folder-btn:focus-visible { outline: 2px solid rgba(56, 189, 248, 0.6); outline-offset: -2px; }",
      ".fw-vp-rag-chevron { width: 14px; height: 14px; flex: 0 0 auto; color: rgba(148, 163, 184, 0.8); transition: transform 140ms ease; }",
      ".fw-vp-rag-folder[data-open='1'] .fw-vp-rag-chevron { transform: rotate(90deg); color: #38bdf8; }",
      ".fw-vp-rag-ico { width: 15px; height: 15px; flex: 0 0 auto; }",
      ".fw-vp-rag-ico-folder { color: #38bdf8; }",
      ".fw-vp-rag-ico-file { color: #94a3b8; }",
      ".fw-vp-rag-path {",
      "  flex: 1 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
      "  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 12px; color: #f1f5f9;",
      "}",
      ".fw-vp-rag-pills { display: inline-flex; align-items: center; gap: 5px; flex: 0 0 auto; }",
      ".fw-vp-rag-pill {",
      "  padding: 1px 7px; border-radius: 999px; font-size: 10.5px; font-variant-numeric: tabular-nums;",
      "  border: 1px solid rgba(148, 163, 184, 0.18); background: rgba(15, 23, 42, 0.82); color: #cbd5e1;",
      "}",
      ".fw-vp-rag-pill-chunks { border-color: rgba(52, 211, 153, 0.26); color: #6ee7b7; background: rgba(16, 185, 129, 0.1); }",
      ".fw-vp-rag-files {",
      "  display: flex; flex-direction: column; gap: 2px; margin: 2px 0 4px 18px; padding-left: 10px;",
      "  border-left: 1px solid rgba(148, 163, 184, 0.18);",
      "}",
      ".fw-vp-rag-file {",
      "  display: flex; align-items: center; gap: 7px; padding: 4px 8px; border-radius: 6px;",
      "}",
      ".fw-vp-rag-file:hover { background: rgba(148, 163, 184, 0.08); }",
      ".fw-vp-rag-file-name {",
      "  flex: 1 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
      "  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 11.5px; color: #cbd5e1;",
      "}",
      ".fw-vp-rag-empty {",
      "  padding: 20px 12px; text-align: center; color: rgba(148, 163, 184, 0.85); font-size: 12px;",
      "}"
    ].join("\n");
    document.head.appendChild(style);
  }

  // =========================================================================
  // 1. Apple-Style Abstract Live Pulse Visualizer
  // =========================================================================

  function parseBurnMode(raw) {
    if (raw === true) return true;
    if (raw === false || raw === null || raw === undefined) return false;
    if (typeof raw === "number") return raw > 0;
    if (typeof raw === "string") {
      const s = raw.trim().toLowerCase();
      return s === "true" || s === "on" || s === "burn" || s === "active" || s === "high" || s === "turbo";
    }
    return false;
  }

  function extractProviderBias(providerMix) {
    if (!providerMix || typeof providerMix !== "object") return 0;
    let claude = 0;
    let codex = 0;
    let gemini = 0;
    if (Array.isArray(providerMix)) {
      for (let i = 0; i < providerMix.length; i += 1) {
        const item = providerMix[i];
        if (!item || typeof item !== "object") continue;
        const name = String(item.id || item.name || item.provider || "").toLowerCase();
        const val = nonNegativeNumber(item.share ?? item.pct ?? item.weight ?? item.value) ?? 0;
        if (name.includes("claude")) claude += val;
        else if (name.includes("codex") || name.includes("openai")) codex += val;
        else if (name.includes("gemini") || name.includes("google")) gemini += val;
      }
    } else {
      claude = nonNegativeNumber(providerMix.claude) ?? 0;
      codex = nonNegativeNumber(providerMix.codex ?? providerMix.openai) ?? 0;
      gemini = nonNegativeNumber(providerMix.gemini ?? providerMix.google) ?? 0;
    }
    const total = claude + codex + gemini;
    if (total <= 0) return 0;
    // Returns a hue shift in degrees (-18..+18) reflecting provider mix
    return ((codex - claude) * 14 + (gemini - claude) * 8) / total;
  }

  function readTelemetrySafe(getter) {
    if (typeof getter === "function") {
      try {
        const result = getter();
        return result && typeof result === "object" ? result : null;
      } catch {
        return null;
      }
    }
    if (getter && typeof getter === "object") return getter;
    return null;
  }

