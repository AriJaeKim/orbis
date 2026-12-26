  // Custom providers live in the daemon. The Overview row is this browser's copy.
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
  // Save one custom provider to the daemon. A failure marks the row unsynced so it offers Retry.
  function syncCustomProvider(entry) {
    return changeCustomProvider(entry.id, (isNewest) => saveProviderToDaemon(entry, isNewest));
  }
  async function saveProviderToDaemon(entry, isNewest) {
    const path = customProvidersPath();
    if (!path) return true;
    let failure = "";
    try {
      const res = await fetch(path, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          id: entry.id,
          display_name: entry.name,
          kind: entry.kind,
          base_url: entry.hosts || "",
          api_key_env: entry.apiKeyEnv || null,
          default_model: entry.defaultModel || null
        })
      });
      if (!res.ok) failure = await daemonRefusal(res);
    } catch (_) {
      failure = "daemon unreachable";
    }
    // A live refresh rebuilds the rows, so look the row up again.
    const current = state.providers.find((p) => p && p.id === entry.id && p.custom);
    if (current && (failure || current.unsynced)) {
      current.unsynced = !!failure;
      saveAndRenderProviders();
    }
    if (!failure) window.__fwReloadModelCatalog?.();
    else if (isNewest()) {
      showToast(entry.name + " is saved in this browser only (daemon sync " + failure +
        "). Use Retry in the provider list.");
    }
    return !failure && isNewest();
  }
  // Remove the daemon record first. 404 means it was only ever in this browser.
  function deleteCustomProvider(id) {
    return changeCustomProvider(id, (isNewest) => removeProviderFromDaemon(id, isNewest));
  }
  async function removeProviderFromDaemon(id, isNewest) {
    const target = state.providers.find((p) => p && p.id === id && p.custom);
    if (!target) return;
    const path = customProvidersPath();
    if (path) {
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

