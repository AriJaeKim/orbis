      if (typeof this.opts.onToggleView === "function") {
        try { this.opts.onToggleView(valid); } catch (_) {}
      }
    }

    setMode(rawMode) {
      if (this.destroyed) return;
      this.mode = normalizeMode(rawMode);
      if (!this.userPinnedView) {
        const defaultView = isOrbitPrimaryMode(this.mode) ? VIEWS.ORBIT : VIEWS.CONSOLE;
        if (defaultView !== this.view) {
          this.setView(defaultView, false);
        }
      }
    }

    focusNode(nodeId) {
      if (this.destroyed || !nodeId) return;
      const worldPt = this._getNodeWorldPos(nodeId);
      if (!worldPt) return;
      const yawRad = CAMERA_CONFIG.BASE_YAW_Y_RAD;
      const tiltRad = CAMERA_CONFIG.BASE_TILT_X_RAD;
      const rot = rotatePointForCamera(worldPt, yawRad, tiltRad);
      this.cameraMode = CAMERA_MODES.MANUAL;
      this.camera.targetPanX = clamp(rot.rx * CAMERA_CONFIG.AUTO_FOLLOW_PAN_FRACTION, -CAMERA_CONFIG.PAN_LIMIT_WORLD, CAMERA_CONFIG.PAN_LIMIT_WORLD);
      this.camera.targetPanY = clamp(rot.ry * CAMERA_CONFIG.AUTO_FOLLOW_PAN_FRACTION, -CAMERA_CONFIG.PAN_LIMIT_WORLD, CAMERA_CONFIG.PAN_LIMIT_WORLD);
      this.camera.targetZoom = String(nodeId).indexOf("sat:") === ZERO
        ? CAMERA_CONFIG.ZOOM_FOCUS_WORKER
        : (nodeId === "core" ? CAMERA_CONFIG.ZOOM_FIT_ALL : CAMERA_CONFIG.ZOOM_FOCUS_STAGE);
      this._updateCameraButtons();
      this.needsRender = true;
      this._scheduleFrame();
    }

    refreshTheme() {
      this._refreshTheme();
    }

    getState() {
      return {
        mode: this.mode,
        view: this.view,
        cameraMode: this.cameraMode,
        zoom: this.camera.zoom,
        targetZoom: this.camera.targetZoom,
        reducedMotion: this.reducedMotion,
        selectedNodeId: this.selectedNodeId,
        model: this.model
      };
    }

    destroy() {
      if (this.destroyed) return;
      this.destroyed = true;
      this._stopRaf();
      this._closeTraceSse();
      if (this.adhocTimerId) { fwStopInterval(this.adhocTimerId); this.adhocTimerId = ZERO; }
      if (this.hostSyncTimerId) { fwStopInterval(this.hostSyncTimerId); this.hostSyncTimerId = ZERO; }
      if (this.elapsedTimerId) { fwStopInterval(this.elapsedTimerId); this.elapsedTimerId = ZERO; }
      if (this.copyTimerId) { window.clearTimeout(this.copyTimerId); this.copyTimerId = ZERO; }
      if (this.resizeObserver) {
        try { this.resizeObserver.disconnect(); } catch (_) {}
        this.resizeObserver = null;
      }
      if (this.themeObserver) {
        try { this.themeObserver.disconnect(); } catch (_) {}
        this.themeObserver = null;
      }
      for (let i = ZERO; i < this.cleanups.length; i += ONE) {
        this.cleanups[i]();
      }
      this.cleanups = [];
      if (this.container && this.dom && this.dom.root && this.dom.root.parentNode === this.container) {
        this.container.removeChild(this.dom.root);
      }
    }

    /* ── Real Host / Network Data Sync (Strictly Opt-In, Zero Fake Data) ─ */

    _syncFromHostGlobals() {
      let changed = false;
      const subSnap = globalScope.__fwOrchSubagents;
      if (subSnap && Array.isArray(subSnap.subs)) {
        this.subagentsCache = subSnap.subs.slice();
        changed = true;
      }
      const ld = globalScope.liveData;
      if (ld && ld.gate_queue && this.traceSnapshotRaw) {
        this.traceSnapshotRaw = Object.assign({}, this.traceSnapshotRaw, { gate_queue: ld.gate_queue });
        changed = true;
      }
      if (changed) this._recomputeModel();
    }

    async _pollAdhocEndpoint() {
      if (this.destroyed || typeof globalScope.fetch !== "function") return;
      try {
        const res = await globalScope.fetch("/v1/adhoc");
        if (this.destroyed || !res || !res.ok) return;
        const data = await res.json();
        if (this.destroyed) return;
        if (data && Array.isArray(data.threads)) {
          this.adhocThreadsCache = data.threads.slice();
          this._recomputeModel();
        }
      } catch (_) {
        /* Fail quietly — never fabricate ad-hoc threads when offline */
      }
    }

    _connectTraceSse(promptId) {
      this._closeTraceSse();
      if (!promptId || typeof globalScope.EventSource !== "function") return;
      try {
        const url = "/v1/prompt/trace?id=" + encodeURIComponent(promptId) + "&stream=1";
        const es = new globalScope.EventSource(url);
        this.sseSource = es;
        this.ssePromptId = promptId;
        let sawEvent = false;
        es.onmessage = (ev) => {
          if (this.destroyed || this.sseSource !== es) return;
          if (!ev || !ev.data) return;
          try {
            const payload = JSON.parse(ev.data);
            if (!payload || typeof payload !== "object") return;
            if (Array.isArray(payload)) {
              for (const item of payload) {
                if (item && typeof item === "object" && !Array.isArray(item)) {
                  sawEvent = true;
                  this.ingestEvent(item);
                }
              }
            } else if (Array.isArray(payload.events)) {
              sawEvent = true;
              this.updateTrace(payload);
            } else {
              sawEvent = true;
              this.ingestEvent(payload);
            }
          } catch (_) {}
        };
        es.addEventListener("trace", es.onmessage);
        es.addEventListener("done", ev => {
          if (this.sseSource !== es) return;
          es.onmessage(ev);
          this._closeTraceSse();
        });
        es.onerror = () => {
          if (this.sseSource !== es) return;
          const closedState = globalScope.EventSource?.CLOSED ?? 2;
          if (!sawEvent || es.readyState === closedState) this._closeTraceSse();
        };
      } catch (_) {}
    }

    _closeTraceSse() {
      if (this.sseSource) {
        try { this.sseSource.close(); } catch (_) {}
        this.sseSource = null;
      }
      this.ssePromptId = null;
    }

    /* ── Model Recomputation & Auto-Follow Camera Logic ────────────────── */

    _recomputeModel() {
      const prevStageId = this._lastActiveStageId;
      this.model = normalizeTraceSnapshot(
        this.traceSnapshotRaw,
        this.adhocThreadsCache,
        this.subagentsCache
      );
      const nextStageId = this.model.activeStageId || null;
      if (nextStageId && nextStageId !== prevStageId) {
        const nextIdx = STAGE_DEFS.findIndex((d) => d.id === nextStageId);
        const fromId = prevStageId || (nextIdx > ZERO ? STAGE_DEFS[nextIdx - ONE].id : "core");
        const fromWorld = this._getNodeWorldPos(fromId);
        const toWorld = this._getNodeWorldPos(nextStageId);
        if (fromWorld && toWorld) {
          this._lightBallThrow = {
            fromWorld: fromWorld,
            toWorld: toWorld,
            startSec: this.simTimeSec,
            durationSec: 1.15
          };
        }
      } else if (!nextStageId) {
        this._lightBallThrow = null;
      }
      this._lastActiveStageId = nextStageId;
      if (this.cameraMode === CAMERA_MODES.AUTO) {
        this._computeAutoCameraTarget();
      }
      this._renderAllViews();
      this.needsRender = true;
      this._scheduleFrame();
    }

    _computeAutoCameraTarget() {
      const m = this.model;
      const yawRad = CAMERA_CONFIG.BASE_YAW_Y_RAD;
      const tiltRad = CAMERA_CONFIG.BASE_TILT_X_RAD;

      /* Case 1: Multiple parallel workers running -> Zoom OUT to frame constellation */
      if (m.runningSatelliteCount >= CAMERA_CONFIG.PARALLEL_WORKER_ZOOM_OUT_THRESHOLD) {
        this.camera.targetPanX = ZERO;
        this.camera.targetPanY = ZERO;
        this.camera.targetZoom = CAMERA_CONFIG.ZOOM_CONSTELLATION_PARALLEL;
        return;
      }

      /* Case 2: Request completed or idle -> Zoom OUT smoothly to frame full constellation */
      if (!m.hasTrace || m.done || (!m.activeStageId && m.runningSatelliteCount === ZERO)) {
        this.camera.targetPanX = ZERO;
        this.camera.targetPanY = ZERO;
        this.camera.targetZoom = CAMERA_CONFIG.ZOOM_FIT_ALL;
        return;
      }

      /* Case 3: Single active worker satellite running -> Zoom IN to track satellite */
      if (m.runningSatelliteCount === ONE) {
        const activeSat = m.satellites.find((s) => s.status === NODE_STATUS.ACTIVE);
        if (activeSat) {
          const workerStage = STAGE_DEFS[WORKERS_STAGE_INDEX];
          const workerAnchor = computeStageWorldPos(workerStage);
          const pt = computeSatelliteWorldPos(activeSat, workerAnchor, this.simTimeSec, m.satellites.length);
          const rot = rotatePointForCamera(pt, yawRad, tiltRad);
          this.camera.targetPanX = clamp(rot.rx * CAMERA_CONFIG.AUTO_FOLLOW_PAN_FRACTION, -CAMERA_CONFIG.PAN_LIMIT_WORLD, CAMERA_CONFIG.PAN_LIMIT_WORLD);
          this.camera.targetPanY = clamp(rot.ry * CAMERA_CONFIG.AUTO_FOLLOW_PAN_FRACTION, -CAMERA_CONFIG.PAN_LIMIT_WORLD, CAMERA_CONFIG.PAN_LIMIT_WORLD);
          this.camera.targetZoom = CAMERA_CONFIG.ZOOM_FOCUS_WORKER;
          return;
        }
      }

      /* Case 4: Single active pipeline stage executing -> Zoom IN on active stage */
      if (m.activeStageId) {
        const worldPt = this._getNodeWorldPos(m.activeStageId);
        if (worldPt) {
          const rot = rotatePointForCamera(worldPt, yawRad, tiltRad);
          this.camera.targetPanX = clamp(rot.rx * CAMERA_CONFIG.AUTO_FOLLOW_PAN_FRACTION, -CAMERA_CONFIG.PAN_LIMIT_WORLD, CAMERA_CONFIG.PAN_LIMIT_WORLD);
          this.camera.targetPanY = clamp(rot.ry * CAMERA_CONFIG.AUTO_FOLLOW_PAN_FRACTION, -CAMERA_CONFIG.PAN_LIMIT_WORLD, CAMERA_CONFIG.PAN_LIMIT_WORLD);
          this.camera.targetZoom = CAMERA_CONFIG.ZOOM_FOCUS_STAGE;
          return;
        }
      }

      this.camera.targetPanX = ZERO;
      this.camera.targetPanY = ZERO;
      this.camera.targetZoom = CAMERA_CONFIG.ZOOM_FIT_ALL;
    }

    _getNodeWorldPos(nodeId) {
      if (nodeId === "core") return { x: ZERO, y: ZERO, z: ZERO };
      const stDef = STAGE_DEFS.find((d) => d.id === nodeId);
      if (stDef) return computeStageWorldPos(stDef);
      const sat = this.model.satellites.find((s) => s.id === nodeId);
      if (sat) {
        const workerAnchor = computeStageWorldPos(STAGE_DEFS[WORKERS_STAGE_INDEX]);
        return computeSatelliteWorldPos(sat, workerAnchor, this.simTimeSec, this.model.satellites.length);
      }
      return null;
    }

    _findNodeById(nodeId) {
      if (nodeId === "core") return this.model.core;
      if (this.model.stageById[nodeId]) return this.model.stageById[nodeId];
      return this.model.satellites.find((s) => s.id === nodeId) || null;
    }

    /* ── UI Rendering (Header, Rail, Static Fallback, Console, Inspector) ─ */

    _refreshTheme() {
      this.theme = readLiveThemePalette(this.dom.root);
      this.needsRender = true;
      this._scheduleFrame();
    }

    _syncLayoutMode() {
      const dom = this.dom;
      const showConsole = this.view === VIEWS.CONSOLE;
      const showStatic = !showConsole && this.reducedMotion;
      const showCanvas = !showConsole && !this.reducedMotion;

      dom.canvasWrap.hidden = !showCanvas;
      dom.staticView.hidden = !showStatic;
      dom.consoleView.hidden = !showConsole;
      dom.followBtn.hidden = !showCanvas;
      dom.zoomGroup.hidden = !showCanvas;
      dom.inspFocusBtn.hidden = !showCanvas;

      dom.viewToggleBtn.setAttribute("aria-pressed", String(showConsole));
      dom.viewToggleBtn.classList.toggle("is-active", showConsole);
      dom.viewIconWrap.replaceChildren(createSvgIcon(showConsole ? "orbit" : "console"));
      dom.viewLabel.textContent = showConsole ? "3D Orbit" : (this.opts.consoleLabel || "Console / Timeline");
      this._updateCameraButtons();
    }

    _updateCameraButtons() {
      const dom = this.dom;
      const isAuto = this.cameraMode === CAMERA_MODES.AUTO;
      dom.followBtn.classList.toggle("is-active", isAuto);
      dom.followBtn.setAttribute("aria-pressed", String(isAuto));
      dom.followIconWrap.replaceChildren(createSvgIcon(isAuto ? "follow" : "fit"));
      dom.followLabel.textContent = isAuto ? "Auto-Follow" : "Fit All";
      dom.zoomReadout.textContent = this.camera.targetZoom.toFixed(TIMING_CONFIG.DECIMAL_PLACES_ZOOM) + "x";
      this._renderHud();
    }

    _renderAllViews() {
      this._renderHeader();
      this._renderStageRail();
      this._renderHud();
      this._renderInspector();
      if (this.reducedMotion && this.view === VIEWS.ORBIT) {
        this._renderStaticDiagram();
      }
      if (this.view === VIEWS.CONSOLE) {
        this._renderConsole();
      }
    }

    _renderHeader() {
      const dom = this.dom;
      const m = this.model;
      dom.beacon.setAttribute("data-status", m.core.status);

      let headline = "Request Orbit";
      if (m.pendingConnection) {
        headline = STATUS_LABELS.pending_connection;
      } else if (m.activeStageId && m.stageById[m.activeStageId]) {
        headline = m.stageById[m.activeStageId].plainLabel;
      } else if (m.runningSatelliteCount > ZERO) {
        headline = m.runningSatelliteCount + " Active " + (m.runningSatelliteCount === ONE ? "Worker" : "Workers");
      } else if (m.failed) {
        headline = "Request Failed";
      } else if (m.needsInput) {
        headline = "Awaiting Input";
      } else if (m.done) {
        headline = "Request Complete";
      }
      dom.titleEl.textContent = headline;

      dom.elapsedEl.textContent = m.pendingConnection
        ? "Offline queued"
        : (m.hasTrace
          ? (m.elapsedMs != null ? formatElapsedMs(m.elapsedMs) : STATUS_LABELS[m.core.status])
          : "Idle");

      const subParts = [];
      if (m.providerModel) subParts.push(m.providerModel);
      if (m.promptText) subParts.push(truncateText(m.promptText, LIMITS_CONFIG.MAX_SUBTITLE_CHARS));
      else if (m.promptId) subParts.push("Trace " + m.promptId);
      dom.subtitleEl.textContent = subParts.length > ZERO
        ? subParts.join(" — ")
        : "Waiting for live trace telemetry";

      dom.emptyHint.hidden = m.hasTrace;
    }

    _renderStageRail() {
      const m = this.model;
      for (let i = ZERO; i < m.stages.length; i += ONE) {
        const st = m.stages[i];
        const entry = this.dom.stageButtons[st.id];
        if (!entry) continue;
        entry.pill.setAttribute("data-status", st.status);
        entry.pill.classList.toggle("is-selected", this.selectedNodeId === st.id);
        let badgeTxt = "";
        if (st.status === NODE_STATUS.PENDING_CONNECTION) {
          badgeTxt = "Waiting";
        } else if (st.id === STAGE_IDS.WORKERS && m.satellites.length > ZERO) {
          badgeTxt = String(m.runningSatelliteCount > ZERO ? m.runningSatelliteCount : m.satellites.length);
        } else if (st.id === STAGE_IDS.DYNAMIC_RAG && st.meta && typeof st.meta.hits === "number") {
          badgeTxt = st.meta.hits + "h";
        } else if (st.elapsedMs != null && st.status !== NODE_STATUS.PENDING) {
          badgeTxt = formatElapsedMs(st.elapsedMs);
        }
        entry.badge.textContent = badgeTxt;
      }
    }

    _renderHud() {
      const dom = this.dom;
      const m = this.model;
      let camText = "Manual View";
      if (this.cameraMode === CAMERA_MODES.FIT) {
        camText = "Fit All Constellation";
      } else if (this.cameraMode === CAMERA_MODES.AUTO) {
        if (m.pendingConnection) {
          camText = STATUS_LABELS.pending_connection;
        } else if (m.runningSatelliteCount >= CAMERA_CONFIG.PARALLEL_WORKER_ZOOM_OUT_THRESHOLD) {
          camText = "Auto-Zoom Out: " + m.runningSatelliteCount + " parallel workers";
        } else if (m.runningSatelliteCount === ONE) {
          const sat = m.satellites.find((s) => s.status === NODE_STATUS.ACTIVE);
          camText = "Following Worker: " + (sat ? sat.label : "Active");
        } else if (m.activeStageId && m.stageById[m.activeStageId]) {
          camText = "Following: " + m.stageById[m.activeStageId].label;
        } else if (m.done) {
          camText = "Constellation: Complete";
        } else {
          camText = "Auto-Follow: Standby";
        }
      }
      dom.cameraPill.textContent = camText;

      if (m.satellites.length > ZERO) {
        dom.workersPill.hidden = false;
        dom.workersPill.textContent = m.runningSatelliteCount + "/" + m.satellites.length + " satellites active";
      } else {
        dom.workersPill.hidden = true;
      }
    }

    _renderStaticDiagram() {
      const dom = this.dom;
      const m = this.model;
      dom.staticDiagram.replaceChildren();

      for (let i = ZERO; i < m.stages.length; i += ONE) {
        const st = m.stages[i];
        const card = document.createElement("button");
        card.type = "button";
        card.className = "fw-oto-static-card";
        card.setAttribute("data-status", st.status);

        const head = document.createElement("div");
        head.className = "fw-oto-static-card-head";

        const title = document.createElement("span");
        title.className = "fw-oto-static-card-title";
        title.textContent = (i + ONE) + ". " + st.label;

        const pill = document.createElement("span");
        pill.className = "fw-oto-status-pill";
        pill.setAttribute("data-status", st.status);
        pill.textContent = STATUS_LABELS[st.status] || "Unknown";

        head.append(title, pill);

        const meta = document.createElement("div");
        meta.className = "fw-oto-static-card-meta";
        const metaBits = [];
        if (st.providerModel) metaBits.push(st.providerModel);
        if (st.elapsedMs != null) metaBits.push(formatElapsedMs(st.elapsedMs));
        meta.textContent = metaBits.length > ZERO ? metaBits.join(" · ") : (st.snippet || "Not reported");

        card.append(head, meta);
        card.addEventListener("click", () => {
          this.selectedNodeId = st.id;
          this._renderInspector();
          this._renderStageRail();
        });
        dom.staticDiagram.appendChild(card);
      }

