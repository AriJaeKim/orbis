    function getNodeReading(node) {
      if (!node.enabled) {
        return {
          status: "OFF (MANUAL)",
          tone: "off",
          loadText: "OFF",
          latText: "—",
          isUnknown: false,
          isOff: true,
          colorKey: "unknown"
        };
      }
      if (node.id !== "fw-daemon" && !getReachableEnabledSet().has(node.id)) {
        return {
          status: "OFF (DEPENDENCY)",
          tone: "off",
          loadText: "DEP OFF",
          latText: "—",
          isUnknown: false,
          isOff: true,
          colorKey: "unknown"
        };
      }
      const st = liveNodeState[node.id];
      if (!st) {
        return {
          status: "LOADING",
          tone: "unknown",
          loadText: "…",
          latText: "—",
          isUnknown: true,
          isOff: false,
          colorKey: "unknown"
        };
      }
      return st;
    }

    function isNodeOfflineLike(node, rd) {
      if (!node || !node.enabled) return true;
      if (!rd) return false;
      if (rd.isOff || rd.tone === "off") return true;
      const st = String(rd.status || "").trim().toLowerCase();
      const ld = String(rd.loadText || "").trim().toLowerCase();
      return (
        st === "off" || st === "offline" || st === "stopped" || st === "disabled" || st === "paused" ||
        st === "muted (ui)" || ld === "off" || ld === "offline" || ld === "stopped" || ld === "paused"
      );
    }

    function isNodeMutedOffline(node, rd) {
      return !!oState.muteOffline && isNodeOfflineLike(node, rd);
    }

    function isEdgeUnknown(edge) {
      return getNodeReading(edge.a).isUnknown || getNodeReading(edge.b).isUnknown;
    }

    function isEdgeActive(edge) {
      if (!edge.a.enabled || !edge.b.enabled) return false;
      const ra = getNodeReading(edge.a);
      const rb = getNodeReading(edge.b);
      if (ra.isOff || rb.isOff || ra.isUnknown || rb.isUnknown) return false;
      if (oState.scenario === "catchup") return edge.a.shell === "inner" || edge.b.shell === "inner";
      if (oState.scenario === "rag") return edge.a.id === "gate-queue" || edge.b.id === "gate-queue" || edge.a.id === "rag" || edge.b.id === "rag";
      if (oState.scenario === "hookblock") return edge.a.id === "hooks" || edge.b.id === "hooks" || edge.a.id === "ledger" || edge.b.id === "ledger";
      if (oState.scenario === "unknown") return false;
      return true;
    }

    function pal() {
      const base = THEME_PALETTES[oState.theme] || THEME_PALETTES.dark;
      return oState.customPalette ? Object.assign({}, base, oState.customPalette) : base;
    }

    function computeOnlineAndFlow() {
      let onlineCount = 0;
      let unknownCount = 0;
      for (let i = 0; i < nodes.length; i++) {
        const rd = getNodeReading(nodes[i]);
        if (rd.isUnknown) unknownCount++;
        else if (!rd.isOff && nodes[i].enabled) onlineCount++;
      }
      return { onlineCount, unknownCount, flowText: liveOrbitKpis.flowText };
    }

    /* 3. Three.js WebGL Engine (Importmap + Graceful 2D SVG Fallback) */
    let THREE = null;
    let OrbitControls = null;
    let renderer = null;
    let scene = null;
    let camera = null;
    let controls = null;
    let raycaster = null;
    let ambientLight = null;
    let hemiLight = null;
    let corePointLight = null;
    let rimLight = null;
    let selectionReticle = null;
    let starDustPoints = null;
    let orbitalRings = [];
    let hitMeshes = [];
    let glowTex = null;
    let packetTex = null;
    let dustTex = null;
    let viewW = 366;
    let viewH = 420;
    let sceneBuilt = false;
    let initPromise = null;
    let interactionWired = false;
    let svgInteractionWired = false;
    let svgJustDragged = false;

    const view2d = {
      panX: 0,
      panY: 0,
      zoom: 1.0,
      minZoom: 0.55,
      maxZoom: 2.6,
      tween: null,
      svgRaf: 0
    };

    function get2DSvgTransformString() {
      const cx = 200;
      const cy = 175;
      const scale = 12.2;
      const tx = cx + view2d.panX * scale * view2d.zoom;
      const ty = cy + view2d.panY * scale * view2d.zoom;
      return "translate(" + tx.toFixed(2) + "," + ty.toFixed(2) + ") scale(" + view2d.zoom.toFixed(4) + ") translate(" + (-cx) + "," + (-cy) + ")";
    }

    function get2DWorldPerPx(zoomVal) {
      const z = clamp(zoomVal, view2d.minZoom, view2d.maxZoom);
      if (oState.webglActive && camera && oState.mode === "2d") {
        const preset = getAdaptiveCamPreset("2d");
        const camY = preset.pos[1] / z;
        const rect = dom.canvas ? dom.canvas.getBoundingClientRect() : dom.stageWrap.getBoundingClientRect();
        const h = Math.max(120, rect.height || viewH || 360);
        const visH = 2 * camY * Math.tan((preset.fov * Math.PI / 180) * 0.5);
        return visH / h;
      }
      const svgEl = dom.svgFallback ? dom.svgFallback.querySelector("svg") : null;
      const rect = svgEl ? svgEl.getBoundingClientRect() : dom.stageWrap.getBoundingClientRect();
      const w = Math.max(120, rect.width || viewW || 360);
      const h = Math.max(120, rect.height || viewH || 350);
      const svgUnitPerPx = Math.max(400 / w, 350 / h);
      return (svgUnitPerPx / 12.2) / z;
    }

    function apply2DCameraImmediate() {
      if (!oState.webglActive || !camera || !controls || !THREE || oState.mode !== "2d") return;
      const preset = getAdaptiveCamPreset("2d");
      const camY = preset.pos[1] / clamp(view2d.zoom, view2d.minZoom, view2d.maxZoom);
      const tx = -view2d.panX;
      const tz = -view2d.panY;
      camera.fov = preset.fov;
      camera.updateProjectionMatrix();
      camera.position.set(tx, camY, tz + 0.04);
      controls.target.set(tx, 0, tz);
      camera.lookAt(tx, 0, tz);
    }

    function sync2DStageVisual() {
      if (dom.stageWrap) {
        dom.stageWrap.setAttribute("data-pan-x", view2d.panX.toFixed(2));
        dom.stageWrap.setAttribute("data-pan-y", view2d.panY.toFixed(2));
        dom.stageWrap.setAttribute("data-zoom", view2d.zoom.toFixed(3));
      }
      if (dom.svgFallback) {
        const vp = dom.svgFallback.querySelector("#orb-svg-viewport");
        if (vp) vp.setAttribute("transform", get2DSvgTransformString());
      }
      if (oState.webglActive && oState.mode === "2d" && camera && controls) {
        apply2DCameraImmediate();
        if (oState.isActive && isAnimationPaused()) {
          renderWebGLFrame(0);
        }
      }
      updateCamHud();
    }

    function zoom2DAtClientPoint(nextZoomRaw, clientX, clientY) {
      const prevZoom = view2d.zoom;
      const nextZoom = clamp(nextZoomRaw, view2d.minZoom, view2d.maxZoom);
      if (Math.abs(nextZoom - prevZoom) < 0.0001) return;
      const targetEl = (oState.webglActive && oState.mode === "2d") ? dom.canvas : (dom.svgFallback.querySelector("svg") || dom.svgFallback);
      const rect = targetEl ? targetEl.getBoundingClientRect() : dom.stageWrap.getBoundingClientRect();
      const cxPx = rect.left + rect.width * 0.5;
      const cyPx = rect.top + rect.height * 0.5;
      const dxPx = (typeof clientX === "number" ? clientX : cxPx) - cxPx;
      const dyPx = (typeof clientY === "number" ? clientY : cyPx) - cyPx;
      const wpp1 = get2DWorldPerPx(prevZoom);
      const wpp2 = get2DWorldPerPx(nextZoom);
      view2d.panX = clamp(view2d.panX - dxPx * (wpp1 - wpp2), -24, 24);
      view2d.panY = clamp(view2d.panY - dyPx * (wpp1 - wpp2), -24, 24);
      view2d.zoom = nextZoom;
      sync2DStageVisual();
    }

    function start2DViewTween(targetPanX, targetPanY, targetZoom, duration) {
      const endPanX = clamp(targetPanX, -24, 24);
      const endPanY = clamp(targetPanY, -24, 24);
      const endZoom = clamp(targetZoom, view2d.minZoom, view2d.maxZoom);
      if (view2d.svgRaf) {
        cancelAnimationFrame(view2d.svgRaf);
        view2d.svgRaf = 0;
      }
      const dur = duration || 0.36;
      if (oState.reducedMotion || (oState.webglActive && isAnimationPaused())) {
        view2d.tween = null;
        view2d.panX = endPanX;
        view2d.panY = endPanY;
        view2d.zoom = endZoom;
        sync2DStageVisual();
        return;
      }
      view2d.tween = {
        elapsed: 0,
        duration: dur,
        startPanX: view2d.panX,
        startPanY: view2d.panY,
        startZoom: view2d.zoom,
        endPanX,
        endPanY,
        endZoom
      };
      if (!oState.webglActive) {
        if (view2d.svgRaf) {
          cancelAnimationFrame(view2d.svgRaf);
          view2d.svgRaf = 0;
        }
        let lastTs = performance.now();
        const stepSvg = (ts) => {
          view2d.svgRaf = 0;
          if (!view2d.tween || !isOrbisTabActive()) return;
          const dt = Math.min(0.05, Math.max(0.001, (ts - lastTs) / 1000));
          lastTs = ts;
          view2d.tween.elapsed += dt;
          const rawT = Math.min(1, view2d.tween.elapsed / view2d.tween.duration);
          const ease = 1 - Math.pow(1 - rawT, 3);
          view2d.panX = view2d.tween.startPanX + (view2d.tween.endPanX - view2d.tween.startPanX) * ease;
          view2d.panY = view2d.tween.startPanY + (view2d.tween.endPanY - view2d.tween.startPanY) * ease;
          view2d.zoom = view2d.tween.startZoom + (view2d.tween.endZoom - view2d.tween.startZoom) * ease;
          if (rawT >= 1) {
            view2d.panX = view2d.tween.endPanX;
            view2d.panY = view2d.tween.endPanY;
            view2d.zoom = view2d.tween.endZoom;
            view2d.tween = null;
          }
          sync2DStageVisual();
          if (view2d.tween && isOrbisTabActive()) view2d.svgRaf = requestAnimationFrame(stepSvg);
        };
        if (isOrbisTabActive()) view2d.svgRaf = requestAnimationFrame(stepSvg);
      }
    }

    function wire2DInteraction(targetEl, isSvg) {
      if (!targetEl) return;
      const pointers = new Map();
      let downX = 0;
      let downY = 0;
      let downTime = 0;
      let movedDist = 0;
      let wasPinching = false;
      let prevPinchDist = 0;
      let prevPinchMid = null;
      let lastEmptyTap = 0;

      const is2DActive = () => isSvg ? dom.svgFallback.classList.contains("is-visible") : (oState.webglActive && oState.mode === "2d");

      targetEl.addEventListener("pointerdown", (ev) => {
        if (!is2DActive()) return;
        if (ev.pointerType === "mouse" && ev.button !== 0) return;
        view2d.tween = null;
        oState.tween = null;
        pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
        if (pointers.size === 1) {
          downX = ev.clientX;
          downY = ev.clientY;
          downTime = performance.now();
          movedDist = 0;
          wasPinching = false;
          prevPinchDist = 0;
          prevPinchMid = null;
          svgJustDragged = false;
        } else if (pointers.size === 2) {
          wasPinching = true;
          const pts = Array.from(pointers.values());
          prevPinchDist = Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y) || 1;
          prevPinchMid = { x: (pts[0].x + pts[1].x) * 0.5, y: (pts[0].y + pts[1].y) * 0.5 };
        }
        try {
          if (targetEl.setPointerCapture) targetEl.setPointerCapture(ev.pointerId);
        } catch (_) {}
      });

      targetEl.addEventListener("pointermove", (ev) => {
        if (!is2DActive() || !pointers.has(ev.pointerId)) return;
        const prev = pointers.get(ev.pointerId);
        const dx = ev.clientX - prev.x;
        const dy = ev.clientY - prev.y;
        pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });

        if (pointers.size === 1 && !wasPinching) {
          movedDist = Math.max(movedDist, Math.hypot(ev.clientX - downX, ev.clientY - downY));
          if (movedDist >= 6) {
            oState.userInteracting = true;
            svgJustDragged = true;
            targetEl.classList.add("is-dragging");
            const wpp = get2DWorldPerPx(view2d.zoom);
            view2d.panX = clamp(view2d.panX + dx * wpp, -24, 24);
            view2d.panY = clamp(view2d.panY + dy * wpp, -24, 24);
            sync2DStageVisual();
          }
        } else if (pointers.size >= 2) {
          wasPinching = true;
          svgJustDragged = true;
          oState.userInteracting = true;
          targetEl.classList.add("is-dragging");
          const pts = Array.from(pointers.values());
          const curDist = Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y) || 1;
          const curMid = { x: (pts[0].x + pts[1].x) * 0.5, y: (pts[0].y + pts[1].y) * 0.5 };
          if (prevPinchMid) {
            const wpp = get2DWorldPerPx(view2d.zoom);
            view2d.panX = clamp(view2d.panX + (curMid.x - prevPinchMid.x) * wpp, -24, 24);
            view2d.panY = clamp(view2d.panY + (curMid.y - prevPinchMid.y) * wpp, -24, 24);
          }
          if (prevPinchDist > 4) {
            zoom2DAtClientPoint(view2d.zoom * (curDist / prevPinchDist), curMid.x, curMid.y);
          } else {
            sync2DStageVisual();
          }
          prevPinchDist = curDist;
          prevPinchMid = curMid;
        }
      });

      const finishPointer = (ev, cancelled) => {
        if (!pointers.has(ev.pointerId)) return;
        pointers.delete(ev.pointerId);
        try {
          if (targetEl.releasePointerCapture && targetEl.hasPointerCapture && targetEl.hasPointerCapture(ev.pointerId)) {
            targetEl.releasePointerCapture(ev.pointerId);
          }
        } catch (_) {}
        if (pointers.size < 2) {
          prevPinchDist = 0;
          prevPinchMid = null;
        }
        if (pointers.size === 0) {
          oState.userInteracting = false;
          targetEl.classList.remove("is-dragging");
          const elapsed = performance.now() - downTime;
          if (!cancelled && !wasPinching && movedDist < 6 && elapsed < 450 && is2DActive() && isSvg) {
            const nodeEl = ev.target && ev.target.closest ? ev.target.closest("[data-node-id]") : null;
            if (nodeEl) {
              selectNode(nodeEl.getAttribute("data-node-id"), true);
              lastEmptyTap = 0;
            } else {
              const now = performance.now();
              if (now - lastEmptyTap < 330) {
                resetCamera();
                lastEmptyTap = 0;
              } else {
                lastEmptyTap = now;
              }
            }
          }
          setTimeout(() => { svgJustDragged = false; }, 40);
        }
      };

      targetEl.addEventListener("pointerup", (ev) => finishPointer(ev, false));
      targetEl.addEventListener("pointercancel", (ev) => finishPointer(ev, true));

      targetEl.addEventListener("wheel", (ev) => {
        if (!is2DActive()) return;
        ev.preventDefault();
        view2d.tween = null;
        oState.tween = null;
        const delta = Math.max(-180, Math.min(180, ev.deltaY));
        const factor = Math.exp(-delta * 0.0018);
        zoom2DAtClientPoint(view2d.zoom * factor, ev.clientX, ev.clientY);
      }, { passive: false });

      targetEl.addEventListener("dblclick", (ev) => {
        if (!is2DActive()) return;
        if (isSvg && ev.target && ev.target.closest && ev.target.closest("[data-node-id]")) return;
        resetCamera();
      });
    }

    const CAM_PRESET_3D = { pos: [15.5, 11.8, 22.8], target: [0, 0, 0], fov: 44 };
    const CAM_PRESET_2D = { pos: [0, 34.5, 0.04], target: [0, 0, 0], fov: 36 };

    function getAdaptiveCamPreset(mode) {
      const base = mode === "2d" ? CAM_PRESET_2D : CAM_PRESET_3D;
      const aspect = viewW / Math.max(1, viewH);
      const portraitMul = aspect < 1.0 ? clamp(1.06 / Math.max(0.68, aspect), 1.0, 1.48) : 1.0;
      return {
        pos: [base.pos[0] * portraitMul, base.pos[1] * portraitMul, base.pos[2] * portraitMul],
        target: base.target.slice(),
        fov: base.fov
      };
    }

    function createRadialTexture(innerRgba, midRgba, outerRgba, size) {
      const sz = size || 128;
      const c = document.createElement("canvas");
      c.width = sz;
      c.height = sz;
      const g = c.getContext("2d");
      const half = sz * 0.5;
      const grad = g.createRadialGradient(half, half, 0, half, half, half);
      grad.addColorStop(0.0, innerRgba);
      grad.addColorStop(0.32, midRgba);
      grad.addColorStop(1.0, outerRgba);
      g.fillStyle = grad;
      g.fillRect(0, 0, sz, sz);
      const tex = new THREE.CanvasTexture(c);
      tex.needsUpdate = true;
      return tex;
    }

    function showFallback(reason) {
      oState.webglActive = false;
      stopLoop();
      dom.fallbackMsg.textContent = reason;
      dom.fallbackBanner.classList.add("is-visible");
      dom.canvas.style.display = "none";
      dom.labelLayer.style.display = "none";
      dom.svgFallback.classList.add("is-visible");
      dom.hudRenderer.textContent = "FALLBACK SVG · " + nodes.length + " NODES";
      dom.hudFps.textContent = "SVG";
      renderSvgFallback();
    }

    function hideFallback() {
      dom.fallbackBanner.classList.remove("is-visible");
      dom.canvas.style.display = "block";
      dom.labelLayer.style.display = "block";
      dom.svgFallback.classList.remove("is-visible");
    }

    function isEdgeMovingIn2D(edge) {
      if (!isEdgeActive(edge)) return false;
      if (!isEdgeFiring(edge)) return false;
      const isRel = edge.a.id === oState.selectedId || edge.b.id === oState.selectedId;
      if (isRel) return true;
      if (edge.kind === "provider") return true;
      if (oState.scenario === "rag" && edge.kind === "rag") return true;
      if (oState.scenario === "catchup" && (edge.kind === "pace" || edge.a.id === "claude" || edge.b.id === "claude")) return true;
      if (oState.scenario === "hookblock" && edge.kind === "guard") return true;
      return false;
    }

