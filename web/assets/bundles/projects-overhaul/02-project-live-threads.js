  function projectLiveThreads(p) {
    const manual = Array.isArray(p.threads) ? p.threads : [];
    const inactive = new Set(projectCounts?.[p.id]?.inactive_thread_ids || []);
    const seen = new Set();
    const result = [];
    const pushUnique = (item) => {
      const key = projectThreadKey(item);
      if (item.archived || item.deleted) inactive.add(key);
      if (!key || seen.has(key) || inactive.has(key)) return;
      seen.add(key);
      result.push((item.thread_id || item.id) === key ? item : { ...item, thread_id: key });
    };
    if (p.mainThreadId) {
      pushUnique({ id: p.mainThreadId, title: p.name, role: "Orchestrator", status: "linked", isMain: true });
    }
    for (const t of manual) pushUnique(t);
    const liveSources = [
      ...(Array.isArray(liveQueueData?.threads) ? liveQueueData.threads : (Array.isArray(window.__fwAllThreads) ? window.__fwAllThreads : [])),
      ...(Array.isArray(window.__fwAllAdhocThreads) ? window.__fwAllAdhocThreads : [])
    ];
    for (const row of liveSources) {
      if (!row) continue;
      if (row.archived || row.deleted) {
        inactive.add(projectThreadKey(row));
        continue;
      }
      if (matchLiveRowToProject(row, projects) === p.id) {
        pushUnique({
          id: row.thread_id || row.id,
          thread_id: row.thread_id || row.id,
          title: row.title || row.name || row.thread_id || row.id || "Thread",
          role: row.role || row.provider || "Thread",
          status: row.status || row.state || "active",
          autoMatched: true
        });
      }
    }
    const inventory = [
      ...(Array.isArray(window.__fwAllThreads) ? window.__fwAllThreads : []),
      ...(Array.isArray(window.__fwT3Threads) ? window.__fwT3Threads : [])
    ];
    for (const row of inventory) {
      if (row?.archived || row?.deleted) inactive.add(projectThreadKey(row));
    }
    const ordered = window.fwProjectOrchestrator?.ordered?.(p, inventory, result) ?? result;
    // ordered() also creates a placeholder for an off-page lead.
    return inactive.size ? ordered.filter(t => !inactive.has(projectThreadKey(t))) : ordered;
  }

  function projectLiveQueue(p) {
    const manual = (Array.isArray(p.queue) ? p.queue : []).filter((q) => {
      const st = String(q?.status || "queued").toLowerCase();
      return !["done", "dropped", "cancelled", "completed"].includes(st);
    });
    const seenIds = new Set(manual.map((q) => String(q.id || "").trim()).filter(Boolean));
    const seenTitles = new Set(manual.map((q) => String(q.title || "").trim().toLowerCase()).filter(Boolean));
    const result = [...manual];
    const backlogItems = Array.isArray(liveQueueData?.backlog?.queue_items)
      ? liveQueueData.backlog.queue_items : [];
    for (const row of backlogItems) {
      if (!row) continue;
      const st = String(row.status || "todo").toLowerCase();
      if (["done", "dropped", "cancelled", "completed"].includes(st)) continue;
      if (matchLiveRowToProject(row, projects) === p.id) {
        const rid = String(row.id || "").trim();
        const rtitle = String(row.title || "").trim().toLowerCase();
        if ((rid && seenIds.has(rid)) || (rtitle && seenTitles.has(rtitle))) continue;
        if (rid) seenIds.add(rid);
        if (rtitle) seenTitles.add(rtitle);
        result.push(row);
      }
    }
    return result;
  }

  function removeUnlinkedT3Count(p, id) {
    const counts = projectCounts[p.id];
    if (!id.startsWith("t3:") || !Array.isArray(counts?.t3_thread_ids) || !counts.t3_thread_ids.includes(id)) return;
    if (id === (p.orchestrator_thread_id || p.mainThreadId)
        || p.threads?.some(t => !t.archived && !t.deleted && projectThreadKey(t) === id)
        || window.__fwT3Threads?.some(t => t.project_id === p.id && projectThreadKey(t) === id)) return;
    counts.t3_thread_ids = counts.t3_thread_ids.filter(tid => tid !== id);
    counts.threads = Math.max(0, counts.threads - 1);
  }

  function projectThreadCount(p, liveCount = projectLiveThreads(p).length) {
    const counts = projectCounts?.[p.id];
    if (!counts) return liveCount;
    const total = Number(counts.threads || 0);
    const counted = counts.t3_thread_ids;
    const ids = new Set(counted || []);
    const lead = p.orchestrator_thread_id || p.mainThreadId;
    if (lead?.startsWith("t3:")) ids.add(lead);
    for (const t of p.threads || []) {
      const id = projectThreadKey(t);
      if (id.startsWith("t3:") && !t.archived && !t.deleted) ids.add(id);
    }
    for (const t of window.__fwT3Threads || []) {
      const id = projectThreadKey(t);
      if (!id.startsWith("t3:")) continue;
      if (t.archived || t.deleted) ids.delete(id);
      else if (t.project_id === p.id) ids.add(id);
    }
    for (const id of counts.inactive_thread_ids || []) ids.delete(id);
    // Keep the full native/manual total even when the browser has just one page.
    if (Array.isArray(counted)) return Math.max(liveCount, total - counted.length + ids.size);
    return Math.max(liveCount, total, Number(counts.daemon_threads || 0) + ids.size);
  }

  function projectQueueCount(p) {
    const liveCount = projectLiveQueue(p).length;
    const daemonCount = Number(projectCounts?.[p.id]?.queue || 0);
    return Math.max(liveCount, daemonCount);
  }

  function syncProjects() {
    if (!isConnected()) return Promise.resolve();
    if (projectSync) return projectSync;
    const epoch = demoEpoch();
    const stale = () => !isConnected() || epoch !== demoEpoch();
    projectSync = serialize(async () => {
      // A remote 401 already has one interactive explanation and retry path.
      if ((await globalThis.fwPairingReady)?.needsLogin?.()) return;
      if (stale()) return;
      const data = await requestProject("GET");
      if (stale()) return;
      if (!Array.isArray(data.projects)) throw new Error("Invalid project response");
      const nextCounts = data.counts && typeof data.counts === "object" ? data.counts : {};
      const countsChanged = JSON.stringify(projectCounts) !== JSON.stringify(nextCounts);
      if (countsChanged) projectCounts = nextCounts;
      const nextRoots = data.roots || [];
      if (JSON.stringify(roots) !== JSON.stringify(nextRoots)) {
        roots = nextRoots;
        populateRoots();
      }
      if (!dirty.size && projects.length === data.projects.length &&
          data.projects.every((p, i) => p.revision && p.id === projects[i].id && p.revision === projects[i].revision &&
            p.orchestrator_thread_id === projects[i].orchestrator_thread_id)) {
        if (countsChanged) renderAll();
        return;
      }
      const remote = new Map(data.projects.map(p => [p.id, projectRecord(p)]));
      for (const local of [...projects]) {
        if (stale()) return;
        const existing = remote.get(local.id);
        if (dirty.has(local.id) && local.revision && existing?.revision !== local.revision) {
          // Preserve unsent work separately instead of overwriting newer queue or doc edits.
          const { revision, mainThreadId, orchestrator_thread_id, ragProjectId, ...copy } = local;
          copy.id = "proj-" + crypto.randomUUID();
          copy.name += " (conflict copy)";
          const beforeCopy = JSON.stringify(local);
          await persist(copy);
          if (stale()) return;
          dirty.delete(local.id);
          if (JSON.stringify(local) !== beforeCopy) {
            // Keep the edited object (including references captured by queued saves) on the copy.
            if (activeProjectId === local.id) activeProjectId = copy.id;
            Object.assign(local, { id: copy.id, name: local.name + " (conflict copy)",
              revision: copy.revision, orchestrator_thread_id: copy.orchestrator_thread_id,
              mainThreadId: copy.orchestrator_thread_id || copy.mainThreadId, ragProjectId: copy.ragProjectId });
            if (activeProjectId === local.id) renderPrompter(local);
            dirty.add(local.id);
            remote.set(copy.id, local);
            cacheProjects();
            await persist(local);
            if (stale()) return;
          } else remote.set(copy.id, copy);
          window.showToast?.("Conflicting edits saved as a separate project.");
        } else if (dirty.has(local.id) || !local.revision) {
          if (!local.revision && existing) {
            // Preserve an independent legacy copy if two browsers reused an ID.
            if (["name","priority","goal","docs","queue","timeline","rules","threads","prompts","target","workspace"].every(k => JSON.stringify(local[k]) === JSON.stringify(existing[k]))) continue;
            local.id = "proj-" + crypto.randomUUID();
          }
          await persist(local);
          if (stale()) return;
          remote.set(local.id, local);
        }
      }
      if (stale()) return;
      projects = [...remote.values()].map(p => {
        const current = projects.find(x => x.id === p.id);
        if (current && dirty.has(current.id)) return current;
        return current ? Object.assign(current, p) : p;
      });
      if (!remote.has(activeProjectId)) activeProjectId = null;
      for (const p of projects) snapshots.set(p.id, JSON.stringify(p));
      cacheProjects();
      renderAll();
    });
    const clear = () => { projectSync = null; };
    projectSync.then(clear, clear);
    return projectSync;
  }

  async function addProject(raw) {
    if (isDemoMode()) return projectRecord(raw);
    const epoch = demoEpoch();
    const p = projectRecord(raw);
    return serialize(async () => {
      if (isConnected()) await persist(p);
      if (isDemoMode() || epoch !== demoEpoch()) return p;
      projects.unshift(p);
      cacheProjects();
      renderAll();
      return p;
    });
  }

  function appoint(project, id) {
    if (typeof isDemoMode === "function" && isDemoMode()) return Promise.resolve();
    const epoch = typeof demoEpoch === "function" ? demoEpoch() : (globalThis.fwOssOnboarding?.generation ?? 0);
    return serialize(async () => {
      const { project: saved } = await requestProject("PATCH", project.id, {
        expectedRevision: project.revision, orchestrator_thread_id: id
      });
      if ((typeof isDemoMode === "function" && isDemoMode())
          || epoch !== (typeof demoEpoch === "function" ? demoEpoch() : (globalThis.fwOssOnboarding?.generation ?? 0))) return;
      const previous = project.orchestrator_thread_id || project.mainThreadId;
      Object.assign(project, { mainThreadId: saved.mainThreadId, orchestrator_thread_id: saved.orchestrator_thread_id, revision: saved.revision });
      const released = previous?.startsWith("t3:") && previous !== (project.orchestrator_thread_id || project.mainThreadId)
        ? previous : null;
      if (released) {
        // Clear only the appointment override before ordering and counting the cached rows.
        for (const row of window.__fwT3Threads || []) {
          if (row.project_id === project.id && projectThreadKey(row) === released) delete row.project_id;
        }
        removeUnlinkedT3Count(project, released);
      }
      cacheProjects();
      renderOverviewPinned();
      if (!activeProjectId) renderHub();
      else if (activeProjectId === project.id) renderDetail();
      window.__fwRefreshAppointment?.(project.id, released);
    });
  }
  window.FW_PROJECTS_API = {
    appoint,
    resolved(p, provider) {
      resolvedProjects.set(p.id, provider);
      const label = projectProviderLabel(p, provider);
      if (p.id === activeProjectId && byId("fwProjDetOrchSel")) byId("fwProjDetOrchSel").textContent = label;
    },
    async listLive() {
      const data = await requestProject("GET");
      return data.projects.filter(p => p?.id && p.name && p.mainThreadId && !p.archived && !isUneditedLegacySample(p));
    },
    list: () => projects.slice(), addProject, sync: syncProjects, populateRoots, targetLabel,
    forThread: id => id && projects.find(p => p.mainThreadId === id),
    open: id => openProjectDetail(id)
  };
  if (connected) {
    window.addEventListener("DOMContentLoaded", syncProjects, { once: true });
    const PROJECT_FOCUS_SYNC_MIN_MS = 5000;
    let focusSyncedAt = -Infinity;
    window.addEventListener("focus", () => {
      const now = Date.now();
      if (now - focusSyncedAt < PROJECT_FOCUS_SYNC_MIN_MS) return;
      focusSyncedAt = now;
      syncProjects();
    });
    window.addEventListener("online", syncProjects);
  }

  function esc(str) {
    return String(str == null ? "" : str)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function byId(id) { return document.getElementById(id); }

  function isGuidedOrCreativeMode() {
    const m = String(document.documentElement.getAttribute("data-mode") || "default").toLowerCase();
    return m === "default" || m === "vibe" || m === "creative";
  }

  const PRIORITY_MIN = 0;
  const PRIORITY_MAX = 9;
  const PRIORITY_LABELS = ["Urgent", "High", "Normal", "Low"];
  const PRIORITY_DEFAULT = PRIORITY_LABELS.indexOf("Normal");

  function projectPriority(p) {
    const value = Number(p.priority ?? PRIORITY_DEFAULT);
    return Number.isInteger(value) ? Math.max(PRIORITY_MIN, Math.min(PRIORITY_MAX, value)) : PRIORITY_DEFAULT;
  }

  function comparePriority(a, b) {
    return projectPriority(a) - projectPriority(b);
  }

  function priorityControl(p) {
    const current = projectPriority(p);
    const simple = isGuidedOrCreativeMode();
    const label = n => PRIORITY_LABELS[n] || "Later";
    const tone = (PRIORITY_LABELS[current] || "Low").toLowerCase();
    let options = "";
    for (let n = PRIORITY_MIN; n <= PRIORITY_MAX; n++) {
      options += `<option value="${n}"${current === n ? " selected" : ""}>P${n}${simple ? " " + label(n) : ""}</option>`;
    }
    return `<select class="fw-proj-prio is-${tone}" data-project-priority="${esc(p.id)}"
      aria-label="Priority for ${esc(p.name)}" title="P${current} ? ${label(current)}">${options}</select>`;
  }

  function wirePriorities(container) {
    container.querySelectorAll("[data-project-priority]").forEach(select => {
      select.addEventListener("click", event => event.stopPropagation());
      select.addEventListener("keydown", event => event.stopPropagation());
      select.addEventListener("change", () => {
        const id = select.dataset.projectPriority;
        const p = projects.find(item => String(item.id) === id);
        if (!p || select.selectedIndex < 0) return;
        const focused = document.activeElement === select;
        p.priority = Number(select.value);
        saveProjects();
        renderOverviewPinned();
        if (activeProjectId) renderDetailPriority(p);
        else renderHub();
        if (focused) {
          Array.from(container.querySelectorAll("[data-project-priority]"))
            .find(control => control.dataset.projectPriority === id)?.focus();
        }
      });
    });
  }

  function formatOrchestratorLabel(orch) {
    return String(orch || "Automatic");
  }

  function syncProjectModeControls() {
    const simple = isGuidedOrCreativeMode();
    const newPrio = byId("fwNewProjPrio");
    if (newPrio) {
      const labels = simple
        ? { "1": "Top Priority", "2": "High", "3": "Normal", "4": "Low", "5": "Later" }
        : { "1": "P1 (Top)", "2": "P2 (High)", "3": "P3 (Normal)", "4": "P4 (Low)", "5": "P5 (Later)" };
      Array.from(newPrio.options).forEach((o) => { if (labels[o.value]) o.textContent = labels[o.value]; });
    }
  }

  function switchToProjectsTab() {
    if (typeof window.switchTab === 'function') { window.switchTab('project'); return; }
    const btn = document.querySelector('.nav-tab[data-tab="project"]') || document.querySelector('.bottom-tab[data-tab="project"]');
    if (btn) btn.click();
  }

  function openProjectDetail(id) {
    const proj = projects.find((p) => p.id === id);
    if (!proj) return;
    activeProjectId = id;
    activeDetailSection = "all";
    switchToProjectsTab();
    renderAll();
    const root = byId("fwProjectsRoot");
    if (root) root.scrollIntoView({ behavior: "smooth", block: "start" });
  }

  function renderOverviewPinned() {
    const grid = byId("overviewPinnedProjectsGrid");
    const count = byId("ovPinnedProjectsCount");
    if (!grid) return;
    const pinned = projects
      .filter((p) => !p.archived && p.pinnedOverview)
      .sort(comparePriority);
    if (count) count.textContent = pinned.length + " pinned";
    if (!pinned.length) {
      grid.innerHTML = '<div class="live-empty-note" style="grid-column:1/-1;">No projects pinned to Quick-Jump yet. Open <strong>Projects Directory</' +
        'strong> below and click <strong>Overview</strong> on any project.</div>';
      return;
    }
    grid.innerHTML = pinned.map((p) => `
      <div class="fw-ov-pin-card" data-open-proj="${esc(p.id)}">
        <div style="display:flex;align-items:center;justify-content:space-between;gap:6px;">
          ${priorityControl(p)}
          <span class="fw-proj-chip is-orch">${esc(formatOrchestratorLabel(p.orchestrator))}</span>
        </div>
        <button type="button" class="fw-proj-name" style="font-size:14px;text-align:left;background:none;border:0;padding:0;cursor:pointer;">${esc(p.name)}</button>
        <div class="fw-proj-goal">${esc(p.goal)}</div>
        <div class="fw-proj-meta-row" style="margin-top:auto;">
          <span class="fw-proj-chip">Queue: ${projectQueueCount(p)}</span>
          <span class="fw-proj-chip">Threads: ${projectThreadCount(p)}</span>
          <span class="fw-proj-chip is-override">${(p.rules || []).filter((r) => r.enabled).length} overrides</span>
        </div>
      </div>
    `).join("");
    wirePriorities(grid);
    grid.querySelectorAll("[data-open-proj]").forEach((el) => {
      el.addEventListener("click", () => openProjectDetail(el.getAttribute("data-open-proj")));
    });
  }

  const PROJ_PIN_SVG = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" ' +
    'stroke-linejoin="round" aria-hidden="true"><path d="M12 17v5"/><path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 ' +
      '1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/></svg>';
  const PROJ_STAR_SVG = '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" ' +
    'stroke-linejoin="round" aria-hidden="true"><polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2"/></svg>';
  const PROJ_ARCHIVE_SVG =
    '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" ' +
      'stroke-linejoin="round" aria-hidden="true"><rect x="2" y="4" width="20" height="5" rx="2"/><path d="M4 9v9a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9"/><path d="M10 13h4"/></svg>';

  function toggleProjectArchived(projId) {
    const p = projects.find((x) => x.id === projId);
    if (!p) return;
    p.archived = !p.archived;
    saveProjects();
    renderAll();
    if (typeof window.showToast === "function") {
      window.showToast((p.archived ? "Archived " : "Restored ") + (p.name || "project"));
    }
  }

  function projectCardHtml(p) {
    const activeOverrides = (p.rules || []).filter((r) => r.enabled).length;
    const nextMile = (p.timeline || []).find((m) => m.status !== "done");
    const statusLabel = p.archived ? "ARCHIVED" : (p.status || "active").toUpperCase();
    return `
      <div class="fw-proj-card${p.archived ? " is-archived" : ""}" data-open-proj="${esc(p.id)}">
        <div class="fw-proj-card-top">
          <div style="display:flex;align-items:center;gap:8px;min-width:0;">
            ${priorityControl(p)}
            <div style="min-width:0;">
              <div class="fw-proj-name">${esc(p.name)}</div>
              <div class="mono" style="font-size:10.5px;color:var(--ink-2);">${esc(p.repoTag || p.status)}</div>
            </div>
          </div>
          <span class="tag mono${p.archived ? " amber" : ""}">${esc(statusLabel)}</span>
        </div>
        <div class="fw-proj-goal">${esc(p.goal)}</div>
        <div data-project-reply-settings></div>
        <div class="fw-proj-meta-row">
          <span class="fw-proj-chip is-orch">Orch: ${esc(formatOrchestratorLabel(p.orchestrator))}</span>
          <span class="fw-proj-chip">Queue: ${projectQueueCount(p)}</span>
          <span class="fw-proj-chip">Threads: ${projectThreadCount(p)}</span>
          ${activeOverrides ? `<span class="fw-proj-chip is-override">${activeOverrides} Rule Override${activeOverrides > 1 ? "s" : ""}</span>` : ""}
          ${nextMile ? `<span class="fw-proj-chip">Next: ${esc(nextMile.date || nextMile.title)}</span>` : ""}
        </div>
        <div class="fw-proj-pin-row">
          <div style="display:flex;gap:6px;flex-wrap:wrap;">
            ${p.archived ? "" : `<button class="fw-pin-btn ${p.pinnedProject ? "is-pinned" : ""}" type="button" data-pin-proj="${esc(p.id)}">${PROJ_PIN_SVG}<span>${
              p.pinnedProject ? "Pinned" : "Project"}</span></button>`}
            ${p.archived ? "" : `<button class="fw-pin-btn ${p.pinnedOverview ? "is-pinned" : ""}" type="button" data-pin-ov="${esc(p.id)}">${PROJ_STAR_SVG}<span>${
              p.pinnedOverview ? "On Overview" : "Overview"}</span></button>`}
            <button class="fw-pin-btn ${p.archived ? "is-pinned" : ""}" type="button" data-archive-proj="${esc(p.id)}" aria-label="${p.archived ? "Restore project" :
              "Archive project"}">${PROJ_ARCHIVE_SVG}<span>${p.archived ? "Restore" : "Archive"}</span></button>
          </div>
          <span class="mono" style="font-size:11px;color:var(--accent);">Open →</span>
        </div>
      </div>
    `;
  }

