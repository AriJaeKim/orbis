  // Custom providers live in the daemon. The Overview row is this browser's copy.
  // The daemon checks both provider_ingest::validate_custom_provider_id and
  // runner::targets::reserved_target (including AgentProvider::parse aliases).
  const reservedProviderIds = new Set([
    "schema_version", "custom", "ingest", "auth", "test", "script", "pacing-mode",
    "auto", "qwen4", "local", "qwen4_local", "colibri", "bonsai", "colab", "qwen4_colab", "colab_t4",
    "claude", "anthropic", "codex", "openai", "agy", "antigravity", "gemini", "freehand"
  ]);
  function validCustomProviderId(id) {
    return typeof id === "string" && /^[a-z0-9][a-z0-9_-]{0,63}$/.test(id) && !reservedProviderIds.has(id);
  }
  function customProvidersPath() {
    const isDemo = Boolean(window.fwDemoActive?.() || (typeof fwDemoActive === "function" && fwDemoActive()) || window.FW_DEMO);
    return !isDemo && typeof fetch === "function" ? window.fwCustomProvidersPath || "" : "";
  }
  function saveAndRenderProviders() {
    saveCustomization();
    renderOverviewStatus();
    renderQuotas();
    renderCustomizeModal();
  }
  async function daemonRefusal(res) {
    const body = await res.json?.().catch(() => null);
    const code = body?.error?.code || (typeof body?.error === "string" ? body.error : "");
    return "HTTP " + res.status + (code ? " " + code : "");
  }
  // Changes to one provider reach the daemon one at a time, in the order they were made. A slow
  // save can no longer finish after the removal that followed it. The newest change decides
  // what happens to the row, so `isNewest` is false in a reply that a later change replaced.
  const customProviderChanges = new Map();
  function changeCustomProvider(id, run) {
    const earlier = customProviderChanges.get(id) || Promise.resolve();
    const isNewest = () => customProviderChanges.get(id) === change;
    const change = earlier.catch(() => {}).then(() => run(isNewest))
      .finally(() => { if (isNewest()) customProviderChanges.delete(id); });
    customProviderChanges.set(id, change);
    return change;
  }
  function customProviderBody(entry) {
    return JSON.stringify({
      id: entry.id,
      display_name: entry.name,
      kind: entry.kind,
      base_url: entry.hosts || "",
      api_key_env: entry.apiKeyEnv || null,
      default_model: entry.defaultModel || null
    });
  }
  function syncCustomProvider(entry) {
    if (!validCustomProviderId(entry.id)) {
      showToast("Remove this browser-only provider and add it with a different name.");
      return Promise.resolve(false);
    }
    if (customProvidersPath() && !entry.unsynced) {
      entry.unsynced = true;
      saveAndRenderProviders();
    }
    const body = customProviderBody(entry);
    return changeCustomProvider(entry.id, (isNewest) => saveProviderToDaemon(entry, body, isNewest));
  }
  async function saveProviderToDaemon(entry, body, isNewest) {
    const path = customProvidersPath();
    if (!path) return true;
    let failure = "";
    try {
      const res = await fetch(path, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body
      });
      if (!res.ok) failure = await daemonRefusal(res);
    } catch (_) {
      failure = "daemon unreachable";
    }
    // A live refresh rebuilds the rows, so look the row up again.
    const current = state.providers.find((p) => p && p.id === entry.id && p.custom);
    if (!isNewest() || !current || customProviderBody(current) !== body) return false;
    if (!failure && current.unsynced) {
      current.unsynced = false;
      saveAndRenderProviders();
    }
    if (!failure) window.__fwReloadModelCatalog?.();
    else {
      showToast(entry.name + " is saved in this browser only (daemon sync " + failure +
        "). Use Retry in the provider list.");
    }
    return !failure;
  }
  // Remove the daemon record first. 404 means it was only ever in this browser.
  function deleteCustomProvider(id) {
    return changeCustomProvider(id, (isNewest) => removeProviderFromDaemon(id, isNewest));
  }
  async function removeProviderFromDaemon(id, isNewest) {
    const target = state.providers.find((p) => p && p.id === id && p.custom);
    if (!target) return;
    const path = customProvidersPath();
    // Older browsers could save IDs the daemon never accepts, even for DELETE.
    if (path && validCustomProviderId(id)) {
      let failure = "";
      try {
        const res = await fetch(path + "/" + encodeURIComponent(id), { method: "DELETE", credentials: "same-origin" });
        if (!res.ok && res.status !== 404) failure = await daemonRefusal(res);
      } catch (_) {
        failure = "daemon unreachable";
      }
      if (failure) {
        renderCustomizeModal();
        showToast("Could not remove " + target.name + " (" + failure + ")");
        return;
      }
      window.__fwReloadModelCatalog?.();
    }
    // The provider was added again or retried meanwhile. That save comes next and needs the row.
    if (!isNewest()) return;
    state.providers = state.providers.filter((p) => !(p && p.id === id && p.custom));
    saveAndRenderProviders();
    showToast("Removed " + target.name);
  }
