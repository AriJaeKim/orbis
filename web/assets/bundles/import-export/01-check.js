(function () {
  "use strict";
  /* Settings → Import & Export. Imports create PAUSED FW schedules via /v1/schedules after a preview;
     exports download server-built bundles that mask secrets and never include Fleet Watch's own code. */
  const IE = {
    api: { configs: "/v1/export/configs-md", info: "/v1/export/info", service: "/v1/import/service", fw: "/v1/schedules", toggles: "/v1/toggles" },
    services: [["t3", "T3 Code"], ["claude", "Claude Code"], ["codex", "Codex"], ["gemini", "Gemini / AGY"]],
    configSections: [["scheduled_tasks", "Scheduled Tasks"], ["skills", "Skills"], ["coach_lessons", "Coach Lessons"], ["stores", "Stores"], ["hooks", "Hooks"], ["board_settings", "Board Settings"]],
    // Board Settings: this browser's dashboard layout, look and panel keys. Keep in step with BOARD_SETTINGS_KEYS in fw-daemon.
    boardKeys: ["fw_grid_layout_v2", "fw_grid_layout_v1", "fw_live_prefs", "fw_live_customize_v1", "fw_live_minimized_v1",
      "fw.designTheme", "fw_saved_themes_v1", "fw_viz_instances_v1", "fw_viz_mode_v1", "fw_orb_projects_ring_v1",
      "fw_hide_help_tips_v1", "fw_flow_zoom_v1", "fw_providers_subtab_v1", "fw_tok_hist_range_v1", "fw_tok_hist_mode_v1"],
    boardFormat: "fw-board-settings/1", boardValueMaxBytes: 32 * 1024,
    infoSections: [["agent_files", "Agent Files"], ["machines", "Machines"], ["pipeline", "Pipeline Files"]],
    pipelineParts: [["core_gate_queue", "Core Gate Queue"], ["prs", "PRs"], ["worktrees", "WorkTrees"], ["collab", "Collab"], ["local_telemetry", "Local Telemetry"], ["json_files",
      "JSON files"], ["collab_md", "Collab.md"], ["other", "Other (User Defined)"]],
    providers: ["auto", "bonsai", "claude", "codex", "gemini", "colab", "ollama"],
    nameMax: 96, promptMaxBytes: 8192, promptMaxChars: 8000, minEverySecs: 60, maxItems: 50,
    aiSourceMaxChars: 5200, fileMaxBytes: 512 * 1024, otherGlobMax: 200,
    mountRetriesMs: [0, 800, 2500, 6000],
    cronRe: /^\S+\s+\S+\s+\S+\s+\S+\s+\S+$/
  };
  const enc = new TextEncoder();
  const $ = (id) => document.getElementById(id);
  const el = (tag, cls, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
    ? window.fwElClassText(tag, cls, text)
    : Object.assign(document.createElement(tag), cls ? { className: cls } : null, text != null ? { textContent: String(text) } : null);
  function btn(label, cls, onClick, title) {
    const b = el("button", "fws-btn" + (cls ? " " + cls : ""), label);
    b.type = "button";
    if (title) b.title = title;
    if (onClick) b.addEventListener("click", onClick);
    return b;
  }
  function check(label, value, checked) {
    const lab = el("label", "fws-check");
    const cb = el("input");
    cb.type = "checkbox"; cb.value = value; cb.checked = !!checked;
    lab.append(cb, el("span", "", label));
    return { lab, cb };
  }
  const ERR = {
    invalid_sections: "Pick at least one section.",
    invalid_pipeline_parts: "Pick at least one Pipeline Files item.",
    invalid_other_glob: "Enter a path or glob (no “..”) for Other.",
    export_too_large: "That export is over the size limit. Pick fewer sections.",
    invalid_service: "Pick a service.",
    unknown_field: "Fleet Watch rejected a field in that schedule.",
    invalid_name: "Schedule name is missing or too long.",
    invalid_prompt: "Schedule prompt is missing.",
    prompt_too_long: "Prompt is over the limit.",
    invalid_cron: "Cron expression isn't valid.",
    invalid_every_secs: "Interval must be at least 60 s.",
    cadence_never_fires: "That schedule would never run.",
    schedule_limit_reached: "Fleet Watch schedule limit reached.",
    invalid_board: "Board settings from this browser were not in the expected shape.",
    body_too_large: "That request is over the size limit.",
    invalid_toggles: "Fleet Watch rejected that layout.",
    method_not_allowed: "This endpoint requires POST on the active Fleet Watch server."
  };
  async function postJson(url, body) {
    const res = await fetch(url, { method: "POST", cache: "no-store", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
    let data = null;
    try { data = await res.json(); } catch (_) { data = null; }
    if (!res.ok || !data || data.ok === false) {
      const code = (data && data.error) || ("HTTP " + res.status);
      throw new Error(ERR[code] || code);
    }
    return data;
  }
  function download(filename, mime, content) {
    const blob = new Blob([content], { type: mime + ";charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = el("a");
    a.href = url; a.download = filename; a.rel = "noopener";
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 4000);
  }
  function kb(n) { return n >= 1048576 ? (n / 1048576).toFixed(1) + " MB" : Math.max(1, Math.round(n / 1024)) + " KB"; }
  function setMsg(node, text, tone) { node.textContent = text || ""; node.dataset.tone = tone || ""; }

  function makeDialog(id, title) {
    const old = $(id);
    if (old) old.remove();
    const dlg = el("dialog", "fws-dialog");
    dlg.id = id;
    const form = el("div", "fws-form");
    const head = el("div", "fws-dlg-head");
    head.append(el("strong", "fws-dlg-title", title), btn("Close", "", () => dlg.close(), "Close"));
    const body = el("div", "stack");
    const err = el("div", "fws-err");
    err.setAttribute("role", "alert");
    const msg = el("div", "fws-msg");
    msg.setAttribute("role", "status");
    msg.setAttribute("aria-live", "polite");
    const foot = el("div", "fws-dlg-foot");
    form.append(head, body, msg, err, foot);
    dlg.appendChild(form);
    dlg.addEventListener("click", (ev) => { if (ev.target === dlg) dlg.close(); });
    dlg.addEventListener("close", () => dlg.remove());
    document.body.appendChild(dlg);
    return {
      dlg, body, foot, err, msg,
      open() { try { dlg.showModal(); } catch (_) { dlg.open = true; } },
      close() { dlg.close(); }
    };
  }

  /* ---------- schedule normalizing + preview + apply (shared by all three imports) ---------- */
  function normalizeSchedule(raw) {
    // Returns { body, reason }. Body is a valid POST /v1/schedules payload, always created paused.
    if (!raw || typeof raw !== "object") return { body: null, reason: "not a schedule" };
    const name = String(raw.name || raw.title || "").trim().slice(0, IE.nameMax);
    const prompt = typeof raw.prompt === "string" ? raw.prompt.trim() : "";
    if (!name) return { body: null, reason: "missing name" };
    if (!prompt) return { body: null, reason: "missing prompt" };
    if (prompt.length > IE.promptMaxChars || enc.encode(prompt).length > IE.promptMaxBytes) return { body: null, reason: "prompt longer than FW's limit" };
    const provider = IE.providers.includes(String(raw.provider || "").toLowerCase()) ? String(raw.provider).toLowerCase() : "auto";
    const body = { name, prompt, provider, enabled: false };
    const cron = typeof raw.cron === "string" ? raw.cron.trim().replace(/\s+/g, " ") : "";
    const secs = Math.floor(Number(raw.every_secs));
    if ((raw.cadence === "cron" || (!raw.cadence && cron)) && IE.cronRe.test(cron)) Object.assign(body, { cadence: "cron", cron });
    else if (Number.isFinite(secs) && secs >= IE.minEverySecs) Object.assign(body, { cadence: "interval", every_secs: secs });
    else return { body: null, reason: "no usable schedule (needs every_secs ≥ 60 or a 5-field cron)" };
    return { body, reason: /\[redacted\]/.test(prompt) ? "prompt has a [redacted] mask; edit it after import" : null };
  }
  function scheduleDetail(b) {
    if (!b) return "";
    return (b.cadence === "cron" ? "cron " + b.cron : "every " + (b.every_secs % 3600 === 0 ? b.every_secs / 3600 + " h" : b.every_secs % 60 === 0 ? b.every_secs / 60 + " min" :
      b.every_secs + " s")) + " · " + b.provider;
  }
  function renderPreview(box, items) {
    // items: [{ title, detail, importable, reason, fw_schedule, kind }]
    box.replaceChildren();
    const boxes = [];
    items.forEach((it) => {
      const row = el("label", "ie-item");
      const cb = el("input");
      cb.type = "checkbox";
      const ok = !!(it.importable && it.fw_schedule);
      cb.disabled = !ok;
      cb.checked = ok && !it.reason; // anything with a warning starts unticked
      if (!ok) row.dataset.off = "1";
      const main = el("div", "ie-item-main");
      main.appendChild(el("span", "ie-item-title", (it.kind && it.kind !== "schedule" ? "[" + it.kind.replace("_", " ") + "] " : "") + String(it.title || "Untitled")));
      if (it.detail) main.appendChild(el("span", "ie-item-sub mono", String(it.detail)));
      if (it.reason) { const r = el("span", "ie-item-sub", String(it.reason)); r.dataset.tone = ok ? "warn" : ""; main.appendChild(r); }
      row.append(cb, main);
      box.appendChild(row);
      if (ok) boxes.push({ cb, body: it.fw_schedule });
    });
    return () => boxes.filter((b) => b.cb.checked).map((b) => b.body);
  }
  async function applySchedules(bodies, d, applyBtn) {
    if (!bodies.length) { d.err.textContent = "Tick at least one schedule to import."; return; }
    d.err.textContent = "";
    applyBtn.disabled = true;
    let ok = 0;
    const fails = [];
    for (const b of bodies) {
      setMsg(d.msg, "Importing " + (ok + fails.length + 1) + " of " + bodies.length + "…");
      try { await postJson(IE.api.fw, b); ok += 1; } catch (e) { fails.push(b.name + ": " + e.message); }
    }
    try {
      const res = await fetch(IE.api.fw, { cache: "no-store" });
      const st = await res.json();
      if (window.fwUxW4 && typeof window.fwUxW4.renderFws === "function") window.fwUxW4.renderFws(st, true);
    } catch (_) { /* the next live tick re-renders */ }
    setMsg(d.msg, "Imported " + ok + " schedule" + (ok === 1 ? "" : "s") + " as PAUSED FW schedules. Review and resume them under Fleet → Scheduled Tasks.", ok ? "ok" : "");
    if (fails.length) d.err.textContent = "Not imported: " + fails.slice(0, 5).join(" · ") + (fails.length > 5 ? " · +" + (fails.length - 5) + " more" : "");
    applyBtn.disabled = false;
    setStatus(ok ? "Imported " + ok + " paused schedule" + (ok === 1 ? "" : "s") + "." : "", ok ? "ok" : "");
  }
  function sourceInputs(d, accept, label) {
    const ta = el("textarea", "fws-input fws-prompt mono");
    ta.rows = 10;
    ta.placeholder = label;
    const file = el("input", "ie-file");
    file.type = "file"; file.accept = accept;
    file.setAttribute("aria-label", "Upload a file");
    file.addEventListener("change", async () => {
      const f = file.files && file.files[0];
      if (!f) return;
      if (f.size > IE.fileMaxBytes) { d.err.textContent = "That file is over " + kb(IE.fileMaxBytes) + "."; return; }
      try { ta.value = await f.text(); d.err.textContent = ""; } catch (_) { d.err.textContent = "Couldn't read that file."; }
    });
    return { ta, file };
  }
  async function aiSchedules(text, hint) {
    const routing = window.FW_AI_ROUTING;
    if (!routing || typeof routing.runJson !== "function") throw new Error("AI routing isn't loaded yet. Reload the page and try again.");
    let src = String(text || "");
    const cut = src.length > IE.aiSourceMaxChars;
    if (cut) src = src.slice(0, IE.aiSourceMaxChars);
    const res = await routing.runJson("create",
      "Convert this " + hint + " into Fleet Watch recurring schedules. Return {\"schedules\":[{\"name\":string (≤96 chars)," +
      "\"prompt\":string (the exact task text),\"cadence\":\"interval\"|\"cron\",\"every_secs\":integer ≥60 (interval only)," +
      "\"cron\":\"5-field cron, Pacific time\" (cron only),\"provider\":\"auto\"}]}. Keep prompts verbatim. Skip anything that is not a recurring task." +
      " Return at most " + IE.maxItems + " schedules. Source:\n" + src);
    const arr = res.json && Array.isArray(res.json.schedules) ? res.json.schedules.slice(0, IE.maxItems) : [];
    return { arr, cut, via: "low-tier " + routing.describe(res.route) + (res.fallbackNote ? " (answered by local fallback)" : "") };
  }
  function itemsFromRaw(arr) {
    return arr.map((raw) => {
      const n = normalizeSchedule(raw);
      return { kind: "schedule", title: (raw && (raw.name || raw.title)) || "Untitled", detail: scheduleDetail(n.body), importable: !!n.body, reason: n.reason, fw_schedule: n.body };
    });
  }

  /* ---------- deterministic parser for Fleet Watch's own "Export Configs (MD)" format ---------- */
  function t3ToFw(sched) {
    if (!sched || typeof sched !== "object") return null;
    if (sched.type === "interval" && Number(sched.everyMs) > 0) return { cadence: "interval", every_secs: Math.max(IE.minEverySecs, Math.floor(Number(sched.everyMs) / 1000)) };
    if (sched.type === "fixed_time") {
      const m = /^(\d{1,2}):(\d{2})$/.exec(String(sched.timeOfDay || ""));
      if (!m) return null;
      const days = Array.isArray(sched.weekdays) && sched.weekdays.length ? Array.from(new Set(sched.weekdays)).sort((a, b) => a - b).join(",") : "*";
      return { cadence: "cron", cron: Number(m[2]) + " " + Number(m[1]) + " * * " + days };
    }
    return null;
  }
  function parseExportMd(text) {
    const lines = String(text || "").replace(/\r\n?/g, "\n").split("\n");
    const out = [];
    let inSched = false, fence = null, cur = null, buf = [];
    const flush = () => { if (cur) out.push(cur); cur = null; };
    for (const line of lines) {
      if (fence) {
        if (line.trim() === fence) { if (cur && cur.prompt == null) cur.prompt = buf.join("\n"); fence = null; buf = []; }
        else buf.push(line);
        continue;
      }
      const f = /^(`{3,}|~{3,})[\w-]*\s*$/.exec(line.trim());
      if (f) { fence = f[1]; buf = []; continue; }
      if (/^##\s/.test(line)) { flush(); inSched = /^##\s+Scheduled Tasks\s*$/i.test(line); continue; }
      if (!inSched) continue;
      if (/^###\s/.test(line)) { flush(); continue; }
      const h = /^####\s+(.+?)\s*$/.exec(line);
      if (h) { flush(); cur = { name: h[1], source: "", provider: "auto", prompt: null, sched: null, fw: null }; continue; }
      if (!cur) continue;
      let m;
      if ((m = /^-\s+Source:\s*(.+)$/.exec(line))) cur.source = m[1].trim();
      else if ((m = /^-\s+Provider:\s*(\S+)/.exec(line))) cur.provider = m[1].trim();
      else if ((m = /^-\s+Schedule JSON:\s*`(.+)`\s*$/.exec(line))) { try { cur.sched = JSON.parse(m[1]); } catch (_) { cur.sched = null; } }
      else if ((m = /^-\s+Schedule:\s*every\s+(\d+)\s*s\s*$/.exec(line))) cur.fw = { cadence: "interval", every_secs: Number(m[1]) };
      else if ((m = /^-\s+Schedule:\s*cron\s+`([^`]+)`/.exec(line))) cur.fw = { cadence: "cron", cron: m[1] };
    }
    flush();
    return out.map((c) => {
      const cad = c.fw || t3ToFw(c.sched);
      if (!cad) return { kind: "schedule", title: c.name, detail: c.sched ? String(c.sched.type || "") : "", importable: false, reason: (c.sched && c.sched.type ? c.sched.type :
        "this") + " schedule has no FW equivalent", fw_schedule: null };
      const n = normalizeSchedule(Object.assign({ name: c.name, prompt: c.prompt || "", provider: c.provider }, cad));
      return { kind: "schedule", title: c.name, detail: (c.source ? c.source + " · " : "") + scheduleDetail(n.body), importable: !!n.body, reason: n.reason, fw_schedule: n.body };
    });
  }

  /* ---------- Board Settings: browser layout/look keys + the server tile layout ---------- */
  function gatherBoard() {
    const browser = {}, dropped = [];
    IE.boardKeys.forEach((k) => {
      let v = null;
      try { v = localStorage.getItem(k); } catch (_) { v = null; }
      if (typeof v !== "string") return;
      if (enc.encode(v).length > IE.boardValueMaxBytes) dropped.push(k);
      else browser[k] = v;
    });
    return { browser, dropped };
  }
  function jsonOk(v) {
    if (!/^\s*[[{]/.test(v)) return true;
    try { JSON.parse(v); return true; } catch (_) { return false; }
  }
  function parseBoardMd(text) {
    // Reads the JSON block under "## Board Settings". Returns null when there is none.
    const lines = String(text || "").replace(/\r\n?/g, "\n").split("\n");
    let inBoard = false, fence = null, buf = null;
    for (const line of lines) {
      if (fence) {
        if (line.trim() === fence) { if (buf) break; fence = null; }
        else if (buf) buf.push(line);
        continue;
      }
      const f = /^(`{3,}|~{3,})([\w-]*)\s*$/.exec(line.trim());
      if (f) { fence = f[1]; if (inBoard && f[2].toLowerCase() === "json") buf = []; continue; }
      if (/^##\s/.test(line)) inBoard = /^##\s+Board Settings\s*$/i.test(line);
    }
    if (!buf) return null;
    let obj = null;
    try { obj = JSON.parse(buf.join("\n")); } catch (_) { return { error: "The Board Settings block isn't valid JSON.", browser: {}, gridLayout: null, skipped: [] }; }
    if (!obj || obj.format !== IE.boardFormat || !obj.browser || typeof obj.browser !== "object" || Array.isArray(obj.browser)) {
      return { error: "The Board Settings block isn't in Fleet Watch's format.", browser: {}, gridLayout: null, skipped: [] };
    }
    const browser = {}, skipped = [];
    Object.keys(obj.browser).forEach((k) => {
      const v = obj.browser[k];
      if (IE.boardKeys.includes(k) && typeof v === "string" && enc.encode(v).length <= IE.boardValueMaxBytes && jsonOk(v)) browser[k] = v;
      else skipped.push(k);
    });
    const g = obj.server && Array.isArray(obj.server.grid_layout) ? obj.server.grid_layout.filter((id) => typeof id === "string") : [];
    return { error: null, browser, gridLayout: g.length ? g : null, skipped };
  }
  function renderBoardItem(box, board) {
    // Adds the Board Settings row to the top of an import preview. Returns its checkbox, or null when nothing applies.
    const n = Object.keys(board.browser).length;
    const ok = !board.error && (n > 0 || !!board.gridLayout);
    const row = el("label", "ie-item");
    const cb = el("input");
    cb.type = "checkbox"; cb.disabled = !ok; cb.checked = ok;
    if (!ok) row.dataset.off = "1";
    const main = el("div", "ie-item-main");
    main.appendChild(el("span", "ie-item-title", "[board settings] Board Settings"));
    if (!board.error) main.appendChild(el("span", "ie-item-sub mono", n + " browser setting" + (n === 1 ? "" : "s") + (board.gridLayout ? " · server tile layout (" +
      board.gridLayout.length + " tiles)" : "")));
    const sk = board.skipped.length ? " Skipped: " + board.skipped.slice(0, 5).join(", ") + (board.skipped.length > 5 ? " +" + (board.skipped.length - 5) + " more" : "") + "." : "";
    const why = el("span", "ie-item-sub", (board.error || (ok ? "Replaces this browser's layout, theme and panels. Reload the page afterwards." : "Nothing to import.")) + sk);
    why.dataset.tone = ok ? "warn" : "";
    main.appendChild(why);
    row.append(cb, main);
    box.prepend(row);
    return ok ? cb : null;
  }
  async function applyBoard(board) {
    let n = 0;
    const fails = [];
    Object.keys(board.browser).forEach((k) => {
      try { localStorage.setItem(k, board.browser[k]); n += 1; } catch (_) { fails.push(k); }
    });
    let server = false;
    if (board.gridLayout) {
      try { await postJson(IE.api.toggles, { grid_layout: board.gridLayout }); server = true; }
      catch (e) { fails.push("server tile layout (" + e.message + ")"); }
    }
    return { n, server, fails };
  }

  /* ---------- dialogs ---------- */
  function openServiceImport() {
    const d = makeDialog("fwIeServiceDlg", "Import from Service");
    d.body.appendChild(el("p", "ie-dlg-text",
      "Pick a connected service. Fleet Watch lists what it found there; schedules you tick are added as PAUSED FW schedules. Skills and agent files " +
        "are listed for reference and stay where they are."));
    const seg = el("div", "ie-seg");
    seg.setAttribute("role", "radiogroup");
    seg.setAttribute("aria-label", "Service");
    const box = el("div", "ie-preview");
    let getSel = () => [];
    const apply = btn("Import selected (paused)", "is-accent", () => applySchedules(getSel(), d, apply));
    apply.disabled = true;
    const segBtns = IE.services.map(([key, label]) => {
      const b = btn(label, "", async () => {
        segBtns.forEach((x) => { x.classList.toggle("is-accent", x === b); x.setAttribute("aria-checked", x === b ? "true" : "false"); x.disabled = true; });
        d.err.textContent = "";
        setMsg(d.msg, "Scanning " + label + "…");
        box.replaceChildren();
        apply.disabled = true;
        try {
          const res = await postJson(IE.api.service, { service: key });
          const items = Array.isArray(res.items) ? res.items : [];
          getSel = renderPreview(box, items);
          const n = items.filter((i) => i.importable).length;
          setMsg(d.msg, items.length ? "Found " + items.length + " item" + (items.length === 1 ? "" : "s") + " in " + label + "; " + n + " can be imported as schedules." :
            "Nothing found in " + label + ".");
          apply.disabled = !n;
        } catch (e) {
          d.err.textContent = "Scan failed: " + e.message;
          setMsg(d.msg, "");
        } finally {
          segBtns.forEach((x) => { x.disabled = false; });
        }
      });
      b.setAttribute("role", "radio");
      b.setAttribute("aria-checked", "false");
      seg.appendChild(b);
      return b;
    });
    d.body.append(seg, box);
    d.foot.append(btn("Cancel", "", () => d.close()), apply);
    d.open();
  }
  function openTextImport(mode) {
    const md = mode === "md";
    const d = makeDialog("fwIeTextDlg", md ? "Import Using MD (AI Assisted)" : "Import Using Fully AI");
    d.body.appendChild(el("p", "ie-dlg-text", md
      ? "Paste or upload a Markdown config file. Fleet Watch's own “Export Configs (MD)” files are read directly, including Board Settings; any other " +
        "Markdown is read by the low-tier AI model. You'll see a preview before anything is added."
      : "Paste or upload any config, notes or schedule list (Markdown, JSON, YAML, crontab, plain text). The low-tier AI model turns it into " +
        "schedules. You'll see a preview before anything is added."));
    const src = sourceInputs(d, md ? ".md,.markdown,.txt" : ".md,.markdown,.txt,.json,.yaml,.yml,.toml,.cron,.csv", md ? "Paste Markdown here…" : "Paste the config or notes here…");
    const box = el("div", "ie-preview");
    let getSel = () => [];
    let board = null, boardCb = null;
    // Schedules come in paused; Board Settings (when ticked) are written to this browser first.
    const apply = btn("Import selected", "is-accent", async () => {
      const bodies = getSel();
      const doBoard = !!(board && boardCb && boardCb.checked);
      if (!doBoard && !bodies.length) { d.err.textContent = "Tick at least one item to import."; return; }
      d.err.textContent = "";
      let note = "", fails = [];
      if (doBoard) {
        apply.disabled = true;
        setMsg(d.msg, "Applying board settings…");
        const r = await applyBoard(board);
        fails = r.fails;
        note = "Board settings applied (" + r.n + " browser setting" + (r.n === 1 ? "" : "s") + (r.server ? " + server tile layout" : "") + "). Reload the page to see them.";
        boardCb.checked = false; boardCb.disabled = true;
        if (!d.foot.querySelector(".ie-reload")) d.foot.insertBefore(btn("Reload page", "ie-reload", () => location.reload()), apply);
        apply.disabled = false;
      }
      if (bodies.length) await applySchedules(bodies, d, apply);
      if (note) {
        setMsg(d.msg, note + (bodies.length ? " " + d.msg.textContent : ""), "ok");
        if (fails.length) d.err.textContent = (d.err.textContent ? d.err.textContent + " · " : "") + "Board settings not applied: " + fails.join(", ");
        setStatus(note, "ok");
      }
    });
    apply.disabled = true;
    const go = btn(md ? "Parse + Preview" : "Convert with AI", "", async () => {
      const text = src.ta.value;
      d.err.textContent = "";
      box.replaceChildren();
      apply.disabled = true;
      board = null; boardCb = null;
      if (!text.trim()) { d.err.textContent = "Paste text or upload a file first."; return; }
      go.disabled = true;
      try {
        let items = md ? parseExportMd(text) : [];
        board = parseBoardMd(text);
        let via = "Fleet Watch export format";
        if (!items.length && !(md && board)) {
          setMsg(d.msg, "Asking the low-tier AI model…");
          const ai = await aiSchedules(text, md ? "Markdown config" : "config or notes");
          items = itemsFromRaw(ai.arr);
          via = ai.via + (ai.cut ? " · only the first " + IE.aiSourceMaxChars + " characters were read" : "");
        }
        getSel = renderPreview(box, items);
        boardCb = board ? renderBoardItem(box, board) : null;
        const n = items.filter((i) => i.importable).length;
        const found = items.length ? "Found " + items.length + " schedule" + (items.length === 1 ? "" : "s") + " (" + n + " importable)" : "No schedules found";
        setMsg(d.msg, (board ? (board.error ? "Board Settings block unreadable · " : "Found Board Settings · ") : "") + found + " · read by " + via + ".");
        apply.disabled = !(n || boardCb);
      } catch (e) {
        d.err.textContent = "Couldn't read that: " + e.message;
        setMsg(d.msg, "");
      } finally {
        go.disabled = false;
      }
    });
    d.body.append(fieldWrap("Source", src.ta), src.file, go, box);
    d.foot.append(btn("Cancel", "", () => d.close()), apply);
    d.open();
  }
