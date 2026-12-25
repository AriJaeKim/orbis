(() => {
  "use strict";
  const page = document.getElementById("orchPage");
  const topActions = page && page.querySelector(".orch-top-actions");
  if (!page || !topActions || document.getElementById("orchToggleFilesBtn")) return;

  const isDemoMode = () => Boolean(window.fwDemoActive?.() || window.FW_DEMO);

  // 1. Add Files & Git/PRs toggle buttons in Main Chat header
  const filesBtn = document.createElement("button");
  filesBtn.type = "button";
  filesBtn.id = "orchToggleFilesBtn";
  filesBtn.className = "mini-btn orch-t3-toggle";
  filesBtn.setAttribute("aria-pressed", "false");
  filesBtn.textContent = "Files";
  filesBtn.title = "Toggle Workspace File Explorer";

  const gitBtn = document.createElement("button");
  gitBtn.type = "button";
  gitBtn.id = "orchToggleGitBtn";
  gitBtn.className = "mini-btn orch-t3-toggle";
  gitBtn.setAttribute("aria-pressed", "false");
  gitBtn.textContent = "Git / PRs";
  gitBtn.title = "Toggle PRs, Branches & Worktrees";

  const expandBtn = document.getElementById("orchExpand");
  if (expandBtn) {
    expandBtn.before(filesBtn, gitBtn);
  } else {
    topActions.prepend(filesBtn, gitBtn);
  }

  // Helper: insert @file ref into Main Chat composer
  function insertAtFileRef(rootName, relPath) {
    const inp = document.getElementById("orchDraft") || document.getElementById("composerTextarea");
    if (!inp) return;
    const ref = "@" + (rootName ? rootName + "/" : "") + relPath + " ";
    const cur = inp.value || "";
    inp.value = cur + (cur && !cur.endsWith(" ") ? " " : "") + ref;
    inp.dispatchEvent(new Event("input", { bubbles: true }));
    if (typeof window.__fwCloseRightDrawer === "function") window.__fwCloseRightDrawer();
    inp.focus();
    if (typeof window.showToast === "function") window.showToast("Inserted " + ref.trim());
  }

  // 2. File Explorer Drawer
  const filesDrawer = document.createElement("aside");
  filesDrawer.id = "orchFilesDrawer";
  filesDrawer.className = "orch-t3-drawer";
  filesDrawer.setAttribute("aria-label", "Workspace File Explorer");
  filesDrawer.hidden = true;

  const fHead = document.createElement("div");
  fHead.className = "orch-t3-head";
  const fTitle = document.createElement("span");
  fTitle.className = "orch-t3-title";
  fTitle.textContent = "File Explorer";
  const fClose = document.createElement("button");
  fClose.type = "button";
  fClose.className = "orch-t3-close";
  fClose.textContent = "×";
  fClose.setAttribute("aria-label", "Close File Explorer");
  fHead.append(fTitle, fClose);

  const fBar = document.createElement("div");
  fBar.className = "orch-t3-toolbar";
  const fRootSel = document.createElement("select");
  fRootSel.className = "orch-t3-select";
  fRootSel.id = "orchFilesRoot";
  fRootSel.setAttribute("aria-label", "Workspace repository");
  const fUpBtn = document.createElement("button");
  fUpBtn.type = "button";
  fUpBtn.className = "orch-t3-btn";
  fUpBtn.textContent = "..";
  fUpBtn.title = "Parent folder";
  fBar.append(fRootSel, fUpBtn);

  const fCrumb = document.createElement("div");
  fCrumb.className = "orch-t3-crumb";
  fCrumb.textContent = "/";

  const fList = document.createElement("div");
  fList.className = "orch-t3-body";
  fList.id = "orchFilesList";

  const fPrev = document.createElement("div");
  fPrev.className = "orch-t3-preview";
  fPrev.hidden = true;
  const fPrevHead = document.createElement("div");
  fPrevHead.className = "orch-t3-preview-head";
  const fPrevPath = document.createElement("span");
  fPrevPath.className = "orch-t3-preview-path";
  const fPrevInsert = document.createElement("button");
  fPrevInsert.type = "button";
  fPrevInsert.className = "orch-t3-at-btn";
  fPrevInsert.textContent = "+ @file";
  fPrevHead.append(fPrevPath, fPrevInsert);
  const fCode = document.createElement("pre");
  fCode.className = "orch-t3-code";
  fPrev.append(fPrevHead, fCode);

  filesDrawer.append(fHead, fBar, fCrumb, fList, fPrev);
  page.appendChild(filesDrawer);

  let curRoot = "";
  let curPath = "";
  let previewTarget = { root: "", path: "" };

  fPrevInsert.addEventListener("click", () => {
    if (previewTarget.path) insertAtFileRef(previewTarget.root, previewTarget.path);
  });

  let treeRequest = 0, treeVersion, gitRequest = 0, gitVersion, gitRoot;
  async function loadTree(root, relPath) {
    const request = ++treeRequest;
    if (root !== curRoot || relPath !== curPath) {
      previewTarget = { root: "", path: "" };
      fPrev.hidden = true;
    }
    if (!treeVersion || root !== curRoot || relPath !== curPath) {
      treeVersion = null;
      fList.textContent = "Loading workspace tree…";
    }
    let data;
    if (isDemoMode()) {
      data = {
        ok: true,
        root: root || "fleet-watch-demo",
        roots: ["fleet-watch-demo"],
        path: relPath || "",
        entries: [
          { name: "src", path: "src", type: "dir" },
          { name: "README.md", path: "README.md", type: "file", size: 2480 },
          { name: "Cargo.toml", path: "Cargo.toml", type: "file", size: 612 },
          { name: "tools/verify.py", path: "tools/verify.py", type: "file", size: 4120 }
        ]
      };
    } else {
      try {
        const q = "?root=" + encodeURIComponent(root || "") + "&path=" + encodeURIComponent(relPath || "");
        data = (await fwPanelRead("/v1/workspace/tree" + q)).data;
      } catch (_) {
        data = { ok: false, error: "workspace_unavailable" };
      }
    }
    if (request !== treeRequest) return;
    if (!data) data = { ok: false };
    const version = data.ok && JSON.stringify([data.root, data.path, data.roots, data.entries]);
    if (version && treeVersion === version) return;
    treeVersion = version;
    fList.textContent = "";
    if (Array.isArray(data.roots) && data.roots.length) {
      fRootSel.textContent = "";
      data.roots.forEach((rn) => {
        const opt = document.createElement("option");
        opt.value = rn;
        opt.textContent = rn;
        fRootSel.appendChild(opt);
      });
    }
    if (!data.ok) {
      const err = document.createElement("div");
      err.className = "orch-t3-meta";
      const errObj = data && data.error;
      const errMsg = (errObj && typeof errObj === "object") ? String(errObj.message || errObj.code || "unavailable") : String(errObj || "error");
      err.textContent = "Blocked or unavailable: " + errMsg;
      fList.appendChild(err);
      return;
    }
    curRoot = data.root || "";
    curPath = data.path || "";
    if (curRoot) fRootSel.value = curRoot;
    fCrumb.textContent = curRoot + "/" + curPath;
    fUpBtn.disabled = !curPath;
    const entries = Array.isArray(data.entries) ? data.entries : [];
    if (!entries.length) {
      const empty = document.createElement("div");
      empty.className = "orch-t3-meta";
      empty.textContent = "Empty directory.";
      fList.appendChild(empty);
      return;
    }
    entries.forEach((entry) => {
      const row = document.createElement("div");
      row.className = "orch-t3-row";
      row.setAttribute("role", "button");
      row.tabIndex = 0;
      const main = document.createElement("div");
      main.className = "orch-t3-row-main";
      const icon = document.createElement("span");
      icon.textContent = entry.type === "dir" ? "▸" : "·";
      icon.style.color = entry.type === "dir" ? "var(--accent, #38bdf8)" : "var(--ink-3, #94a3b8)";
      const name = document.createElement("span");
      name.className = "orch-t3-row-name";
      name.textContent = entry.name + (entry.type === "dir" ? "/" : "");
      main.append(icon, name);
      row.appendChild(main);
      if (entry.type === "file") {
        const atBtn = document.createElement("button");
        atBtn.type = "button";
        atBtn.className = "orch-t3-at-btn";
        atBtn.textContent = "@";
        atBtn.title = "Insert @" + curRoot + "/" + entry.path + " into chat";
        atBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          insertAtFileRef(curRoot, entry.path);
        });
        row.appendChild(atBtn);
      }
      const activate = () => {
        if (entry.type === "dir") loadTree(curRoot, entry.path);
        else loadFilePreview(curRoot, entry.path);
      };
      row.addEventListener("click", activate);
      row.addEventListener("keydown", (e) => { if (e.target === row && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); activate(); } });
      fList.appendChild(row);
    });
  }

  async function loadFilePreview(root, relPath) {
    const target = previewTarget = { root, path: relPath };
    fPrev.hidden = false;
    fPrevPath.textContent = relPath;
    fCode.textContent = "Loading…";
    if (isDemoMode()) {
      fCode.textContent = "# Demo preview for " + relPath + "\n# Read-only workspace viewer (<= 64 KiB)\n";
      return;
    }
    try {
      const r = await window.fwFetchWorkspaceFile(relPath, root);
      const d = await r.json();
      if (previewTarget !== target) return;
      if (!d.ok) {
        fCode.textContent = "Cannot preview: " + String(d.error || "blocked");
      } else if (d.binary) {
        fCode.textContent = "[Binary file · " + (d.size_bytes || 0) + " bytes]";
      } else {
        fCode.textContent = d.content + (d.truncated ? "\n\n… [truncated at 64 KiB]" : "");
      }
    } catch (_) {
      if (previewTarget === target) fCode.textContent = "Failed to load file preview.";
    }
  }

  fRootSel.addEventListener("change", () => { fPrev.hidden = true; loadTree(fRootSel.value, ""); });
  fUpBtn.addEventListener("click", () => {
    if (!curPath) return;
    const parts = curPath.split("/").filter(Boolean);
    parts.pop();
    loadTree(curRoot, parts.join("/"));
  });

  // 3. PRs / Branches / Worktrees Drawer
  const gitDrawer = document.createElement("aside");
  gitDrawer.id = "orchGitDrawer";
  gitDrawer.className = "orch-t3-drawer";
  gitDrawer.setAttribute("aria-label", "PRs, Branches, and Worktrees");
  gitDrawer.hidden = true;

  const gHead = document.createElement("div");
  gHead.className = "orch-t3-head";
  const gTitle = document.createElement("span");
  gTitle.className = "orch-t3-title";
  gTitle.textContent = "PRs · Branches · Worktrees";
  const gClose = document.createElement("button");
  gClose.type = "button";
  gClose.className = "orch-t3-close";
  gClose.textContent = "×";
  gClose.setAttribute("aria-label", "Close Git Drawer");
  gHead.append(gTitle, gClose);

  const gBody = document.createElement("div");
  gBody.className = "orch-t3-body";
  gBody.id = "orchGitBody";
  gitDrawer.append(gHead, gBody);
  page.appendChild(gitDrawer);

  async function loadGitPanel() {
    const request = ++gitRequest, root = curRoot;
    if (!gitVersion || gitRoot !== root) {
      gitVersion = null;
      gBody.textContent = "Loading live repo, PRs & worktrees…";
    }
    let gitInfo = { ok: false, root: null, branch: null, dirty: null, ahead: null, behind: null };
    let liveSnap = null;
    try { liveSnap = (typeof liveData !== "undefined" && liveData) ? liveData : null; } catch (_) {}
    if (!isDemoMode()) {
      const [gr, lr] = await Promise.allSettled([
        fwPanelRead("/v1/workspace/git?root=" + encodeURIComponent(root || "")),
        liveSnap ? { data: liveSnap } : fwPanelRead("/v1/live")
      ]);
      if (request !== gitRequest) return;
      if (curRoot !== root) return loadGitPanel();
      if (gr.value?.data?.ok === true) gitInfo = gr.value.data;
      liveSnap = lr.value?.data || {};
    } else {
      gitInfo = { ok: true, root: "fleet-watch-demo", branch: "main", dirty: 0, ahead: 0, behind: 0 };
      liveSnap = window.fwDemoSnapshot || {};
    }
    const items = (value) => Array.isArray(value) ? value : (Array.isArray(value?.items) ? value.items : null);
    const prs = liveSnap.open_prs?.ok === false ? null : items(liveSnap.open_prs);
    const wtRaw = liveSnap.worktrees, wtArr = items(wtRaw);
    const wtPartial = wtRaw?.ok === false && Boolean(wtArr?.length);
    const wts = wtRaw?.ok === false && !wtArr?.length ? null : wtArr;
    const wtTotal = wts ? (typeof wtRaw?.total_count === "number" && Number.isFinite(wtRaw.total_count) ? wtRaw.total_count : wts.length) : null;
    const gq = liveSnap.gate_queue || {};
    const version = JSON.stringify([gitInfo, gq.running, gq.queued, prs?.slice(0, 15), prs?.length,
      wts?.slice(0, 12), wts?.length, wtTotal, wtPartial]);
    if (gitVersion === version && gitRoot === root) return;
    gitRoot = root;
    gitVersion = version;
    gBody.textContent = "";
    // Current Branch
    const secB = document.createElement("div");
    secB.className = "orch-t3-section";
    secB.textContent = "Current Branch";
    gBody.appendChild(secB);
    const bCard = document.createElement("div");
    bCard.className = "orch-t3-card";
    const bTop = document.createElement("div");
    bTop.className = "orch-t3-card-top";
    const bName = document.createElement("span");
    bName.className = "orch-t3-card-title";
    bName.textContent = gitInfo.ok ? (gitInfo.root || "?") + " · " + (gitInfo.branch || "?") : "Unavailable";
    const bPill = document.createElement("span");
    const dirty = typeof gitInfo.dirty === "number" ? gitInfo.dirty : null;
    bPill.className = "orch-t3-pill " + (dirty === 0 ? "is-ok" : "is-warn");
    bPill.textContent = dirty === null ? "UNKNOWN" : (dirty === 0 ? "CLEAN" : dirty + " DIRTY");
    bTop.append(bName, bPill);
    const bMeta = document.createElement("div");
    bMeta.className = "orch-t3-meta";
    bMeta.textContent = "Ahead " + (gitInfo.ahead ?? "?") + " · Behind " + (gitInfo.behind ?? "?");
    bCard.append(bTop, bMeta);
    gBody.appendChild(bCard);
    // Open PRs
    const runningSet = new Set((Array.isArray(gq.running) ? gq.running : []).map((x) => Number(x.pr)));
    const queuedSet = new Set((Array.isArray(gq.queued) ? gq.queued : []).map((x) => Number(x.pr)));
    const secP = document.createElement("div");
    secP.className = "orch-t3-section";
    secP.textContent = "Open PRs (" + (prs?.length ?? "?") + ")";
    gBody.appendChild(secP);
    if (!prs?.length) {
      const empty = document.createElement("div");
      empty.className = "orch-t3-meta";
      empty.textContent = prs ? "No open pull requests." : "Pull request status unavailable.";
      gBody.appendChild(empty);
    } else {
      prs.slice(0, 15).forEach((pr) => {
        const num = Number(pr.number || pr.pr || 0);
        const card = document.createElement("div");
        card.className = "orch-t3-card";
        const top = document.createElement("div");
        top.className = "orch-t3-card-top";
        const t = document.createElement("span");
        t.className = "orch-t3-card-title";
        t.textContent = "#" + (num || "?") + " " + (pr.title || "PR");
        const pill = document.createElement("span");
        if (runningSet.has(num)) { pill.className = "orch-t3-pill is-acc"; pill.textContent = "CORE RUN"; }
        else if (queuedSet.has(num)) { pill.className = "orch-t3-pill is-warn"; pill.textContent = "CORE QUEUED"; }
        else if (pr.isDraft || pr.draft) { pill.className = "orch-t3-pill"; pill.textContent = "DRAFT"; }
        else { pill.className = "orch-t3-pill is-ok"; pill.textContent = "OPEN"; }
        top.append(t, pill);
        const meta = document.createElement("div");
        meta.className = "orch-t3-meta";
        const sha = String(pr.headRefOid || pr.head_sha || pr.head_short || "").slice(0, 7);
        meta.textContent = (pr.headRefName || pr.branch || "branch") + (sha ? " · " + sha : "");
        card.append(top, meta);
        gBody.appendChild(card);
      });
    }
    // Active Worktrees
    const secW = document.createElement("div");
    secW.className = "orch-t3-section";
    secW.textContent = "Active Worktrees (" + (wtTotal == null ? "?" : (wtPartial ? wtTotal + "+ · partial" : wtTotal)) + ")";
    gBody.appendChild(secW);
    if (!wts?.length) {
      const empty = document.createElement("div");
      empty.className = "orch-t3-meta";
      empty.textContent = wts ? "No active worktrees." : "Worktree status unavailable.";
      gBody.appendChild(empty);
    } else {
      if (wtPartial) {
        const warn = document.createElement("div");
        warn.className = "orch-t3-meta";
        warn.textContent = "Warning: partial worktree scan — some roots could not be scanned.";
        gBody.appendChild(warn);
      }
      wts.slice(0, 12).forEach((wt) => {
        const card = document.createElement("div");
        card.className = "orch-t3-card";
        const top = document.createElement("div");
        top.className = "orch-t3-card-top";
        const t = document.createElement("span");
        t.className = "orch-t3-card-title";
        t.textContent = wt.name || wt.branch || "worktree";
        const pill = document.createElement("span");
        pill.className = "orch-t3-pill is-acc";
        pill.textContent = String(wt.status || "ACTIVE").toUpperCase();
        top.append(t, pill);
        const meta = document.createElement("div");
        meta.className = "orch-t3-meta";
        meta.textContent = wt.branch || [wt.repo, wt.path].filter(Boolean).join(" · ") || wt.head || "worktree";
        card.append(top, meta);
        gBody.appendChild(card);
      });
    }
  }

  // Mount Files & Git panels inside the unified right drawer when present
  const rightFilesSlot = document.getElementById("fwRightPaneFiles");
  const rightGitSlot = document.getElementById("fwRightPaneGit");
  if (rightFilesSlot) {
    filesDrawer.hidden = false;
    filesDrawer.classList.add("is-in-right-drawer");
    rightFilesSlot.appendChild(filesDrawer);
  }
  if (rightGitSlot) {
    gitDrawer.hidden = false;
    gitDrawer.classList.add("is-in-right-drawer");
    rightGitSlot.appendChild(gitDrawer);
  }
  window.__fwLoadRightFiles = () => loadTree(curRoot, curPath);
  window.__fwLoadRightGit = () => loadGitPanel();

  function setDrawer(which) {
    if (rightFilesSlot && rightGitSlot && typeof window.__fwOpenRightDrawer === "function") {
      if (which === "files" || which === "git") {
        window.__fwOpenRightDrawer(which);
      } else if (typeof window.__fwCloseRightDrawer === "function") {
        window.__fwCloseRightDrawer();
      }
      return;
    }
    const showFiles = which === "files" && filesDrawer.hidden;
    const showGit = which === "git" && gitDrawer.hidden;
    filesDrawer.hidden = !showFiles;
    gitDrawer.hidden = !showGit;
    filesBtn.classList.toggle("is-active", showFiles);
    filesBtn.setAttribute("aria-pressed", String(showFiles));
    gitBtn.classList.toggle("is-active", showGit);
    gitBtn.setAttribute("aria-pressed", String(showGit));
    page.classList.toggle("has-side-drawer", showFiles || showGit);
    if (showFiles) loadTree(curRoot, curPath);
    if (showGit) loadGitPanel();
  }

  filesBtn.addEventListener("click", () => setDrawer("files"));
  gitBtn.addEventListener("click", () => setDrawer("git"));
  fClose.addEventListener("click", () => setDrawer(null));
  gClose.addEventListener("click", () => setDrawer(null));
})();
