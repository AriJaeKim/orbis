// Compute / routing preview helper wired to POST /v1/dispatch/evaluate via V1_ROUTES.
(function (root) {
  "use strict";

  const TASK_KINDS = [
    "implementation", "fix", "review", "blind_review", "mechanical", "research", "verification"
  ];
  const RISK_LEVELS = ["low", "medium", "high"];
  const SCOPE_SIZES = ["small", "medium", "large"];
  const AUTHORS = ["claude", "codex", "antigravity", "gemini", "agy", "bonsai", "qwen4"];
  const PHASE_TO_TASK_KIND = Object.freeze({
    observe: "research",
    dedup: "mechanical",
    audit: "review",
    triage: "research",
    build: "implementation"
  });

  let cachedRoutes = (typeof globalThis !== "undefined" && globalThis.V1_ROUTES) || null;
  if (!cachedRoutes && typeof require === "function") {
    try { cachedRoutes = require("./generated/v1-routes.js").V1_ROUTES; } catch (_) {}
  }

  async function resolveV1Routes() {
    if (cachedRoutes) return cachedRoutes;
    if (typeof root !== "undefined" && root.V1_ROUTES) {
      cachedRoutes = root.V1_ROUTES;
      return cachedRoutes;
    }
    const mod = await import("./generated/v1-routes.js");
    cachedRoutes = mod.V1_ROUTES;
    return cachedRoutes;
  }

  function buildEvalPayload(input) {
    const raw = input && typeof input === "object" ? input : {};
    const phase = typeof raw.phase === "string" ? raw.phase : "";
    let taskKind = raw.task_kind;
    if (!TASK_KINDS.includes(taskKind)) {
      if (raw.blind_review === true) taskKind = "blind_review";
      else taskKind = PHASE_TO_TASK_KIND[phase] || "implementation";
    }
    let riskLevel = raw.risk_level;
    if (!RISK_LEVELS.includes(riskLevel)) {
      riskLevel = raw.high_risk === true || raw.conflict === true ? "high" : "low";
    }
    const payload = { task_kind: taskKind, risk_level: riskLevel };
    if (Number.isInteger(raw.stall_count) && raw.stall_count >= 0) payload.stall_count = raw.stall_count;
    if (SCOPE_SIZES.includes(raw.scope_size)) payload.scope_size = raw.scope_size;
    if (AUTHORS.includes(raw.author_provider)) payload.author_provider = raw.author_provider;
    if (typeof raw.touches_ml === "boolean") payload.touches_ml = raw.touches_ml;
    if (Array.isArray(raw.touched_paths) && raw.touched_paths.length) {
      payload.touched_paths = raw.touched_paths.filter((p) => typeof p === "string" && p.trim());
    }
    return payload;
  }

  async function evaluateDispatch(input, fetchImpl) {
    const fn = fetchImpl || (typeof fetch === "function" ? fetch : null);
    if (!fn) throw new Error("fetch unavailable");
    const routes = await resolveV1Routes();
    const url = routes && routes.postDispatchEvaluate;
    if (!url) throw new Error("V1_ROUTES.postDispatchEvaluate unavailable");
    const payload = buildEvalPayload(input);
    const res = await fn(url, {
      method: "POST",
      credentials: "same-origin",
      cache: "no-store",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload)
    });
    const data = await res.json().catch(() => null);
    if (!res.ok) {
      const errMsg = data?.error?.message || data?.error?.code || data?.error || ("HTTP " + res.status);
      throw new Error(String(errMsg));
    }
    return { payload, decision: data };
  }

  function formatDecision(decision) {
    if (!decision || typeof decision !== "object") return "No routing decision returned.";
    if (!decision.allowed) {
      return "Blocked · " + (decision.reason || "no eligible provider");
    }
    const parts = [];
    if (decision.provider) parts.push(String(decision.provider));
    if (decision.model) parts.push(String(decision.model));
    if (decision.effort) parts.push("effort=" + String(decision.effort));
    const head = parts.length ? parts.join(" · ") : "Allowed";
    const risk = decision.effective_risk
      ? " · risk=" + decision.effective_risk + (decision.escalated_risk ? " (escalated)" : "")
      : "";
    const fb = decision.fallback && decision.fallback.provider
      ? " · fallback=" + decision.fallback.provider +
        (decision.fallback.model ? "/" + decision.fallback.model : "")
      : "";
    const why = decision.reason ? " — " + decision.reason : "";
    return head + risk + fb + why;
  }

  function makeSelect(doc, labelText, values, defaultValue, emptyLabel) {
    const label = doc.createElement("label");
    label.style.cssText = "display:inline-flex;align-items:center;gap:4px;font-size:12px;";
    const span = doc.createElement("span");
    span.textContent = labelText;
    const sel = doc.createElement("select");
    sel.className = "tool-select";
    if (emptyLabel) {
      const opt = doc.createElement("option");
      opt.value = "";
      opt.textContent = emptyLabel;
      sel.appendChild(opt);
    }
    for (const v of values) {
      const opt = doc.createElement("option");
      opt.value = v;
      opt.textContent = v;
      if (v === defaultValue) opt.selected = true;
      sel.appendChild(opt);
    }
    label.appendChild(span);
    label.appendChild(sel);
    return { label, select: sel };
  }

  function mount(doc, fetchImpl) {
    const d = doc || (typeof document !== "undefined" ? document : null);
    if (!d) return null;
    const host = d.querySelector("#fleet-compute > .stack");
    if (!host || d.getElementById("fwDispatchPreviewDetails")) return null;

    const details = d.createElement("details");
    details.className = "fw-declutter-details";
    details.id = "fwDispatchPreviewDetails";

    const summary = d.createElement("summary");
    summary.className = "fw-declutter-summary";
    summary.innerHTML =
      '<span class="fw-declutter-summary-left">' +
        '<span class="led ok"></span>' +
        '<span>Dispatch Routing Preview</span>' +
        '<span class="tag mono">POST dispatch evaluate</span>' +
      '</span>' +
      '<span class="fw-declutter-chev" aria-hidden="true">&#9662;</span>';

    const body = d.createElement("div");
    body.className = "fw-declutter-body";
    body.style.cssText = "display:flex;flex-direction:column;gap:8px;padding:10px 12px;";

    const controls = d.createElement("div");
    controls.style.cssText = "display:flex;flex-wrap:wrap;align-items:center;gap:8px;";
    const kindCtl = makeSelect(d, "Task", TASK_KINDS, "implementation");
    const riskCtl = makeSelect(d, "Risk", RISK_LEVELS, "low");
    const scopeCtl = makeSelect(d, "Scope", SCOPE_SIZES, "medium");
    const authorCtl = makeSelect(d, "Author", AUTHORS, "", "Any");

    const runBtn = d.createElement("button");
    runBtn.type = "button";
    runBtn.id = "fwDispatchPreviewBtn";
    runBtn.className = "mini-btn is-accent";
    runBtn.textContent = "Evaluate Route";

    const out = d.createElement("div");
    out.id = "fwDispatchPreviewResult";
    out.className = "mono";
    out.setAttribute("role", "status");
    out.setAttribute("aria-live", "polite");
    out.style.cssText = "font-size:12px;line-height:1.4;color:var(--ink-2);overflow-wrap:anywhere;";
    out.textContent = "Select task parameters and click Evaluate Route.";

    runBtn.addEventListener("click", async () => {
      runBtn.disabled = true;
      out.textContent = "Evaluating route…";
      try {
        const { decision } = await evaluateDispatch({
          task_kind: kindCtl.select.value,
          risk_level: riskCtl.select.value,
          scope_size: scopeCtl.select.value,
          author_provider: authorCtl.select.value || undefined
        }, fetchImpl);
        out.textContent = formatDecision(decision);
      } catch (err) {
        out.textContent = "Evaluation failed: " + (err?.message || "request failed");
      } finally {
        runBtn.disabled = false;
      }
    });

    controls.append(kindCtl.label, riskCtl.label, scopeCtl.label, authorCtl.label, runBtn);
    body.append(controls, out);
    details.append(summary, body);

    const anchor = d.getElementById("fwMonGuidanceDetails");
    if (anchor && anchor.parentNode === host) host.insertBefore(details, anchor.nextSibling);
    else host.appendChild(details);
    return details;
  }

  const api = Object.freeze({
    TASK_KINDS,
    RISK_LEVELS,
    SCOPE_SIZES,
    AUTHORS,
    buildEvalPayload,
    evaluateDispatch,
    formatDecision,
    mount
  });
  root.FWDispatchPreview = api;
  if (typeof module !== "undefined" && module.exports) module.exports = api;

  if (typeof document !== "undefined") {
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", () => mount(document), { once: true });
    } else {
      mount(document);
    }
  }
})(globalThis);
