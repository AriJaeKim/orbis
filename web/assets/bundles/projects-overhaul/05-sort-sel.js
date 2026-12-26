  if (newSave) {
    newSave.addEventListener("click", async () => {
      const name = (byId("fwNewProjName")?.value || "").trim();
      if (!name || newSave.disabled) return;
      newSave.disabled = true;
      let proj;
      try {
        const target = manualTarget === undefined ? window.FW_PROJECT_CREATE?.defaultTarget?.() : manualTarget;
        proj = await addProject({
          name, target: target || null, workspace: byId("fwNewProjWorkspace")?.value || "",
          priority: Number(byId("fwNewProjPrio")?.value || 3),
          status: byId("fwNewProjStatus")?.value || "active",
          goal: (byId("fwNewProjGoal")?.value || "").trim()
        });
      } catch (_) { return; } finally { newSave.disabled = false; }
      if (byId("fwNewProjName")) byId("fwNewProjName").value = "";
      if (byId("fwNewProjGoal")) byId("fwNewProjGoal").value = "";
      if (newForm) newForm.classList.add("fw-proj-hidden");
      openProjectDetail(proj.id);
    });
  }

  document.querySelectorAll("#fwProjFilterPills [data-proj-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      activeFilter = btn.getAttribute("data-proj-filter");
      document.querySelectorAll("#fwProjFilterPills [data-proj-filter]").forEach((b) => b.classList.toggle("is-active", b === btn));
      renderHub();
    });
  });

  const sortSel = byId("fwProjSortSelect");
  if (sortSel) sortSel.addEventListener("change", () => { activeSort = sortSel.value; renderHub(); });

  const backBtn = byId("fwProjBackBtn");
  if (backBtn) backBtn.addEventListener("click", () => { activeProjectId = null; renderAll(); });

  let manualTarget;
  window.addEventListener("fw:project-default", () => { manualTarget = undefined; });
  byId("fwNewProjOrch")?.addEventListener("click", () => {
    window.fwPickProjectModel(manualTarget === undefined ? window.FW_PROJECT_CREATE?.defaultTarget?.() : manualTarget, target => {
      manualTarget = target;
      byId("fwNewProjOrch").textContent = targetLabel(target);
    });
  });
  byId("fwProjDetOrchSel")?.addEventListener("click", () => {
    const p = projects.find(x => x.id === activeProjectId);
    if (!p) return;
    window.fwPickProjectModel(p.target, target => {
      resolvedProjects.delete(p.id);
      delete p.providers;
      delete p.assigned_providers;
      delete p.default_provider;
      p.target = target;
      p.orchestrator = targetLabel(target);
      saveProjects();
      renderAll();
    });
  });
  byId("fwProjContinue")?.addEventListener("click", () => {
    const p = projects.find(x => x.id === activeProjectId);
    if (!p?.mainThreadId) return;
    byId("orchOpen")?.click();
    window.__fwLoadChatThread?.(p.mainThreadId);
  });

  const pinProjDet = byId("fwProjDetPinProjBtn");
  if (pinProjDet) pinProjDet.addEventListener("click", () => {
    const p = projects.find((x) => x.id === activeProjectId);
    if (!p) return;
    p.pinnedProject = !p.pinnedProject;
    saveProjects();
    renderAll();
  });

  const pinOvDet = byId("fwProjDetPinOvBtn");
  if (pinOvDet) pinOvDet.addEventListener("click", () => {
    const p = projects.find((x) => x.id === activeProjectId);
    if (!p) return;
    p.pinnedOverview = !p.pinnedOverview;
    saveProjects();
    renderAll();
  });

  const archProjDet = byId("fwProjDetArchiveBtn");
  if (archProjDet) archProjDet.addEventListener("click", () => {
    if (!activeProjectId) return;
    toggleProjectArchived(activeProjectId);
  });

  const saveGoalBtn = byId("fwProjDetSaveGoalBtn");
  if (saveGoalBtn) saveGoalBtn.addEventListener("click", () => {
    const p = projects.find((x) => x.id === activeProjectId);
    if (!p) return;
    p.goal = (byId("fwProjDetGoalInput")?.value || "").trim();
    saveProjects();
    renderOverviewPinned();
    const submitted = p.goal;
    if (!isConnected()) window.showToast?.("Project goal saved locally");
    else {
      window.showToast?.("Project goal pending");
      pending.then(() => {
        if (p.goal === submitted && !dirty.has(p.id) && projects.includes(p)) window.showToast?.("Project goal saved");
      });
    }
  });

  document.querySelectorAll("#fwProjDetailSectionPills [data-proj-sec]").forEach((btn) => {
    btn.addEventListener("click", () => {
      activeDetailSection = btn.getAttribute("data-proj-sec");
      renderDetail();
    });
  });

  const openOrbisBtn = byId("fwProjOpenOrbisBtn");
  if (openOrbisBtn) openOrbisBtn.addEventListener("click", () => {
    const orbTab = document.querySelector('.nav-tab[data-tab="constellation"]') || document.querySelector('.bottom-tab[data-tab="constellation"]');
    if (orbTab) orbTab.click();
  });

  const mAddBtn = byId("fwProjMileAddBtn");
  if (mAddBtn) mAddBtn.addEventListener("click", () => {
    const p = projects.find((x) => x.id === activeProjectId);
    const title = (byId("fwProjMileTitle")?.value || "").trim();
    if (!p || !title) return;
    p.timeline = p.timeline || [];
    p.timeline.push({ id: "m-" + Date.now(), title, date: (byId("fwProjMileDate")?.value || "").trim() || "TBD", status: "planned" });
    byId("fwProjMileTitle").value = "";
    if (byId("fwProjMileDate")) byId("fwProjMileDate").value = "";
    saveProjects();
    renderDetail();
  });

  const msAddBtn = byId("fwProjMsAddBtn");
  const msAddIn = byId("fwProjMsNewInput");
  if (msAddBtn && msAddIn) {
    const addProjectMilestone = () => {
      const p = projects.find((x) => x.id === activeProjectId);
      const title = (msAddIn.value || "").trim();
      if (!p || !title) return;
      p.timeline = p.timeline || [];
      p.timeline.push({ id: "m-" + Date.now(), title, date: "TBD", status: "planned" });
      msAddIn.value = "";
      saveProjects();
      renderDetail();
    };
    msAddBtn.addEventListener("click", addProjectMilestone);
    msAddIn.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); addProjectMilestone(); } });
  }

  const dAddBtn = byId("fwProjDocAddBtn");
  if (dAddBtn) dAddBtn.addEventListener("click", () => {
    const p = projects.find((x) => x.id === activeProjectId);
    const title = (byId("fwProjDocTitle")?.value || "").trim();
    if (!p || !title) return;
    p.docs = p.docs || [];
    p.docs.push({ id: "d-" + Date.now(), title, ref: (byId("fwProjDocRef")?.value || "").trim() });
    byId("fwProjDocTitle").value = "";
    if (byId("fwProjDocRef")) byId("fwProjDocRef").value = "";
    saveProjects();
    renderDetail();
  });

  const rAddBtn = byId("fwProjRuleAddBtn");
  if (rAddBtn) rAddBtn.addEventListener("click", () => {
    const p = projects.find((x) => x.id === activeProjectId);
    const text = (byId("fwProjRuleText")?.value || "").trim();
    if (!p || !text) return;
    p.rules = p.rules || [];
    p.rules.push({ id: "r-" + Date.now(), scope: byId("fwProjRuleScope")?.value || "Priority", text, enabled: true });
    byId("fwProjRuleText").value = "";
    saveProjects();
    renderAll();
  });

  const thAddBtn = byId("fwProjThreadAddBtn");
  if (thAddBtn) thAddBtn.addEventListener("click", () => {
    const p = projects.find((x) => x.id === activeProjectId);
    const title = (byId("fwProjThreadTitle")?.value || "").trim();
    if (!p || !title) return;
    p.threads = p.threads || [];
    const threads = [...(window.__fwAllThreads || []), ...(window.__fwAllAdhocThreads || []), ...(window.__fwT3Threads || [])];
    const match = threads.find(t => (t.thread_id || t.id) === title);
    const byTitle = threads.filter(t => t.title === title);
    const linked = match || (byTitle.length === 1 ? byTitle[0] : null);
    p.threads.push({ id: "t-" + Date.now(), thread_id: linked?.thread_id || linked?.id,
      title, role: (byId("fwProjThreadRole")?.value || "").trim() || "Worker", status: "waiting" });
    byId("fwProjThreadTitle").value = "";
    if (byId("fwProjThreadRole")) byId("fwProjThreadRole").value = "";
    saveProjects();
    renderAll();
  });

  const promptStates = new Map();
  const promptInput = byId("fwProjPrompterInput");
  const promptStatus = byId("fwProjPrompterStatus");
  const defaultStatus = promptStatus?.textContent;
  const sendBtn = byId("fwProjPrompterSendBtn");

  function renderPrompter(p) {
    if (!promptStates.has(p.id)) promptStates.set(p.id, { draft: "", status: defaultStatus, sending: false });
    const state = promptStates.get(p.id);
    if (promptInput && promptInput.value !== state.draft) promptInput.value = state.draft;
    if (sendBtn) sendBtn.disabled = state.sending;
    if (promptStatus) promptStatus.textContent = state.status;
    const pLog = byId("fwProjPrompterLog");
    if (pLog) window.fwProjectOrchestrator?.preview(pLog, p.mainThreadId);
  }

  function savePromptDraft() {
    const state = promptStates.get(activeProjectId);
    if (state) state.draft = promptInput.value;
  }
  promptInput?.addEventListener("input", savePromptDraft);
  document.querySelectorAll("#fwProjPrompterChips [data-proj-prompt]").forEach((chip) => {
    chip.addEventListener("click", () => {
      if (!promptInput) return;
      promptInput.value = chip.getAttribute("data-proj-prompt");
      savePromptDraft();
      promptInput.focus();
    });
  });

  if (sendBtn) sendBtn.addEventListener("click", async () => {
    const p = projects.find((x) => x.id === activeProjectId);
    if (!p) return;
    const submittedId = p.id;
    const state = promptStates.get(submittedId);
    const submitted = promptInput?.value || "";
    const text = submitted.trim();
    if (!state || state.sending || !text) return;
    state.draft = submitted;
    state.sending = true;
    state.status = "Running live prompt…";
    if (promptStatus) promptStatus.textContent = state.status;
    sendBtn.disabled = true;
    try {
      if (!p.mainThreadId) throw new Error("Project thread unavailable");
      const data = await window.fwSubmitProjectPrompt({ ...p }, text);
      if (data?.accepted) {
        state.status = "Sent to T3";
      } else if (data?.ok && data.reply) {
        const sec = data.latency_ms ? (data.latency_ms / 1000).toFixed(1) + "s" : "ok";
        state.status = "Answered via " + (data.model || data.provider) + " (" + sec + ")";
      } else {
        const rawErr = data && data.error;
        const err = (rawErr && typeof rawErr === "object") ? (rawErr.message || rawErr.code || JSON.stringify(rawErr)) : (rawErr || "Prompt failed");
        state.status = "Error: " + err;
        if (activeProjectId === submittedId && typeof showToast === "function") showToast(`Prompt failed: ${err}`);
        return;
      }
      if (state.draft === submitted) state.draft = "";
    } catch (err) {
      state.status = err.message || "Network error";
    } finally {
      state.sending = false;
      if (activeProjectId === submittedId) {
        const current = projects.find(project => project.id === submittedId);
        if (current) renderPrompter(current);
      }
    }
  });

  // Re-wire "Levers" button on Overview to reveal Maximize Usage Mode levers cleanly
  const ovMaxBtn = byId("ovMaxTokenOpenTimelineBtn");
  if (ovMaxBtn) {
    ovMaxBtn.addEventListener("click", (e) => {
      e.stopImmediatePropagation();
      const details = byId("timelineQuotaDetails");
      const card = byId("maximizeUsageCard");
      const target = card || details;
      if (!target) return;
      const tabPanel = target.closest(".tab-panel");
      if (tabPanel && !tabPanel.classList.contains("is-active")) {
        const tabId = String(tabPanel.id || "").replace(/^tab-/, "");
        if (typeof window.switchTab === "function") {
          window.switchTab(tabId);
        } else {
          const mapped = tabId === "overview" ? "chats" : (tabId === "quotas" ? "project" : tabId);
          const navBtn = document.querySelector('[data-tab="' + mapped + '"]');
          if (navBtn) navBtn.click();
        }
      }
      if (details) details.open = true;
      if (card) {
        card.classList.remove("is-collapsed-in-new");
        const advToggle = byId("newAdvancedQuotasToggle");
        if (advToggle) advToggle.setAttribute("aria-expanded", "true");
      }
      window.requestAnimationFrame(() => {
        target.scrollIntoView({ behavior: "smooth", block: "start" });
      });
    }, true);
  }

  renderAll();
})();
