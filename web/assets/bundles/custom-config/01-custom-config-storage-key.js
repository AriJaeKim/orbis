(function initCustomFleetConfigs() {
  "use strict";

  const CUSTOM_CONFIG_STORAGE_KEY = "fw_custom_fleet_configs_v1";
  const CUSTOM_CONFIG_SCHEMA_VERSION = 1;
  const CUSTOM_CONFIG_API_TIMEOUT_MS = 7000;
  const CUSTOM_CONFIG_MAX_NAME_LEN = 96;
  const CUSTOM_CONFIG_MAX_BODY_LEN = 8000;
  const CUSTOM_CONFIG_DELETE_ARM_MS = 3200;
  const DEFAULT_PACE_5H_CAP_PCT = 80;
  const DEFAULT_PACE_WEEKLY_CAP_PCT = 85;
  const DEFAULT_PACE_RESERVE_PCT = 15;
  const DEFAULT_SCHED_INTERVAL_SECS = 3600;
  const DOMAIN_KEYS = ["hooks", "skills", "schedules", "rag", "pace", "safety"];

  const BASE_PROVIDER_OPTIONS = [
    { value: "auto", label: "Auto (pace-aware / local Bonsai)" },
    { value: "claude", label: "Claude" },
    { value: "codex", label: "Codex" },
    { value: "gemini", label: "Gemini" },
    { value: "bonsai", label: "Bonsai (Local)" },
    { value: "ollama", label: "Ollama (Local)" }
  ];

  const DOMAIN_SCHEMAS = {
    hooks: {
      key: "hooks",
      label: "Custom Hook",
      plural: "Custom Hooks",
      jsonSubsystem: "hooks",
      supportsDaemonApi: true,
      fields: [
        { key: "name", label: "Hook Name", type: "text", required: true, placeholder: "e.g. Pre-Commit Guard" },
        { key: "trigger", label: "Trigger Event", type: "select", required: true, half: true, defaultVal: "PreToolUse", options: ["PreToolUse", "PostToolUse", "SessionStart", "Stop", "Custom"] },
        { key: "matcher", label: "Matcher / Pattern", type: "text", half: true, mono: true, placeholder: "e.g. Bash|Write or *.ts" },
        { key: "command", label: "Command / Script", type: "textarea", required: true, mono: true, placeholder: "e.g. python scripts/hook_guard.py" }
      ],
      titleOf: (e) => e.name || "Untitled Hook",
      summaryOf: (e) => [e.trigger || "PreToolUse", e.matcher ? ("match: " + e.matcher) : "", e.command ? String(e.command).slice(0, 72) : ""].filter(Boolean).join(" · ")
    },
    skills: {
      key: "skills",
      label: "Custom Skill",
      plural: "Custom Skills",
      jsonSubsystem: "skills",
      supportsDaemonApi: true,
      fields: [
        { key: "name", label: "Slug / Name", type: "text", required: true, mono: true, placeholder: "e.g. release-checklist" },
        { key: "description", label: "Description", type: "text", required: true, placeholder: "Short description of when agents should use this skill" },
        { key: "instructions", label: "Markdown Instructions (SKILL.md body)", type: "textarea", required: true, mono: true, placeholder: "# Steps\n1. Inspect workspace...\n2. Run verification..." }
      ],
      titleOf: (e) => "/" + (e.name || "custom-skill"),
      summaryOf: (e) => [e.description || "", e.instructions ? (String(e.instructions).length + " chars SKILL.md") : ""].filter(Boolean).join(" · ")
    },
    schedules: {
      key: "schedules",
      label: "Custom Schedule",
      plural: "Custom Schedules",
      jsonSubsystem: "schedules",
      supportsDaemonApi: true,
      fields: [
        { key: "name", label: "Schedule Name", type: "text", required: true, placeholder: "e.g. Morning Fleet Health Check" },
        { key: "cadence", label: "Cadence / Cron", type: "text", required: true, half: true, mono: true, defaultVal: "hourly", placeholder: "every 30m, hourly, daily, or 0 9 * * *" },
        { key: "provider", label: "Provider", type: "provider_select", required: true, half: true, defaultVal: "auto" },
        { key: "execution_mode", label: "Execution Mode", type: "select", half: true, defaultVal: "console", options: ["console", "delegate", "direct"],
          labels: { console: "Main Console (uses target thread's provider and model)", delegate: "Subagent (Delegate)", direct: "Direct CLI" } },
        { key: "route", label: "Route", type: "select", half: true, defaultVal: "work_thread", options: ["work_thread", "backlog", "thread"],
          labels: { work_thread: "Dedicated Work Thread", backlog: "Backlog (No AI run)", thread: "Specific Thread (Legacy)" } },
        { key: "target_thread_id", label: "Target Thread (Specific Thread route)", type: "text", half: true, defaultVal: "" },
        { key: "actions_mode", label: "Actions", type: "select", half: true, defaultVal: "off", options: ["off", "backlog", "review"],
          labels: { off: "Off", backlog: "Materialize to Backlog", review: "Queue for Review" } },
        { key: "backlog_repo", label: "Backlog Repo (route or actions)", type: "text", half: true, placeholder: "owner/repo" },
        { key: "prompt", label: "Prompt", type: "textarea", required: true, mono: true, placeholder: "Exact prompt executed on each scheduled run…" }
      ],
      titleOf: (e) => e.name || "Untitled Schedule",
      summaryOf: (e) => [e.cadence || "hourly", "provider:" + (e.provider || "auto"), e.prompt ? String(e.prompt).slice(0, 64) : ""].filter(Boolean).join(" · ")
    },
    rag: {
      key: "rag",
      label: "Custom RAG Source",
      plural: "Custom RAG Sources",
      jsonSubsystem: "rag",
      supportsDaemonApi: false,
      fields: [
        { key: "label", label: "Label", type: "text", required: true, placeholder: "e.g. Product Docs or Local Qdrant" },
        { key: "sourceType", label: "Source Type", type: "select", required: true, half: true, defaultVal: "Local Folder", options: ["Local Folder", "Git Repo", "Custom HTTP Endpoint"] },
        { key: "engineMode", label: "Engine Mode", type: "select", required: true, half: true, defaultVal: "Hybrid FTS5 + Local BGE-Small", options: [
          "Hybrid FTS5 + Local BGE-Small", "1-Bit Binary Compact", "FTS5 Keyword-Only", "Custom HTTP / External", "Off"] },
        { key: "pathOrUrl", label: "Path / URL", type: "text", required: true, mono: true, placeholder: "C:/repo/docs, https://github.com/org/repo, or http://127.0.0.1:6333" }
      ],
      titleOf: (e) => e.label || "Untitled RAG Source",
      summaryOf: (e) => [e.sourceType || "Local Folder", e.engineMode || "", e.pathOrUrl || ""].filter(Boolean).join(" · ")
    },
    pace: {
      key: "pace",
      label: "Custom Pace Profile",
      plural: "Custom Pace Profiles",
      jsonSubsystem: "pace",
      supportsDaemonApi: false,
      fields: [
        { key: "name", label: "Profile Name", type: "text", required: true, placeholder: "e.g. Balanced Overnight or Strict Reserve" },
        { key: "mode", label: "Mode", type: "select", required: true, half: true, defaultVal: "Normal", options: ["Normal", "Conservative", "Catch-Up", "Custom"] },
        { key: "cap5h", label: "5h Soft Cap %", type: "number", required: true, half: true, min: 0, max: 100, defaultVal: DEFAULT_PACE_5H_CAP_PCT },
        { key: "capWeekly", label: "Weekly Soft Cap %", type: "number", required: true, half: true, min: 0, max: 100, defaultVal: DEFAULT_PACE_WEEKLY_CAP_PCT },
        { key: "reservePct", label: "Reserve %", type: "number", required: true, half: true, min: 0, max: 100, defaultVal: DEFAULT_PACE_RESERVE_PCT }
      ],
      titleOf: (e) => e.name || "Untitled Pace Profile",
      summaryOf: (e) => (e.mode || "Normal") + " · 5h cap " + e.cap5h + "% · Weekly cap " + e.capWeekly + "% · Reserve " + e.reservePct + "%"
    },
    safety: {
      key: "safety",
      label: "Custom Safety Rule",
      plural: "Custom Safety Rules",
      jsonSubsystem: "safety",
      supportsDaemonApi: false,
      fields: [
        { key: "name", label: "Rule Name", type: "text", required: true, placeholder: "e.g. Guard Production Secrets" },
        { key: "scope", label: "Scope / File Path", type: "text", required: true, half: true, mono: true, placeholder: "e.g. .env*, deploy/**, or git push" },
        { key: "mode", label: "Mode", type: "select", required: true, half: true, defaultVal: "Warn", options: ["Transparent Log", "Warn", "Require Confirm"] },
        { key: "notes", label: "Notes", type: "textarea", required: false, placeholder: "Context, exceptions, or guidance for agents…" }
      ],
      titleOf: (e) => e.name || "Untitled Safety Rule",
      summaryOf: (e) => [e.mode || "Warn", e.scope || "", e.notes ? String(e.notes).slice(0, 64) : ""].filter(Boolean).join(" · ")
    }
  };

  const dlg = document.getElementById("fwCustomConfigDialog");
  const dlgLed = document.getElementById("fwCfgDlgLed");
  const dlgTitle = document.getElementById("fwCfgDlgTitle");
  const dlgDomainTag = document.getElementById("fwCfgDlgDomainTag");
  const dlgForm = document.getElementById("fwCfgDlgForm");
  const dlgFields = document.getElementById("fwCfgDlgFields");
  const dlgEnabledToggle = document.getElementById("fwCfgDlgEnabledToggle");
  const dlgEnabledSub = document.getElementById("fwCfgDlgEnabledSub");
  const dlgFeedback = document.getElementById("fwCfgDlgFeedback");
  const dlgJsonBtn = document.getElementById("fwCfgDlgJsonBtn");
  const dlgDeleteBtn = document.getElementById("fwCfgDlgDeleteBtn");
  const dlgCancelBtn = document.getElementById("fwCfgDlgCancelBtn");
  const dlgCloseBtn = document.getElementById("fwCfgDlgCloseBtn");
  const dlgSaveBtn = document.getElementById("fwCfgDlgSaveBtn");

  let activeDomain = "hooks";
  let activeEditingId = null;
  let activeFieldControls = {};
  let armedDeleteKey = "";
  let armedDeleteTimer = 0;

  function toast(msg) {
    if (typeof window.showToast === "function") window.showToast(msg);
  }

  function setFeedback(msg, tone) {
    if (!dlgFeedback) return;
    dlgFeedback.textContent = msg || "";
    dlgFeedback.classList.remove("is-ok", "is-warn", "is-err");
    if (tone) dlgFeedback.classList.add(tone);
  }

  function makeEmptyStore() {
    const out = { version: CUSTOM_CONFIG_SCHEMA_VERSION };
    DOMAIN_KEYS.forEach((k) => { out[k] = []; });
    return out;
  }

  function readStore() {
    const fallback = makeEmptyStore();
    try {
      const raw = localStorage.getItem(CUSTOM_CONFIG_STORAGE_KEY);
      if (!raw) return fallback;
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return fallback;
      DOMAIN_KEYS.forEach((k) => {
        fallback[k] = Array.isArray(parsed[k]) ? parsed[k] : [];
      });
      return fallback;
    } catch (_) {
      return fallback;
    }
  }

  function writeStore(store) {
    const safe = makeEmptyStore();
    DOMAIN_KEYS.forEach((k) => {
      safe[k] = Array.isArray(store && store[k]) ? store[k] : [];
    });
    try {
      localStorage.setItem(CUSTOM_CONFIG_STORAGE_KEY, JSON.stringify(safe));
    } catch (_) {}
    return safe;
  }

  function slugify(raw) {
    return String(raw || "")
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9._-]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 48);
  }

  function getProviderOptions() {
    const opts = BASE_PROVIDER_OPTIONS.slice();
    const seen = new Set(opts.map((o) => o.value));
    try {
      const savedCustom = JSON.parse(localStorage.getItem("fw_custom_providers_v1") || "[]");
      if (Array.isArray(savedCustom)) {
        savedCustom.forEach((p) => {
          const id = String((p && (p.id || p.name)) || "").trim();
          if (id && !seen.has(id)) {
            seen.add(id);
            opts.push({ value: id, label: String(p.name || id) + " (Custom)" });
          }
        });
      }
    } catch (_) {}
    return opts;
  }

  const MIN_SCHED_INTERVAL_SECS = 60;
  const CRON_FIELD_BOUNDS = [[0, 59], [0, 23], [1, 31], [1, 12], [0, 6]];
  function isValidCronField(raw, min, max) {
    const trimmed = String(raw || "").trim();
    if (!trimmed) return false;
    for (const part of trimmed.split(",")) {
      const p = part.trim();
      if (!p) return false;
      const slashParts = p.split("/");
      if (slashParts.length > 2) return false;
      const rangePart = slashParts[0];
      if (slashParts.length === 2) {
        if (!/^\d+$/.test(slashParts[1])) return false;
        const step = parseInt(slashParts[1], 10);
        if (!Number.isFinite(step) || step < 1 || step > Math.max(max, 1)) return false;
      }
      if (rangePart === "*") continue;
      if (rangePart.includes("-")) {
        const dashParts = rangePart.split("-");
        if (dashParts.length !== 2 || !/^\d+$/.test(dashParts[0]) || !/^\d+$/.test(dashParts[1])) return false;
        const s = parseInt(dashParts[0], 10);
        const e = parseInt(dashParts[1], 10);
        if (s < min || e > max || s > e) return false;
      } else {
        if (!/^\d+$/.test(rangePart)) return false;
        const v = parseInt(rangePart, 10);
        if (v < min || v > max) return false;
      }
    }
    return true;
  }
  function parseScheduleCadence(raw) {
    const txt = String(raw || "").trim();
    if (!txt) {
      return { valid: false, error: "Cadence is required (e.g. hourly, daily, every 30m, or a 5-field cron like 0 9 * * *)." };
    }
    const low = txt.toLowerCase();
    if (low === "hourly" || low === "every 1h") {
      return { valid: true, cadence: "interval", every_secs: DEFAULT_SCHED_INTERVAL_SECS, label: "hourly" };
    }
    if (low === "daily" || low === "every 24h" || low === "every 1d") {
      return { valid: true, cadence: "interval", every_secs: 86400, label: "daily" };
    }
    const mMatch = low.match(/^every\s+(\d+)\s*(s|sec|secs|m|min|mins|h|hr|hrs|d|day|days)$/);
    if (mMatch) {
      const n = parseInt(mMatch[1], 10);
      const u = mMatch[2][0];
      const mult = u === "s" ? 1 : (u === "m" ? 60 : (u === "h" ? 3600 : 86400));
      const secs = n * mult;
      if (!Number.isFinite(n) || n <= 0 || !Number.isFinite(secs) || secs < MIN_SCHED_INTERVAL_SECS) {
        return { valid: false, error: "Interval must be at least 60 seconds (e.g. every 1m, every 60s, hourly)." };
      }
      return { valid: true, cadence: "interval", every_secs: secs, label: txt };
    }
    const cronParts = txt.split(/\s+/);
    if (cronParts.length === 5 && cronParts.every((p, idx) => isValidCronField(p, CRON_FIELD_BOUNDS[idx][0], CRON_FIELD_BOUNDS[idx][1]))) {
      return { valid: true, cadence: "cron", cron: txt, label: txt };
    }
    return {
      valid: false,
      error: "Unsupported cadence “" + txt + "”. Use hourly, daily, every <N><s|m|h|d> (at least 60s), or a 5-field cron (e.g. 0 9 * * *)."
    };
  }

  async function apiJson(url, opts) {
    try {
      const req = Object.assign({ cache: "no-store", credentials: "same-origin" }, opts || {});
      if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function" && !req.signal) {
        req.signal = AbortSignal.timeout(CUSTOM_CONFIG_API_TIMEOUT_MS);
      }
      const res = await fetch(url, req);
      const text = await res.text();
      let data = null;
      try { data = text ? JSON.parse(text) : null; } catch (_) { data = text || null; }
      return { ok: res.ok, status: res.status, data };
    } catch (err) {
      return { ok: false, status: 0, error: String(err && err.message ? err.message : err) };
    }
  }

  // The daemon owns installed preferences and custom instructions. Old browser
  // drafts stay local until their owner explicitly saves them.
  let skillSnapshot = null;
  let skillBusy = false;
  let skillError = "";
  function skillEntries() {
    const drafts = readStore().skills;
    if (!skillSnapshot) return drafts;
    const { skills, instructions, catalog } = skillSnapshot;
    const saved = skills.filter(s => Object.hasOwn(instructions, s.id)).map(s => ({
      id: s.id, name: s.name, enabled: s.enabled, description: s.triggerDescription,
      instructions: instructions[s.id], sync_target: "daemon",
      sharing: sharingLabel(catalog.find(c => c.name === s.name.toLowerCase()))
    }));
    return saved.concat(drafts.filter(d => !saved.some(s => s.id === d.id)));
  }

  function sharingLabel(skill) {
    if (!skill || !skill.enabled) return "Off";
    return skill.providers.length ? skill.providers.join(" \u00b7 ") : "Blocked";
  }

  function renderSharedSkills() {
    const host = document.getElementById("fwSharedSkills");
    if (!host) return;
    host.replaceChildren();
    const note = document.createElement("div");
    note.className = "list-row-sub";
    note.textContent = skillError || (skillSnapshot
      ? "Changes apply to new private sessions. Blocked skills failed safety or size checks."
      : "Reading skills...");
    host.appendChild(note);
    for (const skill of skillSnapshot?.catalog || []) {
      if (skill.source === "Custom") continue;
      const row = document.createElement("div");
      row.className = "list-row";
      const main = document.createElement("div");
      main.className = "list-row-main";
      const title = document.createElement("div");
      title.className = "list-row-title mono";
      title.textContent = "/" + skill.name;
      const source = document.createElement("span");
      source.className = "tag mono";
      source.textContent = skill.source;
      title.appendChild(source);
      const desc = document.createElement("div");
      desc.className = "list-row-sub";
      desc.textContent = skill.root + " \u00b7 " + skill.desc;
      const badge = document.createElement("span");
      badge.className = "tag mono" + (skill.providers.length ? " ok" : "");
      badge.textContent = sharingLabel(skill);
      main.append(title, desc, badge);
      const toggle = document.createElement("button");
      toggle.type = "button";
      toggle.className = "hw-toggle";
      toggle.setAttribute("role", "switch");
      toggle.setAttribute("aria-label", "Share " + skill.name);
      toggle.setAttribute("aria-checked", String(skill.enabled));
      toggle.disabled = skillBusy;
      toggle.addEventListener("click", () => syncSkills({ name: skill.name,
        description: skill.desc, enabled: !skill.enabled }, "installed"));
      row.append(main, toggle);
      host.appendChild(row);
    }
  }

  function skillUpdate(data, entry, action) {
    const skills = data.skills.slice();
    const instructions = { ...data.instructions };
    const installed = action === "installed";
    const index = skills.findIndex(s => installed
      ? s.name.toLowerCase() === entry.name : s.id === entry.id);
    const previous = skills[index];
    if (previous && installed === Object.hasOwn(instructions, previous.id)) {
      throw new Error("Skill changed. Refresh before editing.");
    }
    if (action === "delete") {
      if (previous) skills.splice(index, 1);
      delete instructions[entry.id];
    } else {
      const name = previous && installed ? previous.name : entry.name;
      const id = previous?.id || entry.id || "installed-" + Date.now().toString(36);
      const next = { id, name, enabled: entry.enabled, path: ".agents/skills/" + name + "/SKILL.md",
        triggerDescription: installed ? (previous?.triggerDescription ?? entry.description.replace(/\s+/g, " ")) : entry.description };
      if (previous?.trustTier !== undefined) next.trustTier = previous.trustTier;
      if (previous) skills[index] = next;
      else skills.push(next);
      if (!installed) instructions[id] = entry.instructions;
    }
    return { skills, instructions };
  }

  async function syncSkills(entry, action) {
    if (skillBusy) return false;
    skillBusy = true;
    skillError = "";
    renderSharedSkills();
    try {
      const V1_ROUTES = window.V1_ROUTES || (await import("/assets/generated/v1-routes.js")).V1_ROUTES;
      let reply = await apiJson(V1_ROUTES.getSkills);
      if (!reply.ok || !Array.isArray(reply.data?.catalog)) throw new Error("Skills unavailable. Refresh to retry.");
      skillSnapshot = reply.data;
      if (entry) {
        const payload = skillUpdate(skillSnapshot, entry, action);
        reply = await apiJson(V1_ROUTES.putSkills, { method: "PUT",
          headers: { "Content-Type": "application/json" }, body: JSON.stringify(payload) });
        if (!reply.ok || !Array.isArray(reply.data?.catalog)) {
          throw new Error("Could not save skill. Check for duplicate names, secrets or invalid instructions.");
        }
        skillSnapshot = reply.data;
        if (entry.id) {
          const local = readStore();
          local.skills = local.skills.filter(d => d.id !== entry.id);
          writeStore(local);
        }
      }
      return true;
    } catch (err) {
      skillError = err.message;
      setFeedback(skillError, "is-err");
      toast(skillError);
      return false;
    } finally {
      skillBusy = false;
      renderCustomConfigLists("skills");
    }
  }

  window.fwSkillCatalog = () => skillSnapshot?.catalog;
  window.fwRefreshSkills = () => syncSkills();

  function syncEnabledToggleUi(enabled) {
    const on = Boolean(enabled);
    if (dlgEnabledToggle) dlgEnabledToggle.setAttribute("aria-checked", String(on));
    if (dlgEnabledSub) {
      dlgEnabledSub.textContent = on
        ? "Active — included in Fleet config & JSON inspector"
        : "Paused — kept in config & JSON inspector as disabled";
    }
  }

  function closeModal() {
    if (!dlg) return;
    try { dlg.close(); } catch (_) { dlg.open = false; }
  }

