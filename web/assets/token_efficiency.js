import { V1_ROUTES } from "./generated/v1-routes.js";

const names = { claude: "Claude Code", codex: "Codex", gemini: "Gemini" };
const limits = {
  enable_tool_search: ["Deferred tool search"],
  max_mcp_output_tokens: ["MCP output tokens", 1000, 100000],
  auto_compact_window: ["Auto-compact window", 50000, 500000],
  model_auto_compact_token_limit: ["Auto-compact tokens", 50000, 500000],
  tool_output_token_limit: ["Tool output tokens", 1000, 100000],
  model_reasoning_effort: ["Reasoning effort"]
};

function node(tag, text, parent) {
  const el = document.createElement(tag);
  el.textContent = text;
  parent.appendChild(el);
  return el;
}

function button(parent, label, handler) {
  const btn = node("button", label, parent);
  btn.type = "button";
  btn.className = "mini-btn";
  btn.addEventListener("click", handler);
  return btn;
}

function field(parent, key, current, recommended) {
  const [title, min, max] = limits[key];
  const label = node("label", title, parent);
  label.style.cssText = "display:grid;gap:4px;min-width:0";
  const effort = key === "model_reasoning_effort";
  const input = node(effort ? "select" : "input", "", label);
  input.name = key;
  input.style.cssText = "max-width:100%;box-sizing:border-box";
  if (effort) {
    for (const level of ["low", "medium", "high", "xhigh"]) {
      node("option", level, input).value = level;
    }
  } else if (min) {
    Object.assign(input, { type: "number", min, max, step: 1, required: true });
  } else {
    input.type = "checkbox";
  }
  const reset = () => {
    if (input.type === "checkbox") input.checked = recommended;
    else input.value = recommended;
  };
  reset();
  node("small", "Current " + (current ?? "unset") + " / Recommended " + recommended, label);
  return { read() {
    if (input.type === "checkbox") return input.checked;
    if (!min) return input.value;
    const value = input.valueAsNumber;
    if (!Number.isInteger(value) || value < min || value > max) {
      throw new Error(title + " must be an integer from " + min + " to " + max);
    }
    return value;
  }};
}

export async function mount(root, api) {
  if (!root) return;
  root.replaceChildren();
  node("strong", "Token Efficiency", root);
  node("small", "Inputs start at recommended values. Select providers to change. Drift compares current settings with recommendations.", root);
  const info = node("div", "", root);
  const form = node("fieldset", "", root);
  form.style.cssText = "border:0;padding:0;margin:0;min-width:0;display:grid;gap:10px";
  const list = node("div", "", form);
  const actions = node("div", "", form);
  actions.style.cssText = "display:flex;flex-wrap:wrap;gap:6px";
  const output = node("div", "", root);
  output.style.cssText = "white-space:pre-wrap;overflow-wrap:anywhere";
  output.setAttribute("role", "status");
  const editors = new Map();

  async function request(url, body) {
    const opts = body ? { method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body) } : undefined;
    const res = await api(url, opts);
    if (!res.ok || !res.data) throw new Error(res.data?.error?.code || "Request failed (HTTP " + res.status + ")");
    return res.data;
  }

  async function run(action) {
    if (form.disabled) return;
    form.disabled = true;
    output.textContent = "";
    try { await action(); }
    catch (err) { output.textContent += "\n" + err.message; }
    finally { form.disabled = false; }
  }

  function provider(row) {
    const id = row.provider;
    const card = node("div", "", list);
    card.style.cssText = "display:grid;gap:8px;padding:10px 0;border-bottom:1px solid #8885";
    const label = node("label", "", card);
    const selected = node("input", "", label);
    selected.type = "checkbox";
    selected.disabled = !!row.error || id === "gemini";
    node("strong", " " + names[id] + " / " + row.drift.replaceAll("_", " "), label);
    if (row.error) node("small", row.error.replaceAll("_", " "), card);
    if (id === "gemini") {
      node("small", "Inspection only. No settings will change.", card);
      return;
    }
    const grid = node("div", "", card);
    grid.style.cssText = "display:grid;grid-template-columns:repeat(auto-fit,minmax(min(150px,100%),1fr));gap:8px";
    const fields = {};
    for (const [key, value] of Object.entries(row.recommended)) {
      fields[key] = field(grid, key, row.current[key], value);
    }
    grid.addEventListener("input", () => {
      if (!selected.disabled) selected.checked = true;
      output.textContent = "";
    });
    selected.addEventListener("change", () => { output.textContent = ""; });
    editors.set(id, { selected, fields });
    if (!row.backups.length) return;
    const bar = node("div", "", card);
    const backups = node("select", "", bar);
    backups.setAttribute("aria-label", names[id] + " backup");
    backups.style.maxWidth = "100%";
    for (const backup of row.backups) {
      const [, stamp, hash, kind] = backup.split("-");
      const date = new Date(Number(stamp.slice(0, 13))).toLocaleString();
      const suffix = kind === "missing" ? " / undo creation" : "";
      node("option", date + " / " + hash.slice(0, 8) + suffix, backups).value = backup;
    }
    button(bar, "Restore Backup", () => run(async () => {
      const warning = backups.value.endsWith("-missing")
        ? "Remove the unchanged file created by Orbis?"
        : "Replace the entire settings file, including changes made since this backup?";
      if (!window.confirm(names[id] + " - " + warning)) return;
      await request(V1_ROUTES.postTokenEfficiencyRollback, { provider: id, backup_id: backups.value });
      output.textContent = names[id] + " restored.";
      await refresh();
    }));
  }

  async function refresh() {
    info.textContent = "Checking provider settings...";
    list.replaceChildren();
    editors.clear();
    try {
      const data = await request(V1_ROUTES.getTokenEfficiencyStatus);
      info.textContent = data.rtk_available ? "rtk detected on PATH" : "rtk not detected on PATH";
      data.providers.forEach(provider);
    } catch (err) {
      info.textContent = "Status unavailable. Refresh to retry.";
      throw err;
    }
  }

  async function apply(dryRun) {
    const body = { providers: [], dry_run: dryRun };
    for (const [id, editor] of editors) {
      if (editor.selected.disabled || !editor.selected.checked) continue;
      body.providers.push(id);
      body[id] = {};
      for (const [key, input] of Object.entries(editor.fields)) body[id][key] = input.read();
    }
    if (!body.providers.length) throw new Error("Select Claude Code or Codex first.");
    if (!dryRun && !window.confirm("Back up and apply settings for " +
      body.providers.map(id => names[id]).join(", ") + "? Missing files will be created.")) return;
    const data = await request(V1_ROUTES.postTokenEfficiencyApply, body);
    const lines = [dryRun ? "Preview only" : "Applied"];
    for (const change of data.changes) {
      lines.push(names[change.provider] + (change.diff.length ? "" : " / No changes"));
      for (const { field, before, after } of change.diff) {
        lines.push(limits[field][0] + "  " + (before ?? "unset") + " to " + after);
      }
      if (change.backup_id) lines.push("Backup " + change.backup_id);
    }
    output.textContent = lines.join("\n");
    if (!dryRun) await refresh();
  }

  button(actions, "Refresh", () => run(refresh));
  button(actions, "Preview Diff", () => run(() => apply(true)));
  button(actions, "Install / Apply", () => run(() => apply(false)));
  await run(refresh);
}
