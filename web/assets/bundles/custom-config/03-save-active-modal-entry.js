  async function saveActiveModalEntry() {
    const schema = DOMAIN_SCHEMAS[activeDomain];
    if (!schema) return;

    const values = {};
    for (let i = 0; i < schema.fields.length; i += 1) {
      const f = schema.fields[i];
      const ctrl = activeFieldControls[f.key];
      const raw = ctrl ? String(ctrl.value || "").trim() : "";
      if (f.required && !raw) {
        setFeedback(f.label + " is required.", "is-err");
        if (ctrl && typeof ctrl.focus === "function") ctrl.focus();
        return;
      }
      if (f.type === "number") {
        const num = Number(raw);
        if (!Number.isFinite(num) || (f.min != null && num < f.min) || (f.max != null && num > f.max)) {
          setFeedback(f.label + " must be between " + f.min + " and " + f.max + ".", "is-err");
          if (ctrl && typeof ctrl.focus === "function") ctrl.focus();
          return;
        }
        values[f.key] = Math.round(num);
      } else {
        if (f.type === "textarea" && raw.length > CUSTOM_CONFIG_MAX_BODY_LEN) {
          setFeedback(f.label + " exceeds " + CUSTOM_CONFIG_MAX_BODY_LEN + " characters.", "is-err");
          if (ctrl) ctrl.focus();
          return;
        }
        values[f.key] = raw;
      }
    }

    if (activeDomain === "skills") {
      const cleanSlug = slugify(values.name);
      if (!/^[a-z0-9][a-z0-9_-]*$/.test(cleanSlug)) {
        setFeedback("Slug / Name must contain letters or digits.", "is-err");
        if (activeFieldControls.name) activeFieldControls.name.focus();
        return;
      }
      values.name = cleanSlug;
    }

    if (activeDomain === "rag" && values.sourceType === "Custom HTTP Endpoint") {
      let parsedUrl = null;
      try { parsedUrl = new URL(values.pathOrUrl); } catch (_) {}
      if (!parsedUrl || (parsedUrl.protocol !== "http:" && parsedUrl.protocol !== "https:")) {
        setFeedback("Custom HTTP Endpoint must be a valid http:// or https:// URL.", "is-err");
        if (activeFieldControls.pathOrUrl) activeFieldControls.pathOrUrl.focus();
        return;
      }
    }

    let parsedScheduleCadence = null;
    if (activeDomain === "schedules") {
      parsedScheduleCadence = parseScheduleCadence(values.cadence);
      if (!parsedScheduleCadence || parsedScheduleCadence.valid === false || parsedScheduleCadence.error) {
        setFeedback((parsedScheduleCadence && parsedScheduleCadence.error) || "Invalid schedule cadence.", "is-err");
        if (activeFieldControls.cadence && typeof activeFieldControls.cadence.focus === "function") {
          activeFieldControls.cadence.focus();
        }
        return;
      }
    }

    const enabled = Boolean(dlgEnabledToggle && dlgEnabledToggle.getAttribute("aria-checked") === "true");
    const store = readStore();
    const list = activeDomain === "skills" ? skillEntries() : store[activeDomain] || [];
    const existingIdx = activeEditingId ? list.findIndex((item) => item && item.id === activeEditingId) : -1;
    const existing = existingIdx >= 0 ? list[existingIdx] : null;
    const nowIso = new Date().toISOString();
    const id = existing
      ? existing.id
      : ("custom-" + activeDomain + "-" + (slugify(values.name || values.label || activeDomain) || "entry").slice(0, 24) + "-" + Date.now().toString(36));
    if (activeDomain === "schedules") values.core_id = document.querySelector('[data-user-core="schedule"]')?.value || "";

    const compute = activeDomain === "schedules" && activeFieldControls.compute;
    if (compute && !compute.valid()) return;
    if (compute) values.compute = compute.read();
    const nextEntry = Object.assign({}, existing || {}, values, {
      id,
      domain: activeDomain,
      enabled,
      sync_target: "local",
      created_at: (existing && existing.created_at) || nowIso,
      updated_at: nowIso
    });

    let statusMsg = "Saved locally";
    let statusTone = "is-ok";

    if (activeDomain === "skills") {
      if (await syncSkills(nextEntry, "custom")) closeModal();
      return;
    }
    if (schema.supportsDaemonApi && activeDomain === "hooks") {
      if (dlgSaveBtn) dlgSaveBtn.disabled = true;
      setFeedback("Saving custom hook to daemon…", "");
      try {
        const res = await apiJson("/v1/hooks/custom", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(Object.assign({}, values, { enabled }))
        });
        if (res.ok) {
          const returnedId = (res.data && (res.data.id || (res.data.hook && res.data.hook.id))) || (existing && existing.daemon_id) || "";
          if (returnedId) nextEntry.daemon_id = String(returnedId);
          nextEntry.sync_target = "daemon";
          statusMsg = "Saved to daemon";
          statusTone = "is-ok";
        } else if (res.status >= 400 && res.status < 500) {
          const error = res.data?.error;
          const detail = error?.message || res.data?.message || error?.code || (typeof error === "string" && error) || (typeof res.data === "string" && res.data);
          setFeedback("Custom hook rejected (HTTP " + res.status + ")" + (detail ? " — " + detail : ""), "is-err");
          return;
        } else {
          nextEntry.sync_target = "local";
          statusMsg = "Saved locally (daemon offline or unavailable)";
          statusTone = "is-warn";
        }
      } finally {
        if (dlgSaveBtn) dlgSaveBtn.disabled = false;
      }
    } else if (schema.supportsDaemonApi && activeDomain === "schedules") {
      if (dlgSaveBtn) dlgSaveBtn.disabled = true;
      setFeedback("Saving schedule to daemon…", "");
      try {
        const parsedCad = parsedScheduleCadence;
        const cadenceObj = parsedCad.cadence === "cron"
          ? { kind: "cron", expression: parsedCad.cron }
          : { kind: "interval", interval_secs: Number(parsedCad.every_secs) };

        const hasDaemonId = Boolean(existing && existing.daemon_id);
        const body = {
          name: values.name, provider: values.provider || "auto", prompt: values.prompt,
          cadence: cadenceObj, category: "custom", status: enabled ? "active" : "paused",
          execution_mode: values.execution_mode, route: values.route || "work_thread"
        };
        if (compute) compute.apply(body, hasDaemonId);
        if (body.route === "thread" && values.target_thread_id && String(values.target_thread_id).trim().toLowerCase() !== "main-console") body.target_thread_id = values.target_thread_id.trim();
        body.actions_mode = body.route === "backlog" ? "off" : (values.actions_mode || "off");
        if (body.route === "backlog" || body.actions_mode !== "off") body.backlog_repo = values.backlog_repo || "";

        if (values.core_id || hasDaemonId) body.core_id = values.core_id;
        const res = hasDaemonId
          ? await apiJson("/v1/schedules/" + encodeURIComponent(existing.daemon_id), {
              method: "PATCH",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify(body)
            })
          : await apiJson("/v1/schedules", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify(body)
            });

        if (res.ok) {
          const returnedId = (res.data && (res.data.id || res.data.schedule_id || (res.data.schedule && res.data.schedule.id))) || (existing && existing.daemon_id) || "";
          if (returnedId) nextEntry.daemon_id = String(returnedId);
          nextEntry.sync_target = "daemon";
          statusMsg = "Saved to daemon";
          statusTone = "is-ok";
        } else if (res.status >= 400 && res.status < 500) {
          const error = res.data?.error;
          const detail = error?.message || res.data?.message || error?.code || (typeof error === "string" && error) || (typeof res.data === "string" && res.data);
          setFeedback("Schedule rejected (HTTP " + res.status + ")" + (detail ? " — " + detail : ""), "is-err");
          return;
        } else {
          nextEntry.sync_target = "local";
          statusMsg = "Saved locally (daemon offline or unavailable)";
          statusTone = "is-warn";
        }
      } finally {
        if (dlgSaveBtn) dlgSaveBtn.disabled = false;
      }
    }

    if (existingIdx >= 0) {
      list[existingIdx] = nextEntry;
    } else {
      list.unshift(nextEntry);
    }
    store[activeDomain] = list;
    writeStore(store);

    renderCustomConfigLists(activeDomain);
    setFeedback(statusMsg, statusTone);
    toast(statusMsg + ": " + schema.titleOf(nextEntry));
    closeModal();
  }

  async function toggleCustomEntry(domainKey, entryId) {
    const schema = DOMAIN_SCHEMAS[domainKey];
    if (!schema) return;
    const store = readStore();
    const list = domainKey === "skills" ? skillEntries() : store[domainKey] || [];
    const idx = list.findIndex((item) => item && item.id === entryId);
    if (idx < 0) return;

    const entry = list[idx];
    const nextEnabled = !(entry.enabled !== false);
    entry.enabled = nextEnabled;
    entry.updated_at = new Date().toISOString();

    let statusMsg = "Saved locally";
    if (domainKey === "skills" && entry.sync_target !== "daemon") {
      store.skills = list.filter(s => s.sync_target !== "daemon");
    }
    if (domainKey === "skills" && entry.sync_target === "daemon") {
      return syncSkills(entry, "custom");
    }
    if (schema.supportsDaemonApi && entry.daemon_id) {
      const res = await apiJson("/v1/schedules/" + encodeURIComponent(entry.daemon_id), {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ status: nextEnabled ? "active" : "paused" })
      });
      if (res.ok) {
        entry.sync_target = "daemon";
        statusMsg = "Saved to daemon";
      } else {
        entry.sync_target = "local";
        statusMsg = "Saved locally";
      }
    }

    writeStore(store);
    renderCustomConfigLists(domainKey);
    toast(statusMsg + " · " + schema.titleOf(entry) + (nextEnabled ? " ON" : " OFF"));
  }

  async function deleteCustomEntry(domainKey, entryId) {
    const schema = DOMAIN_SCHEMAS[domainKey];
    if (!schema) return;
    const store = readStore();
    const list = domainKey === "skills" ? skillEntries() : store[domainKey] || [];
    const idx = list.findIndex((item) => item && item.id === entryId);
    if (idx < 0) return;

    const [removed] = list.splice(idx, 1);
    let statusMsg = "Deleted locally";
    if (domainKey === "skills" && removed.sync_target === "daemon") {
      return syncSkills(removed, "delete");
    }
    if (schema.supportsDaemonApi && removed && removed.daemon_id) {
      const res = await apiJson("/v1/schedules/" + encodeURIComponent(removed.daemon_id), {
        method: "DELETE"
      });
      statusMsg = res.ok ? "Deleted from daemon & local" : "Deleted locally (daemon unavailable)";
    }

    store[domainKey] = domainKey === "skills" ? list.filter(s => s.sync_target !== "daemon") : list;
    writeStore(store);
    renderCustomConfigLists(domainKey);
    toast(statusMsg + ": " + schema.titleOf(removed || {}));
  }

  function renderDomainHost(host, domainKey, entries) {
    const schema = DOMAIN_SCHEMAS[domainKey];
    if (!host || !schema) return;
    host.replaceChildren();
    if (!entries.length) return;

    const header = document.createElement("div");
    header.className = "fw-custom-cfg-header";

    const hTitle = document.createElement("span");
    hTitle.className = "fw-custom-cfg-header-title";
    const hText = document.createElement("span");
    hText.textContent = schema.plural;
    const hCount = document.createElement("span");
    hCount.className = "tag mono";
    hCount.textContent = String(entries.length);
    hTitle.append(hText, hCount);

    header.appendChild(hTitle);
    host.appendChild(header);

    const listEl = document.createElement("div");
    listEl.className = "fw-custom-cfg-list";

    entries.forEach((entry) => {
      const enabled = entry.enabled !== false;
      const item = document.createElement("div");
      item.className = "fw-custom-cfg-item" + (enabled ? "" : " is-disabled");

      const main = document.createElement("div");
      main.className = "fw-custom-cfg-item-main";

      const top = document.createElement("div");
      top.className = "fw-custom-cfg-item-top";

      const nameEl = document.createElement("span");
      nameEl.className = "fw-custom-cfg-item-name" + (domainKey === "skills" ? " mono" : "");
      nameEl.textContent = schema.titleOf(entry);

      const stateTag = document.createElement("span");
      const localRule = domainKey === "hooks" || domainKey === "safety";
      stateTag.className = "tag mono " + (enabled && !localRule ? "ok" : "");
      stateTag.textContent = localRule
        ? (enabled ? "Selected locally" : "Off locally")
        : (enabled ? "ACTIVE" : "PAUSED");

      const syncTag = document.createElement("span");
      syncTag.className = "tag mono " + (entry.sync_target === "daemon" ? "accent" : "");
      syncTag.textContent = localRule ? "No enforcement"
        : entry.sync_target === "daemon" ? "Daemon" : "Local";

      top.append(nameEl, stateTag, syncTag);

      const sub = document.createElement("div");
      sub.className = "fw-custom-cfg-item-sub mono";
      sub.textContent = schema.summaryOf(entry) + (entry.sharing ? " \u00b7 " + entry.sharing : "");

      main.append(top, sub);

      const actions = document.createElement("div");
      actions.className = "fw-custom-cfg-item-actions";

      const toggleBtn = document.createElement("button");
      toggleBtn.type = "button";
      toggleBtn.className = "hw-toggle";
      toggleBtn.setAttribute("role", "switch");
      toggleBtn.setAttribute("aria-checked", String(enabled));
      toggleBtn.setAttribute("aria-label", "Toggle " + schema.titleOf(entry));
      toggleBtn.addEventListener("click", () => toggleCustomEntry(domainKey, entry.id));

      const editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "mini-btn fw-cfg-row-btn";
      editBtn.textContent = "Edit";
      editBtn.addEventListener("click", () => openCustomConfigModal(domainKey, entry.id));

      const jsonBtn = document.createElement("button");
      jsonBtn.type = "button";
      jsonBtn.className = "mini-btn fw-cfg-row-btn";
      jsonBtn.textContent = "JSON";
      jsonBtn.title = "Inspect " + schema.plural + " JSON";
      jsonBtn.addEventListener("click", () => {
        if (typeof window.fwOpenJsonInspector === "function") {
          window.fwOpenJsonInspector(schema.jsonSubsystem);
        }
      });

      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "mini-btn fw-danger-btn fw-cfg-row-btn";
      const delKey = domainKey + ":" + entry.id;
      delBtn.textContent = armedDeleteKey === delKey ? "Confirm?" : "Delete";
      delBtn.addEventListener("click", () => {
        if (armedDeleteKey === delKey) {
          armedDeleteKey = "";
          if (armedDeleteTimer) {
            window.clearTimeout(armedDeleteTimer);
            armedDeleteTimer = 0;
          }
          deleteCustomEntry(domainKey, entry.id);
        } else {
          armedDeleteKey = delKey;
          delBtn.textContent = "Confirm?";
          if (armedDeleteTimer) window.clearTimeout(armedDeleteTimer);
          armedDeleteTimer = window.setTimeout(() => {
            armedDeleteKey = "";
            armedDeleteTimer = 0;
            renderCustomConfigLists(domainKey);
          }, CUSTOM_CONFIG_DELETE_ARM_MS);
        }
      });

      actions.append(toggleBtn, editBtn, jsonBtn, delBtn);
      item.append(main, actions);
      listEl.appendChild(item);
    });

    host.appendChild(listEl);
  }

  function renderCustomConfigLists(onlyDomain) {
    const store = readStore();
    const targets = onlyDomain && DOMAIN_SCHEMAS[onlyDomain] ? [onlyDomain] : DOMAIN_KEYS;
    targets.forEach((domainKey) => {
      if (domainKey === "skills") renderSharedSkills();
      const entries = domainKey === "skills" ? skillEntries() : store[domainKey] || [];
      document.querySelectorAll('[data-custom-config-list="' + domainKey + '"]').forEach((host) => {
        renderDomainHost(host, domainKey, entries);
      });
    });
  }

  if (dlgEnabledToggle) {
    dlgEnabledToggle.addEventListener("click", () => {
      const next = dlgEnabledToggle.getAttribute("aria-checked") !== "true";
      syncEnabledToggleUi(next);
    });
  }

  if (dlgForm) {
    dlgForm.addEventListener("submit", (ev) => {
      ev.preventDefault();
      saveActiveModalEntry();
    });
  }

  if (dlgJsonBtn) {
    dlgJsonBtn.addEventListener("click", () => {
      const schema = DOMAIN_SCHEMAS[activeDomain];
      closeModal();
      if (schema && typeof window.fwOpenJsonInspector === "function") {
        window.fwOpenJsonInspector(schema.jsonSubsystem);
      }
    });
  }

  if (dlgDeleteBtn) {
    dlgDeleteBtn.addEventListener("click", async () => {
      if (!activeEditingId) return;
      if (await deleteCustomEntry(activeDomain, activeEditingId) === false) return;
      closeModal();
    });
  }

  if (dlgCancelBtn) dlgCancelBtn.addEventListener("click", closeModal);
  if (dlgCloseBtn) dlgCloseBtn.addEventListener("click", closeModal);
  if (dlg) {
    dlg.addEventListener("click", (ev) => {
      if (ev.target === dlg) closeModal();
    });
  }

  document.addEventListener("click", (ev) => {
    const btn = ev.target && ev.target.closest ? ev.target.closest("[data-custom-config-add]") : null;
    if (!btn) return;
    ev.preventDefault();
    ev.stopPropagation();
    const domainKey = btn.getAttribute("data-custom-config-add");
    if (domainKey && DOMAIN_SCHEMAS[domainKey]) {
      openCustomConfigModal(domainKey, null);
    }
  });

  if (document.querySelector("#fleet-skills.is-active")) void syncSkills();
  window.__fwRenderCustomConfigs = renderCustomConfigLists;
  window.__fwOpenCustomConfigModal = openCustomConfigModal;

  renderCustomConfigLists();
  window.addEventListener("fw-tab-change", () => {
    (window.requestIdleCallback || window.requestAnimationFrame)(() => renderCustomConfigLists());
  });
})();
