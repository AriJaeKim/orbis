(function (host) {
  "use strict";
  const {mount, el, button, request} = host.FWOperatorPanel;
  const JSON_INDENT = 2;
  const ACK_KEY = "fw.drift.acknowledged";
  const MIN_HTTP_STATUS = 100;
  const MAX_HTTP_STATUS = 599;
  const CONFIG_FIELDS = {
    enabled: "Monitor turn outcomes",
    canaries_enabled: "Allow token-spending canaries",
    canary_cooldown_secs: "Canary cooldown (seconds)",
    max_canaries_per_day: "Daily canaries per model",
    degraded_enter_health: "Enter degraded below health",
    degraded_exit_health: "Exit degraded at health",
    throttled_enter_error_rate: "Enter throttled at error rate",
    throttled_exit_error_rate: "Exit throttled at error rate",
    recovery_confirm_samples: "Healthy samples for recovery",
    min_state_dwell_secs: "Minimum time in state (seconds)",
    catalog_drift_webhook_url: "Catalog drift webhook URL (optional)"
  };
  function field(form, label, name, type = "text") {
    const row = el("label", label);
    const input = el("input", null, "tool-select");
    input.name = name;
    input.type = type;
    input.required = type !== "checkbox" && name !== "catalog_drift_webhook_url";
    row.append(input);
    form.append(row);
    return input;
  }
  function configuration(save) {
    const form = el("form");
    const controls = new Map();
    for (const [key, label] of Object.entries(CONFIG_FIELDS)) {
      const type = key.endsWith("enabled") ? "checkbox" : key.endsWith("_url") ? "text" : "number";
      const input = field(form, label, key, type);
      if (input.type === "number") input.step = "any";
      controls.set(key, input);
    }
    const submit = el("button", "Save drift settings", "tool-btn");
    form.append(submit);
    const dirty = new Set();
    form.addEventListener("input", e => dirty.add(e.target.name));
    form.addEventListener("submit", e => {
      e.preventDefault();
      const patch = {};
      for (const key of dirty) {
        const input = controls.get(key);
        patch[key] = input.type === "checkbox" ? input.checked
          : input.type === "text" ? input.value.trim() : input.valueAsNumber;
      }
      if (dirty.size) save(patch, () => dirty.clear());
    });
    const details = el("details");
    details.append(el("summary", "Thresholds and canary budget"), form);
    details.hidden = true;
    return {details, update(config) {
      for (const [key, input] of controls) {
        if (dirty.has(key)) continue;
        if (input.type === "checkbox") input.checked = config[key];
        else input.value = config[key] ?? "";
      }
      details.hidden = false;
    }};
  }
  function outcomeForm(record) {
    const details = el("details");
    const form = el("form");
    const provider = field(form, "Provider ID", "provider");
    const model = field(form, "Model ID", "model");
    const task = field(form, "Task kind (optional)", "task_kind");
    task.required = false;
    const status = field(form, "Observed HTTP status", "http_status", "number");
    status.min = MIN_HTTP_STATUS;
    status.max = MAX_HTTP_STATUS;
    form.append(el("button", "Record observed turn", "tool-btn"));
    form.addEventListener("submit", e => {
      e.preventDefault();
      const payload = {provider: provider.value.trim(), model: model.value.trim(), http_status: status.valueAsNumber};
      if (task.value.trim()) payload.task_kind = task.value.trim();
      record(payload, () => { status.value = ""; });
    });
    details.append(el("summary", "Report a turn missing from telemetry"),
      el("p", "Only submit real, unrecorded turns. A turn can trigger a canary if enabled."), form);
    return details;
  }
  function acknowledgmentKey(m) {
    return JSON.stringify([m.provider, m.model, m.task_kind, m.state_since_ms, m.load_state, m.reasons]);
  }
  function alertButton(m) {
    const key = acknowledgmentKey(m);
    // Storage can be blocked or hold bad data. Treat both as nothing acknowledged.
    function read() {
      try {
        const saved = JSON.parse(host.sessionStorage.getItem(ACK_KEY) || "[]");
        return new Set(Array.isArray(saved) ? saved : []);
      } catch (_) {
        return new Set();
      }
    }
    const toggle = button("", () => {
      const keys = read();
      if (!keys.delete(key)) keys.add(key);
      try {
        host.sessionStorage.setItem(ACK_KEY, JSON.stringify([...keys]));
      } catch (_) {
        toggle.textContent = "Acknowledgment not saved: browser storage is blocked";
        return;
      }
      update();
    });
    function update() {
      toggle.textContent = read().has(key) ? "Reset acknowledgment" : "Acknowledge in this tab";
    }
    update();
    return toggle;
  }
  mount("modelDriftPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const summary = el("p"), catalogSection = el("div"), rows = el("div"), probeResult = el("pre");
    probeResult.hidden = true;
    const config = configuration((patch, committed) => run(async () => {
      const saved = await request(V1_ROUTES.patchModelsDriftConfig, "PATCH", patch);
      committed();
      config.update(saved.config);
      await refresh();
      return "Drift settings saved";
    }));
    const outcome = outcomeForm((payload, committed) => run(async () => {
      const result = await request(V1_ROUTES.postModelsDriftOutcome, "POST", payload);
      if (!result.outcome?.recorded) throw new Error("Turn was not recorded. Check monitoring settings.");
      committed();
      await refresh();
      return "Turn recorded";
    }));
    content.append(summary, catalogSection, config.details, outcome, probeResult, rows);
    let previous, previousCatalog, lastCatalog = null;
    function catalogCard(item) {
      const card = el("article");
      const title = item.provider + " / " + item.model_id + " · " + item.kind;
      const details = [];
      if (Array.isArray(item.missing_efforts) && item.missing_efforts.length) {
        details.push("Efforts: " + item.missing_efforts.join(", "));
      }
      if (Array.isArray(item.new_options) && item.new_options.length) {
        details.push("Options: " + item.new_options.join(", "));
      }
      card.append(
        el("strong", title),
        el("p", (details.length ? details.join(" · ") + " · " : "") + "Detected " + item.detected_at),
        button("Acknowledge", () => run(async () => {
          await request(V1_ROUTES.postModelsDriftCatalogAck, "POST", {id: item.id});
          await refresh();
          return "Catalog drift acknowledged";
        }))
      );
      return card;
    }
    function modelCard(m) {
      const card = el("article");
      const name = m.provider + " / " + m.model;
      const reasons = m.reasons.join(", ");
      card.append(el("strong", name + " · " + m.task_kind),
        el("p", m.load_state + " · Health " + (m.health_score ?? "unknown") + " · Samples " + m.samples));
      if (reasons || ["degraded", "throttled"].includes(m.load_state)) {
        card.append(el("p", reasons || m.load_state));
        try { card.append(alertButton(m)); }
        catch { card.append(el("span", "Session storage unavailable")); }
      }
      const inspect = el("details");
      inspect.append(el("summary", "Telemetry and canary history"), el("pre", JSON.stringify(m, null, JSON_INDENT)));
      card.append(button("Probe model", () => run(async () => {
        if (!host.confirm("Probe " + name + "? This can spend model tokens.")) return "Probe canceled";
        probeResult.hidden = true;
        const result = await request(V1_ROUTES.postModelsProbe, "POST", {provider_id: m.provider, model_id: m.model});
        probeResult.textContent = name + " · " + result.probe_status + "\n" + JSON.stringify(result, null, JSON_INDENT);
        probeResult.hidden = false;
        return "Probe completed";
      })), inspect);
      return card;
    }
    function renderCatalog(catalogResult, outageError) {
      if (catalogResult.ok) lastCatalog = catalogResult.unacknowledged;
      const unack = Array.isArray(lastCatalog) ? lastCatalog : [];
      const unavailable = !catalogResult.ok || Boolean(outageError);
      const reason = !catalogResult.ok ? catalogResult.error : outageError;
      const catalogSummary = !unavailable
        ? String(unack.length)
        : unack.length
          ? unack.length + " (stale, refresh unavailable)"
          : "unavailable";
      const catalogSig = JSON.stringify({
        ok: !unavailable,
        error: unavailable ? reason : null,
        unack
      });
      if (catalogSig !== previousCatalog) {
        const nodes = [];
        if (unavailable) {
          nodes.push(el(
            "p",
            unack.length
              ? "Catalog drift refresh unavailable (" + reason + "); showing last known alerts."
              : "Catalog drift alerts unavailable (" + reason + ")."
          ));
        }
        if (unack.length) {
          const visibleIds = unack.map(item => item.id).filter(Boolean);
          const header = el("div");
          header.append(
            el("strong", "New model / catalog schema alerts (" + unack.length + ") "),
            button("Acknowledge all", () => run(async () => {
              const result = await request(V1_ROUTES.postModelsDriftCatalogAck, "POST", {ids: visibleIds});
              await refresh();
              return result && result.unacknowledged_count > 0
                ? "Displayed catalog drift alerts acknowledged (" + result.unacknowledged_count + " newer remaining)"
                : "All catalog drift alerts acknowledged";
            }))
          );
          nodes.push(header, ...unack.map(catalogCard));
        }
        catalogSection.replaceChildren(...nodes);
        previousCatalog = catalogSig;
      }
      return catalogSummary;
    }
    async function refresh() {
      const [driftOutcome, catalogOutcome] = await Promise.allSettled([
        request(V1_ROUTES.getModelsDrift).then(res => {
          if (!res || !Array.isArray(res.models) || !res.config) {
            throw new Error("Invalid drift report");
          }
          return res;
        }),
        request(V1_ROUTES.getModelsDriftCatalog).then(res => {
          if (!res || !Array.isArray(res.unacknowledged)) {
            throw new Error("Invalid catalog drift report");
          }
          return res.unacknowledged;
        })
      ]);
      const catalogResult = catalogOutcome.status === "fulfilled"
        ? {ok: true, unacknowledged: catalogOutcome.value}
        : {
            ok: false,
            error: catalogOutcome.reason && catalogOutcome.reason.message
              ? String(catalogOutcome.reason.message)
              : "unavailable"
          };
      if (driftOutcome.status !== "fulfilled") {
        const mainErr = driftOutcome.reason instanceof Error
          ? driftOutcome.reason
          : new Error(driftOutcome.reason ? String(driftOutcome.reason) : "Drift refresh unavailable");
        const catalogSummary = renderCatalog(catalogResult, mainErr.message);
        summary.textContent = "Drift status unavailable · Unacknowledged catalog drift " + catalogSummary;
        throw mainErr;
      }
      const data = driftOutcome.value;
      config.update(data.config);
      outcome.hidden = !data.enabled;
      const catalogSummary = renderCatalog(catalogResult, null);
      summary.textContent = (data.enabled ? "Monitoring" : "Monitoring off") +
        " · Advisory only · Canary tokens spent " + (data.canary_tokens_spent_total ?? "unknown") +
        " · Unacknowledged catalog drift " + catalogSummary;
      const signature = JSON.stringify(data.models);
      if (signature !== previous) {
        rows.replaceChildren(...data.models.map(modelCard));
        if (!data.models.length) rows.append(el("p", "No observed turns yet."));
        previous = signature;
      }
    }
    outcome.hidden = true;
    return refresh;
  });
})(window);
