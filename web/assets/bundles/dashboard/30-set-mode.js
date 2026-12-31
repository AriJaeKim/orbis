    function setMode(mode) {
      if (mode !== "2d" && mode !== "3d" && mode !== "flashy") mode = "3d";
      const wasFlowchart = oState.mode === "flowchart";
      oState.mode = mode;
      state.orbitView = mode;

      const map = { "2d": dom.mode2d, "3d": dom.mode3d, flashy: dom.modeFlashy };
      Object.keys(map).forEach((k) => {
        if (!map[k]) return;
        const on = k === mode;
        map[k].classList.toggle("is-active", on);
        map[k].setAttribute("aria-selected", on ? "true" : "false");
      });
      if (dom.styleSelect && dom.styleSelect.value !== mode) {
        dom.styleSelect.value = mode;
      }
      syncOrbTaxonomySelects(mode);

      setFlowchartVisible(false);
      updateModeHudLabels();

      oState.targetModeMix = mode === "2d" ? 0.0 : 1.0;
      if (wasFlowchart) resizeStage();

      if (mode === "flashy" && !state.flashy) applyFlashy(true, true);
      else if (mode !== "flashy" && state.flashy) applyFlashy(false, true);

      if (mode === "2d") {
        view2d.panX = 0;
        view2d.panY = 0;
        view2d.zoom = 1.0;
        view2d.tween = null;
        if (controls) controls.enabled = false;
        sync2DStageVisual();
      } else if (controls) {
        controls.enabled = true;
      }

      if (oState.webglActive) {
        const preset = getAdaptiveCamPreset(mode);
        startCameraTween(preset.pos, preset.target, preset.fov, 0.72);
      }

      syncSceneStyles();
      updateOrbitLauncherSummary();
      requestRenderOnce();
      saveLivePrefs();
    }

    function setScenario(scKey) {
      if (!SCENARIOS[scKey]) return;
      oState.scenario = scKey;

      dom.scenarioPills.forEach((el) => {
        el.classList.toggle("is-active", el.getAttribute("data-orb-scenario") === scKey);
      });

      if (scKey === "catchup") oState.selectedId = "claude";
      else if (scKey === "rag") oState.selectedId = "rag";
      else if (scKey === "hookblock") oState.selectedId = "hooks";
      else if (scKey === "unknown") oState.selectedId = "gemini";

      updateAllUI();
      syncSceneStyles();
      updateOrbitLauncherSummary();
      requestRenderOnce();
    }

    function selectNode(nodeId, subtleFocus) {
      const node = nodeMap[nodeId];
      if (!node) return;
      oState.selectedId = nodeId;

      if (subtleFocus && oState.webglActive && oState.mode !== "2d" && node.shell !== "core" && camera && THREE) {
        const targetLook = [node.cur.x * 0.25, node.cur.y * 0.25, node.cur.z * 0.25];
        const dir = new THREE.Vector3(node.cur.x, node.cur.y + 4.5, node.cur.z).normalize();
        const curDist = camera.position.length();
        const endPos = dir.multiplyScalar(clamp(curDist, 18, 28));
        startCameraTween([endPos.x, Math.max(5.5, endPos.y), endPos.z], targetLook, CAM_PRESET_3D.fov, 0.6);
      }

      updateInspector();
      renderNodeDirectory();
      syncSceneStyles();
      requestRenderOnce();
    }

    function toggleSelectedNode() {
      const node = nodeMap[oState.selectedId];
      if (!node) return;
      node.enabled = !node.enabled;
      updateAllUI();
      syncSceneStyles();
      updateOrbitLauncherSummary();
      requestRenderOnce();
    }

    function zoomCamera(factor) {
      if (oState.mode === "2d" || !oState.webglActive) {
        const mul = factor > 0 ? (1 / factor) : 1;
        start2DViewTween(view2d.panX, view2d.panY, view2d.zoom * mul, 0.24);
        return;
      }
      if (!camera || !controls || !THREE) return;
      const offset = new THREE.Vector3().subVectors(camera.position, controls.target);
      const nextLen = clamp(offset.length() * factor, controls.minDistance, controls.maxDistance);
      offset.setLength(nextLen);
      const dest = new THREE.Vector3().addVectors(controls.target, offset);
      startCameraTween([dest.x, dest.y, dest.z], [controls.target.x, controls.target.y, controls.target.z], camera.fov, 0.28);
    }

    function resetCamera() {
      if (oState.mode === "2d" || !oState.webglActive) {
        oState.tween = null;
        start2DViewTween(0, 0, 1.0, 0.38);
        return;
      }
      const preset = getAdaptiveCamPreset(oState.mode);
      startCameraTween(preset.pos, preset.target, preset.fov, 0.55);
    }

    function setRingOrder(nextOrder) {
      const norm = normalizeOrbitRingOrder(nextOrder);
      oState.ringOrder = norm.slice();
      applyRingLayoutToNodes(norm, { mix: oState.modeMix, syncRings: true });
      if (sceneBuilt && THREE) {
        updateEdgeCurvesGeometry();
      }
      if (oState.showThreads && lastLiveData) {
        syncThreadNodes(lastLiveData);
      }
      updateInspector();
      renderNodeDirectory();
      syncSceneStyles();
      if (!oState.webglActive && dom.svgFallback.classList.contains("is-visible")) {
        renderSvgFallback();
      }
      requestRenderOnce();
    }

    function setMuteOffline(enabled) {
      oState.muteOffline = !!enabled;
      syncSceneStyles();
      if (!oState.webglActive && dom.svgFallback.classList.contains("is-visible")) {
        renderSvgFallback();
      }
      requestRenderOnce();
    }

    function applyLabelMode(nextMode) {
      const valid = (nextMode === "full" || nextMode === "off") ? nextMode : "compact";
      oState.labelMode = valid;
      if (dom.labelLayer) {
        dom.labelLayer.setAttribute("data-label-mode", valid);
      }
      if (dom.btnLabels) {
        const pretty = valid === "compact" ? "Compact" : (valid === "full" ? "Full" : "Off");
        dom.btnLabels.textContent = "Labels: " + pretty;
        dom.btnLabels.classList.toggle("is-active", valid !== "off");
      }
      if (oState.webglActive) {
        updateHtmlLabels();
      } else if (dom.svgFallback.classList.contains("is-visible")) {
        renderSvgFallback();
      }
    }

    function cycleLabelMode() {
      const order = ["compact", "full", "off"];
      const next = order[(order.indexOf(oState.labelMode) + 1) % order.length];
      applyLabelMode(next);
    }

    function updateKpis() {
      const stats = computeOnlineAndFlow();

      if (!liveOrbitKpis.hasLiveData) {
        dom.kpiOnline.textContent = "—";
        dom.kpiOnline.className = "orb-kpi-val";
      } else {
        dom.kpiOnline.textContent = stats.onlineCount + "/" + nodes.length;
        dom.kpiOnline.className = "orb-kpi-val " + (stats.onlineCount >= 14 ? "is-ok" : "is-warn");
      }

      dom.kpiQuota.textContent = liveOrbitKpis.quotaText ?? "—";
      dom.kpiQuota.className = "orb-kpi-val " + (liveOrbitKpis.quotaTone || "");

      dom.kpiHook.textContent = liveOrbitKpis.hookText ?? "—";
      dom.kpiHook.className = "orb-kpi-val " + (liveOrbitKpis.hookTone || "");

      dom.kpiFlow.textContent = liveOrbitKpis.flowText ?? "—";

      dom.hudScenarioBadge.textContent = liveOrbitKpis.badgeText || "LIVE · CONNECTING";
      dom.hudScenarioBadge.className = "orb-hud-alert" + (liveOrbitKpis.badgeTone ? (" " + liveOrbitKpis.badgeTone) : "");
    }

    function updateInspector() {
      const node = nodeMap[oState.selectedId];
      if (!node) return;
      const rd = getNodeReading(node);

      dom.inspShell.textContent = SHELL_META[node.shell].label;
      dom.inspName.textContent = node.label;
      dom.inspDesc.textContent = rd.isUnknown
        ? "Local reading heartbeat stale or unreachable. Fleet Watch isolates unknown nodes with dashed links and never coerces missing values to 0%."
        : node.desc;

      dom.inspLoad.textContent = rd.isUnknown ? "UNKNOWN (≠ 0%)" : rd.loadText;
      dom.inspLatency.textContent = rd.latText;
      dom.inspStatus.textContent = rd.status;

      let totalLinks = 0;
      let activeLinks = 0;
      for (let i = 0; i < edges.length; i++) {
        const e = edges[i];
        if (e.a.id === node.id || e.b.id === node.id) {
          totalLinks++;
          if (isEdgeActive(e)) activeLinks++;
        }
      }
      dom.inspLinks.textContent = activeLinks + " / " + totalLinks;

      dom.btnNodeToggle.classList.toggle("is-on", node.enabled);
      dom.btnNodeToggle.classList.toggle("is-off", !node.enabled);
      dom.btnNodeToggle.setAttribute("aria-pressed", node.enabled ? "true" : "false");
      dom.lblNodeToggle.textContent = node.enabled ? "ON" : "OFF";

      dom.inspNeighbors.innerHTML = "";
      dom.inspNeighbors.style.display = "flex";
      dom.inspNeighbors.style.flexDirection = "column";
      dom.inspNeighbors.style.gap = "10px";
      const catOrder = ["Models & Providers", "Services & Gates", "Devices & Host", "Projects & Apps"];
      const grouped = Object.create(null);
      catOrder.forEach((c) => { grouped[c] = []; });
      const classifyNeighbor = (nb) => {
        const s = (String(nb.id || "") + " " + String(nb.label || "") + " " + String(nb.role || "") + " " + String(nb.group || "")).toLowerCase();
        if (/claude|codex|gemini|bonsai|qwen|colab|ollama|kiro|opencode|provider|model|llm/.test(s)) return "Models & Providers";
        if (/hook|daemon|gate|t3 code|collab|open pr|worktree|schedule|rag|meter|mcp|queue|review/.test(s)) return "Services & Gates";
        if (/device|disk|pc|hub|host|tailscale|laptop|phone|wearable/.test(s)) return "Devices & Host";
        return "Projects & Apps";
      };
      node.neighbors.forEach((nbId) => {
        const nb = nodeMap[nbId];
        if (!nb) return;
        grouped[classifyNeighbor(nb)].push(nb);
      });
      catOrder.forEach((catName) => {
        const list = grouped[catName];
        if (!list || list.length === 0) return;
        const sec = document.createElement("div");
        sec.style.cssText = "display:flex;flex-direction:column;gap:6px;";
        const lbl = document.createElement("div");
        lbl.style.cssText = "font-size:10.5px;font-weight:600;letter-spacing:0.06em;text-transform:uppercase;color:var(--ink-3,#8e918f);";
        lbl.textContent = catName + " (" + list.length + ")";
        const row = document.createElement("div");
        row.className = "orb-chip-row";
        list.forEach((nb) => {
          const nbRd = getNodeReading(nb);
          const chip = document.createElement("button");
          chip.type = "button";
          chip.className = "orb-neighbor-chip" + (nbRd.isUnknown ? " is-unknown" : "");

          const dot = document.createElement("span");
          dot.className = "orb-led" + (nbRd.isOff ? " is-off" : (nbRd.tone === "crit" ? " is-crit" : (nbRd.isUnknown ? " is-unknown" : (nbRd.tone === "warn" ? " is-paused" : ""))));
          const txt = document.createElement("span");
          txt.textContent = nb.label;

          chip.appendChild(dot);
          chip.appendChild(txt);
          chip.addEventListener("click", () => selectNode(nb.id, true));
          row.appendChild(chip);
        });
        sec.appendChild(lbl);
        sec.appendChild(row);
        dom.inspNeighbors.appendChild(sec);
      });
    }

    function renderNodeDirectory() {
      const dirTitle = document.querySelector("#orbDirectoryPanel .orb-panel-title");
      if (dirTitle) dirTitle.textContent = nodes.length + " Fleet Nodes";
      const tabAll = $("orb-tab-all");
      if (tabAll) tabAll.textContent = "ALL " + nodes.length;
      dom.nodeList.innerHTML = "";
      nodes.forEach((n) => {
        if (oState.shellFilter !== "all" && n.shell !== oState.shellFilter) return;
        const rd = getNodeReading(n);

        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "orb-node-row" + (n.id === oState.selectedId ? " is-selected" : "") + (!n.enabled ? " is-off" : "");

        const left = document.createElement("span");
        left.className = "orb-node-row-left";

        const dot = document.createElement("span");
        dot.className = "orb-led" + (rd.isOff ? " is-off" : (rd.tone === "crit" ? " is-crit" : (rd.isUnknown ? " is-unknown" : (rd.tone === "warn" ? " is-paused" : ""))));

        const name = document.createElement("span");
        name.className = "orb-node-row-name";
        name.textContent = n.label;

        left.appendChild(dot);
        left.appendChild(name);

        const stat = document.createElement("span");
        stat.className = "orb-node-row-stat" + (rd.isUnknown ? " is-unknown" : (rd.isOff ? " is-off" : (rd.tone === "crit" ? " is-crit" : "")));
        stat.textContent = rd.isUnknown ? "?" : rd.loadText;

        btn.appendChild(left);
        btn.appendChild(stat);
        btn.addEventListener("click", () => selectNode(n.id, true));
        dom.nodeList.appendChild(btn);
      });
    }

    function updateMotionUi() {
      const paused = isAnimationPaused();
      dom.btnPause.disabled = oState.reducedMotion;
      dom.btnPause.setAttribute("aria-pressed", paused ? "true" : "false");
      dom.ledMotion.classList.toggle("is-paused", paused);

      dom.btnAuto.classList.toggle("is-active", oState.autoOrbit);
      dom.btnAuto.setAttribute("aria-pressed", oState.autoOrbit ? "true" : "false");
      dom.ledAuto.classList.toggle("is-orbit", oState.autoOrbit);
      dom.ledAuto.classList.toggle("is-off", !oState.autoOrbit);
      dom.lblAuto.textContent = oState.autoOrbit ? "ORBIS" : "LOCKED";

      if (!oState.isActive) {
        dom.lblPause.textContent = "IDLE";
        dom.hudFps.textContent = "IDLE";
      } else if (!oState.webglActive && dom.svgFallback.classList.contains("is-visible")) {
        dom.lblPause.textContent = "SVG";
        dom.hudFps.textContent = "SVG";
      } else if (oState.manualPaused) {
        dom.lblPause.textContent = "PAUSED";
        dom.hudFps.textContent = "PAUSED";
      } else if (oState.reducedMotion) {
        dom.lblPause.textContent = "REDUCED";
        dom.hudFps.textContent = "STATIC";
      } else if (oState.docHidden) {
        dom.lblPause.textContent = "IDLE";
        dom.hudFps.textContent = "HIDDEN";
      } else {
        dom.lblPause.textContent = "LIVE";
      }
    }

    function updateAllUI() {
      updateKpis();
      updateInspector();
      renderNodeDirectory();
      updateCamHud();
      updateMotionUi();
    }

    /* 4. Wire Orbit Controls */
    dom.mode2d.addEventListener("click", () => setMode("2d"));
    dom.mode3d.addEventListener("click", () => setMode("3d"));
    dom.modeFlashy.addEventListener("click", () => setMode("flashy"));
    if (dom.modeFlowchart) dom.modeFlowchart.addEventListener("click", () => setMode("flowchart"));
    if (dom.styleSelect) {
      dom.styleSelect.addEventListener("change", () => setMode(dom.styleSelect.value));
    }
    const orbTypeSel = $("orb-type-select");
    const orbDimSel = $("orb-dim-select");
    if (orbTypeSel) {
      orbTypeSel.addEventListener("change", () => {
        setMode(orbTypeSel.value === ORB_TYPE_FLOWCHART ? ORB_TYPE_FLOWCHART : orbLastVisualizerMode);
      });
    }
    if (orbDimSel) {
      orbDimSel.addEventListener("change", () => setMode(orbDimSel.value));
    }
    syncOrbTaxonomySelects(oState.mode || ORB_DEFAULT_VISUALIZER_MODE);

    dom.scenarioPills.forEach((el) => {
      el.addEventListener("click", () => setScenario(el.getAttribute("data-orb-scenario")));
    });

    dom.shellTabs.forEach((tab) => {
      tab.addEventListener("click", () => {
        oState.shellFilter = tab.getAttribute("data-orb-shell");
        dom.shellTabs.forEach((t) => {
          const on = t === tab;
          t.classList.toggle("is-active", on);
          t.setAttribute("aria-selected", on ? "true" : "false");
        });
        renderNodeDirectory();
      });
    });

    dom.btnNodeToggle.addEventListener("click", toggleSelectedNode);
    if (dom.btnLabels) dom.btnLabels.addEventListener("click", cycleLabelMode);
    dom.btnZoomIn.addEventListener("click", () => zoomCamera(0.82));
    dom.btnZoomOut.addEventListener("click", () => zoomCamera(1.22));
    dom.btnResetCam.addEventListener("click", resetCamera);
    applyLabelMode(oState.labelMode);

    dom.btnAuto.addEventListener("click", () => {
      oState.autoOrbit = !oState.autoOrbit;
      updateMotionUi();
      updateOrbitLauncherSummary();
      showToast(oState.autoOrbit ? "3D Auto-Orbis enabled" : "3D Auto-Orbis locked");
    });

    const btnProjectsRing = $("orb-btn-projects");
    let projectsRingVisible = true;
    try {
      const savedProjRing = localStorage.getItem("fw_orb_projects_ring_v1");
      if (savedProjRing === "0") projectsRingVisible = false;
    } catch (_) {}
    function applyProjectsRingVisibility(vis) {
      projectsRingVisible = !!vis;
      if (btnProjectsRing) {
        btnProjectsRing.classList.toggle("is-active", projectsRingVisible);
        btnProjectsRing.setAttribute("aria-pressed", projectsRingVisible ? "true" : "false");
      }
      nodes.forEach((n) => {
        if (n.ringGroup !== "projects") return;
        n.enabled = projectsRingVisible;
        if (n.group) n.group.visible = projectsRingVisible;
        if (n.labelEl) n.labelEl.style.display = projectsRingVisible ? "" : "none";
      });
      if (Array.isArray(orbitalRings)) {
        orbitalRings.forEach((r) => {
          if (r && r.spec && r.spec.key === "projects" && r.pivot) {
            r.pivot.visible = projectsRingVisible;
          }
        });
      }
      if (typeof updateTelemetryVisuals === "function") updateTelemetryVisuals();
      if (oState.isActive && oState.webglActive && typeof renderWebGLFrame === "function") renderWebGLFrame(0);
    }
    if (btnProjectsRing) {
      btnProjectsRing.addEventListener("click", () => {
        applyProjectsRingVisibility(!projectsRingVisible);
        try { localStorage.setItem("fw_orb_projects_ring_v1", projectsRingVisible ? "1" : "0"); } catch (_) {}
        showToast(projectsRingVisible ? "Projects Ring shown in Orbis" : "Projects Ring hidden");
      });
    }
    window.setTimeout(() => applyProjectsRingVisibility(projectsRingVisible), 120);

    const btnRingMotion = $("orb-btn-ring-motion");
    const RING_MOTION_STORAGE_KEY = "fw_orb_ring_motion_v1";
    try {
      const savedRingMotion = localStorage.getItem(RING_MOTION_STORAGE_KEY);
      if (savedRingMotion === "0") oState.ringMotion = false;
      else if (savedRingMotion === "1") oState.ringMotion = true;
    } catch (_) {}
    function applyRingMotion(enabled) {
      oState.ringMotion = !!enabled;
      if (btnRingMotion) {
        btnRingMotion.classList.toggle("is-active", oState.ringMotion);
        btnRingMotion.setAttribute("aria-pressed", oState.ringMotion ? "true" : "false");
      }
      requestRenderOnce();
    }
