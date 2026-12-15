(function () {
  "use strict";
  const NOTIFY_BUBBLE_PREFS_KEY = "fw.notifyBubblePrefs.v1";
  const channels = { notifications: "Notifications", bubbles: "Bubbles" };
  const choice = value => value === "on" || value === "off" ? value : "default";
  function normalize(entries) {
    const result = Object.create(null);
    if (!entries || typeof entries !== "object" || Array.isArray(entries)) return result;
    for (const [id, entry] of Object.entries(entries)) {
      const notifications = choice(entry?.notifications);
      const bubbles = choice(entry?.bubbles);
      if (id && (notifications !== "default" || bubbles !== "default")) result[id] = { notifications, bubbles };
    }
    return result;
  }

  let saved;
  try { saved = JSON.parse(localStorage.getItem(NOTIFY_BUBBLE_PREFS_KEY)); } catch (_) {}
  const prefs = {
    projects: normalize(saved?.projects),
    chats: normalize(saved?.chats),
    globalNotifications: saved?.globalNotifications !== false,
    globalBubbles: saved?.globalBubbles !== false
  };

  function resolveNotifyBubblePolicy({ threadId, projectId, globalNotifications = prefs.globalNotifications,
      globalBubbles = prefs.globalBubbles }) {
    function resolve(channel, fallback) {
      const chat = threadId && prefs.chats[threadId]?.[channel];
      const project = projectId && prefs.projects[projectId]?.[channel];
      if (chat && chat !== "default") return chat === "on";
      if (project && project !== "default") return project === "on";
      return fallback === true;
    }
    return { notifications: resolve("notifications", globalNotifications), bubbles: resolve("bubbles", globalBubbles) };
  }
  window.resolveNotifyBubblePolicy = resolveNotifyBubblePolicy;

  const projects = () => window.FW_PROJECTS_API?.list() || [];
  const findThread = id => window.__fwAllThreads?.find(t => (t.thread_id || t.id) === id)
    || window.__fwAllAdhocThreads?.find(t => (t.thread_id || t.id) === id);

  function projectFor(threadId, thread = findThread(threadId)) {
    const list = projects();
    const raw = thread?.project_id || thread?.projectId || thread?.project || thread?.workspace;
    if (raw && list.some(p => p.id === raw)) return raw;
    const path = String(thread?.cwd || thread?.worktree_path || "");
    const name = String(raw || path.split(/[\\/]/).filter(Boolean).pop() || "").trim().toLowerCase();
    if (name) {
      const matches = list.filter(p => String(p.name).trim().toLowerCase() === name);
      if (matches.length === 1) return matches[0].id;
    }
    if (!threadId) return raw;
    const linked = list.filter(p => Array.isArray(p.threads) && p.threads.some(t => (t?.thread_id || t?.id || t) === threadId));
    return linked.length === 1 ? linked[0].id : raw;
  }

  const overview = document.getElementById("fwReplyOverrides");
  function save() {
    try { localStorage.setItem(NOTIFY_BUBBLE_PREFS_KEY, JSON.stringify(prefs)); }
    catch (_) { window.showToast?.("Reply settings saved for this session only"); }
    document.querySelectorAll(".fw-reply-controls").forEach(syncControls);
  }

  function syncControls(group) {
    const { scope, id, projectId } = group.dataset;
    const inherited = resolveNotifyBubblePolicy({ projectId });
    for (const select of group.querySelectorAll("select")) {
      const channel = select.name;
      select.value = prefs[scope][id]?.[channel] || "default";
      if (scope !== "chats") continue;
      const project = projectId && prefs.projects[projectId]?.[channel];
      const source = project && project !== "default" ? "Project" : "Global";
      const hint = select.value === "default" ? "Inherited from " : "Inherit to use ";
      select.nextElementSibling.textContent = hint + source + " · " + (inherited[channel] ? "On" : "Off");
    }
  }

  function controls(scope, id, projectId) {
    const group = document.createElement("div");
    group.className = "fw-reply-controls";
    Object.assign(group.dataset, { scope, id });
    if (projectId) group.dataset.projectId = projectId;
    for (const [channel, title] of Object.entries(channels)) {
      const label = document.createElement("label");
      label.textContent = title;
      const select = document.createElement("select");
      select.name = channel;
      select.className = "fw-proj-select";
      for (const text of [scope === "projects" ? "Default" : "Inherit", "On", "Off"]) {
        const option = document.createElement("option");
        option.value = text === "Inherit" ? "default" : text.toLowerCase();
        option.textContent = text;
        select.append(option);
      }
      label.append(select);
      if (scope === "chats") label.append(document.createElement("small"));
      group.append(label);
      select.addEventListener("change", () => {
        const entry = prefs[scope][id] ||= { notifications: "default", bubbles: "default" };
        entry[channel] = choice(select.value);
        if (entry.notifications === "default" && entry.bubbles === "default") delete prefs[scope][id];
        save();
        if (!overview.contains(group) || !prefs[scope][id]) renderOverview();
      });
    }
    syncControls(group);
    return group;
  }

  function renderOverview() {
    overview.replaceChildren();
    for (const scope of ["projects", "chats"]) {
      for (const id of Object.keys(prefs[scope])) {
        const chat = scope === "chats";
        const thread = chat && findThread(id);
        const name = chat ? thread?.title || thread?.prompt_preview : projects().find(p => p.id === id)?.name;
        const row = document.createElement("div");
        row.className = "fw-reply-override";
        const heading = document.createElement("div");
        heading.textContent = (chat ? "Chat · " : "Project · ") + (name || id);
        const reset = document.createElement("button");
        reset.type = "button";
        reset.className = "mini-btn";
        reset.textContent = "Reset";
        reset.setAttribute("aria-label", "Reset " + heading.textContent);
        reset.addEventListener("click", () => {
          delete prefs[scope][id];
          save();
          renderOverview();
        });
        heading.append(reset);
        row.append(heading, controls(scope, id, chat && projectFor(id, thread)));
        overview.append(row);
      }
    }
    if (!overview.childElementCount) overview.textContent = "No overrides";
  }
  overview.parentElement.addEventListener("toggle", renderOverview);
  renderOverview();
  for (const suffix of ["Notifications", "Bubbles"]) {
    const toggle = document.getElementById("fwReply" + suffix);
    toggle.checked = prefs["global" + suffix];
    toggle.addEventListener("change", () => {
      prefs["global" + suffix] = toggle.checked;
      save();
    });
  }

  function openChat(id, title, projectId = projectFor(id)) {
    if (!id) return;
    const dialog = document.createElement("dialog");
    dialog.id = "fwReplyDialog";
    dialog.className = "fw-thread-actions-dialog";
    dialog.setAttribute("aria-label", "Notifications & Bubbles");
    const sheet = document.createElement("div");
    sheet.className = "fw-thread-actions-sheet";
    const heading = document.createElement("h3");
    heading.textContent = "Notifications & Bubbles";
    const context = document.createElement("div");
    const name = projects().find(p => p.id === projectId)?.name || projectId;
    context.textContent = (title || id) + (name ? " · " + name : "");
    const done = document.createElement("button");
    done.className = "mini-btn";
    done.type = "button";
    done.textContent = "Done";
    done.addEventListener("click", () => dialog.close());
    sheet.append(heading, context, controls("chats", id, projectId), done);
    dialog.append(sheet);
    dialog.addEventListener("close", () => dialog.remove(), { once: true });
    document.body.append(dialog);
    dialog.showModal();
  }

  window.fwReplySettings = {
    projectFor, openChat,
    notify(threadId, projectId, message) {
      if (resolveNotifyBubblePolicy({ threadId, projectId }).notifications) window.showToast?.(message);
    },
    mountProject(container, id) { container.replaceChildren(controls("projects", id)); }
  };
})();
