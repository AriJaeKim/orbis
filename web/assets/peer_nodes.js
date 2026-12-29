// Peer sessions live on the daemon. The browser only talks to its own daemon.
(() => {
  "use strict";
  const settings = document.getElementById("settingsPageGeneral");
  if (settings && !document.getElementById("peerPairing")) {
    const group = document.createElement("div");
    group.className = "setting-group";
    group.id = "peerPairing";
    const groupContent = document.getElementById("peerPairingTemplate")?.content;
    if (groupContent) group.append(groupContent.cloneNode(true));
    settings.append(group);
    const generate = group.querySelector("button");
    group.append(button("Set up this computer", () => window.fwOnboardingCards?.openSetup()));
    const output = group.querySelector("output");
    const backdrop = document.getElementById("settingsBackdrop");
    let timer;
    let version = 0;
    function clearCode() {
      version++;
      window.clearTimeout(timer);
      output.textContent = "";
    }
    generate.onclick = async () => {
      clearCode();
      const current = version;
      generate.disabled = true;
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const result = await request(V1_ROUTES.postPeersPairingCode, {});
        if (current !== version) return;
        output.textContent = result.pairing_code;
        timer = window.setTimeout(clearCode, result.expires_in_s * 1000);
      } catch {
        if (current === version) output.textContent = "Sign in to Orbis and try again.";
      } finally { generate.disabled = false; }
    };
    if (backdrop) {
      new MutationObserver(() => {
        if (!backdrop.classList.contains("is-open")) clearCode();
      }).observe(backdrop, {attributes:true, attributeFilter:["class"]});
    }
    window.addEventListener("pagehide", clearCode);
  }
  const panel = document.getElementById("overviewParallelLanesPanel");
  if (!panel || document.getElementById("peerNodes")) return;
  const section = document.createElement("details");
  section.id = "peerNodes";
  section.className = "stack";
  const sectionContent = document.getElementById("peerNodesTemplate")?.content;
  if (sectionContent) section.append(sectionContent.cloneNode(true));
  panel.append(section);
  const form = section.querySelector("form");
  const share = section.querySelector("[data-share]");
  const status = section.querySelector("[role=status]");
  const list = section.querySelector("[data-linked]");
  const configArea = section.querySelector("[data-config-sync]");
  const boxes = Array.from(share.querySelectorAll("input"));
  const projectForm = section.querySelector("[data-projects]");
  const output = section.querySelector("[data-output]");
  const routes = () => import("./generated/v1-routes.js");
  const intervalMs = 10000;
  import("./peer_security.js").then(() => window.fwPeerSecurity.attach(section, routes)).catch(() => section.append("Peer security unavailable."));
  let busy = false;
  // Each refresh owns its controller until completion or invalidation.
  let peerRequest = null;
  function cancelRefresh() { peerRequest?.abort(); peerRequest = null; }
  function element(tag, text, className) {
    const node = document.createElement(tag);
    node.textContent = text;
    node.className = className;
    return node;
  }
  function button(title, handler) {
    const node = element("button", title, "mini-btn");
    node.type = "button";
    node.onclick = handler;
    return node;
  }
  let viewing = 0;
  async function viewResult(peer, agent) {
    const current = ++viewing;
    output.hidden = false;
    output.textContent = "Loading result…";
    try {
      const { V1_ROUTES } = await routes();
      const id = peer.node_id + ":" + agent.id;
      const {delegate} = await request(V1_ROUTES.getDelegates + "/" + id);
      if (current !== viewing) return;
      if (delegate.id !== id) throw Error();
      output.textContent = [...new Set([
        id + " · " + delegate.state, delegate.summary, delegate.peer_receipt?.summary,
        delegate.transcript, delegate.truncated && "Output truncated."
      ].filter(Boolean))].join("\n\n");
    } catch {
      if (current === viewing) output.textContent = "Result unavailable. Check the link and sign-in.";
    }
  }
  function addProjects(row, peer) {
    if (!peer.projects?.length) return;
    const task = document.createElement("textarea");
    task.placeholder = "Read-only task from the current thread. Only this text is sent.";
    task.setAttribute("aria-label", "Task for " + peer.node_id);
    const models = document.createElement("select");
    models.setAttribute("aria-label", "Worker for " + peer.node_id);
    const choices = [];
    for (const [provider, ids] of Object.entries(peer.models || {})) {
      if (!peer.capacity?.capabilities.includes("provider:" + provider)) continue;
      for (const model of ids) {
        choices.push({provider, model});
        models.append(element("option", provider + " · " + model, ""));
      }
    }
    row.append(element("strong", "Shared projects", "lane-title"));
    if (choices.length) row.append(models, task);
    else row.append(element("p", "No worker model available.", "lane-sub"));
    for (const project of peer.projects) {
      const title = [project.name, project.repoTag].filter(Boolean).join(" · ");
      row.append(element("div", title, "lane-sub"));
      if (!choices.length) continue;
      row.append(button("Hand off to " + project.name, async () => {
        if (busy) return;
        const prompt = task.value.trim();
        if (!prompt) { task.focus(); return; }
        busy = true;
        cancelRefresh();
        const parent_thread_id = window.__fwActiveChatThreadId || "main-console";
        status.textContent = "Sending read-only task…";
        try {
          const { V1_ROUTES } = await routes();
          const result = await request(V1_ROUTES.postDelegates, {
            id: "del_" + window.crypto.randomUUID(), parent_thread_id, prompt,
            ...choices[models.selectedIndex], target_node: peer.node_id,
            remote_project_id: project.id, task_kind: "research", permission_mode: "read_only"
          });
          if (!result.delegate?.id) throw Error();
          task.value = "";
          status.textContent = "Sent " + result.delegate.id + " to " + peer.node_id + ".";
          window.refreshParallelWorkLanes?.();
        } catch {
          status.textContent = "Handoff unconfirmed. Check peer workers before retrying.";
        } finally { busy = false; }
      }));
    }
  }
  async function transfer(scope, body, submittedInput) {
    if (busy) return;
    const submitted = submittedInput?.value;
    busy = true;
    cancelRefresh();
    status.textContent = "Updating T3 transfer...";
    try {
      const { V1_ROUTES } = await routes();
      const {result} = await request(V1_ROUTES.postPeers + "?scope=t3_" + scope, body);
      if (submittedInput && submittedInput.value === submitted) submittedInput.value = "";
      else submittedInput = null;
      if (scope === "forget") {
        status.textContent = result?.peer_notified === false ? "Removed locally. Peer update unconfirmed." : "Checkpoint removed.";
      } else {
        status.textContent = scope === "resume" ? "Resumed in T3." : "Transfer settings updated.";
      }
    } catch (error) {
      const wait = {t3_cancel_pending: "An earlier cancellation has not reached that computer.", t3_publication_pending: "The other computer has not confirmed this mirror yet."}[error?.code];
      status.textContent = wait ? wait + " Try again after it reconnects." : "Transfer unconfirmed. Check the peer link, T3 and local project before retrying."; submittedInput = null;
    } finally {
      busy = false;
      await refresh(true, submittedInput);
    }
  }
  function threads(t3, peers) {
    if (!t3) return;
    const area = element("div", "", "stack");
    area.append(element("strong", "T3 threads", "panel-title"));
    const known = new Set();
    for (const {checkpoint: c, standby, stopping, pending_project, acknowledged} of t3.checkpoints) {
      const {source_node, source_thread_id, epoch} = c;
      const body = {source_node, source_thread_id, epoch};
      const here = source_node === t3.local_node;
      const target = peers.find(p => p.node_id === standby);
      const source = peers.find(p => p.node_id === source_node);
      const row = element("div", "", "stack");
      known.add(source_thread_id);
      row.append(element("span", source_node, "badge"), element("strong", c.title, "lane-sub"));
      if (c.resumed_thread_id) {
        const link = element("a", "Transferred to " + standby + " \u00b7 " + c.resumed_thread_id, "lane-sub");
        const dest = standby === t3.local_node ? "" :
          target && /^[a-z0-9.-]+$/.test(standby) && Number.isInteger(target.port) ?
            "https://" + standby + ":" + target.port : null;
        if (dest !== null) link.href = dest + "/?thread=" + encodeURIComponent("t3:" + c.resumed_thread_id);
        row.append(button("Forget checkpoint", () => transfer("forget", body)), link);
      } else if (stopping || (here && c.tombstone_target_node)) {
        row.append(element("span", stopping ? "Waiting for T3 to stop" : "Released to " + standby, "lane-sub"));
      } else {
        const toggle = element("input", "", "");
        toggle.type = "checkbox";
        toggle.checked = c.auto_failover;
        toggle.onchange = () => transfer("auto", {...body, auto_failover: toggle.checked});
        const label = element("label", "", "");
        label.append(toggle, here ? " Transfer to " + standby + " on shutdown" : " Automatically resume after release");
        row.append(label);
        if (here) {
          const drain = button("Stop and transfer to " + standby, () => transfer("drain", body));
          drain.disabled = acknowledged === false || target?.status !== "online";
          if (acknowledged === false) row.append(element("span", "Waiting for " + standby + " to confirm the mirror", "lane-sub"));
          row.append(button("Cancel mirror", () => transfer("forget", body)), drain);
        } else if (standby === t3.local_node) {
          const released = c.tombstone_target_node === standby;
          const state = released ? "Source stopped" : source?.status === "offline" ?
            "Offline \u00b7 waiting for a confirmed stop" : "Mirrored \u00b7 waiting for release";
          row.append(element("span", state, "lane-sub"));
          const project = element("input", "", "");
          project.type = "text";
          project.maxLength = 256;
          project.placeholder = "Optional local T3 project ID";
          project.setAttribute("aria-label", project.placeholder);
          if (released && !pending_project) row.append(project);
          const resume = button("Resume in T3 here", () => {
            const project_id = project.value?.trim();
            return transfer("resume", project_id ? {...body, project_id} : body, project);
          });
          resume.disabled = !released || !source || source.status === "login_required";
          if (pending_project) row.append(element("span", "Launch unconfirmed. Retry uses the same request.", "lane-sub"));
          row.append(resume);
        }
      }
      area.append(row);
    }
    const available = (t3.threads || []).filter(t => !known.has(t.source_thread_id));
    const online = peers.filter(p => p.status === "online");
    if (available.length && online.length) {
      const select = element("select", "", "");
      select.setAttribute("aria-label", "Local T3 thread");
      for (const t of available) {
        const option = element("option", t.title, "");
        option.value = t.source_thread_id;
        select.append(option);
      }
      area.append(select, element("span", "Mirroring shares the title, latest assistant summary and Git details.", "lane-sub"));
      for (const p of online) area.append(button("Mirror to " + p.node_id, () => transfer("mirror", {
        source_node: t3.local_node, source_thread_id: select.value, epoch: 0, standby: p.node_id
      })));
    }
    list.append(area);
  }
  const roleNames = {main: "Main", backup: "Backup", worker: "Worker"};
  const syncNames = {in_sync: "In Sync", fallback_active: "Fallback Active", stale: "Stale",
    unconfigured: "Not set up", unknown: "Not checked", offline: "Offline", refused: "Refused"};
  const syncErrors = {
    main_not_selected: "Choose the Main computer.",
    main_not_linked: "Link the Main computer again.",
    main_refused: "Main refused this computer. Link it again on both computers.",
    main_not_ready: "Choose Main on that computer too.",
    main_offline: "Main is offline and no verified backup is available.",
    main_not_verified: "Main is offline. This computer must sync with Main once before it can use Backup.",
    main_and_backup_offline: "Main and Backup are offline. This computer keeps its last verified settings.",
    another_main: "Another computer is also set as Main. Keep only one."
  };
  let lastConfig = null;
  let lastConfigPeers = [];
  function roleSelect(label, role, node_id) {
    const select = element("select", "", "");
    select.setAttribute("aria-label", "Config role for " + label);
    for (const [value, text] of Object.entries(roleNames)) {
      const option = element("option", text, "");
      option.value = value;
      option.selected = value === role;
      select.append(option);
    }
    select.value = role;
    select.onchange = () => change({action: "set_role", role: select.value, ...(node_id ? {node_id} : {})});
    return select;
  }
  function renderConfig(config, peers) {
    if (!configArea) return;
    lastConfig = config;
    lastConfigPeers = peers;
    configArea.replaceChildren();
    if (!config) return;
    const line = (label, role, state, node_id) => {
      const row = element("div", "", "stack");
      row.append(element("strong", label, "lane-title"),
        element("span", (roleNames[role] || "Worker") + " \u00b7 " + (syncNames[state] || "Unknown"), "lane-sub"),
        roleSelect(label, role || "worker", node_id));
      configArea.append(row);
    };
    const synced = config.last_sync_at_ms ? new Date(config.last_sync_at_ms).toLocaleString() : "never";
    configArea.append(element("strong", "Config sync", "lane-title"),
      element("div", (syncNames[config.status] || "Unknown") + " \u00b7 Revision " + (config.config_revision || 0) +
        " \u00b7 Last sync " + synced, "lane-sub"));
    if (config.error) configArea.append(element("div", syncErrors[config.error] || "Config sync needs attention: " + config.error, "lane-sub"));
    line("This computer", config.local_role, config.status);
    for (const peer of peers) if (peer.role) line(peer.node_id, peer.role, peer.sync_status, peer.node_id);
    configArea.append(button("Sync Now", () => change({action: "sync_config"})));
  }
  let renderedPeers;
  function render(peers, t3, config, force = true) {
    const key = JSON.stringify([peers, t3, config]);
    window.fwPairing?.failover?.remember(peers);
    if (!force && key === renderedPeers) return;
    renderConfig(config, peers);
    list.replaceChildren();
    if (!peers.length) list.append(element("p", "No computers linked.", "lane-sub"));
    for (const peer of peers) {
      const row = document.createElement("div");
      row.className = "stack";
      const c = peer.capacity;
      if (c && !Array.isArray(c.capabilities)) throw Error("Invalid peer capacity");
      const ram = Number.isFinite(c?.ram_pct) ? Math.round(c.ram_pct) + "%" : "unknown";
      const state = peer.status === "login_required" ? "Sign in again" : peer.status;
      row.append(element("strong", peer.node_id + " · " + state, "lane-title"));
      if (c) row.append(element("div", "RAM " + ram + " · Active jobs " + (c.active_heavy_jobs ?? "unknown"), "mono"));
      row.append(element("strong", "Available runners", "lane-title"));
      for (const runner of peer.runners || []) {
        row.append(element("div", [runner.provider, ...runner.models].join(" · "), "lane-sub"));
      }
      row.append(element("strong", "Recent workers", "lane-title"));
      for (const agent of peer.runs || []) {
        row.append(element("div", [agent.id, agent.model, agent.state].join(" · "), "lane-sub mono"));
        if (peer.results) row.append(button("View result", () => viewResult(peer, agent)));
      }
      addProjects(row, peer);
      row.append(button("Sign in again", () => {
        form.elements.url.value = "https://" + peer.node_id + ":" + peer.port;
        form.elements.username.focus();
      }), button("Unlink", () => change({action: "unlink", node_id: peer.node_id})));
      list.append(row);
    }
    threads(t3, peers);
    renderedPeers = key;
  }
  async function request(url, body, method = "POST", signal) {
    const options = {credentials: "same-origin", cache: "no-store", redirect: "error", signal};
    if (body) Object.assign(options, {method, headers: {"Content-Type": "application/json"}, body: JSON.stringify(body)});
    const response = await fetch(url, options);
    if (!response.ok) throw Object.assign(new Error("HTTP " + response.status), {code: (await response.json?.().catch(() => null))?.error?.code});
    return response.json();
  }
  async function loadReadiness(result, V1_ROUTES, signal) {
    if (result.peers.length) {
      const view = await request(V1_ROUTES.getPeers + "?view=readiness", null, "GET", signal);
      for (const peer of result.peers) {
        const ready = view.peers.find(item => item.node_id === peer.node_id);
        peer.runners = ready?.agents || [];
        peer.runs = ready?.runs || [];
      }
    }
  }
  async function change(body) {
    if (busy) return;
    busy = true;
    cancelRefresh();
    viewing++;
    if (output) { output.hidden = true; output.textContent = ""; }
    const configChange = body.action === "set_role" || body.action === "sync_config";
    status.textContent = configChange ? "Updating config sync…" : "Connecting…";
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const result = await request(V1_ROUTES.postPeers, body);
      await loadReadiness(result, V1_ROUTES, AbortSignal.timeout(intervalMs)).catch(() => {});
      render(result.peers, result.t3, result.config_sync);
      if (configChange) status.textContent = result.config_sync?.error ? "Config sync needs attention." :
        body.action === "set_role" ? "Computer role saved." : "Config sync checked.";
      else status.textContent = result.revoked === false ? "Unlinked locally. Remote sign-out unconfirmed." :
        body.action === "link" ? "Computer linked." : "Unlinked.";
      window.refreshParallelWorkLanes?.();
    } catch {
      if (configChange) {
        renderConfig(lastConfig, lastConfigPeers);
        status.textContent = "Could not update config sync. Check that the computers are linked and online.";
      } else status.textContent = "Could not update peer. Check the private HTTPS address, certificate and code or login.";
    } finally { busy = false; }
  }
  form.onsubmit = event => {
    event.preventDefault();
    const {url, username, password, pairing_code} = form.elements;
    const code = pairing_code.value.trim();
    const body = {action: "link", url: url.value.trim(), ...(code
      ? {pairing_code: code} : {username: username.value, password: password.value})};
    pairing_code.value = "";
    password.value = "";
    return change(body);
  };
  function canRefresh(force, ignore) {
    if (busy || !section.open || document.hidden) return false;
    const focused = document.activeElement;
    if (configArea?.contains?.(focused)) return false;
    if (focused !== ignore && list.contains?.(focused) && !(force && focused.matches?.("button, input[type=checkbox]"))) return false;
    return !Array.from(list.querySelectorAll?.("textarea, input[type=text]") || []).some(t => t.value);
  }
  async function refresh(force = false, submittedInput) {
    if (peerRequest || !canRefresh(force, submittedInput)) return;
    const controller = new AbortController();
    peerRequest = controller;
    const current = () => peerRequest === controller && canRefresh(force, submittedInput);
    const timer = window.setTimeout(() => {
      if (peerRequest === controller) cancelRefresh();
    }, intervalMs);
    try {
      const { V1_ROUTES } = await routes();
      if (!current()) return;
      const result = await request(V1_ROUTES.getPeers, null, "GET", controller.signal);
      if (!current()) return;
      await loadReadiness(result, V1_ROUTES, controller.signal);
      if (current()) render(result.peers, result.t3, result.config_sync, force);
    } catch {
      if (current()) {
        renderedPeers = null;
        const message = "Peer status unavailable.";
        if (list.children.length !== 1 || list.children[0].textContent !== message) list.replaceChildren(element("p", message, "lane-sub"));
      }
    } finally {
      window.clearTimeout(timer);
      if (peerRequest === controller) peerRequest = null;
    }
  }
  share.onsubmit = async event => {
    event.preventDefault();
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const {policy} = await request(V1_ROUTES.getDelegationBalance);
      const managed = boxes.map(box => "provider:" + box.value);
      const caps = policy.local_capabilities.filter(key => !managed.includes(key));
      for (const box of boxes) if (box.checked) caps.push("provider:" + box.value);
      await request(V1_ROUTES.putDelegationBalancePolicy, {local_capabilities: caps}, "PUT");
      status.textContent = "Shared providers saved.";
    } catch { status.textContent = "Could not save shared providers."; }
  };
  let projectBoxes = [];
  if (projectForm) projectForm.onsubmit = async event => {
    event.preventDefault();
    const shared_project_ids = projectBoxes.filter(b => b.checked).map(b => b.value);
    try {
      const { V1_ROUTES } = await routes();
      await request(V1_ROUTES.patchToggles, {fleet_sharing: {shared_project_ids}}, "PATCH");
      status.textContent = "Project sharing saved.";
    } catch { status.textContent = "Could not save project sharing."; }
  };
  async function loadProjects(routes) {
    const save = projectForm.querySelector("button");
    save.disabled = true;
    const options = projectForm.querySelector("[data-options]");
    options.replaceChildren();
    try {
      const [{projects}, data] = await Promise.all([request(routes.getProjects), request(routes.getToggles)]);
      const selected = (data.toggles || data).fleet_sharing.shared_project_ids || [];
      projectBoxes = projects.filter(p => !p.archived).map(project => {
        const label = document.createElement("label");
        const box = document.createElement("input");
        box.type = "checkbox";
        box.value = project.id;
        box.checked = selected.includes(project.id);
        label.append(box, " " + project.name);
        options.append(label);
        return box;
      });
      save.disabled = false;
    } catch { options.textContent = "Project sharing unavailable."; }
  }
  const startVisibleInterval = window.fwVisibleInterval ?? (typeof fwVisibleInterval === "function" && fwVisibleInterval);
  const stopVisibleInterval = window.fwStopInterval ?? (typeof fwStopInterval === "function" && fwStopInterval);
  let stopInterval = null;
  function stopPolling() {
    cancelRefresh();
    stopInterval?.();
    stopInterval = null;
  }
  function syncPolling() {
    if (!section.open || document.hidden) return stopPolling();
    if (stopInterval) return;
    const tick = () => !section.open || document.hidden ? stopPolling() : refresh();
    const paced = startVisibleInterval && stopVisibleInterval;
    const handle = paced ? startVisibleInterval(tick, intervalMs) : window.setInterval(tick, intervalMs);
    stopInterval = paced ? () => stopVisibleInterval(handle) : () => window.clearInterval?.(handle);
  }
  section.ontoggle = async () => {
    if (!section.open) {
      stopPolling();
      form.elements.password.value = form.elements.pairing_code.value = "";
      viewing++;
      if (output) { output.hidden = true; output.textContent = ""; }
      return;
    }
    syncPolling();
    refresh();
    const save = share.querySelector("button");
    save.disabled = true;
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const {policy} = await request(V1_ROUTES.getDelegationBalance);
      if (projectForm) await loadProjects(V1_ROUTES);
      for (const box of boxes) box.checked = policy.local_capabilities.includes("provider:" + box.value);
      save.disabled = false;
    } catch { status.textContent = "Shared provider settings unavailable."; }
  };
  window.addEventListener?.("fw:peer-setup-applied", () => { if (section.open) section.ontoggle(); });
  document.addEventListener?.("visibilitychange", syncPolling);
  window.addEventListener?.("pagehide", stopPolling);
  syncPolling();
})();
