  const priorityOf = item => Object.hasOwn(priorities, item.priority) ? item.priority : "normal";
  const statusOf = item => Object.hasOwn(queueStatuses, item.status) ? item.status : "queued";
  let queueProject, statusFilter, pillarFilter, editingItem, liveQueueData;

  function renderLinkedActivity(p) {
    const target = byId("fwQueueActivity");
    if (!target) return;
    const data = liveQueueData;
    const terms = (Array.isArray(p.matchTerms) ? p.matchTerms : [])
      .map(term => String(term || "").trim().toLowerCase()).filter(Boolean);
    function matches(row) {
      if (row.project_id) return row.project_id === p.id;
      const text = [row.title, row.name, row.repo, row.headRefName, row.cwd].join(" ").toLowerCase();
      return terms.some(term => text.includes(term));
    }
    function group(label, source, active) {
      const rows = Array.isArray(source) ? source : source?.items ?? source?.schedules;
      if (!Array.isArray(rows) || source.ok === false) return `<div>${label} &middot; unavailable</div>`;
      const linked = rows.filter(row => row && active(row) && matches(row));
      return `<div>${label} &middot; ${linked.length}${linked.map(row =>
        `<div class="fw-proj-row-title">${esc(row.title || row.name || row.thread_id || row.id || (row.number ? "#" + row.number : "Untitled"))}</div>`
      ).join("")}</div>`;
    }
    const threads = [data?.threads ?? window.__fwAllThreads, window.__fwAllAdhocThreads].filter(Array.isArray);
    target.innerHTML = data ? [
      group("Active threads", threads.length ? threads.flat() : null,
        t => ["running", "working", "active", "starting"].includes(String(t.status || t.state).toLowerCase())),
      group("Schedules", data.fw_schedules ?? data.schedules, s => s.enabled ?? s.active ?? (s.status === "active")),
      group("Open PRs", data.open_prs, pr => !pr.state || String(pr.state).toLowerCase() === "open")
    ].join("") : "Live activity unavailable";
  }
  function refreshQueueActivity(event) {
    liveQueueData = event.type === "fw:live-connected" ? event.detail : null;
    renderOverviewPinned();
    if (activeProjectId && queueProject?.id === activeProjectId) {
      renderLinkedActivity(queueProject);
      renderDetail();
    } else if (!activeProjectId) {
      renderHub();
    }
  }
  window.addEventListener("fw:live-connected", refreshQueueActivity);
  window.addEventListener("fw:live-disconnected", refreshQueueActivity);

  function queueSelect(name, options, selected) {
    return `<select class="fw-proj-select" aria-label="${name}" name="${name}">${Object.entries(options)
      .map(([key, label]) => `<option value="${key}" ${selected === key ? "selected" : ""}>${label}</option>`).join("")}</select>`;
  }

  function queueEditor(form, p, item) {
    const current = item || {};
    form.innerHTML = `
      <input class="fw-proj-input" required name="title" aria-label="Queue title" placeholder="Task or PR" value="${esc(current.title)}">
      ${queueSelect("category", categories, categoryOf(current))}
      ${queueSelect("priority", priorities, priorityOf(current))}
      ${queueSelect("status", queueStatuses, statusOf(current))}
      <button class="mini-btn is-accent" type="submit">${item ? "Save" : "+ Add Queue Item"}</button>
      ${item ? '<button class="mini-btn" type="button">Cancel</button>' : ""}`;
    if (item) form.querySelector('[type="button"]').onclick = () => {
      editingItem = null;
      renderQueue(p);
    };
    form.onsubmit = event => {
      event.preventDefault();
      const values = Object.fromEntries(new FormData(form));
      values.title = values.title.trim();
      if (!values.title) return;
      if (item) Object.assign(item, values);
      else {
        (p.queue ??= []).unshift({ id: "q-" + Date.now(), ...values });
        form.reset();
        statusFilter = pillarFilter = "all";
      }
      editingItem = null;
      saveProjects();
      renderAll();
    };
  }

  function renderQueue(p) {
    const list = byId("fwProjQueueList");
    if (!list) return;
    if (queueProject !== p) {
      queueProject = p;
      statusFilter = pillarFilter = "all";
      editingItem = null;
      queueEditor(byId("fwQueueCreate"), p);
    }
    const items = p.queue || [];
    byId("fwQueueCoverage").innerHTML = Object.entries(pillars).map(([key, label]) => {
      const count = items.filter(item => categoryOf(item) === key).length;
      return `<span class="tag mono ${count ? "" : "warn"}">${key === "reliability" ? "Reliability" : label} &middot; ${count}${count ? "" : " &middot; Gap"}</span>`;
    }).join("");
    renderLinkedActivity(p);
    const filters = byId("fwQueueFilters");
    filters.innerHTML = Object.entries({ all: "All", ...queueStatuses }).map(([key, label]) =>
      `<button type="button" class="mini-btn ${statusFilter === key ? "is-accent" : ""}" aria-pressed="${statusFilter === key}" data-status="${key}">${label}</button>`
    ).join("") + queueSelect("pillar", { all: "All pillars", ...categories }, pillarFilter);
    filters.querySelectorAll("button").forEach(button => button.onclick = () => {
      statusFilter = button.dataset.status;
      renderQueue(p);
    });
    filters.querySelector("select").onchange = event => {
      pillarFilter = event.target.value;
      renderQueue(p);
    };
    const visible = items.filter(item => (statusFilter === "all" || statusOf(item) === statusFilter)
      && (pillarFilter === "all" || categoryOf(item) === pillarFilter))
      .sort((a, b) => priorityOrder.indexOf(priorityOf(a)) - priorityOrder.indexOf(priorityOf(b)));
    byId("fwProjQueueCount").textContent = `${visible.length} of ${items.length} items`;
    list.replaceChildren();
    if (!visible.length) list.textContent = items.length ? "No matches. Try another filter." : "Queue is empty. Add a task below.";
    visible.forEach(item => {
      if (item === editingItem) {
        const form = document.createElement("form");
        form.className = "fw-proj-inline-form";
        queueEditor(form, p, item);
        list.append(form);
        form.querySelector("input").focus();
        return;
      }
      const row = document.createElement("div");
      row.className = "fw-proj-row";
      const status = statusOf(item);
      row.innerHTML = `
        <div class="fw-proj-row-main">
          <div class="fw-proj-row-title">${esc(item.title)}</div>
          <div class="fw-proj-row-sub">${queueStatuses[status]} &middot; ${priorities[priorityOf(item)]} priority</div>
          <span class="fw-proj-chip">${categories[categoryOf(item)]}</span>
        </div>
        <div class="fw-proj-inline-form">
          <button class="mini-btn" type="button" data-edit>Edit</button>
          <button class="mini-btn" type="button" data-cycle>${status === "done" ? "Reopen" : "Advance"}</button>
          <button class="mini-btn" type="button" data-delete>Delete</button>
        </div>`;
      row.querySelector("[data-edit]").onclick = () => { editingItem = item; renderQueue(p); };
      row.querySelector("[data-cycle]").onclick = () => {
        const order = Object.keys(queueStatuses);
        item.status = order[(order.indexOf(status) + 1) % order.length];
        saveProjects();
        renderAll();
      };
      row.querySelector("[data-delete]").onclick = () => {
        p.queue = items.filter(other => other !== item);
        saveProjects();
        renderAll();
      };
      list.append(row);
    });
  }

  function renderDetailPriority(p) {
    const badge = byId("fwProjDetPrioBadge");
    if (badge && p.id === activeProjectId) {
      badge.innerHTML = priorityControl(p);
      wirePriorities(badge);
    }
  }

  function renderDetail() {
    const p = projects.find((x) => x.id === activeProjectId);
    if (!p) return;
    if (window.fwProjectMemory) window.fwProjectMemory.mount(byId("fwProjectMemory"), p.id);
    renderDetailPriority(p);
    window.fwReplySettings.mountProject(byId("fwProjectReplySettings"), p.id);
    if (byId("fwProjDetTitle")) byId("fwProjDetTitle").textContent = p.name;
    if (byId("fwProjDetRepoTag")) byId("fwProjDetRepoTag").textContent = p.repoTag || (p.status || "active").toUpperCase();
    if (byId("fwProjDetOrchSel")) byId("fwProjDetOrchSel").textContent = projectProviderLabel(p, resolvedProjects.get(p.id));
    if (byId("fwProjContinue")) byId("fwProjContinue").disabled = !p.mainThreadId;
    syncProjectModeControls();
    if (byId("fwProjDetGoalInput")) byId("fwProjDetGoalInput").value = p.goal || "";
    const pinProj = byId("fwProjDetPinProjBtn");
    if (pinProj) {
      pinProj.classList.toggle("is-pinned", !!p.pinnedProject);
      pinProj.innerHTML = PROJ_PIN_SVG + "<span>" + (p.pinnedProject ? "Pinned on Project" : "Pin Project") + "</span>";
    }
    const pinOv = byId("fwProjDetPinOvBtn");
    if (pinOv) {
      pinOv.classList.toggle("is-pinned", !!p.pinnedOverview);
      pinOv.innerHTML = PROJ_STAR_SVG + "<span>" + (p.pinnedOverview ? "Pinned on Overview" : "Pin Overview") + "</span>";
    }
    const archDet = byId("fwProjDetArchiveBtn");
    if (archDet) {
      archDet.classList.toggle("is-pinned", !!p.archived);
      archDet.innerHTML = PROJ_ARCHIVE_SVG + "<span>" + (p.archived ? "Restore Project" : "Archive") + "</span>";
    }
    // Section filter
    document.querySelectorAll("#fwProjectDetailView [data-proj-card]").forEach((card) => {
      const sec = card.getAttribute("data-proj-card");
      card.classList.toggle("fw-proj-hidden", activeDetailSection !== "all" && sec !== activeDetailSection);
    });
    document.querySelectorAll("#fwProjDetailSectionPills [data-proj-sec]").forEach((btn) => {
      btn.classList.toggle("is-active", btn.getAttribute("data-proj-sec") === activeDetailSection);
    });
    renderQueue(p);
    // Timeline & Milestones (both bound to authoritative p.timeline keyed by p.id)
    const timeline = Array.isArray(p.timeline) ? p.timeline : [];
    const tList = byId("fwProjTimelineList");
    const doneMiles = timeline.filter((m) => m.status === "done").length;
    const pct = timeline.length ? Math.round((doneMiles / timeline.length) * 100) : 0;
    if (byId("fwProjTimelinePct")) byId("fwProjTimelinePct").textContent = pct + "% done";
    const msCard = byId("fwProjMilestonesCard");
    if (msCard) msCard.dataset.projectId = p.id;
    const msTag = byId("fwProjMsProgressTag");
    if (msTag) {
      msTag.textContent = doneMiles + "/" + timeline.length + " Done (" + pct + "%)";
      msTag.className = timeline.length > 0 && doneMiles === timeline.length ? "tag ok mono" : "tag mono";
    }
    const msBar = byId("fwProjMsProgressBar");
    if (msBar) msBar.style.width = pct + "%";
    const msList = byId("fwProjMsList");
    if (msList) {
      msList.replaceChildren();
      if (!timeline.length) {
        const empty = document.createElement("div");
        empty.className = "live-empty-note";
        empty.textContent = "No milestones yet.";
        msList.appendChild(empty);
      } else {
        timeline.forEach((m) => {
          const row = document.createElement("div");
          row.className = "switch-row";
          row.style.cssText = "padding:8px 10px;gap:8px;";
          const chk = document.createElement("input");
          chk.type = "checkbox";
          chk.checked = m.status === "done";
          chk.setAttribute("aria-label", "Toggle milestone " + (m.title || ""));
          chk.addEventListener("change", () => {
            m.status = chk.checked ? "done" : "planned";
            saveProjects();
            renderDetail();
          });
          const txt = document.createElement("span");
          txt.style.cssText = "flex:1;font:500 12.5px/1.35 var(--font-sans);color:" + (m.status === "done" ? "var(--ink-3);text-decoration:line-through;" : "var(--ink);");
          txt.textContent = m.title || "";
          const del = document.createElement("button");
          del.type = "button";
          del.className = "mini-btn";
          del.textContent = "×";
          del.style.cssText = "padding:2px 7px;min-height:24px;color:var(--ink-3);";
          del.setAttribute("aria-label", "Remove milestone");
          del.addEventListener("click", () => {
            p.timeline = (p.timeline || []).filter((x) => x.id !== m.id);
            saveProjects();
            renderDetail();
          });
          row.append(chk, txt, del);
          msList.appendChild(row);
        });
      }
    }
    if (tList) {
      tList.innerHTML = timeline.length
        ? timeline.map((m) => `
          <div class="fw-proj-row">
            <div class="fw-proj-row-main">
              <div class="fw-proj-row-title">${esc(m.title)}</div>
              <div class="fw-proj-row-sub mono">${esc(m.date || "TBD")} · ${esc((m.status || "planned").replace("_", " ").toUpperCase())}</div>
            </div>
            <button class="mini-btn" type="button" data-m-cycle="${esc(m.id)}">${m.status === "done" ? "✓ Done" : m.status === "in_progress" ? "Active" : "Planned"}</button>
          </div>
        `).join("")
        : '<div class="live-empty-note">No milestones yet.</div>';
      tList.querySelectorAll("[data-m-cycle]").forEach((b) => {
        b.addEventListener("click", () => {
          const m = p.timeline.find((x) => x.id === b.getAttribute("data-m-cycle"));
          if (!m) return;
          const order = ["planned", "in_progress", "done"];
          m.status = order[(order.indexOf(m.status) + 1) % order.length];
          saveProjects();
          renderDetail();
        });
      });
    }
    // Design Docs
    const dList = byId("fwProjDocsList");
    if (byId("fwProjDocsCount")) byId("fwProjDocsCount").textContent = (p.docs || []).length + " docs";
    if (dList) {
      dList.innerHTML = (p.docs || []).length
        ? p.docs.map((d) => `
          <div class="fw-proj-row">
            <div class="fw-proj-row-main">
              <div class="fw-proj-row-title">${esc(d.title)}</div>
              <div class="fw-proj-row-sub mono">${esc(d.ref || "")}</div>
            </div>
            <button class="mini-btn" type="button" data-d-del="${esc(d.id)}" aria-label="Remove doc">×</button>
          </div>
        `).join("")
        : '<div class="live-empty-note">No design documents attached yet.</div>';
      dList.querySelectorAll("[data-d-del]").forEach((b) => {
        b.addEventListener("click", () => {
          p.docs = p.docs.filter((x) => x.id !== b.getAttribute("data-d-del"));
          saveProjects();
          renderDetail();
        });
      });
    }
    // Rules (Override Total Rules)
    const rList = byId("fwProjRulesList");
    if (rList) {
      rList.innerHTML = (p.rules || []).length
        ? p.rules.map((r) => `
          <div class="fw-proj-row">
            <div class="fw-proj-row-main">
              <div class="fw-proj-row-title">${esc(r.text)}</div>
              <div class="fw-proj-row-sub mono">OVERRIDES GLOBAL · ${esc(r.scope || "General")}</div>
            </div>
            <button class="mini-btn ${r.enabled ? "is-accent" : ""}" type="button" data-r-tog="${esc(r.id)}">${r.enabled ? "ON" : "OFF"}</button>
            <button class="mini-btn" type="button" data-r-del="${esc(r.id)}" aria-label="Remove rule">×</button>
          </div>
        `).join("")
        : '<div class="live-empty-note">Inheriting all global rules. Add an override below.</div>';
      rList.querySelectorAll("[data-r-tog]").forEach((b) => {
        b.addEventListener("click", () => {
          const r = p.rules.find((x) => x.id === b.getAttribute("data-r-tog"));
          if (!r) return;
          r.enabled = !r.enabled;
          saveProjects();
          renderDetail();
          renderOverviewPinned();
        });
      });
      rList.querySelectorAll("[data-r-del]").forEach((b) => {
        b.addEventListener("click", () => {
          p.rules = p.rules.filter((x) => x.id !== b.getAttribute("data-r-del"));
          saveProjects();
          renderDetail();
          renderOverviewPinned();
        });
      });
    }
    // Threads
    const thList = byId("fwProjThreadsList");
    const associated = projectLiveThreads(p);
    if (byId("fwProjThreadsCount")) byId("fwProjThreadsCount").textContent = projectThreadCount(p, associated.length) + " threads";
    if (thList) {
      thList.innerHTML = associated.length
        ? associated.map((t) => `
          <div class="fw-proj-row ${t.id === p.mainThreadId ? "fw-project-lead" : ""}">
            <div class="fw-proj-row-main">
              <div class="fw-proj-row-title">${esc(t.title)}</div>
              <div class="fw-proj-row-sub mono">${esc(t.role || "Thread")} · ${esc((t.status || "waiting").toUpperCase())}</div>
            </div>
            <button class="mini-btn" type="button" data-th-open="${esc(t.id)}">Open</button>
            <button class="mini-btn" type="button" data-th-appoint="${esc(t.id)}">${t.id === p.mainThreadId ? "Clear" : "Appoint as Project Orchestrator"}</button>
            <button class="mini-btn" type="button" data-th-del="${esc(t.id)}" aria-label="Unlink thread" ${(t.id === p.mainThreadId || t.autoMatched) ? "hidden disabled" : ""}>×</button>
          </div>
        `).join("")
        : '<div class="live-empty-note">No associated threads yet.</div>';
      thList.querySelectorAll("[data-th-open]").forEach(b => b.onclick = () => window.__fwLoadChatThread?.(b.dataset.thOpen));
      thList.querySelectorAll("[data-th-appoint]").forEach(b => b.onclick = () =>
        appoint(p, b.dataset.thAppoint === p.mainThreadId ? null : b.dataset.thAppoint).catch(() => {}));
      thList.querySelectorAll("[data-th-del]").forEach((b) => {
        b.addEventListener("click", () => {
          const id = b.getAttribute("data-th-del");
          const thread = associated.find(t => t.id === id);
          if (!thread || id === p.mainThreadId || thread.autoMatched) return;
          p.threads = p.threads.filter(x => projectThreadKey(x) !== id);
          removeUnlinkedT3Count(p, id);
          saveProjects();
          renderDetail();
        });
      });
    }
    // Prompter
    if (byId("fwProjPrompterTarget")) {
      const ovCount = (p.rules || []).filter((r) => r.enabled).length;
      byId("fwProjPrompterTarget").textContent = `→ ${p.orchestrator} · ${ovCount} active rule override(s)`;
    }
    const pLog = byId("fwProjPrompterLog");
    if (pLog) window.fwProjectOrchestrator?.preview(pLog, p.mainThreadId);
    renderVisualizer(p);
  }

  function renderAll() {
    syncProjectModeControls();
    const hub = byId("fwProjectsHub");
    const det = byId("fwProjectDetailView");
    if (hub && det) {
      hub.classList.toggle("fw-proj-hidden", !!activeProjectId);
      det.classList.toggle("fw-proj-hidden", !activeProjectId);
    }
    renderOverviewPinned();
    if (activeProjectId) renderDetail();
    else renderHub();
  }
  try {
    new MutationObserver(() => { try { renderAll(); } catch (_) {} }).observe(document.documentElement, { attributes: true, attributeFilter: ["data-mode"] });
  } catch (_) {}

  // Wire static controls
  const PINNED_QJ_DISMISS_KEY = "fw.pinnedQuickJumpDismissed.v1";
  function syncPinnedQuickJumpVisibility() {
    const det = byId("fwProjPinnedDetails");
    const restoreBtn = byId("fwRestorePinnedQuickJumpBtn");
    let dismissed = false;
    try { dismissed = localStorage.getItem(PINNED_QJ_DISMISS_KEY) === "1"; } catch (_) {}
    if (det) {
      det.hidden = dismissed;
      if (!dismissed && det.dataset.userToggled !== "1") det.open = true;
    }
    if (restoreBtn) restoreBtn.hidden = !dismissed;
  }
  const pinnedDetEl = byId("fwProjPinnedDetails");
  if (pinnedDetEl) {
    pinnedDetEl.addEventListener("toggle", () => { pinnedDetEl.dataset.userToggled = "1"; });
  }
  const pinnedDismissBtn = byId("fwPinnedQuickJumpDismissBtn");
  if (pinnedDismissBtn) {
    pinnedDismissBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      try { localStorage.setItem(PINNED_QJ_DISMISS_KEY, "1"); } catch (_) {}
      syncPinnedQuickJumpVisibility();
      if (typeof window.showToast === "function") window.showToast("Pinned Projects Quick-Jump dismissed");
    });
  }
  const pinnedRestoreBtn = byId("fwRestorePinnedQuickJumpBtn");
  if (pinnedRestoreBtn) {
    pinnedRestoreBtn.addEventListener("click", () => {
      try { localStorage.removeItem(PINNED_QJ_DISMISS_KEY); } catch (_) {}
      if (pinnedDetEl) {
        delete pinnedDetEl.dataset.userToggled;
        pinnedDetEl.open = true;
      }
      syncPinnedQuickJumpVisibility();
    });
  }
  syncPinnedQuickJumpVisibility();

  const ovOpenBtn = byId("ovOpenProjectsTabBtn");
  if (ovOpenBtn) ovOpenBtn.addEventListener("click", () => {
    activeProjectId = null;
    switchToProjectsTab();
    renderAll();
    const dir = byId("fwProjDirectoryDetails");
    if (dir) {
      dir.open = true;
      try { dir.scrollIntoView({ behavior: "smooth", block: "start" }); } catch (_) {}
    }
  });

  const newToggle = byId("fwNewProjectToggleBtn");
  const newForm = byId("fwNewProjectForm");
  if (newToggle && newForm) newToggle.addEventListener("click", () => newForm.classList.toggle("fw-proj-hidden"));
  const newCancel = byId("fwNewProjCancelBtn");
  if (newCancel && newForm) newCancel.addEventListener("click", () => newForm.classList.add("fw-proj-hidden"));
  const newSave = byId("fwNewProjSaveBtn");
