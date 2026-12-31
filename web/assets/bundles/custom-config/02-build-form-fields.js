  function buildFormFields(domainKey, entry) {
    const schema = DOMAIN_SCHEMAS[domainKey];
    if (!schema || !dlgFields) return;
    dlgFields.replaceChildren();
    activeFieldControls = {};

    schema.fields.forEach((f) => {
      const wrap = document.createElement("div");
      wrap.className = "fw-cfg-field" + (f.half ? " is-half" : "");

      const id = "fwCfgField_" + domainKey + "_" + f.key;
      const lbl = document.createElement("label");
      lbl.className = "fw-cfg-label";
      lbl.setAttribute("for", id);
      lbl.textContent = f.label + (f.required ? " *" : "");
      wrap.appendChild(lbl);

      const initialVal = (entry && entry[f.key] != null)
        ? String(entry[f.key])
        : (entry && f.key === "route") ? "thread" // saved before routes existed
        : (f.defaultVal != null ? String(f.defaultVal) : "");

      let ctrl;
      if (f.type === "select" || f.type === "provider_select") {
        ctrl = document.createElement("select");
        ctrl.className = "tool-select fw-cfg-select";
        const options = f.type === "provider_select"
          ? getProviderOptions()
          : (f.options || []).map((v) => ({ value: v, label: f.labels?.[v] || v }));
        let hasInitial = false;
        options.forEach((opt) => {
          const o = document.createElement("option");
          o.value = opt.value;
          o.textContent = opt.label;
          if (opt.value === initialVal) hasInitial = true;
          ctrl.appendChild(o);
        });
        if (initialVal && !hasInitial) {
          const customOpt = document.createElement("option");
          customOpt.value = initialVal;
          customOpt.textContent = initialVal;
          ctrl.appendChild(customOpt);
        }
        if (initialVal) ctrl.value = initialVal;
      } else if (f.type === "textarea") {
        ctrl = document.createElement("textarea");
        ctrl.className = "settings-input fw-cfg-textarea" + (f.mono ? " mono" : "");
        ctrl.rows = 5;
        ctrl.maxLength = CUSTOM_CONFIG_MAX_BODY_LEN;
        ctrl.placeholder = f.placeholder || "";
        ctrl.value = initialVal;
      } else {
        ctrl = document.createElement("input");
        ctrl.className = "settings-input fw-cfg-input" + (f.mono ? " mono" : "");
        ctrl.type = f.type === "number" ? "number" : "text";
        if (f.type === "number") {
          if (f.min != null) ctrl.min = String(f.min);
          if (f.max != null) ctrl.max = String(f.max);
          ctrl.step = "1";
        } else {
          ctrl.maxLength = f.key === "pathOrUrl" ? 512 : CUSTOM_CONFIG_MAX_NAME_LEN;
        }
        ctrl.autocomplete = "off";
        ctrl.placeholder = f.placeholder || "";
        ctrl.value = initialVal;
      }

      ctrl.id = id;
      if (f.required) ctrl.required = true;
      wrap.appendChild(ctrl);
      dlgFields.appendChild(wrap);
      activeFieldControls[f.key] = ctrl;
    });
    if (domainKey === "schedules") {
      const { execution_mode: mode, provider } = activeFieldControls;
      const compute = activeFieldControls.compute = globalThis.ScheduleCompute?.editor(document);
      if (compute) { compute.load(entry?.compute); dlgFields.appendChild(compute.element); }
      function syncProviders() {
        for (const option of provider.options) {
          option.hidden = option.disabled = mode.value === "delegate" && ["bonsai", "ollama", "freehand"].includes(option.value.trim().toLowerCase());
          if (option.disabled && option.value === provider.value) provider.value = "auto";
        }
      }
      mode.addEventListener("change", syncProviders);
      syncProviders();
    }
  }

  function openCustomConfigModal(domainKey, entryId) {
    if (!dlg || !DOMAIN_SCHEMAS[domainKey]) return;
    const schema = DOMAIN_SCHEMAS[domainKey];
    const store = readStore();
    const list = domainKey === "skills" ? skillEntries() : store[domainKey] || [];
    const existing = entryId ? list.find((item) => item && item.id === entryId) || null : null;

    activeDomain = domainKey;
    const corePicker = document.querySelector('[data-user-core="schedule"]');
    if (corePicker) {
      corePicker.parentElement.hidden = domainKey !== "schedules";
      corePicker.value = existing?.core_id || "";
    }
    activeEditingId = existing ? existing.id : null;

    if (dlgTitle) dlgTitle.textContent = (existing ? "Edit " : "New ") + schema.label;
    if (dlgDomainTag) dlgDomainTag.textContent = schema.plural;
    if (dlgLed) dlgLed.className = "led " + (existing ? "ok" : "accent");
    if (dlgSaveBtn) dlgSaveBtn.textContent = existing ? "Save Changes" : ("Create " + schema.label);
    if (dlgDeleteBtn) dlgDeleteBtn.hidden = !existing;

    buildFormFields(domainKey, existing);
    syncEnabledToggleUi(existing ? existing.enabled !== false : true);
    setFeedback(
      domainKey === "skills" ? "Saved in Orbis. Enable sharing for new private sessions." : schema.supportsDaemonApi
        ? "Persists to daemon POST /v1/schedules with local fallback if offline."
        : "Persists locally in fw_custom_fleet_configs_v1 & appears in View JSON.",
      ""
    );

    if (!dlg.open) {
      try { dlg.showModal(); } catch (_) { dlg.open = true; }
    }
    const firstKey = schema.fields[0] && schema.fields[0].key;
    const firstCtrl = firstKey ? activeFieldControls[firstKey] : null;
    if (firstCtrl && typeof firstCtrl.focus === "function") {
      window.setTimeout(() => { try { firstCtrl.focus(); } catch (_) {} }, 25);
    }
  }

  const hookEditForm = document.getElementById("fwHookEditForm");
  const hookModeButtons = document.getElementById("fwHookModeButtons");
  const hookEditFeedback = document.getElementById("fwHookEditFeedback");

  function renderHookEditors() {
    if (!hookModeButtons) return;
    const modes = [
      "auto_refill", "child_checkpoint", "dispatch_gate_hook", "guard_commands", "guard_paths",
      "guard_protected_branches", "handoff_snapshot", "lesson_prompt_inject", "polymath_research", "post_build_hygiene",
      "prompt_cache_guard", "rag_inject", "surgical_read_guard",
      "usage_hook", "usage_statusline", "write_security_scan"
    ];
    hookModeButtons.innerHTML = "";
    modes.forEach((item) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "mini-btn mono";
      btn.textContent = item;
      btn.addEventListener("click", () => openHookEditor(item));
      hookModeButtons.appendChild(btn);
    });
  }

  function openHookEditor(item) {
    if (!hookEditForm) return;
    if (hookEditForm.elements.hook) hookEditForm.elements.hook.value = String(item || "");
    if (hookEditForm.elements.config && !String(hookEditForm.elements.config.value || "").trim()) {
      hookEditForm.elements.config.value = JSON.stringify({ enabled: true }, null, 2);
    }
    if (hookEditFeedback) hookEditFeedback.textContent = "Editing " + String(item || "");
  }

  async function saveHookFromEditor() {
    if (!hookEditForm) return;
    const hook = String(hookEditForm.elements.hook?.value || "").trim();
    if (!hook) {
      if (hookEditFeedback) hookEditFeedback.textContent = "Select a hook mode first.";
      return;
    }
    let config = {};
    const rawCfg = String(hookEditForm.elements.config?.value || "{}").trim();
    try {
      config = rawCfg ? JSON.parse(rawCfg) : {};
    } catch (_) {
      if (hookEditFeedback) hookEditFeedback.textContent = "Invalid JSON config.";
      return;
    }
    const res = await apiJson("/v1/hooks/config", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ hook, config })
    });
    if (hookEditFeedback) {
      hookEditFeedback.textContent = res.ok
        ? ("Saved " + hook + " config to daemon.")
        : ("Save failed (HTTP " + res.status + ")");
    }
  }

  if (hookEditForm) {
    hookEditForm.addEventListener("submit", (ev) => {
      ev.preventDefault();
      saveHookFromEditor();
    });
  }
  renderHookEditors();

  import("/assets/token_efficiency.js")
    .then(({ mount }) => mount(document.getElementById("fwTokenEfficiency"), apiJson))
    .catch(() => {
      const card = document.getElementById("fwTokenEfficiency");
      if (card) card.textContent = "Token Efficiency could not load.";
    });
  const hookHealthStatus = document.getElementById("fwHookHealthStatus");
  const hookHealthList = document.getElementById("fwHookHealthList");

  function renderHookHealthLines(lines) {
    if (!hookHealthList) return;
    hookHealthList.textContent = "";
    lines.forEach((line) => {
      const li = document.createElement("li");
      li.textContent = line;
      hookHealthList.appendChild(li);
    });
  }

  function hookHealthLines(report) {
    const lines = [];
    (Array.isArray(report?.clients) ? report.clients : []).forEach((c) => {
      lines.push(c.client + " (" + c.scope + "): " + c.status + ", " + c.findings + " finding(s) in " + c.file + (c.error ? " - " + c.error : ""));
    });
    (Array.isArray(report?.findings) ? report.findings : []).forEach((f) => {
      lines.push(f.issue + ": " + f.path + (f.repair_target ? " -> " + f.repair_target : " (no canonical copy)"));
    });
    return lines;
  }

  async function checkHookHealth() {
    if (hookHealthStatus) hookHealthStatus.textContent = "Checking...";
    try {
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      const res = await apiJson(V1_ROUTES.getHooksHealth);
      if (!res.ok || !res.data || typeof res.data !== "object") {
        if (hookHealthStatus) hookHealthStatus.textContent = "Health check failed (HTTP " + res.status + ")";
        renderHookHealthLines([]);
        return;
      }
      if (hookHealthStatus) {
        hookHealthStatus.textContent = "Status: " + res.data.status + ", "
          + (res.data.findings || []).length + " finding(s), " + res.data.commands_checked + " command(s) checked";
      }
      renderHookHealthLines(hookHealthLines(res.data));
    } catch {
      if (hookHealthStatus) hookHealthStatus.textContent = "Unable to load hook routes or reach the daemon.";
      renderHookHealthLines([]);
    }
  }

  async function repairHooks(apply) {
    if (apply && !window.confirm("Rewrite broken hook targets? Each changed file gets a timestamped .bak backup.")) return;
    if (hookHealthStatus) hookHealthStatus.textContent = apply ? "Repairing..." : "Previewing repair...";
    try {
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      const res = await apiJson(V1_ROUTES.postHooksRepair, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ apply: !!apply })
      });
      if (!res.ok || !res.data || typeof res.data !== "object") {
        const errCode = typeof res.data?.error === "string" ? res.data.error : res.data?.error?.code;
        const code = typeof errCode === "string" && errCode ? " " + errCode : "";
        if (hookHealthStatus) hookHealthStatus.textContent = "Repair failed (HTTP " + res.status + code + ")";
        renderHookHealthLines([]);
        return;
      }
      const d = res.data;
      const lines = [];
      (d.changes || []).forEach((c) => lines.push((d.applied ? "rewrote " : "would rewrite ") + c.from + " -> " + c.to));
      (d.unrepairable || []).forEach((u) => lines.push("cannot repair " + u.path + ": " + u.reason));
      (d.errors || []).forEach((e) => lines.push("failed " + e.file + ": " + e.error));
      (d.backups || []).forEach((b) => lines.push("backup " + b));
      if (hookHealthStatus) {
        hookHealthStatus.textContent = (d.applied ? "Applied: " : "Dry run: ") + (d.changes || []).length
          + " change(s), " + (d.unrepairable || []).length + " unrepairable, " + (d.errors || []).length + " errors, health now " + (d.health?.status || "unknown");
      }
      renderHookHealthLines(lines.concat(hookHealthLines(d.health)));
    } catch {
      if (hookHealthStatus) hookHealthStatus.textContent = "Unable to load hook routes or reach the daemon.";
      renderHookHealthLines([]);
    }
  }

  document.getElementById("fwHookHealthCheckBtn")?.addEventListener("click", () => checkHookHealth());
  document.getElementById("fwHookRepairPreviewBtn")?.addEventListener("click", () => repairHooks(false));
  document.getElementById("fwHookRepairApplyBtn")?.addEventListener("click", () => repairHooks(true));

