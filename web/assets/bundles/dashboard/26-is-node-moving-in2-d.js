    function isNodeMovingIn2D(node) {
      const rd = getNodeReading(node);
      if (rd.isOff || rd.isUnknown) return false;
      if (isNodeFiring(node)) return true;
      if (node.id === ORBIT_HUB_ID && anyNodeFiring()) return true;
      for (let i = 0; i < edges.length; i++) {
        const e = edges[i];
        if ((e.a.id === node.id || e.b.id === node.id) && isEdgeMovingIn2D(e)) return true;
      }
      return false;
    }

    function renderSvgFallback() {
      const p = pal();
      const cx = 200;
      const cy = 175;
      const scale = 12.2;
      const haloStroke = p.isLight ? "rgba(246,247,250,0.96)" : "rgba(6,9,15,0.94)";
      let edgeSvg = "";
      let flowSvg = "";
      for (let i = 0; i < edges.length; i++) {
        const e = edges[i];
        const unk = isEdgeUnknown(e);
        const moving = isEdgeMovingIn2D(e);
        const x1n = cx + e.a.p2.x * scale;
        const y1n = cy + e.a.p2.z * scale;
        const x2n = cx + e.b.p2.x * scale;
        const y2n = cy + e.b.p2.z * scale;
        const x1 = x1n.toFixed(1);
        const y1 = y1n.toFixed(1);
        const x2 = x2n.toFixed(1);
        const y2 = y2n.toFixed(1);
        const strokeCol = unk ? p.edgeUnknown : (moving ? p.edgeHi : p.edgeBase);
        const strokeCss = hexToCss(strokeCol);
        const isCalmSvg = oState.density === "calm";
        const strokeOp = unk ? (isCalmSvg ? 0.42 : 0.55) : (moving ? (isCalmSvg ? 0.68 : 0.78) : (isCalmSvg ? 0.06 : 0.14));
        const strokeW = moving ? (isCalmSvg ? 1.55 : 1.85) : (isCalmSvg ? 0.7 : 0.9);
        edgeSvg += '<line x1="' + x1 + '" y1="' + y1 + '" x2="' + x2 + '" y2="' + y2 +
          '" stroke="' + strokeCss +
          '" stroke-opacity="' + strokeOp + '" stroke-width="' + strokeW + '"' +
          (unk ? ' stroke-dasharray="4 4"' : "") + "/>";

        if (moving && !unk) {
          // Subtle directional arrowhead mid-edge (source -> destination)
          const mx = x1n + (x2n - x1n) * 0.54;
          const my = y1n + (y2n - y1n) * 0.54;
          const ang = Math.atan2(y2n - y1n, x2n - x1n) * 180 / Math.PI;
          let pktColHex = p.edgeHi;
          if (oState.scenario === "hookblock" && e.kind === "guard") pktColHex = p.crit;
          else if (oState.scenario === "catchup" && (e.kind === "pace" || e.a.id === "claude" || e.b.id === "claude")) pktColHex = p.crit;
          else if (e.kind === "rag") pktColHex = p.info;
          else if (e.kind === "provider") pktColHex = p.gold;
          else if (e.kind === "control" || e.kind === "guard") pktColHex = p.ok;
          const pktCss = hexToCss(pktColHex);

          const mxFwd = x1 + (x2 - x1) * 0.58;
          const myFwd = y1 + (y2 - y1) * 0.58;
          const mxRev = x1 + (x2 - x1) * 0.42;
          const myRev = y1 + (y2 - y1) * 0.42;
          flowSvg += '<polygon points="4.2,0 -2.6,-2.5 -1.1,0 -2.6,2.5" fill="' + pktCss +
            '" fill-opacity="0.88" transform="translate(' + mxFwd.toFixed(1) + ',' + myFwd.toFixed(1) + ') rotate(' + ang.toFixed(1) + ')"/>';
          flowSvg += '<polygon points="4.2,0 -2.6,-2.5 -1.1,0 -2.6,2.5" fill="' + pktCss +
            '" fill-opacity="0.72" transform="translate(' + mxRev.toFixed(1) + ',' + myRev.toFixed(1) + ') rotate(' + (ang + 180).toFixed(1) + ')"/>';

          if (oState.reducedMotion) continue;
          // Bidirectional luminous comet particles (outbound source->target + inbound return)
          const pathD = "M " + x1 + " " + y1 + " L " + x2 + " " + y2;
          const pathRev = "M " + x2 + " " + y2 + " L " + x1 + " " + y1;
          const durNum = 2.1 + (i % 4) * 0.28;
          const dur = durNum.toFixed(2) + "s";
          const baseBegin = (e.seed || 0) * 1.8;
          const cometDots = [
            { r: 2.5, op: 0.96, lag: 0.00, fill: p.isLight ? pktCss : "#FFFFFF" },
            { r: 2.0, op: 0.62, lag: 0.09, fill: pktCss },
            { r: 1.5, op: 0.38, lag: 0.18, fill: pktCss },
            { r: 1.0, op: 0.19, lag: 0.27, fill: pktCss }
          ];
          for (let dir = 0; dir < 2; dir++) {
            const pStr = dir === 0 ? pathD : pathRev;
            const offset = dir === 0 ? 0 : durNum * 0.5;
            for (let ci = 0; ci < cometDots.length; ci++) {
              const cd = cometDots[ci];
              const bVal = (baseBegin + offset - cd.lag).toFixed(2) + "s";
              flowSvg += '<circle r="' + cd.r + '" fill="' + cd.fill + '" fill-opacity="' + cd.op + '">' +
                '<animateMotion dur="' + dur + '" begin="' + bVal + '" repeatCount="indefinite" path="' + pStr + '"/>' +
                '</circle>';
            }
          }
        }
      }
      const isFull = oState.labelMode === "full";
      const svgPad = isFull ? 5 : 3;
      const placedSvgBoxes = [];

      function svgCollides(box) {
        for (let bi = 0; bi < placedSvgBoxes.length; bi++) {
          const o = placedSvgBoxes[bi];
          if (
            box.x < o.x + o.w + svgPad &&
            box.x + box.w + svgPad > o.x &&
            box.y < o.y + o.h + svgPad &&
            box.y + box.h + svgPad > o.y
          ) {
            return true;
          }
        }
        return false;
      }

      const svgItems = nodes.map((n) => {
        const rd = getNodeReading(n);
        const moving = isNodeMovingIn2D(n);
        const xn = cx + n.p2.x * scale;
        const yn = cy + n.p2.z * scale;
        const r = n.shell === "core" ? 10 : (n.shell === "inner" ? 6.5 : (n.shell === "thread" ? 3.8 : 4.5));
        const isSel = n.id === oState.selectedId;
        const isCalmSvg = oState.density === "calm";
        const showLbl = oState.labelMode !== "off" && (isCalmSvg
          ? (isSel || moving || n.shell === "core" || rd.isUnknown || rd.tone === "crit")
          : (isSel || moving || n.shell === "core" || n.shell === "inner" || n.shell === "thread" || isFull));
        let priority = 200;
        if (isSel) priority = 1000;
        else if (moving) priority = 880;
        else if (n.shell === "core") priority = 840;
        else if (rd.isUnknown || rd.tone === "crit") priority = 780;
        else if (n.shell === "inner") priority = 700;
        else if (n.shell === "mid") priority = 480;
        else priority = 300;
        return { n, rd, moving, xn, yn, r, isSel, showLbl, priority };
      });

      const resolvedSvgLabels = new Map();
      const labelQueue = svgItems.filter((it) => it.showLbl).sort((a, b) => b.priority - a.priority);
      for (let li = 0; li < labelQueue.length; li++) {
        const it = labelQueue[li];
        const { n, xn, yn, r, moving, isSel } = it;
        const fontSize = moving || isSel ? 8.2 : 7.3;
        const txtW = n.label.length * (fontSize * 0.62) + (isFull ? 9 : 5);
        const txtH = isFull ? 12 : 10;
        const dx = xn - cx;
        const dy = yn - cy;
        const dist = Math.hypot(dx, dy) || 1;
        const ux = n.shell === "core" ? 0 : dx / dist;
        const uy = n.shell === "core" ? 1 : dy / dist;
        const push = r + 10;

        const baseCx = n.shell === "core" ? xn : xn + ux * (push + txtW * 0.32);
        const baseCy = n.shell === "core" ? yn + r + 10 : yn + uy * (push + txtH * 0.45);
        const candidates = [
          { x: baseCx - txtW * 0.5, y: baseCy - txtH * 0.5 },
          { x: baseCx + ux * 14 - txtW * 0.5, y: baseCy + uy * 14 - txtH * 0.5 },
          { x: baseCx - txtW * 0.5, y: baseCy - txtH * 0.5 - (txtH + svgPad) },
          { x: baseCx - txtW * 0.5, y: baseCy - txtH * 0.5 + (txtH + svgPad) },
          { x: baseCx - txtW * 0.5 - (txtW * 0.55), y: baseCy - txtH * 0.5 },
          { x: baseCx - txtW * 0.5 + (txtW * 0.55), y: baseCy - txtH * 0.5 },
          { x: baseCx - txtW * 0.5, y: baseCy - txtH * 0.5 - 2 * (txtH + svgPad) },
          { x: baseCx - txtW * 0.5, y: baseCy - txtH * 0.5 + 2 * (txtH + svgPad) }
        ];

        let chosen = null;
        for (let ci = 0; ci < candidates.length; ci++) {
          const cand = candidates[ci];
          const box = {
            x: clamp(cand.x, 6, 394 - txtW),
            y: clamp(cand.y, 12, 338 - txtH),
            w: txtW,
            h: txtH
          };
          if (!svgCollides(box)) {
            chosen = box;
            break;
          }
        }
        if (!chosen && isSel) {
          chosen = {
            x: clamp(xn - txtW * 0.5, 6, 394 - txtW),
            y: clamp(yn + r + 4, 12, 338 - txtH),
            w: txtW,
            h: txtH
          };
        }
        if (chosen) {
          placedSvgBoxes.push(chosen);
          resolvedSvgLabels.set(n.id, { box: chosen, fontSize });
        }
      }

      let nodeSvg = "";
      for (let i = 0; i < svgItems.length; i++) {
        const { n, rd, moving, xn, yn, r, isSel } = svgItems[i];
        const x = xn.toFixed(1);
        const y = yn.toFixed(1);
        const mutedOff = isNodeMutedOffline(n, rd);
        const col = hexToCss(mutedOff ? p.edgeOff : (p[rd.colorKey] || p.info));
        const pulseSvg = (moving && !mutedOff && !oState.reducedMotion)
          ? '<circle cx="' + x + '" cy="' + y + '" r="' + (r + 4.5).toFixed(1) + '" fill="none" stroke="' + col + '" stroke-width="1.4" stroke-opacity="0.72">' +
            '<animate attributeName="r" values="' + (r + 2).toFixed(1) + ';' + (r + 8).toFixed(1) + '" dur="2.1s" repeatCount="indefinite"/>' +
            '<animate attributeName="stroke-opacity" values="0.75;0.05" dur="2.1s" repeatCount="indefinite"/>' +
            '</circle>'
          : "";

        let lblSvg = "";
        const placedLbl = resolvedSvgLabels.get(n.id);
        if (placedLbl) {
          const b = placedLbl.box;
          const textX = b.x + b.w * 0.5;
          const textY = b.y + b.h - 2.6;
          lblSvg = (isFull
            ? '<rect x="' + b.x.toFixed(1) + '" y="' + b.y.toFixed(1) + '" width="' + b.w.toFixed(1) + '" height="' + b.h.toFixed(1) + '" rx="2" fill="' +
              (p.isLight ? 'rgba(246,247,250,0.92)' : 'rgba(13,17,24,0.90)') + '" stroke="' + col + '" stroke-opacity="' + (mutedOff ? '0.28' : '0.52') + '" stroke-width="0.75"/>'
            : '<rect x="' + (b.x - 2).toFixed(1) + '" y="' + b.y.toFixed(1) + '" width="' + (b.w + 4).toFixed(1) + '" height="' + b.h.toFixed(1) + '" rx="' + (b.h * 0.5).toFixed(1) + '" fill="' +
              (p.isLight ? 'rgba(246,247,250,0.88)' : 'rgba(9,13,22,0.78)') + '"/>') +
            '<text x="' + textX.toFixed(1) + '" y="' + textY.toFixed(1) +
            '" text-anchor="middle" font-family="ui-monospace,monospace" font-size="' + placedLbl.fontSize.toFixed(1) +
            '" font-weight="' + (!mutedOff && (moving || isSel) ? '600' : '400') + '" fill="currentColor" fill-opacity="' + (mutedOff ? '0.68' : (moving || isSel ? '0.96' : '0.68')) +
            '" style="pointer-events:none;paint-order:stroke;stroke:' + haloStroke + ';stroke-width:' + (isFull ? '0' : '3px') + ';stroke-linejoin:round;">' +
            String(n.label).replace(/[&<>"']/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[ch]) + "</text>";
        }

        nodeSvg += '<g data-node-id="' + escapeHtml(n.id) + '" data-muted-offline="' + (mutedOff ? 'true' : 'false') +
          '" style="cursor:pointer;' + (mutedOff ? 'opacity:0.28;filter:saturate(0.15);' : '') + '">' +
          pulseSvg +
          '<circle cx="' + x + '" cy="' + y + '" r="' + r + '" fill="' + col +
          '" fill-opacity="' + (mutedOff ? 0.28 : (rd.isOff ? 0.18 : (moving ? 0.96 : 0.34))) + '" stroke="' +
          (isSel && !mutedOff ? "#FFFFFF" : col) + '" stroke-width="' +
          (isSel ? 2.2 : (!mutedOff && moving ? 1.6 : 0.9)) + '" stroke-opacity="' + (mutedOff ? 0.35 : (moving || isSel ? 1 : 0.45)) + '"/>' +
          lblSvg +
          "</g>";
      }

      dom.svgFallback.innerHTML =
        '<svg viewBox="0 0 400 350" style="width:100%;height:100%;max-height:420px;touch-action:none;">' +
        '<g id="orb-svg-viewport" transform="' + get2DSvgTransformString() + '">' +
        '<circle cx="' + cx + '" cy="' + cy + '" r="' + (SHELL_META.inner.r2 * scale).toFixed(1) + '" fill="none" stroke="currentColor" stroke-opacity="0.14"/>' +
        '<circle cx="' + cx + '" cy="' + cy + '" r="' + (SHELL_META.mid.r2 * scale).toFixed(1) + '" fill="none" stroke="currentColor" stroke-opacity="0.12"/>' +
        '<circle cx="' + cx + '" cy="' + cy + '" r="' + (SHELL_META.outer.r2 * scale).toFixed(1) + '" fill="none" stroke="currentColor" stroke-opacity="0.10"/>' +
        edgeSvg + flowSvg + nodeSvg + "</g></svg>";

      if (!svgInteractionWired) {
        svgInteractionWired = true;
        wire2DInteraction(dom.svgFallback, true);
      }

      dom.svgFallback.querySelectorAll("[data-node-id]").forEach((el) => {
        el.addEventListener("click", () => {
          if (svgJustDragged) return;
          selectNode(el.getAttribute("data-node-id"), true);
        });
      });
      sync2DStageVisual();
    }

    function measureStage() {
      const rect = dom.stageWrap.getBoundingClientRect();
      if (rect.width > 10 && rect.height > 10) {
        viewW = dom.stageWrap.clientWidth;
        viewH = dom.stageWrap.clientHeight;
        return true;
      }
      return false;
    }

    async function initThreeEngine() {
      if (sceneBuilt && oState.webglActive) return true;
      try {
        const testCanvas = document.createElement("canvas");
        const gl = testCanvas.getContext("webgl2") || testCanvas.getContext("webgl") || testCanvas.getContext("experimental-webgl");
        if (!gl) {
          showFallback("WebGL context unavailable on this browser/GPU — showing calibrated 2D SVG visualizer.");
          return false;
        }

        // Pinned three@0.170.0 embedded in the daemon and served same-origin from /vendor/three/ (no CDN request).
        const VISUALIZER_IMPORT_TIMEOUT_MS = 10_000;
        let loadTimerId = null;
        const loadTimeout = new Promise((_, reject) => { loadTimerId = setTimeout(() => reject(new Error("local Three.js load timeout")), VISUALIZER_IMPORT_TIMEOUT_MS); });
        const mods = await Promise.race([Promise.all([import("three"), import("three/addons/controls/OrbitControls.js")]), loadTimeout]).finally(() => { if (loadTimerId !==
          null) clearTimeout(loadTimerId); });
        THREE = mods[0];
        OrbitControls = mods[1].OrbitControls;

        if (!sceneBuilt) {
          buildThreeScene();
          sceneBuilt = true;
        }
        hideFallback();
        oState.webglActive = true;
        applyThemeToScene();
        syncSceneStyles();
        updateModeHudLabels();

        if (oState.isActive) {
          resizeStage();
          if (!isAnimationPaused()) {
            startLoop();
          } else {
            renderWebGLFrame(0);
          }
        } else {
          stopLoop();
        }
        return true;
      } catch (err) {
        const msg = err && err.message ? err.message : "Unable to load Three.js WebGL module";
        showFallback("Three.js WebGL fallback active (" + msg + "). All local readings & scenarios remain interactive.");
        return false;
      }
    }

    function ensureThreeInitialized() {
      if (sceneBuilt && oState.webglActive) return Promise.resolve(true);
      if (!initPromise) {
        initPromise = initThreeEngine().then((ok) => {
          if (!ok) initPromise = null;
          return ok;
        });
      }
      return initPromise;
    }

    function buildThreeScene() {
      measureStage();

      renderer = new THREE.WebGLRenderer({
        canvas: dom.canvas,
        antialias: true,
        alpha: true,
        powerPreference: "high-performance"
      });
      renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
      renderer.setSize(viewW, viewH, false);
      renderer.toneMapping = THREE.ACESFilmicToneMapping;
      renderer.toneMappingExposure = 1.15;

      scene = new THREE.Scene();

      const initCam = getAdaptiveCamPreset(oState.mode);
      camera = new THREE.PerspectiveCamera(initCam.fov, viewW / viewH, 0.1, 240);
      camera.position.set(initCam.pos[0], initCam.pos[1], initCam.pos[2]);

      controls = new OrbitControls(camera, dom.canvas);
      controls.enableDamping = !oState.reducedMotion;
      controls.dampingFactor = 0.065;
      controls.enablePan = true;
      controls.minDistance = 8.5;
      controls.maxDistance = 54;
      controls.autoRotate = oState.autoOrbit && !oState.reducedMotion;
      controls.autoRotateSpeed = 0.52;
      controls.target.set(0, 0, 0);
      controls.touches = {
        ONE: THREE.TOUCH.ROTATE,
        TWO: THREE.TOUCH.DOLLY_PAN
      };

      controls.addEventListener("start", () => {
        oState.userInteracting = true;
        oState.tween = null;
        dom.canvas.classList.add("is-dragging");
      });
      controls.addEventListener("end", () => {
        oState.userInteracting = false;
        dom.canvas.classList.remove("is-dragging");
      });
      controls.addEventListener("change", () => {
        if (oState.isActive && isAnimationPaused() && !updatingControls) {
          renderWebGLFrame(0);
        }
      });

      raycaster = new THREE.Raycaster();

      ambientLight = new THREE.AmbientLight(0xffffff, 0.85);
      scene.add(ambientLight);

      hemiLight = new THREE.HemisphereLight(0xcbe2ff, 0x1a1e2e, 0.72);
      scene.add(hemiLight);

      corePointLight = new THREE.PointLight(0xffaa33, 3.8, 36, 1.5);
      corePointLight.position.set(0, 0, 0);
      scene.add(corePointLight);

      rimLight = new THREE.DirectionalLight(0x88c4ff, 0.9);
      rimLight.position.set(16, 22, 14);
      scene.add(rimLight);

      glowTex = createRadialTexture(
        "rgba(255,255,255,0.95)",
        "rgba(255,255,255,0.34)",
        "rgba(255,255,255,0.0)",
        128
      );
      packetTex = createRadialTexture(
        "rgba(255,255,255,1.0)",
        "rgba(255,255,255,0.58)",
        "rgba(255,255,255,0.0)",
        64
      );
      dustTex = createRadialTexture(
        "rgba(255,255,255,0.9)",
        "rgba(255,255,255,0.22)",
        "rgba(255,255,255,0.0)",
        64
      );

      buildOrbitalRings();
      buildStarDust();
      buildNodes3D();
      buildEdges3D();
      buildSelectionReticle();
      buildHtmlLabels();
      wireCanvasInteraction();
    }

