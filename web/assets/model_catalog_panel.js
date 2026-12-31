/* Shared daemon dashboard and Tauri webview. No credentials in panel state. */
(function (host) {
  "use strict";
  const builtins = new Map([
    ["claudeAgent", "Claude"], ["codex", "Codex"], ["antigravity", "Antigravity / Gemini"],
    ["colab", "Colab · Tier-0 Qwen"], ["qwen4", "Local Qwen4"], ["ollama", "Ollama"],
    ["bonsai", "Bonsai"], ["freehand", "Freehand"]
  ]);
  const kinds = {
    "openai-compatible": "openai_compatible", "anthropic-compatible": "anthropic_compatible",
    "llama.cpp": "llamacpp", "vllm": "openai_compatible", "custom-http": "openai_compatible",
    "custom-cli": "custom_cli"
  };
  function providerPayload({id, name, preset, endpoint, apiKeyEnv, defaultModel}) {
    return {id, display_name: name, kind: kinds[preset] || preset, base_url: endpoint,
      api_key_env: apiKeyEnv || null, default_model: defaultModel || null};
  }
  function presetFor(kind) {
    return Object.keys(kinds).find(key => kinds[key] === kind) || kind;
  }
  function pacing(report) {
    if (!report || report.coverage_complete === false) return null;
    if (![report.remaining_cu, report.banked_cu, report.total_cu, report.used_cu].some(Number.isFinite)) return null;
    return {...report, ok: true, total_cu: report.total_cu ?? null,
      daily_used_pct: report.daily_used_pct ?? null};
  }
  function summary(status, report, local) {
    const amount = value => Number.isFinite(value) ? value + " CU" : "unknown";
    const budget = pacing(report);
    return [
      "Colab · " + (status?.status || "unknown") + " · " + (status?.gpu_tier || "tier unknown") +
        " · " + (status?.model || "model unknown"),
      "Runtime endpoint · " + (status?.endpoint_url || "unknown") +
        " · " + (status?.endpoint_health || "not probed"),
      "Planning balance · " + amount(budget?.remaining_cu ?? budget?.banked_cu) + " · today " +
        amount(status?.daily_settled_cu) + " / " + amount(status?.daily_cu_cap),
      "Total allocation " + amount(budget?.total_cu),
      "Pacing · " + (budget?.pace_level || "unknown") + " · " +
        (report?.coverage_complete === false ? "incomplete ledger" : report?.recommended_action || ""),
      status?.last_error,
      "Local LLM · " + (local?.status || "unknown") + " · " + (local?.model_label || local?.model_name || "model unknown") +
        (local?.port ? " · port " + local.port : ""), local?.message
    ].filter(Boolean).join("\n");
  }

  async function request(path, method = "GET", payload) {
    const options = {method, credentials: "same-origin", cache: "no-store", redirect: "error"};
    if (payload !== undefined) {
      options.headers = {"Content-Type": "application/json"};
      options.body = JSON.stringify(payload);
    }
    const response = await host.fetch(path, options);
    const data = await response.json().catch(() => null);
    if (!response.ok || !data || typeof data !== "object" || data.error) {
      const reason = data?.error?.message || data?.error?.code || data?.message || data?.error;
      throw new Error(path + " · HTTP " + response.status + " · " + (reason || "invalid response"));
    }
    return data;
  }

  function modelItem(provider, id) {
    // The registry accepts literal colons (Ollama tags), not percent escapes.
    if (![provider, id].every(value => /^[a-z0-9][a-z0-9_.:-]*$/i.test(value))) {
      throw new Error("Invalid model or provider ID");
    }
    return id + "?provider_id=" + provider;
  }
  function saveModel(payload, existing) {
    if (!existing) return request("/v1/models/registry", "POST", payload);
    return request("/v1/models/registry/" + modelItem(payload.provider_id, payload.model_id), "PUT", payload);
  }
  function probeModel({provider_id, model_id}) {
    if (!model_id) return request("/v1/models/registry/probe", "POST", {provider_id});
    return request("/v1/models/probe", "POST", {provider_id, model_id});
  }

  // Keep discovery availability separate from editable registry metadata.
  function inventory(data, providers, custom, registry, harnesses) {
    const groups = new Map();
    function group(id, label) {
      if (!groups.has(id)) groups.set(id, {id, label: label || id, models: new Map()});
      return groups.get(id);
    }
    function add(g, model) {
      const id = typeof model === "string" ? model : model?.id || model?.model_id;
      if (id && !g.models.has(id)) g.models.set(id, {model_id: id, provider_id: g.id});
    }
    for (const [id, label] of builtins) group(id, label);
    for (const [key, row] of Object.entries(providers?.providers || {})) {
      const g = group(row.id || key, row.display_name);
      if (row.enabled === false) g.state = "disabled";
      if (Array.isArray(row.models)) row.models.forEach(m => add(g, m));
    }
    for (const row of custom?.providers || []) {
      const g = group(row.id, row.display_name);
      g.endpoint = row.base_url;
      add(g, row.default_model);
      for (const model of row.ingested_models || []) add(g, model);
    }
    for (const [name, id] of harnesses || []) add(group(name), id);
    for (const row of data?.providers || []) {
      const g = group(row.provider);
      g.state ||= row.available ? row.source : "unavailable";
      if (row.available) for (const m of row.models || []) add(g, m);
    }
    for (const m of registry?.models || []) group(m.provider_id).models.set(m.model_id, m);
    return groups;
  }

  async function loadCatalog(refresh, errors) {
    async function read(label, operation) {
      try { return await operation; }
      catch (e) { errors.push(label + " · " + e.message); return null; }
    }
    const [data, providers, capabilities, custom] = await Promise.all([
      read("Discovery", refresh ? request("/v1/models/refresh", "POST", {}) : request("/v1/models/catalog")),
      read("Providers", request("/v1/providers")),
      read("Capabilities", request("/v1/providers/capabilities")),
      read("Custom providers", request("/v1/providers/custom"))
    ]);
    // Discovery can insert registry records. Read the registry after it finishes.
    const registry = await read("Registry", request("/v1/models/registry"));
    return {data, providers, capabilities, custom, registry};
  }

  function mount(root, merge) {
    const doc = root.ownerDocument;
    const el = (tag, text, cls) => {
      const node = doc.createElement(tag);
      if (text) node.textContent = text;
      if (cls) node.className = cls;
      return node;
    };
    function button(label, handler) {
      const node = el("button", label, "mini-btn");
      node.type = "button";
      node.onclick = handler;
      return node;
    }
    function field(label, tag = "input") {
      const node = el(tag, "", tag === "select" ? "tool-select" : "settings-input");
      node.setAttribute("aria-label", label);
      const wrap = el("label", label + " ", "customize-field");
      wrap.append(node);
      fields.append(wrap);
      return node;
    }
    const panel = el("details");
    const fields = el("fieldset", "", "local-llm-form");
    const notice = el("div", "", "setting-desc");
    notice.setAttribute("role", "status");
    const runtime = el("div", "", "setting-desc");
    runtime.style.whiteSpace = "pre-line";
    const options = (node, entries) => {
      node.replaceChildren(...entries.map(([value, label]) => {
        const option = el("option", label);
        option.value = value;
        return option;
      }));
    };
    const provider = field("Provider", "select");
    const model = field("Saved or discovered model", "select");
    const id = field("Model ID");
    const family = field("Family");
    const caps = field("Capabilities (JSON)", "textarea");
    const recommendations = field("Recommendations (JSON)", "textarea");
    const pin = field("Pin manual settings");
    pin.type = "checkbox";
    const info = el("div", "", "setting-desc");
    const warm = button("24/7 status unknown", () => run(async () => {
      const next = warm.getAttribute("aria-pressed") !== "true";
      const result = await request("/v1/colab/settings", "PATCH", {always_active: next});
      if (result.always_active !== next) throw new Error("Keep-warm change was not confirmed.");
      updateWarm(result);
      await host.__fwRefreshColabStatus?.(true);
      notice.textContent = next ? "Keep-warm enabled." : "Keep-warm disabled.";
    }));
    function updateWarm(status) {
      warm.disabled = typeof status?.always_active !== "boolean";
      warm.textContent = warm.disabled ? "24/7 status unknown" : status.always_active ? "24/7 on" : "24/7 off";
      warm.setAttribute("aria-pressed", warm.disabled ? "mixed" : String(status.always_active));
    }
    updateWarm(null);
    const save = button("Save model", () => run(async () => {
      const row = selected();
      const payload = {provider_id: provider.value, model_id: id.value.trim(), pinned_by_user: pin.checked};
      if (!payload.model_id) throw new Error("Enter a model ID.");
      if (family.value.trim()) payload.family = family.value.trim();
      for (const [key, control] of [["capabilities", caps], ["efficiency_profile", recommendations]]) {
        const value = JSON.parse(control.value || "{}");
        if (!value || Array.isArray(value) || typeof value !== "object") throw new Error(key + " must be an object.");
        payload[key] = value;
      }
      const saved = await saveModel(payload, Boolean(row?.source));
      await reload(false, saved, "Model saved.");
    }));
    const probe = button("Probe model", () => run(async () => {
      const updated = await probeModel(selected());
      await reload(false, updated, "Probe completed.");
    }));
    const sync = button("Reload", () => run(() => reload(false)));
    const refresh = button("Refresh discovery", () => run(() => reload(true)));
    const check = button("Check notebook runtime", () => run(() => health(true)));
    let groups = new Map(), busy = false;
    const current = () => groups.get(provider.value);
    const selected = () => current()?.models.get(model.value);
    function showModel() {
      const row = selected();
      id.value = row?.model_id || "";
      id.readOnly = Boolean(row);
      family.value = row?.family || "";
      caps.value = JSON.stringify(row?.capabilities || {
        context_window_tokens: null, max_output_tokens: null, supports_tools: null,
        supports_vision: null, supports_reasoning_effort: null, supports_prompt_cache: null
      });
      const profile = row?.efficiency_profile || {
        recommended_compact_threshold_tokens: null, recommended_reasoning_effort: null,
        recommended_roles: [], recommended_cost_ratio_preset: null
      };
      recommendations.value = JSON.stringify(Object.fromEntries(
        Object.entries(profile).filter(([key]) => key.startsWith("recommended_"))));
      pin.checked = profile.pinned_by_user ?? true;
      probe.disabled = !row?.source;
      info.textContent = [current()?.endpoint, row?.source, row?.probe_status].filter(Boolean).join(" · ");
    }
    function showProvider(preferred) {
      options(model, [["", "+ New model"], ...Array.from(current()?.models.keys() || [], key => [key, key])]);
      if (current()?.models.has(preferred)) model.value = preferred;
      showModel();
    }
    provider.onchange = () => showProvider();
    model.onchange = showModel;
    async function run(operation) {
      if (busy) return;
      busy = fields.disabled = true;
      notice.textContent = "Working…";
      try { await operation(); }
      catch (e) { notice.textContent = e.message; }
      finally { busy = fields.disabled = false; }
    }
    async function health(explicit) {
      const errors = [];
      const safe = promise => promise.catch(e => { errors.push(e.message); return null; });
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const [status, report, local] = await Promise.all([
        safe(explicit ? request("/v1/colab/probe") : request("/v1/colab/status")),
        safe(request("/v1/colab/pacing")), safe(request(V1_ROUTES.getLocalLlmStatus))
      ]);
      updateWarm(status);
      runtime.textContent = [summary(status, report, local), ...errors].join("\n");
      if (explicit) notice.textContent = errors.length ? "Some checks failed." : "Runtime check complete.";
    }
    async function reload(refresh, preferred = selected(), message = "") {
      const errors = [];
      const snapshot = await loadCatalog(refresh, errors);
      const {data, providers, capabilities, custom, registry} = snapshot;
      groups = inventory(data, providers, custom, registry, host.fwHarnessTargets);
      const key = preferred?.provider_id || provider.value;
      options(provider, Array.from(groups.values(), g => [g.id, g.label + " · " + (g.state || "unknown")]));
      if (groups.has(key)) provider.value = key;
      showProvider(preferred?.model_id);
      save.disabled = !Array.isArray(registry?.models);
      notice.textContent = [message, ...errors].filter(Boolean).join(" ");
      merge(snapshot);
    }
    fields.append(info, save, probe, sync, refresh, check, warm, runtime);
    panel.append(el("summary", "Model catalog & runtime checks", "setting-group-label"),
      el("p", "Edit provider endpoints in Universal Providers and commands in Custom Harnesses. Discovery refresh and probes can run configured models.", "setting-desc"),
      fields, notice);
    root.append(panel);
    panel.ontoggle = () => {
      if (panel.open) run(() => Promise.all([reload(false), health(false)]));
    };
    return () => run(() => reload(false));
  }
  const api = {mount, providerPayload, presetFor, pacing, summary, inventory, saveModel, probeModel, loadCatalog};
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  if (host.document) host.FWModelPanel = api;
})(globalThis);
