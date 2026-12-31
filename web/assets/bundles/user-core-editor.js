
(() => {
  const el = id => document.getElementById(id);
  const picker = el("coreEditChoice");
  const message = el("coreMessage");
  const controls = new Map();
  const selectors = () => [...document.querySelectorAll("[data-user-core]")];
  let spec, rows = [], editing = "", source = "";
  const current = key => selectors().find(s => s.dataset.userCore === key)?.value || "";
  window.userCores = {
    selection(key, mode) {
      const id = current(key) || (key === "chat" && mode && mode !== "off" ? current("delegate") : "");
      return id ? {core_id:id} : {};
    },
    needsBearer(body) {
      const core = rows.find(r => r.id === JSON.parse(body).core_id);
      // Same order as the daemon: local-only ignores the Core's harness and provider.
      if (!core || core.profile === "local-only") return false;
      const provider = (core.provider || "").trim().toLowerCase();
      return Boolean(core.harness || provider.startsWith("harness:") || window.fwIsCustomProvider?.(provider));
    }
  };
  async function api(path = "", method = "GET", data) {
    const res = await fetch("/v1/cores" + path, {method, credentials:"same-origin", cache:"no-store",
      headers:{"Content-Type":"application/json"}, body:data && JSON.stringify(data)});
    if (!res.ok) throw Error("Core request failed (" + res.status + "). Check the slug, fields and connection.");
    return res.json();
  }
  function show(row, clone = false) {
    const locked = row?.id === "review" && !clone;
    source = clone ? row.id : "";
    editing = clone ? "" : row?.id || "";
    picker.value = editing;
    el("coreSave").disabled = locked;
    el("coreRemove").disabled = !editing || locked;
    el("coreClone").disabled = !editing;
    for (const [key,input] of controls) {
      input.disabled = locked || (key === "id" && !!editing);
      if (key === "enabled") input.checked = row?.enabled ?? true;
      else input.value = row?.[key] ?? (input.options ? input.options[0].value : "");
    }
    if (!editing) controls.get("id").value = "user-" + Date.now().toString(36);
    if (clone) controls.get("name").value += " copy";
  }
  function fields() {
    el("coreFields").replaceChildren();
    for (const [key,f] of Object.entries(spec.schema.properties)) {
      const label = document.createElement("label");
      label.textContent = key.charAt(0).toUpperCase() + key.slice(1);
      const input = document.createElement(f.enum ? "select" : f.maxLength > 256 ? "textarea" : "input");
      input.className = "fw-proj-select";
      input.style.cssText = "display:block;box-sizing:border-box;width:100%;margin:4px 0";
      if (f.type === "boolean") { input.type = "checkbox"; input.style.width = "auto"; }
      if (f.enum) for (const v of f.enum) input.add(new Option(v,v));
      if (f.maxLength) input.maxLength = f.maxLength;
      if (f.pattern) input.pattern = f.pattern;
      if (key === "instructions") { input.rows = 5; label.style.gridColumn = "1/-1"; }
      const help = document.createElement("small");
      help.className = "setting-desc";
      help.textContent = f.description;
      label.append(input,help);
      el("coreFields").append(label);
      controls.set(key,input);
    }
  }
  async function refresh(id) {
    const data = await api();
    rows = data.presets.concat(data.items);
    for (const s of [picker,...selectors()]) {
      const previous = s.value;
      s.replaceChildren(new Option(s === picker ? "New Core" : "Automatic",""));
      for (const row of rows) if (s === picker || row.enabled) s.add(new Option(row.name + " (" + row.id + ")", row.id));
      s.value = previous;
      if (s.selectedIndex < 0) s.selectedIndex = 0;
      if (s !== picker) s.onchange = () => {
        for (const peer of selectors()) if (peer.dataset.userCore === s.dataset.userCore) peer.value = s.value;
      };
    }
    if (spec) show(rows.find(r => r.id === id));
  }
  function action(id,run) {
    el(id).onclick = async () => {
      message.textContent = "";
      try { await run(); } catch (e) { message.textContent = e.message; }
    };
  }
  async function openEditor() {
    if (!rows.length) await refresh();
    spec = await api("/template");
    fields();
    show(rows.find(r => r.id === picker.value));
    picker.onchange = () => show(rows.find(r => r.id === picker.value));
    action("coreNew", () => show());
    action("coreClone", () => show(rows.find(r => r.id === editing),true));
    action("coreSave", async () => {
      const data = Object.fromEntries([...controls].map(([k,c]) => [k,k === "enabled" ? c.checked : c.value]));
      if (!data.name.trim() || [...controls.values()].some(c => !c.reportValidity())) throw Error("Check name and field formats.");
      await api(source ? "/" + source + "/duplicate" : editing ? "/" + editing : "",editing ? "PATCH" : "POST",data);
      await refresh(data.id);
      message.textContent = "Saved.";
    });
    action("coreRemove", async () => {
      if (!confirm("Delete " + editing + "? Schedules using it will stop executing.")) return;
      await api("/" + editing,"DELETE");
      await refresh();
    });
    action("coreCopy", async () => {
      await navigator.clipboard.writeText(JSON.stringify(spec,null,2));
      message.textContent = "Template copied.";
    });
    action("coreSchema", () => {
      const link = document.createElement("a");
      link.download = "custom-core.schema.json";
      link.href = URL.createObjectURL(new Blob([JSON.stringify(spec.schema,null,2)],{type:"application/json"}));
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href),1000);
    });
    action("coreImport", () => {
      const v = JSON.parse(el("corePaste").value);
      if (!v || Object.keys(v).length !== controls.size || [...controls].some(([k,c]) =>
        typeof v[k] !== (k === "enabled" ? "boolean" : "string") ||
        (c.options && !spec.schema.properties[k].enum.includes(v[k])))) throw Error("Use a complete Core from the current template.");
      show();
      for (const [k,c] of controls) if (k === "enabled") c.checked = v[k]; else c.value = v[k];
      message.textContent = "Review the imported Core before saving.";
    });
  }
  const report = e => { message.textContent = e.message; };
  const editor = el("userCores");
  let opening = false;
  const load = () => {
    if (!editor.open || spec || opening) return;
    opening = true;
    message.textContent = "";
    openEditor().catch(report).finally(() => { opening = false; });
  };
  // The composer lists need the Cores at startup. Only the editor needs the template.
  refresh().catch(report);
  editor.addEventListener("toggle", load);
  load();
})();
