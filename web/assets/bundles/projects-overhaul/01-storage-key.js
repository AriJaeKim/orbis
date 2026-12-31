(function () {
  const STORAGE_KEY = "fw.projects.v1";

  const DEFAULT_PROJECTS = [];
  const LEGACY_SAMPLE_PROJECT_NAMES = {
    "proj-sample-web": "Sample Web App",
    "proj-api-service": "API Service",
    "proj-local-compute": "Local Compute"
  };

  function isUneditedLegacySample(p) {
    if (!p || typeof p !== "object") return false;
    const expected = LEGACY_SAMPLE_PROJECT_NAMES[p.id];
    return Boolean(expected && String(p.name || "").trim() === expected);
  }

  const isDemoMode = () => Boolean(window.fwDemoActive?.() || window.FW_DEMO);
  const demoEpoch = () => globalThis.fwOssOnboarding?.generation ?? 0;

  function loadProjects() {
    if (isDemoMode()) return DEFAULT_PROJECTS.slice();
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw);
        if (Array.isArray(parsed)) {
          const cleaned = parsed.filter((p) => p && !isUneditedLegacySample(p));
          if (cleaned.length !== parsed.length) {
            try { localStorage.setItem(STORAGE_KEY, JSON.stringify(cleaned)); } catch (_) {}
          }
          return cleaned;
        }
      }
    } catch (_) {}
    return DEFAULT_PROJECTS.slice();
  }

  const isConnected = () => Boolean(window.location?.protocol?.startsWith("http") && !isDemoMode());
  let projectsHydrationInFlight = false;
  async function hydrateProjectsFromDaemonWorkspaces() {
    if (isDemoMode() || projects.length > 0 || projectsHydrationInFlight) return;
    const epoch = demoEpoch();
    projectsHydrationInFlight = true;
    const fetchInit = { credentials: "same-origin", cache: "no-store" };
    const fetchWorkspaceJson = async (url) => {
      const res = await fetch(url, fetchInit).catch(() => null);
      return res && res.ok ? res.json().catch(() => null) : null;
    };
    const makeProjectFromName = (rawName, goalText, repoTagText, idx) => {
      const cleanName = String(rawName || ("Workspace " + (idx + 1))).trim();
      const slug = cleanName.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || ("ws-" + (idx + 1));
      return {
        id: "proj-ws-" + slug,
        name: cleanName.slice(0, 80),
        priority: idx + 1,
        status: "active",
        repoTag: repoTagText || (cleanName + " · Workspace"),
        matchTerms: [cleanName.toLowerCase()],
        pinnedProject: idx < 2,
        pinnedOverview: idx < 2,
        orchestrator: "Automatic",
        goal: goalText || "Connected local workspace repository.",
        queue: [],
        timeline: [],
        docs: [],
        rules: [],
        threads: [],
        prompts: []
      };
    };
    try {
      const [treeData, threadsData] = await Promise.all([
        fetchWorkspaceJson("/v1/workspace/tree"),
        fetchWorkspaceJson("/v1/threads?limit=100&archived=false")
      ]);
      const seenSlugs = new Set();
      const discovered = [];
      const addUnique = (name, goalText, repoTagText) => {
        const clean = String(name || "").trim();
        if (!clean) return;
        const slug = clean.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
        if (!slug || seenSlugs.has(slug)) return;
        seenSlugs.add(slug);
        discovered.push(makeProjectFromName(clean, goalText, repoTagText, discovered.length));
      };
      const roots = Array.isArray(treeData && treeData.roots) ? treeData.roots : [];
      roots.forEach((r) => {
        const rootName = typeof r === "string" ? r : String((r && (r.name || r.id || r.path)) || "");
        addUnique(rootName, "Connected local workspace repository.", rootName + " · Workspace");
      });
      const threads = Array.isArray(threadsData && threadsData.threads) ? threadsData.threads : [];
      threads.forEach((t) => {
        if (!t || typeof t !== "object") return;
        const rawProj = String(t.project_id || t.project || t.workspace || "").trim();
        const rawCwd = String(t.cwd || t.worktree_path || "").trim();
        const leaf = rawProj || (rawCwd ? rawCwd.replace(/[\\/]+$/, "").split(/[\\/]/).pop() : "");
        if (leaf && leaf.length >= 2) {
          addUnique(leaf, "Discovered from active daemon threads.", leaf + " · Active Threads");
        }
      });
      if (isDemoMode() || epoch !== demoEpoch()) return;
      if (discovered.length && projects.length === 0) {
        projects = discovered;
        saveProjects();
        if (typeof renderAll === "function") renderAll();
      }
    } catch (_) {
    } finally {
      projectsHydrationInFlight = false;
    }
  }
  if (!window.location?.protocol?.startsWith("http") && !isDemoMode()) setTimeout(hydrateProjectsFromDaemonWorkspaces, 300);
  window.addEventListener("fw-tab-change", (ev) => {
    const tab = ev && ev.detail && ev.detail.tab;
    if (tab === "project" || tab === "projects" || tab === "overview") {
      fwAfterPaint(() => {
        if (isDemoMode()) return;
        return isConnected() ? syncProjects() : hydrateProjectsFromDaemonWorkspaces();
      });
    }
  });

  // Pull-to-refresh when scrolled to the very top of the page
  (function installPullToRefresh() {
    if (window.__fwPullToRefreshInstalled) return;
    window.__fwPullToRefreshInstalled = true;
    const PULL_THRESHOLD_PX = 76;
    const PULL_MAX_PX = 128;
    const PULL_RESET_MS = 420;
    let startY = 0;
    let pulling = false;
    let refreshing = false;
    let deltaY = 0;
    const pill = document.createElement("div");
    pill.id = "fwPullToRefreshPill";
    pill.setAttribute("aria-live", "polite");
    pill.style.cssText =
      "position:fixed;left:50%;transform:translateX(-50%);z-index:9999;" +
      "padding:8px 16px;border-radius:999px;font-size:12.5px;font-weight:600;" +
      "background:rgba(17,24,39,0.92);color:#e2e8f0;border:1px solid rgba(138,180,248,0.45);" +
      "box-shadow:0 8px 24px rgba(0,0,0,0.45);pointer-events:none;opacity:0;" +
      "transition:transform 280ms cubic-bezier(0.22,1,0.36,1),opacity 220ms ease;";
    pill.textContent = "Pull to refresh";
    document.body.appendChild(pill);
    function isAtTop() {
      const scroller = document.scrollingElement || document.documentElement;
      return (window.scrollY || (scroller && scroller.scrollTop) || 0) <= 0;
    }
    // Shared with the version watcher. Some sheets use hidden instead of is-open.
    window.__fwHasOpenOverlay = () => !!document.querySelector(
      "dialog[open], [role='dialog'].is-open, #settingsBackdrop.is-open, .settings-backdrop.is-open, " +
      ".sheet-backdrop.is-open, #fwModelSheet.is-open, .fw-chats-sidebar.is-open, .inbox-backdrop.is-open, " +
      "#fwRightDrawer.is-open, #fwThreadInspectorDialog.is-open, " +
      ".fw-mode-picker-backdrop:not([hidden]), .fw-cmd-backdrop:not([hidden]), .fw4-overlay, " +
      ".orch-delegate-sheet:not([hidden]), #orchPage.has-side-drawer"
    );
    function ownsScroll(target) {
      if (target?.closest?.("dialog, [role='dialog'], .settings-backdrop, .sheet-backdrop, .settings-sheet, " +
          ".fw-chats-sidebar, .inbox-drawer, .orch-t3-drawer, .orch-delegate-sheet, .bottom-nav")) return true;
      for (let el = target; el && el !== document.body && el !== document.documentElement; el = el.parentElement) {
        if (el.scrollTop > 0) return true;
      }
      return false;
    }
    function gestureClaimed(ev) {
      return ev.defaultPrevented || window.__fwSwipeAxisLock === "h" || window.__fwOrbDragging;
    }
    function cancelPull() {
      pulling = false;
      deltaY = 0;
      pill.style.opacity = "0";
      pill.style.transform = "translateX(-50%)";
    }
    window.addEventListener("touchstart", (ev) => {
      if (refreshing) return;
      if (pulling) cancelPull();
      if (ev.touches.length !== 1 || gestureClaimed(ev) || !isAtTop() ||
          ownsScroll(ev.target) || window.__fwHasOpenOverlay()) return;
      // Both headers can wrap on phones. Keep the entire animation below their controls.
      const bottoms = Array.from(document.querySelectorAll(".app-header, #orchPage .orch-top"),
        (header) => header.getBoundingClientRect().bottom);
      pill.style.top = "max(env(safe-area-inset-top, 0px), " + Math.max(0, ...bottoms) + "px)";
      startY = ev.touches[0].clientY;
      deltaY = 0;
      pulling = true;
    }, { passive: true });
    window.addEventListener("touchmove", (ev) => {
      if (!pulling) return;
      if (ev.touches.length !== 1 || gestureClaimed(ev) || !isAtTop()) return cancelPull();
      const dy = ev.touches[0].clientY - startY;
      if (dy < 0) return cancelPull();
      deltaY = Math.min(PULL_MAX_PX, dy * 0.55);
      pill.style.opacity = String(Math.min(1, deltaY / PULL_THRESHOLD_PX));
      pill.style.transform = "translate(-50%," + Math.round(deltaY / 4) + "px)";
      pill.textContent = deltaY >= PULL_THRESHOLD_PX ? "Release to refresh" : "Pull to refresh";
    }, { passive: true });
    window.addEventListener("touchcancel", cancelPull, { passive: true });
    window.addEventListener("touchend", (ev) => {
      if (!pulling) return;
      if (deltaY < PULL_THRESHOLD_PX || gestureClaimed(ev) || !isAtTop() ||
          window.__fwHasOpenOverlay()) return cancelPull();
      pulling = false;
      refreshing = true;
      pill.style.opacity = "1";
      pill.style.transform = "translate(-50%,8px)";
      pill.textContent = "Refreshing…";
      window.location.reload();
      setTimeout(() => { refreshing = false; }, PULL_RESET_MS);
    }, { passive: true });
  })();

  let projects = loadProjects();

  function targetLabel(t) {
    return t && String(t.provider || "").trim() && String(t.provider).toLowerCase() !== "auto" ? [t.provider, t.model, t.effort].join(" · ") : "Auto";
  }

  function projectProviderLabel(p, resolved) {
    const ids = p.providers?.length ? p.providers : p.assigned_providers;
    const label = ids?.length ? ids.join(", ") : p.target ? targetLabel(p.target) : p.default_provider || "Auto";
    return label.toLowerCase() === "auto" ? (resolved ? "Auto → " + resolved : "Auto") : label;
  }

  const resolvedProjects = new Map();
  function projectRecord(raw) {
    const { designDoc, milestones, ...p } = raw;
    delete p.pendingSync;
    if (p.orchestrator_thread_id) p.mainThreadId = p.orchestrator_thread_id;
    if (!p.id || (window.location?.protocol?.startsWith("http") && !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(p.id))) {
      if (p.id) p.legacyId = p.id;
      p.id = "proj-" + crypto.randomUUID();
    }
    p.name ||= "New Project";
    p.matchTerms ||= [p.name, p.workspace].filter(Boolean).map(v => v.toLowerCase());
    p.status ||= "active";
    p.priority ??= 3;
    p.pinnedProject ??= true;
    p.pinnedOverview ??= false;
    p.goal ||= "";
    p.workspace ||= "";
    p.repoTag ||= p.workspace;
    p.timeline = [...(p.timeline || []), ...(milestones || [])];
    p.docs ??= [];
    p.queue ??= [];
    p.rules ??= [];
    p.prompts ??= [];
    p.threads ??= [];
    const parts = String(p.orchestrator || "").split(" · ");
    if (!("target" in p)) p.target = parts[1] ? { provider: parts[0], model: parts[1], effort: parts[2] || "Auto" } : null;
    p.orchestrator = projectProviderLabel(p);
    p.designText ??= [p.goal, ...(designDoc || []).map(pair => pair.q + "\nAnswer: " + pair.a)].join("\n\n");
    if (!p.revision && !p.docs.some(d => d.id === "design-" + p.id)) {
      p.docs.unshift({ id: "design-" + p.id, title: "Design Doc", ref: p.designText });
    }
    return p;
  }

  const cachedProjects = projects;
  projects = cachedProjects.map(projectRecord);
  let activeProjectId = null;
  let activeFilter = "all";
  let activeSort = "pinned_prio";
  let activeDetailSection = "all";

  const connected = isConnected();
  let pending = Promise.resolve();
  let roots = [];
  const dirty = new Set(cachedProjects.filter(p => p.pendingSync).map(p => p.id));
  const snapshots = new Map(projects.map(p => [p.id, JSON.stringify(p)]));
  function cacheProjects() {
    if (isDemoMode()) return;
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(projects.map(p => dirty.has(p.id) ? { ...p, pendingSync: true } : p)));
    } catch (_) {}
    window.dispatchEvent(new Event("fw:projects-updated"));
  }

  async function requestProject(method, id, data) {
    if (isDemoMode()) throw new Error("Read-only demo");
    const resp = await fetch("/v1/projects" + (id ? "/" + encodeURIComponent(id) : ""), {
      method, credentials: "same-origin", cache: "no-store",
      headers: { "Content-Type": "application/json" }, body: JSON.stringify(data)
    });
    if (resp.status === 409) {
      const conflict = new Error("Project changed on another device. Your pending edits are kept on this device.");
      conflict.conflict = true;
      throw conflict;
    }
    if (!resp.ok) throw new Error("Project sync failed (" + resp.status + ")");
    return resp.json();
  }

  function serialize(job) {
    const result = pending.then(job);
    pending = result.catch(err => window.showToast?.(err.message));
    return result;
  }

  async function persist(p) {
    if (isDemoMode()) return p;
    const epoch = demoEpoch();
    const { id, revision, mainThreadId, orchestrator_thread_id, ragProjectId, ...data } = p;
    const before = JSON.stringify(p);
    const { project } = revision
      ? await requestProject("PATCH", id, { ...data, expectedRevision: revision })
      : await requestProject("POST", "", { id, ...data });
    if (isDemoMode() || epoch !== demoEpoch()) return p;
    if (JSON.stringify(p) === before) dirty.delete(id);
    Object.assign(p, { revision: project.revision, orchestrator_thread_id: project.orchestrator_thread_id,
      mainThreadId: project.orchestrator_thread_id || project.mainThreadId, ragProjectId: project.ragProjectId });
    snapshots.set(id, JSON.stringify(p));
    cacheProjects();
    return p;
  }

  function saveProjects() {
    if (isDemoMode()) return;
    for (const p of isConnected() ? projects : []) {
      const value = JSON.stringify(p);
      if (snapshots.get(p.id) === value) continue;
      snapshots.set(p.id, value);
      dirty.add(p.id);
      serialize(async () => {
        if (!dirty.has(p.id)) return;
        try { await persist(p); }
        catch (err) {
          if (!err.conflict) throw err;
          syncProjects();
        }
      });
    }
    cacheProjects();
  }

  function populateRoots() {
    for (const id of ["fwNewProjWorkspace", "orchProjectWorkspace"]) {
      const select = byId(id);
      if (!select) continue;
      const current = select.value;
      select.replaceChildren();
      for (const name of ["", ...roots]) {
        const option = document.createElement("option");
        option.value = name;
        option.textContent = name || "No workspace";
        select.append(option);
      }
      select.value = roots.includes(current) ? current : "";
    }
  }

  let projectSync = null;
  let projectCounts = {};

  function projectMatchKeys(p) {
    const exact = new Set();
    const terms = new Set();
    const addSlug = (raw) => {
      const clean = String(raw || "").trim().toLowerCase();
      if (clean.length < 2) return;
      exact.add(clean);
      const slashLeaf = clean.split(/[\\/]/).pop()?.trim();
      if (slashLeaf && slashLeaf.length >= 2) exact.add(slashLeaf);
    };
    addSlug(p.id);
    addSlug(p.workspace);
    if (p.repoTag) {
      for (const part of String(p.repoTag).split(/[·|,;]/)) {
        const clean = part.trim();
        if (!clean || /^(workspace|active threads)$/i.test(clean)) continue;
        addSlug(clean);
      }
    }
    if (Array.isArray(p.matchTerms)) {
      for (const t of p.matchTerms) {
        addSlug(t);
        const low = String(t || "").trim().toLowerCase();
        if (low.length >= 3) terms.add(low);
      }
    }
    if (p.name) {
      const low = String(p.name).trim().toLowerCase();
      if (low.length >= 3) terms.add(low);
      for (const part of String(p.name).split(/[\/·|()]/)) {
        const clean = part.trim().toLowerCase();
        if (clean.length >= 3) {
          terms.add(clean);
          exact.add(clean);
        }
      }
    }
    return { exact, terms };
  }

  function matchLiveRowToProject(row, allProjects) {
    if (!row || typeof row !== "object") return null;
    const pid = String(row.project_id || "").trim();
    if (pid) {
      const byId = allProjects.find((proj) => proj.id === pid);
      if (byId) return byId.id;
      return null;
    }
    const rowId = String(row.thread_id || row.id || "").trim();
    if (rowId) {
      const byMain = allProjects.find((proj) => proj.mainThreadId === rowId || proj.orchestrator_thread_id === rowId);
      if (byMain) return byMain.id;
    }
    const repoRaw = String(row.repo || row.tag || row.project || row.workspace || "").trim().toLowerCase();
    const repoLeaf = repoRaw.split(/[\\/]/).pop()?.trim() || "";
    const cwdRaw = String(row.cwd || row.worktree_path || row.worktree || "").trim().toLowerCase();
    const cwdSegs = new Set(cwdRaw.split(/[\\/]/).map((s) => s.trim()).filter((s) => s.length >= 2));
    const titleRaw = String(row.title || row.name || row.headRefName || "").trim().toLowerCase();

    const keysByProj = allProjects.map((proj) => ({ id: proj.id, ...projectMatchKeys(proj) }));
    if (repoRaw) {
      const hits = keysByProj.filter((k) => k.exact.has(repoRaw) || (repoLeaf && k.exact.has(repoLeaf)));
      if (hits.length === 1) return hits[0].id;
    }
    if (cwdSegs.size) {
      const hits = keysByProj.filter((k) => [...k.exact].some((key) => cwdSegs.has(key)));
      if (hits.length === 1) return hits[0].id;
    }
    if (titleRaw) {
      const hits = keysByProj.filter((k) => [...k.terms].some((term) => term.length >= 3 && titleRaw.includes(term)));
      if (hits.length === 1) return hits[0].id;
    }
    return null;
  }

  function projectThreadKey(item) {
    return String(item?.thread_id || "").trim() || String(item?.id || "").trim();
  }

