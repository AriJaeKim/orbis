      if (m.satellites.length > ZERO) {
        dom.staticSatsWrap.hidden = false;
        dom.staticSatGrid.replaceChildren();
        for (let i = ZERO; i < m.satellites.length; i += ONE) {
          const sat = m.satellites[i];
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "fw-oto-stage-pill";
          btn.setAttribute("data-status", sat.status);

          const dot = document.createElement("span");
          dot.className = "fw-oto-stage-dot";
          dot.setAttribute("aria-hidden", "true");

          const lbl = document.createElement("span");
          lbl.textContent = sat.label;

          const stTxt = document.createElement("span");
          stTxt.className = "fw-oto-stage-badge";
          stTxt.textContent = STATUS_LABELS[sat.status] || "Unknown";

          btn.append(dot, lbl, stTxt);
          btn.addEventListener("click", () => {
            this.selectedNodeId = sat.id;
            this._renderInspector();
          });
          dom.staticSatGrid.appendChild(btn);
        }
      } else {
        dom.staticSatsWrap.hidden = true;
      }
    }

    _renderConsole() {
      const dom = this.dom;
      const m = this.model;
      const statParts = [m.events.length + (m.events.length === ONE ? " trace event" : " trace events")];
      if (m.subagentCount > ZERO) statParts.push(m.subagentCount + " subagents");
      if (m.adhocCount > ZERO) statParts.push(m.adhocCount + " Ad-Hoc");
      dom.consoleStats.textContent = statParts.join(" · ");

      dom.consoleList.replaceChildren();

      if (m.pendingConnection && m.events.length === ZERO) {
        const row = document.createElement("div");
        row.className = "fw-oto-console-row";

        const ts = document.createElement("span");
        ts.className = "fw-oto-console-ts";
        ts.textContent = "queued";

        const kind = document.createElement("span");
        kind.className = "fw-oto-console-kind";
        kind.setAttribute("data-status", NODE_STATUS.PENDING_CONNECTION);
        kind.textContent = "pending_connection";

        const msg = document.createElement("div");
        msg.className = "fw-oto-console-msg";
        msg.textContent = STATUS_LABELS.pending_connection;
        if (m.promptText) {
          const det = document.createElement("span");
          det.className = "fw-oto-console-detail";
          det.textContent = m.promptText;
          msg.appendChild(det);
        }

        const stageBadge = document.createElement("span");
        stageBadge.className = "fw-oto-console-ts";
        stageBadge.textContent = "Prompt";

        row.append(ts, kind, msg, stageBadge);
        dom.consoleList.appendChild(row);
        return;
      }

      if (m.events.length === ZERO && m.satellites.length === ZERO) {
        const empty = document.createElement("div");
        empty.className = "fw-oto-console-empty";
        empty.textContent = "No real trace events recorded for this request yet.";
        dom.consoleList.appendChild(empty);
        return;
      }

      for (let i = ZERO; i < m.events.length; i += ONE) {
        const ev = m.events[i];
        const row = document.createElement("div");
        row.className = "fw-oto-console-row";

        const ts = document.createElement("span");
        ts.className = "fw-oto-console-ts";
        ts.textContent = ev.elapsedMs != null ? formatElapsedMs(ev.elapsedMs) : "--";

        const kind = document.createElement("span");
        kind.className = "fw-oto-console-kind";
        kind.setAttribute("data-status", ev.status);
        kind.textContent = ev.kind;

        const msg = document.createElement("div");
        msg.className = "fw-oto-console-msg";
        msg.textContent = ev.title;
        if (ev.detail) {
          const det = document.createElement("span");
          det.className = "fw-oto-console-detail";
          det.textContent = ev.detail;
          msg.appendChild(det);
        }

        const stageBadge = document.createElement("span");
        stageBadge.className = "fw-oto-console-ts";
        const stObj = m.stageById[ev.stageId];
        stageBadge.textContent = stObj ? stObj.shortLabel : ev.stageId;

        row.append(ts, kind, msg, stageBadge);
        dom.consoleList.appendChild(row);
      }

      for (let i = ZERO; i < m.satellites.length; i += ONE) {
        const sat = m.satellites[i];
        const row = document.createElement("div");
        row.className = "fw-oto-console-row";

        const ts = document.createElement("span");
        ts.className = "fw-oto-console-ts";
        ts.textContent = sat.elapsedMs != null ? formatElapsedMs(sat.elapsedMs) : "--";

        const kind = document.createElement("span");
        kind.className = "fw-oto-console-kind";
        kind.setAttribute("data-status", sat.status);
        kind.textContent = sat.satelliteKind;

        const msg = document.createElement("div");
        msg.className = "fw-oto-console-msg";
        msg.textContent = sat.plainLabel + (sat.providerModel ? (" · " + sat.providerModel) : "");
        if (sat.snippet) {
          const det = document.createElement("span");
          det.className = "fw-oto-console-detail";
          det.textContent = sat.snippet;
          msg.appendChild(det);
        }

        const st = document.createElement("span");
        st.className = "fw-oto-console-ts";
        st.textContent = STATUS_LABELS[sat.status] || "Unknown";

        row.append(ts, kind, msg, st);
        dom.consoleList.appendChild(row);
      }

      dom.consoleList.scrollTop = dom.consoleList.scrollHeight;
    }

    _renderInspector() {
      const dom = this.dom;
      if (!this.selectedNodeId) {
        dom.inspector.hidden = true;
        return;
      }
      const node = this._findNodeById(this.selectedNodeId);
      if (!node) {
        dom.inspector.hidden = true;
        return;
      }

      dom.inspector.hidden = false;
      const iconName = node.nodeType === "core"
        ? "orbit"
        : (node.nodeType === "satellite" ? "satellite" : node.id);
      dom.inspIconWrap.replaceChildren(createSvgIcon(iconName));
      dom.inspTitle.textContent = node.plainLabel || node.label;
      dom.inspKind.textContent = node.nodeType === "core"
        ? "Central Request Core"
        : (node.nodeType === "satellite" ? node.kindLabel : "Pipeline Stage " + (node.index + ONE) + " of " + STAGE_DEFS.length);

      dom.inspStatusPill.setAttribute("data-status", node.status);
      dom.inspStatusPill.textContent = STATUS_LABELS[node.status] || "Unknown";

      dom.inspGrid.replaceChildren();
      const addKv = (k, v) => {
        const box = document.createElement("div");
        box.className = "fw-oto-kv";
        const lbl = document.createElement("span");
        lbl.className = "fw-oto-kv-label";
        lbl.textContent = k;
        const val = document.createElement("span");
        val.className = "fw-oto-kv-val";
        val.textContent = v;
        val.title = v;
        box.append(lbl, val);
        dom.inspGrid.appendChild(box);
      };

      addKv("Provider / Model", node.providerModel || "Not reported");
      addKv("Elapsed Time", formatElapsedMs(node.elapsedMs));

      if (node.id === STAGE_IDS.DYNAMIC_RAG && node.meta) {
        addKv("RAG Hits", typeof node.meta.hits === "number" ? String(node.meta.hits) : "Not reported");
        addKv("Backend", node.meta.backend || "Not reported");
      } else if (node.nodeType === "satellite") {
        if (node.project) addKv("Project", node.project);
        if (node.category) addKv("Category", node.category);
      } else if (node.nodeType === "stage") {
        addKv("Observed Events", String(node.eventCount || ZERO));
        if (node.id === STAGE_IDS.WORKERS) {
          addKv("Satellites", this.model.runningSatelliteCount + " active / " + this.model.satellites.length + " total");
        }
      }

      const snippetText = node.snippet || "No redacted detail reported for this node yet.";
      dom.inspSnippet.textContent = snippetText;
    }

    _copyRawTrace() {
      const lines = [];
      const m = this.model;
      for (let i = ZERO; i < m.events.length; i += ONE) {
        const ev = m.events[i];
        lines.push("[" + (ev.elapsedMs != null ? formatElapsedMs(ev.elapsedMs) : "--") + "] [" + ev.kind.toUpperCase() + "] " + ev.title + (ev.detail ? (" — " + ev.detail) : ""));
      }
      for (let i = ZERO; i < m.satellites.length; i += ONE) {
        const s = m.satellites[i];
        lines.push("[" + (s.elapsedMs != null ? formatElapsedMs(s.elapsedMs) : "--") + "] [" + s.satelliteKind.toUpperCase() + "] " + s.plainLabel + " (" + STATUS_LABELS[s.status] + ")");
      }
      const text = lines.join("\n");
      const flashLabel = (msg) => {
        this.dom.copyBtnText.textContent = msg;
        if (this.copyTimerId) window.clearTimeout(this.copyTimerId);
        this.copyTimerId = window.setTimeout(() => {
          if (!this.destroyed) this.dom.copyBtnText.textContent = "Copy Trace";
        }, TIMING_CONFIG.COPY_FEEDBACK_MS);
      };
      if (!text) {
        flashLabel("Empty");
        return;
      }
      if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
        navigator.clipboard.writeText(text).then(
          () => flashLabel("Copied"),
          () => flashLabel("Copy Ready")
        );
      } else {
        flashLabel("Copy Ready");
      }
    }

    /* ── Canvas Sizing & Hit Testing ───────────────────────────────────── */

    _resizeCanvas() {
      const wrap = this.dom.canvasWrap;
      const canvas = this.dom.canvas;
      if (!wrap || !canvas) return;
      const rect = wrap.getBoundingClientRect();
      const rawW = Math.round(rect.width || wrap.clientWidth || ZERO);
      const rawH = Math.round(rect.height || wrap.clientHeight || ZERO);
      const w = rawW > ZERO ? rawW : LIMITS_CONFIG.MIN_CANVAS_WIDTH_PX;
      const h = rawH > ZERO ? rawH : LIMITS_CONFIG.MIN_CANVAS_HEIGHT_PX;
      const dpr = clamp(window.devicePixelRatio || ONE, ONE, ORBIT_GEOMETRY.MAX_DPR);

      this.canvasWidth = w;
      this.canvasHeight = h;
      if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
        canvas.width = Math.round(w * dpr);
        canvas.height = Math.round(h * dpr);
      }
      if (this.dom.ctx) {
        this.dom.ctx.setTransform(dpr, ZERO, ZERO, dpr, ZERO, ZERO);
      }
    }

    _hitTestCanvas(clientX, clientY) {
      const rect = this.dom.canvas.getBoundingClientRect();
      if (rect.width <= ZERO || rect.height <= ZERO) return null;
      const x = (clientX - rect.left) * (this.canvasWidth / rect.width);
      const y = (clientY - rect.top) * (this.canvasHeight / rect.height);
      /* hitNodes is ordered back-to-front; iterate reverse so closest node wins */
      for (let i = this.hitNodes.length - ONE; i >= ZERO; i -= ONE) {
        const node = this.hitNodes[i];
        const dist = Math.hypot(x - node.sx, y - node.sy);
        if (dist <= node.hitRadius) {
          return node;
        }
      }
      return null;
    }

    /* ── Animation Loop Management ─────────────────────────────────────── */

    _shouldKeepAnimating() {
      if (this.destroyed || this.suspended || document.hidden || this.reducedMotion || this.view !== VIEWS.ORBIT) {
        return false;
      }
      const cameraMoving =
        Math.abs(this.camera.panX - this.camera.targetPanX) > CAMERA_CONFIG.SETTLE_POS_EPSILON ||
        Math.abs(this.camera.panY - this.camera.targetPanY) > CAMERA_CONFIG.SETTLE_POS_EPSILON ||
        Math.abs(this.camera.zoom - this.camera.targetZoom) > CAMERA_CONFIG.SETTLE_ZOOM_EPSILON;
      const hasLiveMotion = Boolean(
        this.model.activeStageId ||
        this.model.runningSatelliteCount > ZERO ||
        this.model.pendingConnection ||
        this.model.core.status === NODE_STATUS.ACTIVE ||
        this.model.core.status === NODE_STATUS.NEEDS_INPUT ||
        this.model.core.status === NODE_STATUS.PENDING_CONNECTION
      );
      return cameraMoving || hasLiveMotion || this.needsRender;
    }

    _scheduleFrame() {
      if (this.destroyed || this.suspended || document.hidden || this.reducedMotion || this.view !== VIEWS.ORBIT) {
        return;
      }
      if (this.rafId) return;
      this.rafId = window.requestAnimationFrame((ts) => this._onFrame(ts));
    }

    _stopRaf() {
      if (this.rafId) {
        window.cancelAnimationFrame(this.rafId);
        this.rafId = ZERO;
      }
      this.lastFrameMs = ZERO;
    }

    _onFrame(nowMs) {
      this.rafId = ZERO;
      if (this.destroyed || this.suspended || document.hidden || this.reducedMotion || this.view !== VIEWS.ORBIT) {
        return;
      }

      const dtSec = this.lastFrameMs > ZERO
        ? clamp((nowMs - this.lastFrameMs) / TIMING_CONFIG.MS_PER_SECOND, ZERO, TIMING_CONFIG.MAX_FRAME_DT_SEC)
        : TIMING_CONFIG.MAX_FRAME_DT_SEC * HALF;
      this.lastFrameMs = nowMs;
      this.simTimeSec += dtSec;

      if (this.cameraMode === CAMERA_MODES.AUTO && this._lightBallThrow) {
        const elapsedThrow = this.simTimeSec - this._lightBallThrow.startSec;
        const rawT = clamp(elapsedThrow / this._lightBallThrow.durationSec, ZERO, ONE);
        const easeT = rawT < HALF ? 4 * rawT * rawT * rawT : ONE - Math.pow(-TWO * rawT + TWO, 3) * HALF;
        const fw = this._lightBallThrow.fromWorld;
        const tw = this._lightBallThrow.toWorld;
        const mx = (fw.x + tw.x) * HALF;
        const mz = (fw.z + tw.z) * HALF;
        const my = (fw.y + tw.y) * HALF - ORBIT_GEOMETRY.ARC_CONTROL_LIFT;
        const inv = ONE - easeT;
        const ballPt = {
          x: inv * inv * fw.x + TWO * inv * easeT * mx + easeT * easeT * tw.x,
          y: inv * inv * fw.y + TWO * inv * easeT * my + easeT * easeT * tw.y,
          z: inv * inv * fw.z + TWO * inv * easeT * mz + easeT * easeT * tw.z
        };
        const rot = rotatePointForCamera(ballPt, CAMERA_CONFIG.BASE_YAW_Y_RAD, CAMERA_CONFIG.BASE_TILT_X_RAD);
        this.camera.targetPanX = clamp(rot.rx * CAMERA_CONFIG.AUTO_FOLLOW_PAN_FRACTION, -CAMERA_CONFIG.PAN_LIMIT_WORLD, CAMERA_CONFIG.PAN_LIMIT_WORLD);
        this.camera.targetPanY = clamp(rot.ry * CAMERA_CONFIG.AUTO_FOLLOW_PAN_FRACTION, -CAMERA_CONFIG.PAN_LIMIT_WORLD, CAMERA_CONFIG.PAN_LIMIT_WORLD);
        this.camera.targetZoom = CAMERA_CONFIG.ZOOM_FOCUS_STAGE;
        if (rawT >= ONE) {
          this._lightBallThrow = null;
          this._computeAutoCameraTarget();
        }
      } else if (this.cameraMode === CAMERA_MODES.AUTO && this.model.runningSatelliteCount === ONE) {
        this._computeAutoCameraTarget();
      }

      /* Smooth exponential spring camera interpolation */
      const lerpFactor = ONE - Math.exp(-CAMERA_CONFIG.SPRING_RATE_PER_SEC * dtSec);
      this.camera.panX += (this.camera.targetPanX - this.camera.panX) * lerpFactor;
      this.camera.panY += (this.camera.targetPanY - this.camera.panY) * lerpFactor;
      this.camera.zoom += (this.camera.targetZoom - this.camera.zoom) * lerpFactor;

      if (Math.abs(this.camera.panX - this.camera.targetPanX) <= CAMERA_CONFIG.SETTLE_POS_EPSILON) {
        this.camera.panX = this.camera.targetPanX;
      }
      if (Math.abs(this.camera.panY - this.camera.targetPanY) <= CAMERA_CONFIG.SETTLE_POS_EPSILON) {
        this.camera.panY = this.camera.targetPanY;
      }
      if (Math.abs(this.camera.zoom - this.camera.targetZoom) <= CAMERA_CONFIG.SETTLE_ZOOM_EPSILON) {
        this.camera.zoom = this.camera.targetZoom;
      }

      this.dom.zoomReadout.textContent = this.camera.zoom.toFixed(TIMING_CONFIG.DECIMAL_PLACES_ZOOM) + "x";
      this.needsRender = false;
      this._renderCanvas3D();

      if (this._shouldKeepAnimating()) {
        this._scheduleFrame();
      }
    }

    /* ── 3D Perspective Canvas Renderer ────────────────────────────────── */

    _statusRgb(status) {
      const t = this.theme;
      if (status === NODE_STATUS.ACTIVE) return t.accent;
      if (status === NODE_STATUS.COMPLETED) return t.ok;
      if (status === NODE_STATUS.NEEDS_INPUT || status === NODE_STATUS.PENDING_CONNECTION) return t.amber;
      if (status === NODE_STATUS.FAILED) return t.danger;
      return t.ink3;
    }

    _draw3DEllipse(ctx, centerWorld, rx, rz, tiltLocalRad, yawRad, tiltRad, strokeStyle, lineWidth, dashed) {
      ctx.save();
      ctx.beginPath();
      for (let i = ZERO; i <= ORBIT_GEOMETRY.RING_ELLIPSE_SEGMENTS; i += ONE) {
        const theta = (i / ORBIT_GEOMETRY.RING_ELLIPSE_SEGMENTS) * FULL_TURN_RAD;
        const lx = Math.cos(theta) * rx;
        const lz = Math.sin(theta) * rz;
        const ly = Math.sin(theta) * rx * Math.sin(tiltLocalRad) * HALF;
        const pt = projectPoint3D(
          { x: centerWorld.x + lx, y: centerWorld.y + ly, z: centerWorld.z + lz },
          this.camera,
          this.canvasWidth,
          this.canvasHeight,
          yawRad,
          tiltRad
        );
        if (i === ZERO) ctx.moveTo(pt.sx, pt.sy);
        else ctx.lineTo(pt.sx, pt.sy);
      }
      if (dashed) {
        ctx.setLineDash([ORBIT_GEOMETRY.DASH_SEG_PX, ORBIT_GEOMETRY.DASH_GAP_PX]);
      }
      ctx.strokeStyle = strokeStyle;
      ctx.lineWidth = lineWidth;
      ctx.stroke();
      ctx.restore();
    }

    _drawStageArc(ctx, fromWorld, toWorld, status, yawRad, tiltRad, arcIndex) {
      const midX = (fromWorld.x + toWorld.x) * HALF;
      const midZ = (fromWorld.z + toWorld.z) * HALF;
      const midY = (fromWorld.y + toWorld.y) * HALF - ORBIT_GEOMETRY.ARC_CONTROL_LIFT;
      const points = [];
      for (let i = ZERO; i <= ORBIT_GEOMETRY.ARC_SEGMENTS; i += ONE) {
        const t = i / ORBIT_GEOMETRY.ARC_SEGMENTS;
        const inv = ONE - t;
        const wx = inv * inv * fromWorld.x + TWO * inv * t * midX + t * t * toWorld.x;
        const wy = inv * inv * fromWorld.y + TWO * inv * t * midY + t * t * toWorld.y;
        const wz = inv * inv * fromWorld.z + TWO * inv * t * midZ + t * t * toWorld.z;
        points.push(projectPoint3D({ x: wx, y: wy, z: wz }, this.camera, this.canvasWidth, this.canvasHeight, yawRad, tiltRad));
      }

      const isActive = status === NODE_STATUS.ACTIVE;
      const isDone = status === NODE_STATUS.COMPLETED;
      const rgb = this._statusRgb(status);
      const alpha = isActive
        ? ALPHA_LEVELS.ARC_ACTIVE
        : (isDone ? ALPHA_LEVELS.ARC_COMPLETED : ALPHA_LEVELS.ARC_IDLE);

      ctx.save();
      ctx.beginPath();
      for (let i = ZERO; i < points.length; i += ONE) {
        if (i === ZERO) ctx.moveTo(points[i].sx, points[i].sy);
        else ctx.lineTo(points[i].sx, points[i].sy);
      }
      if (!isActive && !isDone) {
        ctx.setLineDash([ORBIT_GEOMETRY.DASH_SEG_PX, ORBIT_GEOMETRY.DASH_GAP_PX]);
      }
      ctx.strokeStyle = rgbaFromRgb(rgb, alpha);
      ctx.lineWidth = isActive ? ORBIT_GEOMETRY.LINE_WIDTH_ACTIVE_ARC : ORBIT_GEOMETRY.LINE_WIDTH_ARC;
      ctx.stroke();
      ctx.restore();

