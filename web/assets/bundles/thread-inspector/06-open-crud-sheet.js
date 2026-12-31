  function openCrudSheet(opts) {
    const titleEl = crudDlg.querySelector("#fwCrudTitle");
    const kindTag = crudDlg.querySelector("#fwCrudKindTag");
    const body = crudDlg.querySelector("#fwCrudBody");
    const store = loadCrudStore();
    const key = opts.kind + ":" + opts.id;
    const saved = (store.edits && store.edits[key]) || {};
    const curName = saved.name || opts.name || "";
    const curDesc = saved.desc || opts.desc || "";
    titleEl.textContent = opts.isNew ? ("Add " + opts.kind) : curName;
    kindTag.textContent = opts.builtin ? ("Built-in · " + opts.kind) : ("Custom · " + opts.kind);
    body.replaceChildren();

    const nameLbl = document.createElement("label");
    nameLbl.style.cssText = "display:flex;flex-direction:column;gap:4px;font:600 12px/1.2 var(--font-sans);color:var(--ink-2);";
    nameLbl.textContent = "Name";
    const nameIn = document.createElement("input");
    nameIn.type = "text";
    nameIn.value = curName;
    nameIn.placeholder = "Item name...";
    nameIn.style.cssText = "padding:9px 11px;border-radius:10px;border:1px solid var(--line-strong);background:var(--bg-card);color:var(--ink);font:500 13px/1.3 var(--font-sans);";
    nameLbl.appendChild(nameIn);

    const descLbl = document.createElement("label");
    descLbl.style.cssText = "display:flex;flex-direction:column;gap:4px;font:600 12px/1.2 var(--font-sans);color:var(--ink-2);margin-top:10px;";
    descLbl.textContent = "Details / Rule / Command";
    const descIn = document.createElement("textarea");
    descIn.rows = 3;
    descIn.value = curDesc;
    descIn.placeholder = "What this item does or involves...";
    descIn.style.cssText = "padding:9px 11px;border-radius:10px;border:1px solid var(--line-strong);background:var(--bg-card);color:var(--ink);font:400 12.5px/1.4 var(--font-mono);resize:vertical;";
    descLbl.appendChild(descIn);

    const foot = document.createElement("div");
    foot.style.cssText = "display:flex;gap:8px;margin-top:14px;align-items:center;justify-content:flex-end;";
    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button"; cancelBtn.className = "mini-btn"; cancelBtn.textContent = "Cancel";
    cancelBtn.addEventListener("click", () => crudDlg.close());
    const saveBtn = document.createElement("button");
    saveBtn.type = "button"; saveBtn.className = "keycap-btn is-accent"; saveBtn.textContent = "Save";
    saveBtn.addEventListener("click", () => {
      const nextName = nameIn.value.trim();
      const nextDesc = descIn.value.trim();
      if (!nextName) { nameIn.focus(); return; }
      const st = loadCrudStore();
      st.edits = st.edits || {};
      st.edits[key] = { name: nextName, desc: nextDesc };
      saveCrudStore(st);
      if (opts.onSave) opts.onSave(nextName, nextDesc);
      if (typeof showToast === "function") showToast("Saved " + opts.kind + ": " + nextName);
      crudDlg.close();
    });
    foot.append(cancelBtn, saveBtn);

    const dangerWrap = document.createElement("div");
    dangerWrap.style.cssText = "margin-top:16px;padding-top:12px;border-top:1px solid var(--line-subtle);display:flex;justify-content:center;";
    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.style.cssText = "background:none;border:none;color:var(--danger,#ef4444);font:600 12.5px/1.2 var(--font-sans);cursor:pointer;padding:6px 10px;";
    delBtn.textContent = opts.builtin ? "Remove / Hide from list" : ("Delete " + opts.kind);
    delBtn.addEventListener("click", () => {
      if (opts.destructive && !window.confirm("Remove destructive guardrail \"" + curName + "\"?")) return;
      const st = loadCrudStore();
      st.removed = st.removed || {};
      st.removed[key] = true;
      saveCrudStore(st);
      if (opts.onRemove) opts.onRemove();
      if (typeof showToast === "function") showToast("Removed " + opts.kind + ": " + curName + " (reset via Reset Layout)");
      crudDlg.close();
    });
    dangerWrap.appendChild(delBtn);

    body.append(nameLbl, descLbl, foot, dangerWrap);
    try { crudDlg.showModal(); } catch (_) { crudDlg.open = true; }
  }

  // Delegate tap-to-edit on Guardrails, Schedules, Skills, Services, Stores rows (ignoring clicks on switches/buttons)
  function inferCrudKind(el) {
    if (el.closest("#fleet-safety, #fleetSafetySimpleSection")) return "Guardrail";
    if (el.closest('[data-fleet-panel="schedules"], #fleetSchedulesPanel')) return "Schedule";
    if (el.closest('[data-fleet-panel="skills"], #fleetSkillsPanel')) return "Skill";
    if (el.closest('[data-fleet-panel="services"], #fleetServicesPanel')) return "Service";
    if (el.closest('[data-fleet-panel="rag"], #fleetRagPanel')) return "Store";
    return null;
  }
  document.addEventListener("click", (ev) => {
    if (ev.target.closest("button, input, select, textarea, a, label")) return;
    const row = ev.target.closest(
      "#fleet-safety .switch-row, #fleet-safety .pro-hook-row, #fleetSafetySimpleSection .switch-row, #tab-fleet .switch-row, #tab-fleet " +
        ".pro-hook-row, #tab-fleet .fw-infra-row, #tab-fleet .skill-card, #tab-fleet .store-row");
    if (!row) return;
    const kind = inferCrudKind(row);
    if (!kind) return;
    const nameEl = row.querySelector(".switch-label, .pro-hook-name, .skill-name, strong");
    const descEl = row.querySelector(".switch-sub, .pro-hook-involves, .skill-desc, .muted");
    const name = (nameEl && nameEl.textContent || "").trim();
    if (!name) return;
    const desc = (descEl && descEl.textContent || "").trim();
    const id = (row.dataset.crudId || name.toLowerCase().replace(/[^a-z0-9]+/g, "-").slice(0, 48));
    openCrudSheet({
      kind, id, name, desc, builtin: true,
      destructive: kind === "Guardrail" && /destructive|prod|delete|secret/i.test(name),
      onSave: (n, d) => { if (nameEl) nameEl.textContent = n; if (descEl && d) descEl.textContent = d; },
      onRemove: () => { row.style.display = "none"; }
    });
  });

  // Apply persisted edits/removals on load
  setTimeout(() => {
    const st = loadCrudStore();
    document.querySelectorAll("#fleet-safety .switch-row, #fleet-safety .pro-hook-row, #fleetSafetySimpleSection .switch-row, #tab-fleet .switch-row, #tab-fleet .pro-hook-row").forEach((row) => {
      const kind = inferCrudKind(row);
      const nameEl = row.querySelector(".switch-label, .pro-hook-name, strong");
      const descEl = row.querySelector(".switch-sub, .pro-hook-involves, .muted");
      if (!kind || !nameEl) return;
      const id = nameEl.textContent.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").slice(0, 48);
      const key = kind + ":" + id;
      if (st.removed && st.removed[key]) row.style.display = "none";
      if (st.edits && st.edits[key]) {
        if (st.edits[key].name) nameEl.textContent = st.edits[key].name;
        if (st.edits[key].desc && descEl) descEl.textContent = st.edits[key].desc;
      }
    });
  }, 600);

  // Swipe right to close Full-Page Chat (#orchPageOverlay) without interfering with vertical scroll
  const orchSwipeDlg = document.getElementById("orchPageOverlay");
  if (orchSwipeDlg && !orchSwipeDlg.dataset.swipeRightBound) {
    orchSwipeDlg.dataset.swipeRightBound = "1";
    let sx = 0, sy = 0, st = 0, lx = 0, hLock = false, vLock = false;
    orchSwipeDlg.addEventListener("touchstart", (e) => {
      if (!e.touches || e.touches.length !== 1) return;
      sx = lx = e.touches[0].clientX;
      sy = e.touches[0].clientY;
      st = performance.now();
      hLock = false;
      vLock = false;
    }, { passive: true });
    orchSwipeDlg.addEventListener("touchmove", (e) => {
      if (vLock || !e.touches || e.touches.length !== 1) return;
      const dx = e.touches[0].clientX - sx;
      const dy = e.touches[0].clientY - sy;
      lx = e.touches[0].clientX;
      if (!hLock) {
        if (Math.abs(dy) > 14 && Math.abs(dy) >= dx) { vLock = true; return; }
        if (dx > 18 && dx > Math.abs(dy) * 1.35) {
          hLock = true;
          orchSwipeDlg.style.transition = "none";
        }
      }
      if (hLock) {
        orchSwipeDlg.style.transform = dx > 0 ? ("translateX(" + Math.round(dx) + "px)") : "";
      }
    }, { passive: true });
    const endOrchSwipe = () => {
      if (!hLock) return;
      hLock = false;
      const dx = lx - sx;
      const dt = Math.max(1, performance.now() - st);
      const vx = dx / dt;
      if (dx > 85 || (dx > 40 && vx > 0.45)) {
        orchSwipeDlg.style.transition = "transform 160ms ease-out";
        orchSwipeDlg.style.transform = "translateX(100%)";
        setTimeout(() => {
          const backBtn = document.getElementById("orchPageBack");
          if (backBtn) backBtn.click();
          else try { orchSwipeDlg.close(); } catch (_) {}
          orchSwipeDlg.style.transition = "";
          orchSwipeDlg.style.transform = "";
        }, 155);
      } else {
        orchSwipeDlg.style.transition = "transform 180ms cubic-bezier(.22,1,.36,1)";
        orchSwipeDlg.style.transform = "";
        setTimeout(() => { orchSwipeDlg.style.transition = ""; }, 190);
      }
    };
    orchSwipeDlg.addEventListener("touchend", endOrchSwipe, { passive: true });
    orchSwipeDlg.addEventListener("touchcancel", endOrchSwipe, { passive: true });
  }

  function provMatchesKey(provStr, pid) {
    const s = String(provStr || "").toLowerCase();
    const p = String(pid || "").toLowerCase();
    if (p === "claude") return s.includes("claude") && !s.includes("bonsai");
    if (p === "codex") return s.includes("codex") || s.includes("openai") || s.includes("gpt");
    if (p === "gemini") return s.includes("gemini") || s.includes("antigravity");
    if (p === "bonsai") return s.includes("bonsai");
    if (p === "colab") return s.includes("colab");
    if (p === "ollama") return s.includes("ollama");
    return s.includes(p);
  }

  let providerSheetRequest = 0;
  async function openProviderUsageSheet(pid, displayName) {
    if (!puDlg || !puBody) return;
    if (puTitle) puTitle.textContent = (displayName || pid) + " — Activity & Controls";
    if (puLed) puLed.className = "led accent";
    puBody.replaceChildren();
    const loading = document.createElement("div");
    loading.className = "live-empty-note";
    loading.textContent = "Checking what " + (displayName || pid) + " is running…";
    puBody.appendChild(loading);
    if (!puDlg.open) puDlg.showModal();
    try {
      const request = ++providerSheetRequest;
      const [threads, toggles, projectList] = await Promise.allSettled([
        fwPanelRead("/v1/threads?limit=40"),
        fwPanelRead("/v1/toggles"),
        window.FW_PROJECTS_API.listLive()
      ]);
      if (request !== providerSheetRequest || !puDlg.open) return;
      const data = threads.value?.data;
      const pacing = toggles.value?.data?.provider_pacing;
      const provPacing = pacing?.[pid] || {};
      let alwaysActive = !!provPacing.always_active;

      puBody.replaceChildren();
      const matches = [];
      const seen = new Set();
      function collect(node) {
        if (!node) return;
        const id = node.thread_id || node.subagent_id || node.id;
        if (id && !seen.has(id) && (provMatchesKey(node.provider, pid) || provMatchesKey(node.model, pid))) {
          seen.add(id);
          matches.push({ ...node, thread_id: id });
        }
        (node.children || []).forEach(collect);
      }
      if (Array.isArray(data?.threads)) data.threads.forEach(collect);

      const running = matches.filter(m => classifySubStatus(m).bucket === "in_progress");
      const recent = matches.filter(m => classifySubStatus(m).bucket !== "in_progress").slice(0, 6);
      const projects = projectList.value || [];
      const activeProjects = projects.map(p => ({
        ...p, count: running.filter(t => t.thread_id === p.mainThreadId || t.parent_thread_id === p.mainThreadId ||
          (t.project_id && (t.project_id === p.id || t.project_id === p.ragProjectId))).length
      })).filter(p => p.count);
      if (puLed) puLed.className = "led " + (running.length ? "ok" : "muted");

      // 1. Dedicated Colab GPU Runtime view when long-pressing Colab (CLB)
      if (pid === "colab") {
        const clbLbl = document.createElement("div");
        clbLbl.className = "fw-ti-section-label";
        clbLbl.textContent = "Colab GPU Runtimes (A100 · H100 · G4 · L4 · T4)";
        puBody.appendChild(clbLbl);
        const profs = (window.__fwLastCoachLoop && window.__fwLastCoachLoop.colab_profiles) || {};
        const clbCard = document.createElement("div");
        clbCard.className = "fw-ti-node";
        clbCard.style.cssText = "display:flex;flex-direction:column;gap:8px;";
        const savedCapCu = window.__fwColabRuntime?.daily_cu_cap;
        [["a100", "NVIDIA A100 (40/80 GB)"], ["h100", "NVIDIA H100 (80 GB)"], ["g4", "NVIDIA G4 (RTX PRO)"], ["l4", "NVIDIA L4 (24 GB)"], ["t4", "NVIDIA T4 (16 GB)"]].forEach(([pk, pname]) => {
          const abl = profs[pk + "-abliterated"];
          const base = profs[pk];
          const isLive = (p) => p && (p.status === "ready" || p.status === "starting");
          const info = isLive(abl) ? abl : (isLive(base) ? base : (abl || base || {}));
          const row = document.createElement("div");
          row.style.cssText = "display:flex;align-items:center;justify-content:space-between;gap:8px;padding:6px 8px;border-radius:10px;" +
            "background:var(--bg-shell);border:1px solid var(--line-subtle);";
          const st = String(info.status || "unknown");
          const effCap = Number.isFinite(savedCapCu) && savedCapCu > 0 ? savedCapCu : "unknown";
          const detail = [
            info.model,
            info.gen_tok_s != null ? (info.gen_tok_s + " tok/s") : null,
            info.settled_cu != null ? (info.settled_cu + "/" + effCap + " CU") : null,
            info.reason
          ].filter(Boolean).join(" · ") || "No telemetry";
          const left = document.createElement("div");
          left.style.cssText = "min-width:0;flex:1;";
          const titleEl = document.createElement("div");
          titleEl.style.cssText = "font:600 12.5px/1.2 var(--font-sans);color:var(--ink);";
          titleEl.textContent = pname;
          const detailEl = document.createElement("div");
          detailEl.className = "mono";
          detailEl.style.cssText = "font-size:11px;color:var(--ink-3);margin-top:2px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;";
          detailEl.textContent = detail;
          left.append(titleEl, detailEl);
          const tag = document.createElement("span");
          tag.className = "tag mono" + (st === "ready" ? " ok" : (st === "starting" ? " accent" : ""));
          tag.textContent = st;
          row.append(left, tag);
          clbCard.appendChild(row);
        });
        puBody.appendChild(clbCard);
      }

      // 1b. Always Active on Something toggle (persisted to /v1/toggles)
      if (["claude", "codex", "gemini", "colab", "bonsai", "ollama"].includes(pid)) {
        const optCard = document.createElement("div");
        optCard.className = "fw-ti-node";
        const row = document.createElement("div");
        row.style.cssText = "display:flex;align-items:center;justify-content:space-between;gap:10px;";
        const left = document.createElement("div");
        const nm = document.createElement("div");
        nm.style.cssText = "font:600 13px/1.25 var(--font-sans);color:var(--ink);";
        nm.textContent = "Always active";
        const sub = document.createElement("div");
        sub.style.cssText = "font:400 11.5px/1.3 var(--font-sans);color:var(--ink-3);margin-top:2px;";
        sub.textContent = pacing ? "Start work now and refill idle slots as capacity allows." : "Provider settings unavailable.";
        left.append(nm, sub);
        const sw = document.createElement("button");
        sw.type = "button";
        sw.className = "hw-toggle";
        sw.setAttribute("role", "switch");
        sw.setAttribute("aria-checked", String(alwaysActive));
        sw.disabled = !pacing;
        sw.setAttribute("aria-label", "Always active for " + (displayName || pid));
        sw.addEventListener("click", async () => {
          if (sw.disabled) return;
          sw.disabled = true;
          const next = !alwaysActive;
          alwaysActive = next;
          sw.setAttribute("aria-checked", String(next));
          try {
            const r = await fetch("/v1/toggles", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ provider_pacing: { [pid]: { always_active: next } } })
            });
            const j = await r.json().catch(() => ({}));
            if (r.ok && j.ok && j.provider_pacing?.[pid]?.always_active === next) {
              if (next) {
                window.showToast?.((displayName || pid) + " · Always Active saved");
                const started = await fetch("/v1/prompt", {
                  method: "POST",
                  headers: { "Content-Type": "application/json" },
                  body: JSON.stringify({
                    prompt: "Always Active on Something was just enabled for " + (displayName || pid) + " (" + pid +
                      "). Auto-choose the highest-priority active project for this provider and assign real work now.",
                    provider: pid
                  })
                }).then(async response => response.ok && (await response.json())?.ok === true).catch(() => false);
                if (!started) window.showToast?.("Always Active saved. Project start unconfirmed. Check before retrying.");
              } else if (typeof showToast === "function") {
                showToast((displayName || pid) + ": Always Active OFF (saved)");
              }
            } else {
              alwaysActive = !next;
              sw.setAttribute("aria-checked", String(alwaysActive));
              if (typeof showToast === "function") showToast("Could not save Always Active (" + (j.error || r.status) + ")");
            }
          } catch (_) {
            alwaysActive = !next;
            sw.setAttribute("aria-checked", String(alwaysActive));
            window.showToast?.("Could not save Always Active");
          } finally { sw.disabled = false; }
        });
        row.append(left, sw);
        optCard.appendChild(row);
        puBody.appendChild(optCard);
      }

      // Show the daily cap confirmed by the daemon.
      if (pid === "colab" || pid === "colab-t4") {
        const serverCu = window.__fwColabRuntime?.daily_cu_cap;
        let curCu = Number.isFinite(serverCu) ? serverCu : "";
        let savedTimer;
        const cuCard = document.createElement("div");
        cuCard.className = "fw-ti-node";
        cuCard.style.cssText = "display:flex;flex-direction:column;gap:8px;";
        const cuTop = document.createElement("div");
        cuTop.style.cssText = "display:flex;align-items:center;justify-content:space-between;gap:8px;";
        const cuLblWrap = document.createElement("div");
        const cuTitle = document.createElement("div");
        cuTitle.style.cssText = "font:600 13px/1.25 var(--font-sans);color:var(--ink);";
        cuTitle.textContent = "Colab CU / Day Limit";
        const cuSub = document.createElement("div");
        cuSub.style.cssText = "font:400 11.5px/1.3 var(--font-sans);color:var(--ink-3);margin-top:2px;";
        cuSub.textContent = "Daily Compute Unit budget (1–3000) before Colab pauses auto-work";
        cuLblWrap.append(cuTitle, cuSub);
        const cuInputWrap = document.createElement("div");
        cuInputWrap.style.cssText = "display:flex;align-items:center;gap:6px;flex:none;";
        const cuInput = document.createElement("input");
        cuInput.type = "number";
        cuInput.placeholder = "?";
        cuInput.inputMode = "numeric";
        cuInput.autocomplete = "off";
        cuInput.min = "1";
        cuInput.max = "3000";
        cuInput.step = "1";
        cuInput.value = String(curCu);
        cuInput.setAttribute("aria-label", "Colab CU per day limit");
        cuInput.style.cssText =
          "width:82px;padding:6px 8px;border-radius:9px;border:1px solid var(--line-strong);background:var(--bg-card);color:var(--ink);font:600 14px/" +
            "1.2 var(--font-mono);text-align:right;touch-action:manipulation;";
        ["touchstart", "pointerdown", "mousedown"].forEach((ev) => cuInput.addEventListener(ev, (e) => e.stopPropagation(), { passive: true }));
        const cuSaveBtn = document.createElement("button");
        cuSaveBtn.type = "button";
        cuSaveBtn.className = "mini-btn";
        cuSaveBtn.textContent = "Save";
        cuSaveBtn.style.touchAction = "manipulation";
        cuInputWrap.append(cuInput, cuSaveBtn);
        cuTop.append(cuLblWrap, cuInputWrap);
        const presetsRow = document.createElement("div");
        presetsRow.style.cssText = "display:flex;flex-wrap:wrap;gap:6px;";
        const setConfirmedCap = cap => {
          curCu = cap;
          cuInput.value = String(cap);
          presetsRow.querySelectorAll("button").forEach(b => b.classList.toggle("is-active", Number(b.dataset.cuVal) === cap));
        };
        let edits = 0;
        cuInput.addEventListener("input", () => { edits++; });
        const applyRefreshedCap = async request => {
          const generation = window.__fwColabStatusGen, edit = edits, value = cuInput.value;
          const status = await request;
          if (generation !== window.__fwColabStatusGen || edits !== edit || cuInput.value !== value) return;
          if (Number.isFinite(status?.daily_cu_cap)) setConfirmedCap(status.daily_cu_cap);
        };
        const saveCuCap = async (val) => {
          if (window.fwColabSettings.pending) return;
          const n = Number(val);
          if (!Number.isFinite(n) || n < 1 || n > 3000) {
            if (typeof showToast === "function") showToast("Enter a CU/day limit between 1 and 3000");
            return;
          }
          const submitted = Math.round(n);
          clearTimeout(savedTimer);
          cuInput.value = String(submitted);
          const controls = [cuInput, cuSaveBtn, ...presetsRow.querySelectorAll("button")];
          controls.forEach(control => { control.disabled = true; });
          cuSaveBtn.textContent = "Saving…";

          let savedOk = false;
          let errMsg = "";
          try {
            const { res: r, data: j } = await window.fwColabSettings.patch({ daily_cu_cap: submitted });
            if (r.ok && j?.daily_cu_cap === submitted) {
              savedOk = true;
              window.__fwColabRuntime = {...window.__fwColabRuntime, ...j};
              setConfirmedCap(submitted);
            } else {
              errMsg = window.__fwFormatColabErr?.(j, r.status) || String(r.status);
            }
          } catch (e) {
            errMsg = String(e && e.message || "network");
            // Join the status read started when the save guard released its lock.
            void applyRefreshedCap(window.__fwColabStatusPromise);
          } finally {
            controls.forEach(control => { control.disabled = false; });
          }
          cuSaveBtn.textContent = savedOk ? "Saved" : "Save";
          if (savedOk) {
            savedTimer = setTimeout(() => { cuSaveBtn.textContent = "Save"; }, 1800);
            if (typeof showToast === "function") showToast("Colab CU / day cap saved: " + submitted + " CU");
          } else {
            if (typeof showToast === "function") showToast("Failed to save CU/day cap (" + errMsg + ")");
          }
        };
        [25, 50, 100, 200, 500, 1000].forEach((preset) => {
          const pb = document.createElement("button");
          pb.type = "button";
          pb.className = "mini-btn" + (preset === curCu ? " is-active" : "");
          pb.dataset.cuVal = String(preset);
          pb.textContent = preset + " CU/day";
          pb.addEventListener("click", () => saveCuCap(preset));
          presetsRow.appendChild(pb);
        });
        cuSaveBtn.addEventListener("click", () => saveCuCap(cuInput.value));
        cuInput.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); saveCuCap(cuInput.value); } });
        cuCard.append(cuTop, presetsRow);
        puBody.appendChild(cuCard);
        const refreshCap = async () => {
          const pending = window.fwColabSettings.pending;
          if (pending) {
            const saved = await pending.catch(() => null);
            if (cuInput.value !== String(curCu)) return;
            if (saved?.res.ok && Number.isFinite(saved.data?.daily_cu_cap)) setConfirmedCap(saved.data.daily_cu_cap);
          }
          await applyRefreshedCap(window.__fwRefreshColabStatus?.(true));
        };
        void refreshCap();
      }

      // 2. Active Projects & Start Work launcher
      const projLbl = document.createElement("div");
      projLbl.className = "fw-ti-section-label";
      projLbl.textContent = "Projects";
      puBody.appendChild(projLbl);

      const projCard = document.createElement("div");
      projCard.className = "fw-ti-node";
      const pillsRow = document.createElement("div");
