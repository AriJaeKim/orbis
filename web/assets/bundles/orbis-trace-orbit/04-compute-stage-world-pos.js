  function computeStageWorldPos(stageDef) {
    const x = Math.cos(stageDef.angleRad) * ORBIT_GEOMETRY.STAGE_RING_RADIUS_X;
    const z = Math.sin(stageDef.angleRad) * ORBIT_GEOMETRY.STAGE_RING_RADIUS_Z;
    const y = stageDef.elevationFactor * ORBIT_GEOMETRY.STAGE_RING_ELEVATION_Y;
    return { x: x, y: y, z: z };
  }

  function computeSatelliteWorldPos(sat, workerAnchor, simTimeSec, totalSatCount) {
    const useOuterConstellation = totalSatCount > ORBIT_GEOMETRY.SATELLITES_PER_LOCAL_RING;
    const ringBand = Math.floor(sat.orbitIndex / ORBIT_GEOMETRY.SATELLITES_PER_LOCAL_RING);
    const phaseOffset = (sat.orbitIndex / Math.max(ONE, totalSatCount)) * FULL_TURN_RAD;
    const angularSpeed = ORBIT_GEOMETRY.WORKER_ORBIT_BASE_SPEED_RAD +
      (sat.orbitIndex % ORBIT_GEOMETRY.SATELLITES_PER_LOCAL_RING) * ORBIT_GEOMETRY.WORKER_ORBIT_SPEED_STEP_RAD;

    const angle = sat.status === NODE_STATUS.ACTIVE
      ? (phaseOffset + simTimeSec * angularSpeed)
      : phaseOffset;

    if (useOuterConstellation) {
      const scale = sat.status === NODE_STATUS.COMPLETED ? ORBIT_GEOMETRY.WORKER_SETTLED_RADIUS_FACTOR : ONE;
      const rx = (ORBIT_GEOMETRY.WORKER_OUTER_RING_RADIUS_X + ringBand * ORBIT_GEOMETRY.WORKER_ORBIT_RING_STEP) * scale;
      const rz = (ORBIT_GEOMETRY.WORKER_OUTER_RING_RADIUS_Z + ringBand * ORBIT_GEOMETRY.WORKER_ORBIT_RING_STEP) * scale;
      const tilt = ORBIT_GEOMETRY.WORKER_ORBIT_INCLINATION_RAD * (sat.orbitIndex % TWO === ZERO ? ONE : -ONE);
      const localX = Math.cos(angle) * rx;
      const localZ = Math.sin(angle) * rz;
      const localY = Math.sin(angle) * rx * Math.sin(tilt) * HALF;
      return { x: localX, y: localY, z: localZ };
    }

    const baseR = ORBIT_GEOMETRY.WORKER_ORBIT_BASE_RADIUS + ringBand * ORBIT_GEOMETRY.WORKER_ORBIT_RING_STEP;
    const r = sat.status === NODE_STATUS.COMPLETED ? (baseR * ORBIT_GEOMETRY.WORKER_SETTLED_RADIUS_FACTOR) : baseR;
    const tilt = ORBIT_GEOMETRY.WORKER_ORBIT_INCLINATION_RAD * (sat.orbitIndex % TWO === ZERO ? ONE : -ONE);
    const dx = Math.cos(angle) * r;
    const dz = Math.sin(angle) * r;
    const dy = Math.sin(angle) * r * Math.sin(tilt);
    return {
      x: workerAnchor.x + dx,
      y: workerAnchor.y + dy,
      z: workerAnchor.z + dz
    };
  }

  function projectPoint3D(worldPt, camera, viewportW, viewportH, yawRad, tiltRad) {
    const cosY = Math.cos(yawRad);
    const sinY = Math.sin(yawRad);
    const cosX = Math.cos(tiltRad);
    const sinX = Math.sin(tiltRad);

    const rx = worldPt.x * cosY - worldPt.z * sinY;
    const rz1 = worldPt.x * sinY + worldPt.z * cosY;
    const ry = worldPt.y * cosX - rz1 * sinX;
    const rz = worldPt.y * sinX + rz1 * cosX;

    const depth = Math.max(CAMERA_CONFIG.MIN_PROJ_DEPTH, CAMERA_CONFIG.CAMERA_DEPTH_Z + rz);
    const baseScale = clamp(
      Math.min(viewportW, viewportH) / ORBIT_GEOMETRY.BASE_VIEWPORT_SCALE_REF,
      ORBIT_GEOMETRY.MIN_VIEWPORT_SCALE,
      ORBIT_GEOMETRY.MAX_VIEWPORT_SCALE
    );
    const perspScale = (CAMERA_CONFIG.PERSPECTIVE_FOCAL_LENGTH / depth) * baseScale * camera.zoom;

    const sx = viewportW * HALF + (rx - camera.panX) * perspScale;
    const sy = viewportH * HALF + (ry - camera.panY) * perspScale;

    return {
      sx: sx,
      sy: sy,
      rx: rx,
      ry: ry,
      rz: rz,
      depth: depth,
      scale: perspScale
    };
  }

  function rotatePointForCamera(worldPt, yawRad, tiltRad) {
    const cosY = Math.cos(yawRad);
    const sinY = Math.sin(yawRad);
    const cosX = Math.cos(tiltRad);
    const sinX = Math.sin(tiltRad);
    const rx = worldPt.x * cosY - worldPt.z * sinY;
    const rz1 = worldPt.x * sinY + worldPt.z * cosY;
    const ry = worldPt.y * cosX - rz1 * sinX;
    return { rx: rx, ry: ry };
  }

  /* ── Main Instance Class ─────────────────────────────────────────────── */

  class OrbisTraceOrbitInstance {
    constructor(container, opts) {
      this.container = container;
      this.opts = Object.assign({
        mode: null,
        initialView: null,
        consoleLabel: "Console / Timeline",
        pollAdhoc: false,
        syncHostGlobals: false,
        connectTraceStream: false,
        promptId: null,
        onToggleView: null,
        onSelectNode: null
      }, opts || {});

      this.destroyed = false;
      this.mode = this.opts.mode ? normalizeMode(this.opts.mode) : readDocumentMode();
      this.userPinnedView = Boolean(this.opts.initialView);
      this.view = this.opts.initialView === VIEWS.CONSOLE
        ? VIEWS.CONSOLE
        : (this.opts.initialView === VIEWS.ORBIT
          ? VIEWS.ORBIT
          : (isOrbitPrimaryMode(this.mode) ? VIEWS.ORBIT : VIEWS.CONSOLE));

      this.cameraMode = CAMERA_MODES.AUTO;
      this.camera = {
        panX: ZERO,
        panY: ZERO,
        zoom: CAMERA_CONFIG.DEFAULT_ZOOM,
        targetPanX: ZERO,
        targetPanY: ZERO,
        targetZoom: CAMERA_CONFIG.ZOOM_FIT_ALL
      };

      this.simTimeSec = ZERO;
      this.lastFrameMs = ZERO;
      this.rafId = ZERO;
      this.needsRender = true;
      this.canvasWidth = LIMITS_CONFIG.MIN_CANVAS_WIDTH_PX;
      this.canvasHeight = LIMITS_CONFIG.MIN_CANVAS_HEIGHT_PX;

      this.traceSnapshotRaw = null;
      this.adhocThreadsCache = [];
      this.subagentsCache = [];
      this.model = createEmptyTraceModel();
      this.selectedNodeId = null;
      this.hoveredNodeId = null;
      this.hitNodes = [];
      this._lastActiveStageId = null;
      this._lightBallThrow = null;

      this.activePointers = new Map();
      this.dragState = null;
      this.pinchState = null;

      this.reducedMotionMql = typeof window !== "undefined" && typeof window.matchMedia === "function"
        ? window.matchMedia("(prefers-reduced-motion: reduce)")
        : null;
      this.reducedMotion = Boolean(this.reducedMotionMql && this.reducedMotionMql.matches);

      this.theme = readLiveThemePalette(container);
      this.sseSource = null;
      this.ssePromptId = null;
      this.adhocTimerId = ZERO;
      this.hostSyncTimerId = ZERO;
      this.elapsedTimerId = ZERO;
      this.copyTimerId = ZERO;
      this.resizeObserver = null;
      this.themeObserver = null;
      this.cleanups = [];

      this._buildDom();
      this._bindEvents();
      this._syncLayoutMode();
      this._refreshTheme();

      if (this.opts.syncHostGlobals) {
        this._syncFromHostGlobals();
        this.hostSyncTimerId = fwVisibleInterval(() => {
          if (!document.hidden && !this.destroyed) this._syncFromHostGlobals();
        }, TIMING_CONFIG.HOST_SYNC_INTERVAL_MS);
      }

      if (this.opts.pollAdhoc) {
        this._pollAdhocEndpoint();
        this.adhocTimerId = fwVisibleInterval(() => {
          if (!document.hidden && !this.destroyed) this._pollAdhocEndpoint();
        }, TIMING_CONFIG.ADHOC_POLL_INTERVAL_MS);
      }

      if (this.opts.connectTraceStream && this.opts.promptId) {
        this._connectTraceSse(String(this.opts.promptId));
      }

      this.elapsedTimerId = fwVisibleInterval(() => {
        if (!document.hidden && !this.destroyed && !this.suspended && this.model.startedAtMs != null && !this.model.done && !this.model.failed) {
          this.model.elapsedMs = Math.max(ZERO, Date.now() - this.model.startedAtMs);
          this.model.core.elapsedMs = this.model.elapsedMs;
          this._renderHeader();
          if (this.selectedNodeId === "core") this._renderInspector();
        }
      }, TIMING_CONFIG.ELAPSED_TICK_MS);

      this._renderAllViews();
      this._scheduleFrame();
    }

    /* ── DOM Construction (100% safe DOM APIs, zero innerHTML, zero emojis) */

    _buildDom() {
      const root = document.createElement("section");
      root.className = "fw-oto-root";
      root.setAttribute("aria-label", "Orbis 3D Request Orbit");

      /* Header */
      const header = document.createElement("header");
      header.className = "fw-oto-header";

      const titleGroup = document.createElement("div");
      titleGroup.className = "fw-oto-title-group";

      const beacon = document.createElement("span");
      beacon.className = "fw-oto-beacon";
      beacon.setAttribute("data-status", NODE_STATUS.PENDING);
      beacon.setAttribute("aria-hidden", "true");

      const titleStack = document.createElement("div");
      titleStack.className = "fw-oto-title-stack";

      const titleRow = document.createElement("div");
      titleRow.className = "fw-oto-title-row";

      const titleEl = document.createElement("h3");
      titleEl.className = "fw-oto-title";
      titleEl.textContent = "Request Orbit";

      const elapsedEl = document.createElement("span");
      elapsedEl.className = "fw-oto-elapsed";
      elapsedEl.textContent = "Idle";

      titleRow.append(titleEl, elapsedEl);

      const subtitleEl = document.createElement("div");
      subtitleEl.className = "fw-oto-subtitle";
      subtitleEl.textContent = "Waiting for live trace telemetry";

      titleStack.append(titleRow, subtitleEl);
      titleGroup.append(beacon, titleStack);

      const controls = document.createElement("div");
      controls.className = "fw-oto-controls";

      /* Auto-Follow / Fit All toggle */
      const followBtn = document.createElement("button");
      followBtn.type = "button";
      followBtn.className = "fw-oto-btn is-active";
      followBtn.setAttribute("data-oto-action", "follow");
      followBtn.setAttribute("aria-pressed", "true");
      followBtn.title = "Toggle Auto-Follow camera and Fit All constellation view";
      const followIconWrap = document.createElement("span");
      followIconWrap.appendChild(createSvgIcon("follow"));
      const followLabel = document.createElement("span");
      followLabel.textContent = "Auto-Follow";
      followBtn.append(followIconWrap, followLabel);

      /* Zoom group */
      const zoomGroup = document.createElement("div");
      zoomGroup.className = "fw-oto-zoom-group";

      const zoomOutBtn = document.createElement("button");
      zoomOutBtn.type = "button";
      zoomOutBtn.className = "fw-oto-btn fw-oto-btn--icon";
      zoomOutBtn.setAttribute("aria-label", "Zoom out");
      zoomOutBtn.title = "Zoom out";
      zoomOutBtn.appendChild(createSvgIcon("zoomOut"));

      const zoomReadout = document.createElement("span");
      zoomReadout.className = "fw-oto-zoom-readout";
      zoomReadout.textContent = "1.0x";

      const zoomInBtn = document.createElement("button");
      zoomInBtn.type = "button";
      zoomInBtn.className = "fw-oto-btn fw-oto-btn--icon";
      zoomInBtn.setAttribute("aria-label", "Zoom in");
      zoomInBtn.title = "Zoom in";
      zoomInBtn.appendChild(createSvgIcon("zoomIn"));

      zoomGroup.append(zoomOutBtn, zoomReadout, zoomInBtn);

      /* Console / Raw Trace toggle */
      const viewToggleBtn = document.createElement("button");
      viewToggleBtn.type = "button";
      viewToggleBtn.className = "fw-oto-btn";
      viewToggleBtn.setAttribute("data-oto-action", "toggle-view");
      viewToggleBtn.setAttribute("aria-pressed", "false");
      viewToggleBtn.title = "Switch between 3D Request Orbit and Console / Raw Trace";
      const viewIconWrap = document.createElement("span");
      viewIconWrap.appendChild(createSvgIcon("console"));
      const viewLabel = document.createElement("span");
      viewLabel.textContent = "Console / Raw Trace";
      viewToggleBtn.append(viewIconWrap, viewLabel);

      controls.append(followBtn, zoomGroup, viewToggleBtn);
      header.append(titleGroup, controls);

      /* Stage Quick-Focus Rail */
      const stageRail = document.createElement("nav");
      stageRail.className = "fw-oto-stage-rail";
      stageRail.setAttribute("aria-label", "Pipeline stages");
      const stageButtons = {};
      for (let i = ZERO; i < STAGE_DEFS.length; i += ONE) {
        const def = STAGE_DEFS[i];
        const pill = document.createElement("button");
        pill.type = "button";
        pill.className = "fw-oto-stage-pill";
        pill.setAttribute("data-stage-id", def.id);
        pill.setAttribute("data-status", NODE_STATUS.PENDING);

        const dot = document.createElement("span");
        dot.className = "fw-oto-stage-dot";
        dot.setAttribute("aria-hidden", "true");

        const lbl = document.createElement("span");
        lbl.textContent = def.shortLabel;

        const badge = document.createElement("span");
        badge.className = "fw-oto-stage-badge";
        badge.textContent = "";

        pill.append(dot, lbl, badge);
        stageRail.appendChild(pill);
        stageButtons[def.id] = { pill: pill, badge: badge };
      }

      /* Main Viewport */
      const viewport = document.createElement("div");
      viewport.className = "fw-oto-viewport";

      /* 3D Canvas Wrap */
      const canvasWrap = document.createElement("div");
      canvasWrap.className = "fw-oto-canvas-wrap";

      const canvas = document.createElement("canvas");
      canvas.className = "fw-oto-canvas";
      canvas.setAttribute("role", "img");
      canvas.setAttribute("aria-label", "Interactive 3D request pipeline orbit");

      const hud = document.createElement("div");
      hud.className = "fw-oto-hud";

      const cameraPill = document.createElement("span");
      cameraPill.className = "fw-oto-hud-pill";

      const workersPill = document.createElement("span");
      workersPill.className = "fw-oto-hud-pill";
      workersPill.hidden = true;

      hud.append(cameraPill, workersPill);

      const emptyHint = document.createElement("div");
      emptyHint.className = "fw-oto-empty-hint";
      emptyHint.textContent = "Waiting for a live request trace — click any stage to inspect";

      canvasWrap.append(canvas, hud, emptyHint);

      /* Reduced-motion static fallback */
      const staticView = document.createElement("div");
      staticView.className = "fw-oto-static-view";
      staticView.hidden = true;

      const staticBanner = document.createElement("div");
      staticBanner.className = "fw-oto-static-banner";
      staticBanner.textContent = "Static orbital diagram active (reduced motion preference detected)";

      const staticDiagram = document.createElement("div");
      staticDiagram.className = "fw-oto-static-diagram";

      const staticSatsWrap = document.createElement("div");
      staticSatsWrap.className = "fw-oto-static-sats";
      staticSatsWrap.hidden = true;

      const staticSatsLabel = document.createElement("div");
      staticSatsLabel.className = "fw-oto-static-sats-label";
      staticSatsLabel.textContent = "Workers & Subagents";

      const staticSatGrid = document.createElement("div");
      staticSatGrid.className = "fw-oto-static-sat-grid";

      staticSatsWrap.append(staticSatsLabel, staticSatGrid);
      staticView.append(staticBanner, staticDiagram, staticSatsWrap);

      /* Console / Raw Trace view */
      const consoleView = document.createElement("div");
      consoleView.className = "fw-oto-console-view";
      consoleView.hidden = true;

      const consoleBar = document.createElement("div");
      consoleBar.className = "fw-oto-console-bar";

      const consoleStats = document.createElement("div");
      consoleStats.className = "fw-oto-console-stats";
      consoleStats.textContent = "0 events";

      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "fw-oto-btn";
      copyBtn.appendChild(createSvgIcon("copy"));
      const copyBtnText = document.createElement("span");
      copyBtnText.textContent = "Copy Trace";
      copyBtn.appendChild(copyBtnText);

      consoleBar.append(consoleStats, copyBtn);

      const consoleList = document.createElement("div");
      consoleList.className = "fw-oto-console-list";
      consoleList.setAttribute("role", "log");
      consoleList.setAttribute("aria-live", "polite");

      consoleView.append(consoleBar, consoleList);

      /* Glass Drill-Down Inspector Card */
      const inspector = document.createElement("aside");
      inspector.className = "fw-oto-inspector";
      inspector.setAttribute("aria-label", "Node details");
      inspector.hidden = true;

      const inspHead = document.createElement("div");
      inspHead.className = "fw-oto-inspector-head";

      const inspTitleWrap = document.createElement("div");
      inspTitleWrap.className = "fw-oto-inspector-title-wrap";

      const inspIconWrap = document.createElement("span");
      inspIconWrap.className = "fw-oto-inspector-icon-wrap";

      const inspTitleCol = document.createElement("div");
      const inspTitle = document.createElement("h4");
      inspTitle.className = "fw-oto-inspector-title";
      const inspKind = document.createElement("div");
      inspKind.className = "fw-oto-inspector-kind";
      inspTitleCol.append(inspTitle, inspKind);

      inspTitleWrap.append(inspIconWrap, inspTitleCol);

      const inspCloseBtn = document.createElement("button");
      inspCloseBtn.type = "button";
      inspCloseBtn.className = "fw-oto-btn fw-oto-btn--icon";
      inspCloseBtn.setAttribute("aria-label", "Close details");
      inspCloseBtn.appendChild(createSvgIcon("close"));

      inspHead.append(inspTitleWrap, inspCloseBtn);

      const inspStatusPill = document.createElement("span");
      inspStatusPill.className = "fw-oto-status-pill";

      const inspGrid = document.createElement("div");
      inspGrid.className = "fw-oto-inspector-grid";

      const inspSnippetWrap = document.createElement("div");
      inspSnippetWrap.className = "fw-oto-snippet-wrap";
      const inspSnippetLabel = document.createElement("div");
      inspSnippetLabel.className = "fw-oto-snippet-label";
      inspSnippetLabel.textContent = "Redacted Snippet";
      const inspSnippet = document.createElement("pre");
      inspSnippet.className = "fw-oto-snippet";
      inspSnippetWrap.append(inspSnippetLabel, inspSnippet);

      const inspActions = document.createElement("div");
      inspActions.className = "fw-oto-inspector-actions";

      const inspFocusBtn = document.createElement("button");
      inspFocusBtn.type = "button";
