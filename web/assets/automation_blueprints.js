/* Settings → Automation Blueprints: fill a template's typed fields and create a
 * paused schedule from it. */
(function (host) {
  "use strict";
  const DAYS = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

  /** Instantiate body values from [field, value] pairs; blank optional inputs are left to the daemon's defaults. */
  function slotValues(entries) {
    const values = {};
    for (const [field, value] of entries) {
      if (Array.isArray(value) ? value.length : value !== "") values[field.name] = value;
    }
    return values;
  }

  /** The daemon takes weekdays as names, in week order. */
  const checkedDays = (checked) => DAYS.filter((_, index) => checked[index]);

  if (typeof module === "object" && module.exports) {
    module.exports = { slotValues, checkedDays };
    return;
  }
  const { mount, el, request } = host.FWOperatorPanel;

  function input(field) {
    const fallback = field.default;
    if (field.type === "weekdays") {
      const group = el("fieldset");
      group.append(el("legend", field.label));
      const boxes = DAYS.map((day) => {
        const label = el("label", null), box = el("input");
        box.type = "checkbox";
        box.checked = Array.isArray(fallback) && fallback.includes(day);
        label.append(box, document.createTextNode(" " + day + " "));
        group.append(label);
        return box;
      });
      return { node: group, read: () => checkedDays(boxes.map((box) => box.checked)) };
    }
    const label = el("label", field.label + " ");
    const control = el(field.type === "enum" ? "select" : "input", null, "tool-select");
    if (field.type === "enum") {
      for (const option of field.options || []) control.append(el("option", option));
    } else {
      control.type = field.type === "time" ? "time" : "text";
      if (field.type === "text") control.maxLength = 500;
    }
    if (typeof fallback === "string") control.value = fallback;
    control.required = fallback === undefined;
    label.append(control, field.type === "time" ? document.createTextNode(" UTC unless the blueprint sets a time zone") : "");
    return { node: label, read: () => control.value };
  }

  function card(blueprint, routes, run) {
    const form = el("form");
    form.append(el("strong", blueprint.title), el("p", blueprint.description, "setting-desc"));
    const slots = (blueprint.fields || []).map((field) => {
      const slot = input(field);
      form.append(slot.node);
      return [field, slot];
    });
    const errors = el("p", "", "setting-desc");
    errors.setAttribute("role", "alert");
    form.append(el("button", "Create paused schedule", "tool-btn"), errors);
    // One request id per filled form, so a retry after a lost reply does not create a second schedule.
    let requestId = null;
    form.addEventListener("input", () => { requestId = null; });
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      run(async () => {
        errors.textContent = "";
        requestId ??= "blueprint-" + host.crypto.randomUUID();
        const path = routes.postSchedulesBlueprintsIdInstantiate.replace("{id}", encodeURIComponent(blueprint.key));
        const response = await (host.fwPrivateFetch || host.fetch).call(host, path, {
          method: "POST",
          credentials: "same-origin",
          redirect: "error",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            client_request_id: requestId,
            values: slotValues(slots.map(([field, slot]) => [field, slot.read()])),
          }),
        });
        const data = await response.json().catch(() => null);
        if (response.ok && data?.schedule) return "Created a paused schedule. Review it under Schedules, then resume it.";
        if (data?.error?.code === "blueprint_fields") {
          errors.textContent = data.fields.map((row) => row.field + ": " + row.reason.replaceAll("_", " ")).join(" · ");
          return "Check the highlighted fields";
        }
        throw new Error("HTTP " + response.status + " · " + (data?.error?.message || data?.error?.code || "Invalid daemon response"));
      });
    });
    return form;
  }

  mount("blueprintsPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const note = el("p", "", "setting-desc"), list = el("div");
    content.append(note, list);
    let shown;
    return async () => {
      const data = await request(V1_ROUTES.getSchedulesBlueprints);
      if (!Array.isArray(data.blueprints)) throw new Error("Invalid blueprint list");
      note.textContent = data.custom_status === "ok" ? "" : "Custom blueprints could not be read.";
      const next = JSON.stringify(data.blueprints);
      if (next === shown) return;
      shown = next;
      list.replaceChildren(...data.blueprints.map((blueprint) => card(blueprint, V1_ROUTES, run)));
    };
  });
})(typeof window === "object" ? window : globalThis);
