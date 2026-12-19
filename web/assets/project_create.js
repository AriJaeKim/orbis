(() => {
  "use strict";
  const PC_KEY = "fw_project_create_v1";
  const ORCH_KEY = "fw_default_proj_orch_v1";

  // Creating a project is a one-send action. Never restore consent from storage.
  let projectCreateOn = false;
  const pcListeners = [];
  function setProjectCreate(on) {
    projectCreateOn = !!on;
    try { localStorage.setItem(PC_KEY, projectCreateOn ? "1" : "0"); } catch (_) {}
    pcListeners.forEach((fn) => { try { fn(projectCreateOn); } catch (_) {} });
  }

  function loadDefaultOrch() {
    try { return localStorage.getItem(ORCH_KEY) || "prompt_default"; } catch (_) { return "prompt_default"; }
  }
  let defaultProjOrch = loadDefaultOrch();
  function setDefaultOrch(val) {
    defaultProjOrch = String(val || "prompt_default");
    try { localStorage.setItem(ORCH_KEY, defaultProjOrch); } catch (_) {}
  }

  window.FW_PROJECT_CREATE = {
    isOn: () => projectCreateOn,
    set: setProjectCreate,
    getDefaultOrchestrator: () => defaultProjOrch,
    setDefaultOrchestrator: setDefaultOrch,
    buildModeDesignQuestions,
    createFromPrompt, defaultTarget, preparePrompt
  };

  // Mode-tailored Design Document questions
  function getCurrentMode() {
    return (document.documentElement.getAttribute("data-mode") || "default").toLowerCase();
  }
  function modeAllowsMilestones(mode) {
    const m = String(mode || getCurrentMode()).toLowerCase();
    // Milestones ONLY for Creative/Vibe, Coder/Engineer, and Expert/Complex; hidden for Guided/Default
    return m !== "default" && m !== "guided";
  }

  function buildModeDesignQuestions(mode) {
    const m = String(mode || getCurrentMode()).toLowerCase();
    if (m === "vibe" || m === "creative") {
      return [
        "What is the core vibe, visual feel, and user story for this project?",
        "What 1–2 wow moments should stand out immediately on first open?",
        "What milestones should we hit first (MVP prototype -> polish -> launch)?",
        "Are there any brand colors, references, or constraints to respect?"
      ];
    }
    if (m === "engineer" || m === "coder") {
      return [
        "What is the concrete technical goal and acceptance test for done?",
        "Which repositories, modules, or APIs are in scope vs. untouched?",
        "What are the key engineering milestones (schema/API -> UI -> tests/gate)?",
        "Are there performance, security, or compatibility constraints?"
      ];
    }
    if (m === "complex" || m === "expert") {
      return [
        "What is the end-state architecture, SLA/latency target, and verification gate?",
        "Which workstreams can fan out in parallel vs. require sequential merge order?",
        "What are the concrete milestones, rollback checkpoints, and release criteria?",
        "What security boundaries, quota caps, or approval gates apply?"
      ];
    }
    // Guided / Default (plain-English, NO milestones!)
    return [
      "What plain-English result do you want to see when this is finished?",
      "Who is going to use it and on what device (phone, desktop, or both)?",
      "Is there anything important we should avoid changing?"
    ];
  }

  function defaultTarget() {
    if (defaultProjOrch === "prompt_default") {
      const provider = document.getElementById("composerFamily")?.value;
      const model = document.getElementById("composerModel")?.value;
      return provider && provider !== "Auto" && model && model !== "Auto"
        ? { provider, model, effort: document.getElementById("composerEffort")?.value || "Auto" } : null;
    }
    try { return JSON.parse(defaultProjOrch); } catch (_) {
      const [provider, model] = defaultProjOrch.split(" · ");
      return model ? { provider, model, effort: "Auto" } : null;
    }
  }

  function isChatPing(goal) {
    const compact = goal.toLowerCase().replace(/[\s\p{P}\p{S}]/gu, "");
    return !compact || /^(?:(?:hi|hey|hello)(?:there)?|ping|pong|yo|thanks|ok|areyouthere|(?:just)?test(?:ing)?(?:it|this|123)?)$/.test(compact);
  }

  async function createFromPrompt(promptText, clarifications) {
    if (!projectCreateOn) return null;
    const mode = getCurrentMode();
    const allowMs = modeAllowsMilestones(mode);
    const cleanPrompt = String(promptText || "").trim();
    if (isChatPing(cleanPrompt)) return null;

    const firstLine = cleanPrompt.split(/\r?\n/)[0].trim();
    const title = firstLine.length > 48 ? firstLine.slice(0, 47) + "…" : firstLine;
    const target = defaultTarget();
    const baseQs = buildModeDesignQuestions(mode);
    const qaList = Array.isArray(clarifications) && clarifications.length
      ? clarifications
      : baseQs.map((q) => ({ q, a: "" }));

    const milestones = allowMs ? [
      { id: "ms-1", title: "Scope & Architecture", status: "in_progress" },
      { id: "ms-2", title: "Core Implementation", status: "pending" },
      { id: "ms-3", title: "Verification & Ship", status: "pending" }
    ] : [];

    const created = await window.FW_PROJECTS_API?.addProject?.({
      name: title,
      goal: cleanPrompt,
      priority: 1,
      target, workspace: document.getElementById("orchProjectWorkspace")?.value || "",
      mode,
      designDoc: qaList,
      milestones
    });

    if (created) {
      const stream = document.getElementById("orchStream");
      if (stream) {
        const banner = document.createElement("div");
        banner.className = "fw-pc-created-banner";
        const left = document.createElement("div");
        const strong = document.createElement("strong");
        strong.textContent = "Project created: " + created.name;
        const meta = document.createElement("div");
        meta.className = "fw-pc-created-meta";
        meta.textContent = "Orchestrator: " + created.orchestrator + " · Design Qs: " + qaList.length
          + (allowMs ? (" · Milestones: " + created.timeline.length) : " · Guided mode (Milestones hidden)");
        left.append(strong, meta);
        const openBtn = document.createElement("button");
        openBtn.type = "button";
        openBtn.className = "mini-btn";
        openBtn.textContent = "Open in Projects";
        openBtn.addEventListener("click", () => {
          document.getElementById("orchBack")?.click();
          window.FW_PROJECTS_API?.open?.(created.id);
        });
        banner.append(left, openBtn);
        stream.appendChild(banner);
        stream.scrollTop = stream.scrollHeight;
      }
      if (typeof window.showToast === "function") window.showToast("Project added to Projects tab: " + created.name);
    }
    return created;
  }

  // 1. Mount Project Create toggle right next to Suggest, Clarify, Auto Delegate
  const quickBar = document.querySelector(".orch-t3-quick-bar");
  if (quickBar && !document.getElementById("orchProjectCreate")) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.id = "orchProjectCreate";
    btn.className = "orch-starter-chip";
    btn.setAttribute("role", "switch");
    btn.title = "When ON, prompts automatically create a structured project card in the Projects tab";
    const sync = (on) => {
      btn.classList.toggle("is-on", on);
      btn.setAttribute("aria-checked", String(on));
      btn.textContent = "Project Create: " + (on ? "ON" : "OFF");
    };
    btn.addEventListener("click", () => setProjectCreate(!projectCreateOn));
    pcListeners.push(sync);
    sync(projectCreateOn);
    quickBar.appendChild(btn);
    // Replace flat Project Create toggle with Project mode (Create | Existing | Auto-Route RAG) + conditional Ad-Hoc (Ad-Hoc | Auto | Off)
    btn.hidden = true;
    if (!document.getElementById("orchProjectModeWrap")) {
      const pmKey = "fw_orch_project_mode_v1";
      const ahKey = "fw_orch_adhoc_mode_v1";
      const epKey = "fw_orch_existing_project_v1";
      let projMode = localStorage.getItem(pmKey);
      if (projMode === "create") projMode = "none";

      let adhocMode = localStorage.getItem(ahKey) || "auto";
      let existingProj = localStorage.getItem(epKey) || "";
      // Only a user choice starts a new conversation. Refreshes and saved defaults are passive.
      let pendingChoice = null;
      function chooseExisting() {
        const choice = () => {
          if (pendingChoice === choice) pendingChoice = null;
        };
        pendingChoice = choice;
      }
      const pmWrap = document.createElement("div");
      pmWrap.id = "orchProjectModeWrap";
      pmWrap.style.cssText = "display:flex;flex-direction:column;gap:6px;padding:6px 4px;border-top:1px solid var(--line,rgba(255,255,255,0.1));margin-top:2px;";

      const mkGroup = (labelTxt, opts, getVal, onPick) => {
        const g = document.createElement("div");
        g.style.cssText = "display:flex;flex-direction:column;gap:4px;";
        const lbl = document.createElement("div");
        lbl.className = "mono";
        lbl.style.cssText = "font-size:10px;letter-spacing:0.06em;color:var(--ink-3);text-transform:uppercase;";
        lbl.textContent = labelTxt;
        const row = document.createElement("div");
        row.style.cssText = "display:grid;grid-template-columns:repeat(" + opts.length + ",1fr);gap:4px;";
        const btns = [];
        opts.forEach(([val, text]) => {
          const b = document.createElement("button");
          b.type = "button";
          b.className = "orch-starter-chip";
          b.style.cssText = "justify-content:center;text-align:center;padding:6px 6px;font-size:11px;border-radius:8px;";
          b.textContent = text;
          b.dataset.val = val;
          b.addEventListener("click", (ev) => {
            ev.stopPropagation();
            onPick(val);
            syncAll();
          });
          btns.push(b);
          row.appendChild(b);
        });
        g.append(lbl, row);
        g._sync = () => {
          const cur = getVal();
          btns.forEach((b) => {
            const active = b.dataset.val === cur;
            b.classList.toggle("is-on", active);
            b.setAttribute("aria-pressed", String(active));
            b.style.borderColor = active ? "var(--accent, #ec4899)" : "";
            b.style.background = active ? "rgba(236,72,153,0.18)" : "";
          });
        };
        return g;
      };

      const existingSel = document.createElement("select");
      existingSel.id = "orchExistingProjectSel";
      existingSel.className = "fws-input";
      existingSel.style.cssText = "font-size:11.5px;padding:6px 8px;min-height:32px;border-radius:8px;";
      [
        ["", "Choose an existing project"],
        ["sample-web", "Sample Web App"],
        ["api-service", "API Service"],
        ["orbis-core", "Orbis Core"],
        ["local-compute", "Local Compute"]
      ].forEach(([v, l]) => { const o = document.createElement("option"); o.value = v; o.textContent = l; existingSel.appendChild(o); });
      function refreshProjectOptions() {
        existingSel.querySelectorAll("[data-user-project]").forEach(option => option.remove());
        for (const project of window.FW_PROJECTS_API?.list() || []) {
          if (!project.id || project.archived || Array.from(existingSel.options).some(o => o.value === project.id)) continue;
          const option = document.createElement("option");
          option.dataset.userProject = "";
          option.value = project.id;
          option.textContent = project.name;
          existingSel.append(option);
        }
        existingSel.value = Array.from(existingSel.options).some(o => o.value === existingProj) ? existingProj : "";
      }
      refreshProjectOptions();
      window.addEventListener("fw:projects-updated", () => { refreshProjectOptions(); syncAll(); });
      existingSel.addEventListener("click", (ev) => ev.stopPropagation());
      existingSel.addEventListener("change", () => {
        existingProj = existingSel.value;
        chooseExisting();
        try { localStorage.setItem(epKey, existingProj); } catch (_) {}
        syncAll();
      });

      const projGroup = mkGroup("Project", [["create", "Create"], ["existing", "Existing"], ["auto_rag", "Auto (RAG)"], ["none", "No Project"]], () => projMode, (v) => {
        projMode = v;
        if (v === "existing") chooseExisting();
        else pendingChoice = null;
        try { localStorage.setItem(pmKey, v === "create" ? "none" : v); } catch (_) {}
        setProjectCreate(v === "create");
      });
      const adhocGroup = mkGroup("Ad-Hoc", [["adhoc", "Ad-Hoc"], ["auto", "Auto"], ["off", "Off"]], () => adhocMode, (v) => {
        adhocMode = v;
        try { localStorage.setItem(ahKey, v); } catch (_) {}
      });
      const delKey = "fw_orch_delegate_mode_v1";
      const oldDelBtn = document.getElementById("orchDelegate");
      if (oldDelBtn) oldDelBtn.hidden = true;
      let delMode = (typeof state !== "undefined" && state?.delegation)
        ? (!state.delegation.enabled || state.delegation.mode === "off" ? "off" : (state.delegation.mode === "full" ? "full" : "smart"))
        : (localStorage.getItem(delKey) || "full");
      const delGroup = mkGroup("Auto-Delegate", [["off", "Off"], ["smart", "Smart"], ["full", "Full Fleet"]], () => delMode, (v) => {
        delMode = v;
        try { localStorage.setItem(delKey, v); } catch (_) {}
        if (typeof state !== "undefined" && state?.delegation) {
          state.delegation.enabled = v !== "off";
          state.delegation.mode = v;
          if (typeof syncDelegationUI === "function") try { syncDelegationUI(); } catch (_) {}
        }
        const mBtn = document.querySelector('#orchDelegateSheet [data-orch-del-mode="' + v + '"], #composerDelegateMenu [data-del-mode="' + v + '"]');
        if (mBtn) try { mBtn.click(); } catch (_) {}
      });

      const delAgentsKey = "fw_orch_delegate_agents_v1";
      let delAgents = localStorage.getItem(delAgentsKey) || (typeof state !== "undefined" && state?.delegation?.maxAgents ? String(state.delegation.maxAgents) : "unlimited");
      const delAgentsGroup = mkGroup("Max Agents", [["4", "4"], ["8", "8"], ["16", "16"], ["auto", "Auto"], ["unlimited", "∞"]], () => delAgents, (v) => {
        delAgents = v;
        try { localStorage.setItem(delAgentsKey, v); } catch (_) {}
        if (typeof state !== "undefined" && state?.delegation) {
          state.delegation.maxAgents = v;
          if (typeof syncDelegationUI === "function") try { syncDelegationUI(); } catch (_) {}
        }
        const aBtn = document.querySelector('#orchDelegateSheet [data-orch-del-agents="' + v + '"], #composerDelegateMenu [data-del-agents="' + v + '"]');
        if (aBtn) try { aBtn.click(); } catch (_) {}
      });

      function syncAll() {
        delGroup._sync();
        delAgentsGroup._sync();
        projGroup._sync();
        adhocGroup._sync();
        delAgentsGroup.hidden = delMode === "off";
        adhocGroup.hidden = false;
        existingSel.hidden = projMode !== "existing";
        workspace.hidden = projMode !== "create";
        window.__fwPromptRouting = { projectMode: projMode, existingProject: existingSel.value, adhocMode: adhocMode, delegateMode: delMode, maxAgents: delAgents };
      }
      pcListeners.push(on => {
        if (!on && projMode === "create") {
          projMode = "none";
          syncAll();
        }
      });
      window.FW_PROJECT_CREATE.pendingChoice = () => pendingChoice;
      const workspace = document.createElement("select");
      workspace.id = "orchProjectWorkspace";
      workspace.setAttribute("aria-label", "Project workspace");
      workspace.addEventListener("click", ev => ev.stopPropagation());
      window.addEventListener("fw:project-created", ev => {
        projMode = "existing";
        pendingChoice = null;
        existingProj = ev.detail.id;
        setProjectCreate(false);
        localStorage.setItem(pmKey, projMode);
        localStorage.setItem(epKey, existingProj);
        refreshProjectOptions();
        syncAll();
      });
      pmWrap.append(delGroup, delAgentsGroup, projGroup, existingSel, workspace, adhocGroup);
      quickBar.appendChild(pmWrap);
      window.FW_PROJECTS_API?.populateRoots?.();
      syncAll();
    }
  }
  const toolsPillBtn = document.getElementById("orchToolsPillBtn");
  const toolsMenu = document.getElementById("orchToolsMenu");
  if (toolsPillBtn && toolsMenu && !toolsPillBtn.__fwWired) {
    toolsPillBtn.__fwWired = true;
    const consoleHeader = toolsMenu.closest(".orch-page")?.querySelector(".orch-top");
    const viewport = window.visualViewport;
    const fitToolsMenu = () => {
      if (toolsMenu.hidden || !toolsMenu.getClientRects().length) return;
      const top = Math.max(viewport?.offsetTop ?? 0, consoleHeader?.getBoundingClientRect().bottom ?? 0);
      const available = toolsMenu.getBoundingClientRect().bottom - top - 8;
      toolsMenu.style.setProperty("--orch-tools-max-height", `${Math.max(0, Math.floor(available))}px`);
    };
    const syncToolsActiveDot = () => {
      const clarifyOn = document.getElementById("orchClarify")?.getAttribute("aria-checked") === "true";
      const pcOn = document.getElementById("orchProjectCreate")?.getAttribute("aria-checked") === "true";
      const delText = String(document.getElementById("orchDelegate")?.textContent || "");
      const delOn = /on|smart|full|auto/i.test(delText) && !/off/i.test(delText);
      toolsPillBtn.classList.toggle("has-active", !!(clarifyOn || pcOn || delOn));
    };
    const setToolsOpen = (open) => {
      toolsMenu.hidden = !open;
      toolsMenu.setAttribute("data-menu-open", open ? "true" : "false");
      toolsPillBtn.setAttribute("aria-expanded", String(open));
      if (open) fitToolsMenu();
      syncToolsActiveDot();
    };
    window.addEventListener("resize", fitToolsMenu);
    viewport?.addEventListener("resize", fitToolsMenu);
    viewport?.addEventListener("scroll", fitToolsMenu);
    if (typeof ResizeObserver === "function") {
      const toolsLayout = new ResizeObserver(fitToolsMenu);
      toolsLayout.observe(toolsMenu.parentElement);
      if (consoleHeader) toolsLayout.observe(consoleHeader);
    }
    toolsPillBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      setToolsOpen(toolsMenu.hidden);
    });
    document.addEventListener("click", (ev) => {
      if (!toolsMenu.hidden && !toolsMenu.contains(ev.target) && ev.target !== toolsPillBtn && !toolsPillBtn.contains(ev.target)) {
        setToolsOpen(false);
      }
    });
    toolsMenu.addEventListener("click", (ev) => {
      const t = ev.target && ev.target.closest ? ev.target.closest("button") : null;
      if (t && t.id === "orchDelegate") {
        setToolsOpen(false);
      } else {
        setTimeout(syncToolsActiveDot, 30);
      }
    });
    setTimeout(syncToolsActiveDot, 200);
  }

  mountProjectOverview(window.FW_PROJECT_CREATE, pcListeners);

  async function preparePrompt(text) {
    if (window.__fwPromptRouting?.projectMode !== "create" || !projectCreateOn) return null;
    // Extract Clarifications block if folded in by Clarify
    const parts = text.split(/\n\nClarifications:\n/);
    const origGoal = parts[0].trim();
    if (isChatPing(origGoal)) {
      setProjectCreate(false);
      return null;
    }
    const qa = [];
    if (parts[1]) {
      const blocks = parts[1].split(/\n(?=\d+\.\s)/);
      blocks.forEach((b) => {
        const m = b.match(/^\d+\.\s*(.+)\nAnswer:\s*(.+)$/s);
        if (m) qa.push({ q: m[1].trim(), a: m[2].trim() });
      });
    }
    const origin = window.__fwActiveChatThreadId;
    const project = await createFromPrompt(origGoal, qa);
    if (!project?.mainThreadId) throw new Error("Project thread unavailable");
    window.dispatchEvent(new CustomEvent("fw:project-created", { detail: project }));
    if (window.__fwActiveChatThreadId === origin) await window.__fwLoadChatThread?.(project.mainThreadId);
    return project;
  }
})();
