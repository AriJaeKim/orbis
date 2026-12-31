  function wireCardEvents(container) {
    if (!container) return;
    wirePriorities(container);
    container.querySelectorAll("[data-pin-proj]").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        const p = projects.find((x) => x.id === btn.getAttribute("data-pin-proj"));
        if (!p) return;
        p.pinnedProject = !p.pinnedProject;
        saveProjects();
        renderAll();
      });
    });
    container.querySelectorAll("[data-pin-ov]").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        const p = projects.find((x) => x.id === btn.getAttribute("data-pin-ov"));
        if (!p) return;
        p.pinnedOverview = !p.pinnedOverview;
        saveProjects();
        renderAll();
      });
    });
    container.querySelectorAll("[data-archive-proj]").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        toggleProjectArchived(btn.getAttribute("data-archive-proj"));
      });
    });
    container.querySelectorAll("[data-open-proj]").forEach((card) => {
      const settings = card.querySelector("[data-project-reply-settings]");
      window.fwReplySettings.mountProject(settings, card.dataset.openProj);
      settings.addEventListener("click", event => event.stopPropagation());
      card.addEventListener("click", () => openProjectDetail(card.dataset.openProj));
    });
  }

  function renderHub() {
    const pinnedWrap = byId("fwProjectsPinnedWrap");
    const pinnedGrid = byId("fwProjectsPinnedGrid");
    const pinnedCount = byId("fwProjectsPinnedCount");
    const allGrid = byId("fwProjectsGrid");
    const allCount = byId("fwProjectsAllCount");
    const archivedFilterBtn = byId("fwProjFilterArchivedBtn");
    if (!allGrid) return;
    const archivedCount = projects.filter((p) => !!p.archived).length;
    if (archivedFilterBtn) {
      archivedFilterBtn.textContent = archivedCount > 0 ? ("Archived (" + archivedCount + ")") : "Archived";
    }
    let list = projects.slice();
    if (activeFilter === "archived") {
      list = list.filter((p) => !!p.archived);
    } else {
      list = list.filter((p) => !p.archived);
      if (activeFilter === "pinned") list = list.filter((p) => p.pinnedProject || p.pinnedOverview);
      else if (activeFilter === "active") list = list.filter((p) => p.status === "active");
      else if (activeFilter === "goal") list = list.filter((p) => p.status === "goal");
    }
    list.sort((a, b) => {
      if (activeSort === "name") return a.name.localeCompare(b.name);
      if (activeSort === "prio") return comparePriority(a, b);
      const pinDiff = (b.pinnedProject ? 1 : 0) - (a.pinnedProject ? 1 : 0);
      if (pinDiff !== 0) return pinDiff;
      return comparePriority(a, b);
    });
    const pinned = projects.filter((p) => !p.archived && p.pinnedProject).sort(comparePriority);
    if (pinnedWrap && pinnedGrid) {
      pinnedWrap.classList.toggle("fw-proj-hidden", !pinned.length || activeFilter === "goal" || activeFilter === "archived");
      if (pinnedCount) pinnedCount.textContent = pinned.length + " pinned";
      pinnedGrid.innerHTML = pinned.map(projectCardHtml).join("");
      wireCardEvents(pinnedGrid);
    }
    if (allCount) allCount.textContent = list.length + " shown";
    allGrid.innerHTML = list.length
      ? list.map(projectCardHtml).join("")
      : (activeFilter === "archived"
          ? '<div class="live-empty-note" style="grid-column:1/-1;">No archived projects.</div>'
          : '<div class="live-empty-note" style="grid-column:1/-1;">No projects match this filter. Click <strong>+ New Project</strong> to create one.</div>');
    wireCardEvents(allGrid);
  }

  const projOrbitState = {
    project: null,
    raf: 0,
    yaw: 0.35,
    pitch: 0.56,
    targetYaw: 0.35,
    targetPitch: 0.56,
    dragging: false,
    lastX: 0,
    lastY: 0,
    hoverId: null,
    visible: true,
    wired: false,
    projected: [],
    stars: Array.from({ length: 34 }, (_, idx) => ({
      x: ((idx * 73 + 19) % 100) / 100,
      y: ((idx * 41 + 11) % 100) / 100,
      r: 0.6 + (idx % 3) * 0.45,
      tw: idx * 0.9
    }))
  };

  function projStatusColor(kind, status) {
    if (kind === "core") return "#34d399";
    if (kind === "thread") {
      if (status === "working") return "#34d399";
      if (status === "waiting") return "#60a5fa";
      return "#94a3b8";
    }
    if (status === "done") return "#34d399";
    if (status === "in_progress") return "#f59e0b";
    if (status === "needs_review") return "#38bdf8";
    return "#a78bfa";
  }

  function hexToRgba(hex, alpha) {
    const clean = (hex || "#60a5fa").replace("#", "");
    const n = parseInt(clean.length === 3 ? clean.split("").map((c) => c + c).join("") : clean, 16);
    const r = (n >> 16) & 255;
    const g = (n >> 8) & 255;
    const b = n & 255;
    return `rgba(${r},${g},${b},${alpha})`;
  }

  function projectOrbit3D(x, y, z, yaw, pitch, cx, cy) {
    const cosY = Math.cos(yaw), sinY = Math.sin(yaw);
    const rx = x * cosY - z * sinY;
    const rz0 = x * sinY + z * cosY;
    const cosP = Math.cos(pitch), sinP = Math.sin(pitch);
    const ry = y * cosP - rz0 * sinP;
    const rz = y * sinP + rz0 * cosP;
    const fov = 460;
    const scale = fov / (fov + rz + 140);
    return { x: cx + rx * scale, y: cy + ry * scale, z: rz, scale };
  }

  function drawProjOrbitFrame(nowMs) {
    const canvas = byId("fwProjVisualizerCanvas");
    const stage = byId("fwProjOrbisStage");
    const p = projOrbitState.project;
    if (!canvas || !stage || !p) {
      projOrbitState.raf = 0;
      return;
    }
    const rect = stage.getBoundingClientRect();
    const w = Math.max(240, Math.round(rect.width || 420));
    const h = Math.max(180, Math.round(rect.height || 268));
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
      canvas.width = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
    }
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const reducedMotion = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    const t = reducedMotion ? 0 : (nowMs || 0) * 0.001;
    if (!projOrbitState.dragging && !reducedMotion) {
      projOrbitState.targetYaw += 0.0022;
    }
    projOrbitState.yaw += (projOrbitState.targetYaw - projOrbitState.yaw) * 0.1;
    projOrbitState.pitch += (projOrbitState.targetPitch - projOrbitState.pitch) * 0.1;
    const cs = getComputedStyle(document.documentElement);
    const inkColor = (cs.getPropertyValue("--ink") || "#e8eefc").trim();
    const isLight = document.documentElement.dataset.theme === "light" ||
      document.documentElement.getAttribute("data-theme") === "light" ||
      document.body.classList.contains("theme-light") ||
      (cs.getPropertyValue("--orb-bg-inset") || "").toLowerCase().includes("#f");
    ctx.save();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, w, h);
    const cx = w * 0.5;
    const cy = h * 0.52;
    const minDim = Math.min(w, h);
    const innerR = minDim * 0.34;
    const outerR = minDim * 0.54;
    // Subtle Orbis ambient starfield dust
    for (let i = 0; i < projOrbitState.stars.length; i += 1) {
      const s = projOrbitState.stars[i];
      const tw = 0.25 + 0.55 * (0.5 + 0.5 * Math.sin(t * 1.4 + s.tw));
      ctx.fillStyle = isLight ? `rgba(40,68,120,${(tw * 0.22).toFixed(3)})` : `rgba(196,220,255,${(tw * 0.36).toFixed(3)})`;
      ctx.beginPath();
      ctx.arc(s.x * w, s.y * h, s.r, 0, Math.PI * 2);
      ctx.fill();
    }
    // Draw tilted 3D orbital rings (matching Orbis multi-ring instrument aesthetic)
    const ringSpecs = [
      { r: innerR, color: isLight ? "rgba(37,99,235,0.28)" : "rgba(96,165,250,0.34)", dash: [] },
      { r: outerR, color: isLight ? "rgba(124,58,237,0.24)" : "rgba(167,139,250,0.28)", dash: [4, 5] }
    ];
    for (const ring of ringSpecs) {
      ctx.save();
      ctx.beginPath();
      const segs = 72;
      for (let i = 0; i <= segs; i += 1) {
        const a = (i / segs) * Math.PI * 2;
        const pt = projectOrbit3D(Math.cos(a) * ring.r, 0, Math.sin(a) * ring.r, projOrbitState.yaw, projOrbitState.pitch, cx, cy);
        if (i === 0) ctx.moveTo(pt.x, pt.y);
        else ctx.lineTo(pt.x, pt.y);
      }
      ctx.setLineDash(ring.dash);
      ctx.strokeStyle = ring.color;
      ctx.lineWidth = 1.25;
      ctx.stroke();
      ctx.restore();
    }
    const corePt = projectOrbit3D(0, 0, 0, projOrbitState.yaw, projOrbitState.pitch, cx, cy);
    const threads = (p.threads || []).slice(0, 10);
    const queue = p.queue || [];
    const nodes = [];

    nodes.push({
      id: "core",
      kind: "core",
      label: (p.orchestrator || "Automatic").slice(0, 14),
      fullTitle: p.orchestrator || "Automatic",
      status: p.name || "Core Orchestrator",
      color: projStatusColor("core", "working"),
      active: true,
      radius: 14.5,
      pt: corePt
    });

    threads.forEach((th, i) => {
      const ang = (i / Math.max(1, threads.length)) * Math.PI * 2 + t * 0.28;
      const bob = Math.sin(t * 1.5 + i * 1.3) * 4;
      const pt = projectOrbit3D(Math.cos(ang) * innerR, bob, Math.sin(ang) * innerR, projOrbitState.yaw, projOrbitState.pitch, cx, cy);
      nodes.push({
        id: "th:" + i,
        kind: "thread",
        label: (th.title || "Thread").slice(0, 15),
        fullTitle: th.title || "Thread",
        status: (th.status || "idle").toUpperCase(),
        color: projStatusColor("thread", th.status),
        active: th.status === "working",
        radius: th.status === "working" ? 7.8 : 6.4,
        pt
      });
    });
    queue.forEach((q, i) => {
      const ang = (i / Math.max(1, queue.length)) * Math.PI * 2 - t * 0.16 + 0.45;
      const bob = Math.cos(t * 1.2 + i * 1.1) * 5;
      const pt = projectOrbit3D(Math.cos(ang) * outerR, bob, Math.sin(ang) * outerR, projOrbitState.yaw, projOrbitState.pitch, cx, cy);
      nodes.push({
        id: "q:" + i,
        kind: "queue",
        label: (q.title || "Task").slice(0, 14),
        fullTitle: q.title || "Queue Task",
        status: (q.status || "queued").replace("_", " ").toUpperCase(),
        color: projStatusColor("queue", q.status),
        active: q.status === "in_progress",
        radius: q.status === "in_progress" ? 6.8 : 5.4,
        pt
      });
    });
    // Luminous curved orbital links + animated data packets (like Orbis)
    for (let i = 1; i < nodes.length; i += 1) {
      const n = nodes[i];
      const isHover = projOrbitState.hoverId === n.id;
      const mx = (corePt.x + n.pt.x) * 0.5;
      const my = (corePt.y + n.pt.y) * 0.5 - (n.kind === "thread" ? 12 : 18);
      const depthAlpha = Math.max(0.18, Math.min(0.75, 0.45 - n.pt.z / 420));
      ctx.beginPath();
      ctx.moveTo(corePt.x, corePt.y);
      ctx.quadraticCurveTo(mx, my, n.pt.x, n.pt.y);
      ctx.strokeStyle = hexToRgba(n.color, isHover ? 0.92 : (n.active ? depthAlpha + 0.18 : depthAlpha * 0.72));
      ctx.lineWidth = isHover ? 2.1 : (n.active ? 1.45 : 1.0);
      ctx.stroke();
      if (n.active || isHover) {
        const u = ((t * 0.55 + i * 0.27) % 1 + 1) % 1;
        const inv = 1 - u;
        const px = inv * inv * corePt.x + 2 * inv * u * mx + u * u * n.pt.x;
        const py = inv * inv * corePt.y + 2 * inv * u * my + u * u * n.pt.y;
        const pGrad = ctx.createRadialGradient(px, py, 0, px, py, 5.5);
        pGrad.addColorStop(0, "#ffffff");
        pGrad.addColorStop(0.45, hexToRgba(n.color, 0.9));
        pGrad.addColorStop(1, hexToRgba(n.color, 0));
        ctx.fillStyle = pGrad;
        ctx.beginPath();
        ctx.arc(px, py, 5.5, 0, Math.PI * 2);
        ctx.fill();
      }
    }
    // Depth-sort back-to-front so front orbs render cleanly above back orbs
    nodes.sort((a, b) => b.pt.z - a.pt.z);
    projOrbitState.projected = [];
    for (const n of nodes) {
      const r = Math.max(4, n.radius * n.pt.scale * 1.15);
      const isHover = projOrbitState.hoverId === n.id;
      const depthFade = Math.max(0.55, Math.min(1, 0.88 - n.pt.z / 520));
      projOrbitState.projected.push({ id: n.id, x: n.pt.x, y: n.pt.y, r: Math.max(12, r + 6), node: n });
      // Additive glow aura sprite
      const glowR = r * (n.kind === "core" ? 3.1 : isHover ? 3.0 : 2.35);
      const aura = ctx.createRadialGradient(n.pt.x, n.pt.y, r * 0.2, n.pt.x, n.pt.y, glowR);
      aura.addColorStop(0, hexToRgba(n.color, (n.kind === "core" ? 0.52 : 0.42) * depthFade));
      aura.addColorStop(0.5, hexToRgba(n.color, 0.16 * depthFade));
      aura.addColorStop(1, hexToRgba(n.color, 0));
      ctx.fillStyle = aura;
      ctx.beginPath();
      ctx.arc(n.pt.x, n.pt.y, glowR, 0, Math.PI * 2);
      ctx.fill();
      // Animated pulse corona ring on core & active/hovered nodes
      if (n.kind === "core" || n.active || isHover) {
        const pulse = (t * 0.9 + (n.kind === "core" ? 0 : 0.4)) % 1;
        const pr = r * (1.2 + pulse * 1.15);
        ctx.beginPath();
        ctx.arc(n.pt.x, n.pt.y, pr, 0, Math.PI * 2);
        ctx.strokeStyle = hexToRgba(n.color, (1 - pulse) * (isHover ? 0.85 : 0.55));
        ctx.lineWidth = isHover ? 1.6 : 1.1;
        ctx.stroke();
      }
      // 3D-shaded Orbis glass sphere with specular highlight
      const sphereGrad = ctx.createRadialGradient(
        n.pt.x - r * 0.34, n.pt.y - r * 0.34, r * 0.1,
        n.pt.x, n.pt.y, r
      );
      sphereGrad.addColorStop(0, "#ffffff");
      sphereGrad.addColorStop(0.28, n.color);
      sphereGrad.addColorStop(1, isLight ? hexToRgba(n.color, 0.85) : "rgba(8,14,26,0.92)");
      ctx.fillStyle = sphereGrad;
      ctx.beginPath();
      ctx.arc(n.pt.x, n.pt.y, r, 0, Math.PI * 2);
      ctx.fill();
      // Crisp glass rim
      ctx.strokeStyle = hexToRgba(n.color, isHover ? 1 : 0.82 * depthFade);
      ctx.lineWidth = n.kind === "core" ? 1.6 : (isHover ? 1.5 : 1.0);
      ctx.stroke();
      // Label for core, threads, or hovered node
      if (n.kind === "core" || n.kind === "thread" || isHover) {
        ctx.font = (n.kind === "core" ? "700 10.5px " : "500 9.5px ") + "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace";
        ctx.textAlign = "center";
        ctx.fillStyle = isLight ? "rgba(15,23,42,0.92)" : `rgba(232,238,252,${(0.92 * depthFade).toFixed(2)})`;
        ctx.fillText(n.label, n.pt.x, n.pt.y + r + 13);
      }
    }
    ctx.restore();
    const projTabPanel = canvas.closest ? canvas.closest(".tab-panel") : null;
    const projTabActive = !projTabPanel || projTabPanel.classList.contains("is-active");
    if (!reducedMotion && projOrbitState.visible && projTabActive && !document.hidden) {
      projOrbitState.raf = requestAnimationFrame(drawProjOrbitFrame);
    } else {
      projOrbitState.raf = 0;
    }
  }

  function wireProjOrbitInteractions() {
    if (projOrbitState.wired) return;
    const canvas = byId("fwProjVisualizerCanvas");
    const stage = byId("fwProjOrbisStage");
    const tooltip = byId("fwProjOrbisTooltip");
    if (!canvas || !stage) return;
    projOrbitState.wired = true;
    function hitTest(clientX, clientY) {
      const rect = canvas.getBoundingClientRect();
      const x = clientX - rect.left;
      const y = clientY - rect.top;
      for (let i = projOrbitState.projected.length - 1; i >= 0; i -= 1) {
        const item = projOrbitState.projected[i];
        const dx = x - item.x, dy = y - item.y;
        if (dx * dx + dy * dy <= item.r * item.r) return item;
      }
      return null;
    }
    function updateTooltip(hit) {
      if (!tooltip) return;
      if (!hit) {
        tooltip.classList.remove("is-visible");
        return;
      }
      const n = hit.node;
      tooltip.innerHTML = `<strong>${esc(n.fullTitle)}</strong><div class="fw-proj-orbis-tooltip-sub">${esc(n.kind.toUpperCase())} · ${esc(n.status)}</div>`;
      tooltip.style.left = Math.max(76, Math.min(stage.clientWidth - 76, hit.x)) + "px";
      tooltip.style.top = Math.max(46, hit.y - 8) + "px";
      tooltip.classList.add("is-visible");
    }
    canvas.addEventListener("pointerdown", (ev) => {
      projOrbitState.dragging = true;
      projOrbitState.lastX = ev.clientX;
      projOrbitState.lastY = ev.clientY;
      canvas.classList.add("is-dragging");
      try { canvas.setPointerCapture(ev.pointerId); } catch (_) {}
      const hit = hitTest(ev.clientX, ev.clientY);
      projOrbitState.hoverId = hit ? hit.id : null;
      updateTooltip(hit);
    });
    canvas.addEventListener("pointermove", (ev) => {
      if (projOrbitState.dragging) {
        const dx = ev.clientX - projOrbitState.lastX;
        const dy = ev.clientY - projOrbitState.lastY;
        projOrbitState.lastX = ev.clientX;
        projOrbitState.lastY = ev.clientY;
        projOrbitState.targetYaw += dx * 0.01;
        projOrbitState.targetPitch = Math.max(0.18, Math.min(1.22, projOrbitState.targetPitch + dy * 0.008));
        if (!projOrbitState.raf) projOrbitState.raf = requestAnimationFrame(drawProjOrbitFrame);
        return;
      }
      const hit = hitTest(ev.clientX, ev.clientY);
      projOrbitState.hoverId = hit ? hit.id : null;
      canvas.classList.toggle("is-hovering", !!hit);
      updateTooltip(hit);
    });
    const endDrag = () => {
      projOrbitState.dragging = false;
      canvas.classList.remove("is-dragging");
    };
    canvas.addEventListener("pointerup", endDrag);
    canvas.addEventListener("pointercancel", endDrag);
    canvas.addEventListener("pointerleave", () => {
      endDrag();
      projOrbitState.hoverId = null;
      canvas.classList.remove("is-hovering");
      updateTooltip(null);
    });
    const syncProjOrbitLoop = () => {
      const tabPanel = stage.closest ? stage.closest(".tab-panel") : null;
      const active = !document.hidden && projOrbitState.visible && (!tabPanel || tabPanel.classList.contains("is-active"));
      if (active) {
        if (!projOrbitState.raf && projOrbitState.project) {
          projOrbitState.raf = requestAnimationFrame(drawProjOrbitFrame);
        }
      } else if (projOrbitState.raf) {
        cancelAnimationFrame(projOrbitState.raf);
        projOrbitState.raf = 0;
      }
    };
    if (typeof IntersectionObserver !== "undefined") {
      const obs = new IntersectionObserver((entries) => {
        projOrbitState.visible = entries.some((e) => e.isIntersecting);
        syncProjOrbitLoop();
      }, { threshold: 0.05 });
      obs.observe(stage);
    }
    document.addEventListener("visibilitychange", syncProjOrbitLoop);
    window.addEventListener("fw-tab-change", syncProjOrbitLoop);
  }

  function renderVisualizer(p) {
    const cap = byId("fwProjVizCaption");
    const hud = byId("fwProjOrbisHud");
    const threads = p.threads || [];
    const queue = p.queue || [];
    projOrbitState.project = p;
    wireProjOrbitInteractions();
    if (hud) {
      hud.textContent = `ORBIS · ${(p.orchestrator || "Automatic").split(" ")[0].toUpperCase()} · ${threads.length}T · ${queue.length}Q`;
    }
    if (cap) {
      cap.textContent = `${p.orchestrator} at core · ${threads.length} thread(s) inner ring · ${queue.length} queue node(s) outer ring`;
    }
    if (projOrbitState.raf) cancelAnimationFrame(projOrbitState.raf);
    projOrbitState.raf = requestAnimationFrame(drawProjOrbitFrame);
  }

  const queueStatuses = { queued: "To-Do", in_progress: "In Progress", needs_review: "Needs Review", done: "Done" };
  const pillars = { architecture: "Architecture", ux: "UX", integrations: "Integrations",
    reliability: "Reliability & Failure Modes", maintenance: "Maintenance" };
  const categories = { general: "General", ...pillars };
  const priorities = { high: "High", normal: "Normal", low: "Low" };
  const priorityOrder = Object.keys(priorities);
  const categoryOf = item => Object.hasOwn(categories, item.category) ? item.category : "general";
