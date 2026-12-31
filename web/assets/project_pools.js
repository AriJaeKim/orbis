// Worker budgets for each project and limits for each computer. All values come from the daemon.
(() => {
  "use strict";
  const page = document.getElementById("settingsPageEngine");
  if (!page || document.getElementById("projectPools")) return;

  const POLL_MS = 5000;
  const ANY_HOST = "*";
  const HOST = /^[A-Za-z0-9._-]{1,253}$/;
  const REASONS = {
    disabled: "Paused",
    no_demand: "No queued work",
    demand_met: "All queued work has a slot",
    at_max_workers: "At its maximum",
    stretch_disabled: "At its minimum. Stretching is off",
    global_limit: "Waiting for a free slot",
    draining: "Over budget. Extra workers finish normally",
    ram_gated: "Waiting for RAM",
    cpu_gated: "Waiting for CPU",
    provider_held: "Waiting for provider quota",
    no_eligible_host: "No allowed computer can take work",
    no_launchable_work: "Queued work cannot start. Check its worktree",
    empty_backlog_paused: "Paused (empty backlog)"
  };
  const REFILL_MODES = [
    ["always", "Always"],
    ["burn_until_on_pace", "Burn until on pace"]
  ];
  // Used only when the daemon has no saved engine settings yet.
  const NEW_ENGINE = {
    disk_free_gb: null, tailscale_enabled: false, tailscale_hosts: "", phone_https_bridge: false, parallel_streams: null,
    slot_refill: {enabled: false, min_active_streams: 4},
    limits: {max_open_prs: null, max_concurrent_agents: null, max_backlog_items: null}
  };

  function make(tag, text = "", className = "") {
    const node = document.createElement(tag);
    if (text) node.textContent = text;
    if (className) node.className = className;
    return node;
  }
  function button(text, onclick, className = "mini-btn") {
    const node = make("button", text, className);
    node.type = "button";
    node.onclick = onclick;
    return node;
  }
  function field(title, value, placeholder = "") {
    const label = make("label", "", "setting-stack");
    const input = make("input", "", "num-stepper-input mono");
    input.value = String(value ?? "");
    input.placeholder = placeholder;
    input.setAttribute("aria-label", title);
    label.append(make("span", title, "setting-desc"), input);
    return {label, input};
  }
  function selectField(title, value, options) {
    const label = make("label", "", "setting-stack");
    const input = make("select", "", "num-stepper-input mono");
    input.setAttribute("aria-label", title);
    for (const [optValue, optLabel] of options) {
      const option = make("option", optLabel);
      option.value = optValue;
      input.append(option);
    }
    input.value = String(value ?? options[0][0]);
    label.append(make("span", title, "setting-desc"), input);
    return {label, input};
  }
  function check(title, checked) {
    const label = make("label", "", "setting-desc");
    const input = make("input");
    input.type = "checkbox";
    input.checked = checked;
    label.append(input, make("span", " " + title));
    return {label, input};
  }
  function row(...nodes) {
    const node = make("div", "", "fwx-limit-ctl");
    node.append(...nodes);
    return node;
  }

  const section = make("details", "", "setting-group");
  section.id = "projectPools";
  const totals = make("p", "", "setting-desc");
  const status = make("p", "", "setting-desc");
  status.setAttribute("role", "status");
  const poolList = make("div", "", "setting-stack");
  const found = make("div", "", "setting-stack");
  const hostList = make("div", "", "setting-stack");
  const guardList = make("div", "", "setting-stack");
  const names = make("datalist");
  names.id = "projectPoolHosts";
  const newName = field("Repository name", "", "orbis");
  const save = button("Save pools", () => commit(), "keycap-btn is-accent");
  const summary = make("summary", "Multi-Project Elastic Pools", "setting-group-label");

  let saved = {pools: [], guards: []};
  let live = null;
  let pools = [];
  let guards = [];
  let loaded = false;
  let busy = false;
  let timer = null;

  // The daemon identifies a project by its lowercase repository name.
  const slug = (name) => name.trim().toLowerCase().replace(/[^a-z0-9._/-]+/g, "-").replace(/^-+|-+$/g, "")
    .replace(/\/+/g, "/").replace(/^\/+|\/+$/g, "");
  const MAX_ID = 128;
  const longId = (id) => id.length > MAX_ID && "Shorten the repository name to " + MAX_ID + " characters.";
  // The daemon counts UTF-8 bytes in a label.
  const longLabel = (label) => new TextEncoder().encode(label).length > MAX_ID && "Shorten the label to " + MAX_ID + " bytes.";
  const percent = (value) => value == null ? "unknown" : Math.round(value * 10) / 10 + "%";

  async function request(name, body) {
    const {V1_ROUTES} = await import("./generated/v1-routes.js");
    const options = {credentials: "same-origin", cache: "no-store", redirect: "error"};
    if (body) Object.assign(options, {method: "PATCH", headers: {"Content-Type": "application/json"}, body: JSON.stringify(body)});
    const response = await fetch(V1_ROUTES[name], options);
    if (!response.ok) throw new Error("The daemon refused the request (HTTP " + response.status + ").");
    return response.json();
  }
  async function readToggles(body) {
    const reply = await request("getToggles", body);
    if (!reply.toggles || (body && reply.ok !== true)) throw new Error("The daemon did not confirm the settings.");
    return reply.toggles;
  }
  function lists(toggles) {
    const refill = toggles.engine_settings?.slot_refill;
    return {pools: refill?.project_pools ?? [], guards: refill?.host_guards ?? []};
  }

  function liveText(project) {
    const hosts = project.placements.map((place) => place.workers + " on " + place.host_id).join(", ");
    return [
      project.active_workers + " active / " + project.allocated_budget + " allocated / " + project.stretched_slots +
        " stretched, " + project.queued_demand + " queued",
      REASONS[project.reason] || project.reason,
      hosts && "Next: " + hosts,
      !project.runs_locally && "Not started by this computer's automatic refill"
    ].filter(Boolean).join(". ");
  }
  function hostText(host) {
    const name = host.host_id === "local" ? host.label + " (this computer)" : host.label;
    if (!host.online) return name + ": offline";
    return name + ": CPU " + percent(host.cpu_pct) + " of " + host.max_cpu_pct + "%" + (host.cpu_gated ? " (holding new work)" : "") +
      ", RAM " + percent(host.ram_pct) + " of " + host.max_ram_pct + "%" + (host.ram_gated ? " (holding new work)" : "") +
      ", " + host.available_slots + " free";
  }

  function addPool(pool) {
    const box = make("div", "", "fwx-rule");
    const counts = make("div", "", "setting-desc");
    const label = field("Label", pool.label);
    const min = field("Minimum workers", String(pool.min_workers ?? 0));
    const max = field("Maximum workers", pool.max_workers, "Unlimited");
    const weight = field("Priority", String(pool.priority_weight ?? 100));
    const hosts = field("Preferred computers", (pool.preferred_hosts ?? []).join(", "), "Any");
    const refillMode = selectField(
      "Refill mode",
      pool.refill_mode === "burn_until_on_pace" ? "burn_until_on_pace" : "always",
      REFILL_MODES
    );
    const enabled = check("Enabled", pool.enabled !== false);
    const stretch = check("Stretch into idle slots", pool.stretch_enabled !== false);
    const entry = {id: pool.project_id, box, counts, label, min, max, weight, hosts, refillMode, enabled, stretch};
    box.append(make("strong", pool.project_id, "mono"), counts,
      row(label.label, min.label, max.label, weight.label, hosts.label, refillMode.label),
      row(enabled.label, stretch.label, button("Remove " + pool.project_id, () => {
        pools = pools.filter((other) => other !== entry);
        box.remove();
        showLive();
      })));
    pools.push(entry);
    poolList.append(box);
  }
  function addGuard(guard) {
    const host = field("Computer", guard.host, "Name, or * for any other");
    host.input.setAttribute("list", names.id);
    const cpu = field("CPU limit %", guard.max_cpu_pct, "Default");
    const ram = field("RAM limit %", guard.max_ram_pct, "Default");
    const entry = {host, cpu, ram};
    const box = row(host.label, cpu.label, ram.label, button("Remove limit", () => {
      guards = guards.filter((other) => other !== entry);
      box.remove();
    }));
    guards.push(entry);
    guardList.append(box);
  }
  function showDraft() {
    pools = [];
    guards = [];
    poolList.replaceChildren();
    guardList.replaceChildren();
    saved.pools.forEach(addPool);
    saved.guards.forEach(addGuard);
    showLive();
  }
  function showLive() {
    const projects = live?.projects ?? [];
    for (const pool of pools) {
      const project = projects.find((item) => item.settings.project_id === pool.id);
      pool.counts.textContent = project ? liveText(project) : "No live counts yet";
    }
    found.replaceChildren(...projects.filter((item) => !pools.some((pool) => pool.id === item.settings.project_id)).map((item) => {
      const id = item.settings.project_id;
      return row(make("span", id + ": " + liveText(item), "setting-desc"),
        button("Set limits for " + id, () => { addPool({project_id: id, label: id}); showLive(); }));
    }));
    hostList.replaceChildren(...(live?.hosts ?? []).map((host) => make("div", hostText(host), "setting-desc")));
    names.replaceChildren(...[ANY_HOST, ...(live?.hosts ?? []).map((host) => host.host_id === "local" ? host.label : host.host_id)]
      .map((value) => { const option = make("option"); option.value = value; return option; }));
    totals.textContent = !live ? "Live worker counts are unavailable." : [
      live.active_workers + " of " + live.max_active_streams + " workers active",
      live.global_available_slots + " free",
      live.ram_gated && "RAM limit reached or unknown",
      live.cpu_gated && "CPU limit reached or unknown",
      live.empty_backlog_paused && "Empty backlog — refill paused",
      !live.refill_enabled && "Automatic refill is off",
      !live.pools_configured && "No project pools saved. Refill uses its normal target"
    ].filter(Boolean).join(" · ");
  }

  function whole(input, min, max, title, optional) {
    const value = input.value.trim();
    if (optional && value === "") return null;
    const number = Number(value);
    if (!/^\d+$/.test(value) || number < min || number > max) {
      throw new Error(title + " must be a whole number from " + min + " to " + max + ".");
    }
    return number;
  }
  function collect() {
    const project_pools = pools.map((pool) => {
      const label = pool.label.input.value.trim();
      const long = longId(pool.id) || longLabel(label);
      if (long) throw new Error(pool.id + ": " + long);
      const min_workers = whole(pool.min.input, 0, 100000, pool.id + ": minimum workers");
      const max_workers = whole(pool.max.input, 1, 100000, pool.id + ": maximum workers", true);
      if (max_workers !== null && max_workers < min_workers) throw new Error(pool.id + ": maximum workers must be at least the minimum.");
      const preferred_hosts = pool.hosts.input.value.split(",").map((host) => host.trim()).filter(Boolean);
      const bad = preferred_hosts.find((host) => !HOST.test(host));
      if (bad) throw new Error(pool.id + ": " + bad + " is not a computer name.");
      const refill_mode = pool.refillMode.input.value === "burn_until_on_pace" ? "burn_until_on_pace" : "always";
      return {
        project_id: pool.id, label, enabled: pool.enabled.input.checked, min_workers, max_workers,
        priority_weight: whole(pool.weight.input, 1, 10000, pool.id + ": priority"),
        stretch_enabled: pool.stretch.input.checked, preferred_hosts, refill_mode
      };
    });
    const seen = new Set();
    const host_guards = guards.map((guard) => {
      const host = guard.host.input.value.trim();
      if (host !== ANY_HOST && !HOST.test(host)) throw new Error("Enter a computer name for each limit, or * for any other computer.");
      if (seen.has(host.toLowerCase())) throw new Error(host + " has two limits.");
      seen.add(host.toLowerCase());
      const max_cpu_pct = whole(guard.cpu.input, 10, 100, host + ": CPU limit", true);
      const max_ram_pct = whole(guard.ram.input, 10, 95, host + ": RAM limit", true);
      if (max_cpu_pct === null && max_ram_pct === null) throw new Error(host + ": set a CPU or RAM limit.");
      return {host, max_cpu_pct, max_ram_pct};
    });
    return {project_pools, host_guards};
  }

  async function commit() {
    if (busy || !loaded) return;
    busy = true;
    save.disabled = true;
    try {
      const next = collect();
      status.textContent = "Saving…";
      // Other engine settings may have changed since the load. Send their current values.
      const current = await readToggles();
      if (JSON.stringify(lists(current)) !== JSON.stringify(saved)) {
        throw new Error("Pools changed elsewhere. Reload before saving.");
      }
      const engine = current.engine_settings ??
        {...NEW_ENGINE, slot_refill: {...NEW_ENGINE.slot_refill, enabled: (await request("getSlotRefillPools")).refill_enabled}};
      saved = lists(await readToggles({engine_settings: {...engine, slot_refill: {...engine.slot_refill, ...next}}}));
      showDraft();
      status.textContent = "Saved.";
    } catch (error) {
      status.textContent = error.message;
    } finally {
      busy = false;
      save.disabled = !loaded;
    }
    await refresh();
  }
  async function load() {
    loaded = false;
    save.disabled = true;
    try {
      saved = lists(await readToggles());
      loaded = true;
      save.disabled = false;
      status.textContent = "";
      showDraft();
    } catch {
      status.textContent = "Project pools could not be read. Sign in to Orbis and reload.";
    }
  }
  async function refresh() {
    try {
      live = await request("getSlotRefillPools");
    } catch {
      live = null;
    }
    showLive();
  }
  function schedule() {
    window.clearTimeout(timer);
    if (!section.open) return;
    timer = window.setTimeout(async () => {
      // A closed settings dialog hides the page, so it needs no requests.
      if (!document.hidden && page.offsetParent !== null) await refresh();
      schedule();
    }, POLL_MS);
  }

  section.append(summary,
    make("p", "Projects share worker slots. A busy project borrows idle slots and gives them back as its workers finish. " +
      "Leave the maximum empty for unlimited stretching up to Max Active Streams.", "setting-desc"),
    totals, poolList, found,
    row(newName.label, button("Add project", () => {
      const id = slug(newName.input.value);
      if (!id || pools.some((pool) => pool.id === id)) return;
      if (longId(id)) {
        status.textContent = longId(id);
        return;
      }
      addPool({project_id: id, label: newName.input.value.trim()});
      newName.input.value = "";
      showLive();
    })),
    make("p", "Automatic refill starts work only on this computer. Other computers receive work through dispatch.", "setting-desc"),
    make("div", "Computer limits", "setting-name"),
    make("p", "A computer stops taking new work at its CPU or RAM limit. Running workers continue. " +
      "Use * for any computer without its own limit.", "setting-desc"),
    hostList, guardList, names,
    row(button("Add computer limit", () => addGuard({host: ""})),
      button("Set default for any computer", () => {
        if (!guards.some((guard) => guard.host.input.value.trim() === ANY_HOST)) addGuard({host: ANY_HOST, max_cpu_pct: 85});
      })),
    status, row(button("Reload", () => load().then(refresh)), save));
  save.disabled = true;
  section.ontoggle = async () => {
    schedule();
    if (!section.open) return;
    if (!loaded) await load();
    await refresh();
  };
  const anchor = document.getElementById("settingsDelegationGroup");
  if (anchor) anchor.after(section);
  else page.append(section);
})();
