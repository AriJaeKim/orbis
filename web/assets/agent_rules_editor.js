/* In-app editor for ~/.fleet-watch/SHARED_AGENT_RULES.md (GET/PUT /v1/agent-rules).
   Save writes the file atomically, runs the canonical sync script and shows the
   per-harness result. DOM is built with textContent only. */
(function initAgentRulesEditor(root) {
  "use strict";

  const DIFF_MAX_CELLS = 4000000; // LCS table cap (lines x lines) before falling back.
  const DIFF_MAX_ROWS = 400;      // Rendered diff rows.
  const READ_TIMEOUT_MS = 8000;
  const SAVE_TIMEOUT_MS = 30000;  // Daemon allows the sync script 20 s.
  const STATUS_TEXT = { in_sync: "In sync", source_matches: "Source matches", drift: "Out of date", missing: "Missing", unreadable: "Unreadable" };

  function splitLines(text) {
    const s = String(text == null ? "" : text).replace(/\r\n?/g, "\n");
    if (!s) return [];
    return s.split("\n");
  }

  // Line diff: [{op:" "|"+"|"-", text}]. Trims the common prefix/suffix, then LCS.
  function lineDiff(before, after) {
    const a = splitLines(before), b = splitLines(after);
    let start = 0;
    while (start < a.length && start < b.length && a[start] === b[start]) start++;
    let endA = a.length, endB = b.length;
    while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) { endA--; endB--; }
    const midA = a.slice(start, endA), midB = b.slice(start, endB);
    const out = [];
    const n = midA.length, m = midB.length;
    if (n * m > DIFF_MAX_CELLS) {
      midA.forEach((text) => out.push({ op: "-", text }));
      midB.forEach((text) => out.push({ op: "+", text }));
    } else {
      const w = m + 1;
      const t = new Uint32Array((n + 1) * w);
      for (let i = n - 1; i >= 0; i--) {
        for (let j = m - 1; j >= 0; j--) {
          t[i * w + j] = midA[i] === midB[j] ? t[(i + 1) * w + j + 1] + 1 : Math.max(t[(i + 1) * w + j], t[i * w + j + 1]);
        }
      }
      let i = 0, j = 0;
      while (i < n && j < m) {
        if (midA[i] === midB[j]) { out.push({ op: " ", text: midA[i] }); i++; j++; }
        else if (t[(i + 1) * w + j] >= t[i * w + j + 1]) out.push({ op: "-", text: midA[i++] });
        else out.push({ op: "+", text: midB[j++] });
      }
      while (i < n) out.push({ op: "-", text: midA[i++] });
      while (j < m) out.push({ op: "+", text: midB[j++] });
    }
    return { start, rows: out, added: out.filter((r) => r.op === "+").length, removed: out.filter((r) => r.op === "-").length };
  }

  function summarizeSync(sync) {
    if (!sync || typeof sync !== "object") return "";
    if (sync.ok) return "Saved and synced to all harness files.";
    return "Saved, but sync failed: " + String(sync.error || "unknown error") + ".";
  }

  // Textareas normalize line endings. A re-sync must preserve the original bytes.
  function contentForSave(original, value) {
    if (original.replace(/\r\n?/g, "\n") === value) return original;
    return original.includes("\r\n") ? value.replace(/\n/g, "\r\n") : value;
  }

  const api = { lineDiff, summarizeSync, contentForSave };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  if (!root || !root.document) return;

  const doc = root.document;
  function init(method, bearer, body) {
    const req = { method, cache: "no-store", credentials: "same-origin", redirect: "error", headers: {} };
    if (bearer) req.headers.Authorization = "Bearer " + bearer;
    if (body) { req.headers["Content-Type"] = "application/json"; req.body = JSON.stringify(body); }
    if (root.AbortSignal && typeof root.AbortSignal.timeout === "function") {
      req.signal = root.AbortSignal.timeout(method === "PUT" ? SAVE_TIMEOUT_MS : READ_TIMEOUT_MS);
    }
    return req;
  }
  async function call(method, body) {
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const session = await fetch(V1_ROUTES.getFilePolicy + "/session", init("GET"));
      if (!session.ok) return { ok: false, status: session.status };
      const { bearer } = await session.json();
      if (typeof bearer !== "string" || !bearer) return { ok: false, status: 401 };
      const res = method === "PUT"
        ? await fetch(V1_ROUTES.putAgentRules, init("PUT", bearer, body))
        : await fetch(V1_ROUTES.getAgentRules, init("GET", bearer));
      let data = null;
      try { data = await res.json(); } catch (_) { data = null; }
      return { ok: res.ok, status: res.status, data };
    } catch (err) {
      return { ok: false, status: 0, data: null, error: String(err && err.message || err) };
    }
  }

  function bind() {
    const panel = doc.getElementById("fwAgentRules");
    if (!panel || panel.dataset.bound === "1") return;
    panel.dataset.bound = "1";
    const $ = (id) => doc.getElementById(id);
    const text = $("fwAgentRulesContent"), diffBox = $("fwAgentRulesDiff"), table = $("fwAgentRulesHarness");
    const save = $("fwAgentRulesSave"), reload = $("fwAgentRulesLoad"), revert = $("fwAgentRulesRevert");
    const status = $("fwAgentRulesStatus"), badge = $("fwAgentRulesBadge"), meta = $("fwAgentRulesMeta");
    let loaded = null, busy = false, needsAuthReload = false;

    function setStatus(msg, tone) {
      status.textContent = msg || "";
      status.className = "fw-wave-status" + (tone ? " " + tone : "");
    }
    function dirty() { return !!loaded && text.value !== loaded.normalized; }
    function sync() {
      text.disabled = busy || !loaded;
      save.disabled = busy || !loaded;
      save.textContent = dirty() ? "Save & sync" : "Re-sync";
      revert.disabled = busy || !dirty();
      reload.disabled = busy;
    }
    function renderDiff() {
      $("fwAgentRulesPreview").textContent = text.value;
      diffBox.replaceChildren();
      if (!loaded || !dirty()) { diffBox.hidden = true; return; }
      const d = lineDiff(loaded.content, text.value);
      const head = doc.createElement("div");
      head.className = "fw-ar-diff-head";
      head.textContent = "+" + d.added + " / -" + d.removed + " lines vs saved file";
      diffBox.append(head);
      let lineNo = d.start;
      d.rows.slice(0, DIFF_MAX_ROWS).forEach((row) => {
        if (row.op !== "+") lineNo++;
        const el = doc.createElement("div");
        el.className = "fw-ar-diff-row" + (row.op === "+" ? " is-add" : row.op === "-" ? " is-del" : "");
        el.textContent = (row.op === "+" ? "    " : String(lineNo).padStart(4, " ")) + " " + row.op + " " + row.text;
        diffBox.append(el);
      });
      if (d.rows.length > DIFF_MAX_ROWS) {
        const more = doc.createElement("div");
        more.className = "fw-ar-diff-head";
        more.textContent = (d.rows.length - DIFF_MAX_ROWS) + " more rows not shown.";
        diffBox.append(more);
      }
      diffBox.hidden = false;
    }
    function renderHarness(list) {
      table.replaceChildren();
      (Array.isArray(list) ? list : []).forEach((h) => {
        const tr = doc.createElement("tr");
        const cells = [
          String(h.harness || "?"),
          STATUS_TEXT[h.status] || "Unknown",
          h.file_sha256 ? String(h.file_sha256) : "—",
          String(h.path || ""),
        ];
        cells.forEach((value, i) => {
          const td = doc.createElement("td");
          td.textContent = value;
          if (i === 1) td.className = "fw-ar-state is-" + String(h.status || "unknown");
          if (i >= 2) td.classList.add("mono");
          tr.append(td);
        });
        table.append(tr);
      });
      const verified = list.every(h => h.status === "in_sync");
      const bad = list.filter(h => !["in_sync", "source_matches"].includes(h.status)).length;
      badge.textContent = verified ? "In sync" : bad ? bad + " out of sync" : "Source matches";
      badge.className = "tag mono" + (verified ? " ok" : bad ? " amber" : "");
    }
    function valid(data) {
      return typeof data?.content === "string" && /^[a-f0-9]{64}$/.test(data.sha256)
        && Array.isArray(data.harnesses) && data.harnesses.length === 3
        && ["codex", "gemini", "claude"].every(name => data.harnesses.some(h => h?.harness === name));
    }
    function apply(data) {
      text.value = data.content;
      loaded = { content: data.content, normalized: text.value, sha256: data.sha256 };
      needsAuthReload = false;
      meta.textContent = data.path + " · " + data.bytes + " bytes · SHA-256 " + data.sha256;
      renderHarness(data.harnesses);
      renderDiff();
    }
    function markUnavailable() {
      badge.textContent = loaded ? "Stale · sync unavailable" : "Unavailable";
      badge.className = "tag mono amber";
      table.replaceChildren();
    }
    async function load() {
      if (busy) return;
      if (dirty() && !root.confirm("Discard unsaved edits and reload from disk?")) return;
      busy = true; sync(); setStatus("Loading…", "");
      const res = await call("GET");
      busy = false;
      if (res.ok && valid(res.data)) { apply(res.data); setStatus("", ""); }
      else {
        markUnavailable();
        if (res.status === 401) {
          needsAuthReload = !dirty();
          setStatus(dirty()
            ? "Sign in required (HTTP 401). Unsaved edits are kept."
            : "Sign in required (HTTP 401).", "is-err");
        } else {
          const code = res.data && res.data.error && res.data.error.code;
          setStatus(code === "file_policy_blocked" ? "File policy blocks access to the shared rules or a harness file."
            : code === "agent_rules_missing" ? "SHARED_AGENT_RULES.md does not exist."
            : "Could not load the rules (" + (code || "HTTP " + res.status) + ").", "is-err");
        }
      }
      sync();
    }
    async function submit(event) {
      event.preventDefault();
      if (busy || !loaded) return;
      busy = true; sync(); setStatus("Saving and running sync…", "");
      const res = await call("PUT", { content: contentForSave(loaded.content, text.value), base_sha256: loaded.sha256 });
      busy = false;
      if (res.ok && valid(res.data) && typeof res.data.sync?.ok === "boolean") {
        apply(res.data);
        setStatus(summarizeSync(res.data.sync), res.data.sync && res.data.sync.ok ? "is-ok" : "is-warn");
      } else {
        markUnavailable();
        const code = res.data && res.data.error && res.data.error.code;
        setStatus(res.status === 401
          ? (dirty()
            ? "Session expired (HTTP 401). Unsaved edits are kept — sign in and save again."
            : "Session expired (HTTP 401). Sign in and try again.")
          : code === "agent_rules_changed" ? "The file changed on disk since you loaded it. Copy your edits, then Reload."
          : code === "agent_rules_too_large" || res.status === 413 ? "Rules exceed the 256 KiB limit."
          : code === "agent_rules_empty" ? "Rules cannot be empty."
          : "Save unconfirmed (" + (code || "HTTP " + res.status) + "). Reload to verify.", "is-err");
      }
      sync();
    }
    function onAuthRecovered() {
      if (busy) return;
      if (dirty()) {
        setStatus("Signed in. Unsaved edits are kept — click Save & sync to retry.", "is-warn");
      } else if (needsAuthReload && !loaded && panel.open) {
        void load();
      }
    }
    text.addEventListener("input", () => { renderDiff(); sync(); setStatus(dirty() ? "Unsaved edits" : ""); });
    $("fwAgentRulesForm").addEventListener("submit", submit);
    reload.addEventListener("click", load);
    revert.addEventListener("click", () => { if (loaded) { text.value = loaded.content; renderDiff(); sync(); setStatus(""); } });
    panel.addEventListener("toggle", () => { if (panel.open && !loaded) load(); });
    root.addEventListener?.("fw:pairing-connected", onAuthRecovered);
    if (panel.open) load();
    sync();
  }

  if (doc.readyState === "loading") doc.addEventListener("DOMContentLoaded", bind, { once: true });
  else bind();
})(typeof window !== "undefined" ? window : null);
