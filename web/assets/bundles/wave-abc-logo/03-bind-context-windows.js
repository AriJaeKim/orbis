  function bindContextWindows() {
    const panel = document.getElementById("fwWindows");
    if (!panel) return;
    const find = selector => panel.querySelector(selector);
    const form = find("form"), fields = find("fieldset"), status = find("output");
    const profiles = find("[data-profiles]"), preset = find("select"), tools = find("[data-tools]");
    const add = find("[data-add]"), reload = find("[data-reload]");
    const flags = [...fields.querySelectorAll("input[type=checkbox]")];
    let data;
    const EFFORT_SCALE = { low: 0.75, medium: 1.0, high: 1.25, max: 1.5 };
    function recommendedForProfile(task, effort) {
      const presets = Array.isArray(data?.presets) ? data.presets : [];
      const base = presets.find(p => p.task === task) || presets[0];
      if (!base) return {};
      const scale = EFFORT_SCALE[effort] ?? 1.0;
      const clamp = n => Math.min(data.max_tokens, Math.max(data.min_tokens, Math.round(n / 1000) * 1000));
      const parse = v => (v != null && Number.isFinite(Number(v)) ? clamp(Number(v) * scale) : null);
      const clear = parse(base.auto_clear_threshold_tokens), raw = parse(base.auto_compact_threshold_tokens);
      if (clear == null && raw == null) return {};
      if (raw == null) return { auto_clear_threshold_tokens: clear };
      if (clear == null) return { auto_compact_threshold_tokens: raw };
      const compact = Math.min(data.max_tokens, Math.max(clear + MIN_CLEAR_TO_COMPACT_GAP_TOKENS, raw));
      const bounded = Math.min(clear, compact - MIN_CLEAR_TO_COMPACT_GAP_TOKENS);
      if (bounded < data.min_tokens) return { auto_clear_threshold_tokens: clear };
      return { auto_compact_threshold_tokens: compact, auto_clear_threshold_tokens: bounded };
    }
    function row(values, custom) {
      const group = document.createElement("div");
      group.dataset.windowRow = "";
      group.role = "group";
      const controls = {};
      const control = (name, title, choices) => {
        const label = document.createElement("label");
        label.className = "fw-cw-field";
        const caption = document.createElement("span");
        caption.textContent = title;
        label.append(caption);
        const el = document.createElement(choices ? "select" : "input");
        el.className = "settings-input";
        el.name = name;
        if (choices) {
          el.add(new Option("Any", ""));
          for (const value of choices) el.add(new Option(value.replaceAll("_", " "), value));
        } else if (name !== "model") {
          el.type = "number";
          el.min = data.min_tokens;
          el.max = data.max_tokens;
          el.step = "1";
        }
        el.value = values[name] ?? "";
        if (el.type === "number" && el.value === "") {
          // Blank stays blank when saved; the placeholder only says what blank means.
          const recommended = custom ? {} : recommendedForProfile(data.presets[0]?.task, "medium");
          el.placeholder = custom ? "Inherits global" :
            recommended[name] ? "Recommended " + recommended[name].toLocaleString("en-US") : "Not set";
        }
        controls[name] = el;
        label.append(el);
        group.append(label);
      };
      if (custom) {
        control("model", "Model ID");
        control("task", "Task", data.presets.map(p => p.task));
        control("effort", "Effort", ["low", "medium", "high", "max"]);
      }
      control("auto_compact_threshold_tokens", "Compact (tokens)");
      control("auto_clear_threshold_tokens", "Clear (tokens)");
      if (custom) {
        const compactEl = controls.auto_compact_threshold_tokens;
        const clearEl = controls.auto_clear_threshold_tokens;
        const markManual = () => { group.dataset.manualTokens = "1"; };
        if (typeof compactEl.addEventListener === "function") compactEl.addEventListener("input", markManual);
        if (typeof clearEl.addEventListener === "function") clearEl.addEventListener("input", markManual);
        const autoFill = () => {
          if (group.dataset.manualTokens === "1") return;
          const rec = recommendedForProfile(controls.task.value, controls.effort.value);
          if (!Object.keys(rec).length) return;
          compactEl.value = rec.auto_compact_threshold_tokens ?? ""; clearEl.value = rec.auto_clear_threshold_tokens ?? "";
          status.textContent = "Thresholds auto-sized from profile — click Save to persist.";
        };
        if (typeof controls.task.addEventListener === "function") controls.task.addEventListener("change", autoFill);
        if (typeof controls.effort.addEventListener === "function") controls.effort.addEventListener("change", autoFill);
        controls.task.onchange = autoFill;
        controls.effort.onchange = autoFill;
        const remove = document.createElement("button");
        remove.type = "button";
        remove.className = "keycap-btn";
        remove.textContent = "Delete profile";
        remove.onclick = () => { group.remove(); add.disabled = false; status.textContent = "Profile removed — click Save to persist."; };
        group.append(remove);
      }
      return group;
    }
    function append(values) {
      profiles.append(row(values, true));
      add.disabled = profiles.childElementCount >= data.max_profiles;
    }
    add.onclick = () => {
      if (reload.disabled) return;
      const chosen = data.presets[preset.value];
      const seed = chosen ? { ...chosen } : { task: data.presets[0]?.task || "", ...recommendedForProfile(data.presets[0]?.task, "medium") };
      append(seed);
      flags.find(f => f.name === "auto_select_window").checked = true;
      status.textContent = "Profile added with auto-sized thresholds — click Save to persist.";
    };
    async function sync(update) {
      if (reload.disabled) return;
      fields.disabled = reload.disabled = true;
      if (!data) status.textContent = "Loading context window settings\u2026";
      const path = "/v1/context-policy";
      try {
        const res = await (update ? putSettings(path, update) : apiJsonLive(path));
        if (!res.ok || !res.data?.context_policy || !res.data.presets) throw Error("Could not load or save context windows. Check limits and daemon version.");
        data = res.data;
        const policy = data.context_policy;
        for (const flag of flags) flag.checked = policy[flag.name] ?? Boolean(policy.threshold_overrides?.length);
        find("[data-global]").replaceChildren(row(policy, false));
        profiles.replaceChildren();
        add.disabled = false;
        preset.length = 1;
        data.presets.forEach((p, i) => preset.add(new Option(p.task.replaceAll("_", " "), String(i))));
        (policy.threshold_overrides || []).forEach(append);
        status.textContent = update ? "Windows saved." : "";
      } catch (err) {
        status.textContent = err.message;
      } finally {
        reload.disabled = false;
        fields.disabled = !data;
        // Never show a dead empty form: the controls appear only once the daemon returned real settings.
        fields.hidden = !data;
        if (tools) tools.hidden = !data;
      }
    }
    reload.onclick = () => sync();
    panel.addEventListener("toggle", () => { if (panel.open && !data) sync(); });
    form.onsubmit = event => {
      event.preventDefault();
      try {
        const rows = [...fields.querySelectorAll("[data-window-row]")].map(group => {
          const values = {};
          for (const el of group.querySelectorAll("input,select")) {
            if (el.value.trim()) values[el.name] = el.type === "number" ? el.valueAsNumber : el.value.trim();
          }
          return values;
        });
        return sync(windowUpdate(data.context_policy, Object.fromEntries(flags.map(f => [f.name, f.checked])), rows));
      } catch (err) { status.textContent = err.message; }
    };
  }

  function bindPersonalRagSettings() {
    const panel = document.getElementById("fwPersonalRag");
    if (!panel) return;
    const form = document.getElementById("fwPersonalRagForm");
    const enabled = document.getElementById("fwPersonalRagEnabled");
    const roots = document.getElementById("fwPersonalRagRoots");
    const excluded = document.getElementById("fwPersonalRagExcluded");
    const save = document.getElementById("fwPersonalRagSave");
    const reload = document.getElementById("fwPersonalRagLoad");
    const status = document.getElementById("fwPersonalRagStatus");
    const path = "/v1/rag/policy";
    let policy = null;
    let busy = false;
    const setBusy = (value) => {
      busy = value;
      reload.disabled = busy;
      enabled.disabled = roots.disabled = excluded.disabled = save.disabled = busy || !policy;
    };
    async function load() {
      if (busy) return;
      setBusy(true);
      const res = await apiJsonLive(path);
      if (res.ok && res.data && res.data.policy) {
        policy = res.data.policy;
        enabled.checked = policy.pc_indexing_enabled === true;
        roots.value = (policy.pc_roots || []).join("\n");
        excluded.value = (policy.excluded_paths || []).join("\n");
        setStatus(status, "", "");
      } else {
        policy = null;
        roots.value = excluded.value = "";
        enabled.checked = false;
        setStatus(status, "Personal RAG settings are unavailable.", "is-err");
      }
      setBusy(false);
    }
    reload.addEventListener("click", load);
    panel.addEventListener("toggle", () => { if (panel.open && !policy) load(); });
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (busy || !policy) return;
      const lines = (value) => value.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
      const update = {
        ...policy,
        pc_indexing_enabled: enabled.checked,
        pc_roots: lines(roots.value),
        excluded_paths: lines(excluded.value)
      };
      delete update.updated_at_ms;
      setBusy(true);
      const res = await putSettings(path, update);
      if (res.ok && res.data && res.data.policy) {
        policy = res.data.policy;
        setStatus(status, "Personal RAG settings saved.", "is-ok");
        if (policy.pc_indexing_enabled === true) {
          // Best effort: never blocks or fails the save on older daemons.
          const turnedOn = await enablePersonalVectorCollections();
          if (turnedOn > 0) setStatus(status, "Personal RAG settings saved. Personal vector collection enabled.", "is-ok");
        }
      } else {
        setStatus(status, res.status === 400
          ? "Check the absolute paths and shorten long lists before saving."
          : "Could not confirm the save. Reload to check the saved policy.", "is-err");
      }
      setBusy(false);
    });
  }

  // Personal RAG on => the `personal` vector collection should be on too; returns how many were enabled.
  async function enablePersonalVectorCollections() {
    let enabledCount = 0;
    try {
      const res = await apiJsonLive("/v1/rag/collections");
      const list = res && res.ok && res.data && Array.isArray(res.data.collections) ? res.data.collections : [];
      for (const row of list) {
        if (row && row.domain === "personal" && !row.enabled && await setVectorCollectionEnabled(row, true)) enabledCount++;
      }
      if (enabledCount && typeof window.__fwRefreshVectorCatalog === "function") window.__fwRefreshVectorCatalog();
    } catch (_) {}
    return enabledCount;
  }

  function bindStandingGrants() {
    const panel = document.getElementById("fwStandingGrants");
    if (!panel) return;
    const form = document.getElementById("fwStandingGrantsForm");
    const content = document.getElementById("fwStandingGrantsContent");
    const badge = document.getElementById("fwStandingGrantsBadge");
    const status = document.getElementById("fwStandingGrantsStatus");
    const save = document.getElementById("fwStandingGrantsSave");
    const reset = document.getElementById("fwStandingGrantsReset");
    const reload = document.getElementById("fwStandingGrantsLoad");
    const path = "/v1/grants";
    const template = "# Standing Grants\n\nRecord actions you explicitly authorize here.\n";
    const labels = { verified: "Verified", uninitialized: "Uninitialized", tampered: "Tampered" };
    let savedState = null;
    let expectedRevision;
    let reloadRequired = false;
    let dirty = false;
    let busy = false;
    function sync() {
      badge.textContent = labels[savedState] || "Unknown";
      badge.className = "tag mono" + (savedState === "verified" ? " ok" : savedState === "tampered" ? " amber" : "");
      content.disabled = reset.disabled = busy || !savedState;
      save.disabled = busy || !savedState || !dirty || reloadRequired;
      reload.disabled = busy;
    }
    function apply(data) {
      savedState = data && Object.hasOwn(labels, data.status) ? data.status : null;
      content.value = data && typeof data.content === "string" ? data.content : "";
      dirty = savedState === "uninitialized";
      // Null means create only. A damaged file has no verified revision to compare.
      expectedRevision = savedState === "verified" ? data.sha256 : dirty ? null : undefined;
      reloadRequired = savedState === "verified" &&
        (typeof expectedRevision !== "string" || !/^[a-f0-9]{64}$/.test(expectedRevision));
      if (reloadRequired) {
        setStatus(status, "The grants revision is missing. Reload before saving.", "is-err");
        return;
      }
      setStatus(status, savedState === "tampered"
        ? "Stored grants failed verification. Enter replacement grants or start from the template."
        : savedState ? "" : "Standing grants are unavailable.", savedState === "verified" ? "" : "is-warn");
    }
    async function load() {
      if (busy) return;
      busy = true;
      sync();
      const res = await apiJsonLive(path);
      apply(res.ok ? res.data : null);
      busy = false;
      sync();
    }
    reload.addEventListener("click", load);
    panel.addEventListener("toggle", () => { if (panel.open && !savedState) load(); });
    content.addEventListener("input", () => { dirty = true; sync(); });
    reset.addEventListener("click", () => {
      content.value = template;
      dirty = true;
      setStatus(status, "Template loaded. Save to apply it.", "");
      sync();
    });
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (busy || !savedState || !dirty || reloadRequired) return;
      busy = true;
      sync();
      const update = { content: content.value };
      if (expectedRevision !== undefined) update.expected_sha256 = expectedRevision;
      const res = await putSettings(path, update);
      if (res.ok) {
        apply(res.data);
        if (savedState === "verified" && !reloadRequired) setStatus(status, "Grants saved and verified.", "is-ok");
      } else if (res.status === 409) {
        reloadRequired = true;
        setStatus(status, "Grants changed elsewhere. Copy your draft, then reload before saving.", "is-err");
      } else {
        setStatus(status, res.status === 413
          ? "Grants exceed the 64 KiB limit." : "Could not confirm the save. Reload to check verification.", "is-err");
      }
      busy = false;
      sync();
    });
  }

  function bindMultiFamilyApproval() {
    const panel = document.getElementById("fwStandingGrants");
    const card = document.getElementById("fwMultiFamilyApprovalCard");
    const toggle = document.getElementById("fwMultiFamilyApprovalToggle");
    const adversarialToggle = document.getElementById("fwAdversarialReviewToggle");
    const minSelect = document.getElementById("fwMultiFamilyApprovalMin");
    const status = document.getElementById("fwMultiFamilyApprovalStatus");
    if (!card || !toggle || !minSelect) return;
    let current = { enabled: false, min_distinct_families: 2, require_adversarial: true };
    let loaded = false;
    let busy = false;
    let revision = 0;

    function syncControls() {
      toggle.checked = Boolean(current.enabled);
      if (adversarialToggle) {
        adversarialToggle.checked = Boolean(current.require_adversarial);
        adversarialToggle.disabled = busy;
      }
      minSelect.value = String(current.min_distinct_families);
      toggle.disabled = busy;
      minSelect.disabled = busy || !current.enabled;
    }

    function applyConfig(cfg) {
      const minRaw = Number(cfg && cfg.min_distinct_families);
      const validMin = Number.isInteger(minRaw) && minRaw >= 2 && minRaw <= 5 ? minRaw : 2;
      current = {
        enabled: Boolean(cfg && cfg.enabled),
        min_distinct_families: validMin,
        require_adversarial: cfg && typeof cfg.require_adversarial === "boolean" ? cfg.require_adversarial : true
      };
      syncControls();
    }

    async function load() {
      if (busy) return;
      const reqRev = revision;
      try {
        const res = await fetch("/v1/toggles", {
          cache: "no-store",
          credentials: "same-origin",
          signal: window.AbortSignal?.timeout?.(4000)
        });
        if (reqRev !== revision) return;
        if (!res.ok) {
          setStatus(status, "Could not load multi-family approval setting.", "is-warn");
          return;
        }
        const body = await res.json();
        const cfg = body && body.toggles && body.toggles.multi_family_approval;
        if (!cfg || typeof cfg.enabled !== "boolean") {
          setStatus(status, "Connected daemon does not support multi-family approval yet.", "is-warn");
          return;
        }
        loaded = true;
        applyConfig(cfg);
        setStatus(status, "", "");
      } catch (_) {
        if (reqRev === revision) setStatus(status, "Could not load multi-family approval setting.", "is-warn");
      }
    }

    async function save() {
      if (busy) return;
      const prev = {
        enabled: current.enabled,
        min_distinct_families: current.min_distinct_families,
        require_adversarial: current.require_adversarial
      };
      const nextEnabled = Boolean(toggle.checked);
      const nextAdversarial = adversarialToggle ? Boolean(adversarialToggle.checked) : true;
      const parsedMin = Number.parseInt(minSelect.value, 10);
      const nextMin = Number.isInteger(parsedMin) && parsedMin >= 2 && parsedMin <= 5 ? parsedMin : 2;
      current = { enabled: nextEnabled, min_distinct_families: nextMin, require_adversarial: nextAdversarial };
      revision += 1;
      busy = true;
      syncControls();
      setStatus(status, "Saving...", "");
      try {
        const res = await fetch("/v1/toggles", {
          method: "PATCH",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            multi_family_approval: {
              enabled: nextEnabled,
              min_distinct_families: nextMin,
              require_adversarial: nextAdversarial,
              require_flaws_fixed: true
            }
          }),
          signal: window.AbortSignal?.timeout?.(4000)
        });
        const body = res.ok ? await res.json() : null;
        const saved = body && body.toggles && body.toggles.multi_family_approval;
        if (
          !res.ok
          || !saved
          || saved.enabled !== nextEnabled
          || saved.min_distinct_families !== nextMin
          || (typeof saved.require_adversarial === "boolean" && saved.require_adversarial !== nextAdversarial)
        ) {
          current = prev;
          setStatus(
            status,
            res.status === 400
              ? "Connected daemon rejected multi-family approval (older daemon or invalid setting)."
              : "Could not save multi-family approval setting.",
            "is-err"
          );
        } else {
          loaded = true;
          applyConfig(saved);
          const advLabel = saved.require_adversarial === false ? "standard review" : "adversarial review";
          setStatus(status, saved.enabled ? `Enabled (min ${saved.min_distinct_families} families, ${advLabel}).` : `Disabled (${advLabel}).`, "is-ok");
        }
      } catch (_) {
        current = prev;
        setStatus(status, "Could not save multi-family approval setting.", "is-err");
      } finally {
        busy = false;
        syncControls();
      }
    }

    toggle.addEventListener("change", save);
    if (adversarialToggle) adversarialToggle.addEventListener("change", save);
    minSelect.addEventListener("change", save);
    if (panel) panel.addEventListener("toggle", () => { if (panel.open && !loaded) load(); });
    syncControls();
    load();
  }

  bindVectorCatalog();
