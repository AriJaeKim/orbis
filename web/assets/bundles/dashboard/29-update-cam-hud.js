    function updateCamHud() {
      if (!oState.webglActive || !camera || !controls || !THREE) {
        const panMoved = Math.abs(view2d.panX) > 0.08 || Math.abs(view2d.panY) > 0.08;
        const panTxt = panMoved ? (" (" + (view2d.panX >= 0 ? "+" : "") + view2d.panX.toFixed(1) + ", " + (view2d.panY >= 0 ? "+" : "") + view2d.panY.toFixed(1) + ")") : "";
        dom.hudCam.textContent = (oState.mode === "2d" ? "2D PAN" : "PLANAR") + panTxt + " · " + view2d.zoom.toFixed(2) + "×";
        return;
      }
      if (oState.mode === "2d") {
        const panMoved = Math.abs(view2d.panX) > 0.08 || Math.abs(view2d.panY) > 0.08;
        const panTxt = panMoved ? (" (" + (view2d.panX >= 0 ? "+" : "") + view2d.panX.toFixed(1) + ", " + (view2d.panY >= 0 ? "+" : "") + view2d.panY.toFixed(1) + ")") : "";
        dom.hudCam.textContent = "2D PAN" + panTxt + " · " + view2d.zoom.toFixed(2) + "×";
        return;
      }
      const offset = new THREE.Vector3().subVectors(camera.position, controls.target);
      const dist = offset.length();
      const zoom = clamp(29.0 / Math.max(6, dist), 0.4, 4.0);
      const az = Math.round(Math.atan2(offset.x, offset.z) * 180 / Math.PI);
      const el = Math.round(Math.asin(clamp(offset.y / Math.max(0.01, dist), -1, 1)) * 180 / Math.PI);
      const sAz = (az >= 0 ? "+" : "") + az + "°";
      const sEl = (el >= 0 ? "+" : "") + el + "°";
      dom.hudCam.textContent = "AZ " + sAz + " · EL " + sEl + " · " + zoom.toFixed(2) + "×";
    }

    function renderWebGLFrame(dt) {
      if (!oState.webglActive || !renderer || !scene || !camera || !THREE) return;

      const p = pal();
      const isFlashy = oState.mode === "flashy";
      const is2D = oState.mode === "2d";
      const t = oState.time;
      const hasRealActivity = anyNodeFiring();

      const prevMix = oState.modeMix;
      if (dt > 0) {
        oState.modeMix += (oState.targetModeMix - oState.modeMix) * (1 - Math.exp(-dt * 6.5));
        if (Math.abs(oState.targetModeMix - oState.modeMix) < 0.001) {
          oState.modeMix = oState.targetModeMix;
        }
      } else {
        oState.modeMix = oState.targetModeMix;
      }

      const mix = oState.modeMix;
      const mixChanged = Math.abs(mix - prevMix) > 0.0005 || dt === 0;
      let activePulseCount = 0;

      const RING_ROTATION_SPEED_RAD_PER_SEC = {
        inner: 0.24,
        mid: -0.17,
        outer: 0.11,
        projects: -0.08
      };
      const RING_ROTATION_FLASHY_MULT = 1.45;
      const ringMotionActive = !!oState.ringMotion;
      if (ringMotionActive && dt > 0) {
        const speedMult = isFlashy ? RING_ROTATION_FLASHY_MULT : 1.0;
        Object.keys(RING_ROTATION_SPEED_RAD_PER_SEC).forEach((k) => {
          oState.ringAngles[k] = (oState.ringAngles[k] || 0) + dt * RING_ROTATION_SPEED_RAD_PER_SEC[k] * speedMult;
        });
      }

      for (let i = 0; i < nodes.length; i++) {
        const n = nodes[i];
        const nodeFiring = isNodeFiring(n);
        const shellSpin = (n.shell !== "core" && oState.ringAngles && typeof oState.ringAngles[n.shell] === "number")
          ? oState.ringAngles[n.shell]
          : 0;
        if (!n.isThread && n.shell !== "core" && typeof n.ringAngle === "number" && RING_TILTS[n.shell] && (shellSpin !== 0 || (hasRealActivity && nodeFiring && !is2D))) {
          const r3 = SHELL_META[n.shell].r3;
          const r2 = SHELL_META[n.shell].r2;
          const tilt = RING_TILTS[n.shell];
          const dAng = (hasRealActivity && nodeFiring && !is2D) ? (Math.sin(t * 0.55 + i * 0.9) * 0.018 * mix) : 0;
          const a = n.ringAngle + shellSpin + dAng;
          const p3Live = rotateTilt(Math.cos(a) * r3, 0, Math.sin(a) * r3, tilt.rx, tilt.rz);
          const p2LiveX = Math.cos(a) * r2;
          const p2LiveZ = Math.sin(a) * r2;
          n.cur.x = p2LiveX + (p3Live.x - p2LiveX) * mix;
          n.cur.y = p3Live.y * mix;
          n.cur.z = p2LiveZ + (p3Live.z - p2LiveZ) * mix;
        } else {
          n.cur.x = n.p2.x + (n.p3.x - n.p2.x) * mix;
          n.cur.y = n.p2.y + (n.p3.y - n.p2.y) * mix;
          n.cur.z = n.p2.z + (n.p3.z - n.p2.z) * mix;
        }
        n.group.position.set(n.cur.x, n.cur.y, n.cur.z);

        const rd = getNodeReading(n);
        const moving2D = is2D && isNodeMovingIn2D(n);
        const mutedOff = isNodeMutedOffline(n, rd);
        // Pulse rings ONLY appear when a node (or the hub) has real live activity.
        const shouldPulse = !mutedOff && !rd.isOff && !rd.isUnknown && (
          nodeFiring ||
          (n.id === ORBIT_HUB_ID && hasRealActivity)
        );
        if (shouldPulse) {
          activePulseCount++;
          const phase = (t * (rd.tone === "crit" ? 1.05 : (moving2D ? 0.78 : 0.65)) + i * 0.17) % 1;
          const baseR = SHELL_META[n.shell].size;
          n.pulseRing.visible = true;
          n.pulseRing.scale.setScalar(baseR * (0.95 + phase * (isFlashy ? 2.2 : (moving2D ? 1.85 : 1.55))));
          n.pulseRing.material.opacity = (1 - phase) * (p.isLight ? 0.48 : (isFlashy ? 0.68 : (moving2D ? 0.62 : 0.42)));
        } else {
          n.pulseRing.visible = false;
        }
      }
      lastActivePulseCount = activePulseCount;

      orbitalRings.forEach((r) => {
        r.pivot.rotation.x = r.spec.tilt.rx * mix;
        r.pivot.rotation.z = r.spec.tilt.rz * mix;
        const scaleR = (r.spec.r2 + (r.spec.radius - r.spec.r2) * mix) / (r.baseRadius || r.spec.radius);
        r.pivot.scale.setScalar(scaleR);
        const ringSpin = (oState.ringAngles && typeof oState.ringAngles[r.spec.key] === "number")
          ? oState.ringAngles[r.spec.key]
          : 0;
        if (r.torusMesh) r.torusMesh.rotation.y = -ringSpin;
        if (r.loopLine) r.loopLine.rotation.y = -ringSpin;
        if (r.ticksMesh) r.ticksMesh.rotation.y = -ringSpin;
        r.sweepMesh.visible = isFlashy && oState.density !== "calm" && (hasRealActivity || ringMotionActive);
        if (r.sweepMesh.visible) {
          r.sweepMesh.rotation.y = -ringSpin + t * r.spec.speed;
        }
      });

      if (mixChanged || (ringMotionActive && dt > 0) || (hasRealActivity && !is2D && dt > 0)) {
        updateEdgeCurvesGeometry();
      }

      const selNode = nodeMap[oState.selectedId];
      if (selectionReticle && selNode) {
        selectionReticle.position.set(selNode.cur.x, selNode.cur.y, selNode.cur.z);
        const s = SHELL_META[selNode.shell].size;
        selectionReticle.scale.setScalar(s * 0.95);
        selectionReticle.lookAt(camera.position);
        if (hasRealActivity) selectionReticle.rotation.z += t * 0.45;
      }

      if (starDustPoints && starDustPoints.visible && hasRealActivity) {
        starDustPoints.rotation.y = t * 0.045;
        starDustPoints.rotation.x = Math.sin(t * 0.08) * 0.06;
      }

      if (corePointLight) {
        const coreOn = nodeMap["fw-daemon"].enabled;
        const baseInt = p.isLight ? 1.8 : (isFlashy ? 4.8 : 3.5);
        corePointLight.intensity = coreOn
          ? (hasRealActivity ? baseInt * (0.88 + Math.sin(t * 2.4) * 0.14) : baseInt * 0.85)
          : 0.2;
      }

      let activePacketCount = 0;
      for (let ei = 0; ei < edges.length; ei++) {
        const edge = edges[ei];
        const active = isEdgeActive(edge);
        const unk = isEdgeUnknown(edge);
        const firingEdge = hasRealActivity && active && !unk && isEdgeFiring(edge);
        const isRel = edge.a.id === oState.selectedId || edge.b.id === oState.selectedId;

        if (edge.arrowMesh) edge.arrowMesh.visible = firingEdge;
        if (edge.arrowMeshRev) edge.arrowMeshRev.visible = firingEdge;

        let count = 0;
        if (firingEdge && edge.curve) {
          if (isFlashy) {
            count = 2;
          } else if (is2D) {
            count = 1;
          } else {
            count = isRel ? 2 : 1;
          }
        }

        let pktColor = p.edgeHi;
        if (oState.scenario === "hookblock" && edge.kind === "guard") pktColor = p.crit;
        else if (oState.scenario === "catchup" && (edge.kind === "pace" || edge.a.id === "claude" || edge.b.id === "claude")) pktColor = p.crit;
        else if (edge.kind === "rag") pktColor = p.info;
        else if (edge.kind === "provider") pktColor = p.gold;
        else if (edge.kind === "control" || edge.kind === "guard") pktColor = p.ok;
        else if (edge.kind === "pace") pktColor = p.warn;

        const speed = 0.26 + (edge.kind === "rag" ? 0.10 : 0);

        const trailOffsets = [0.022, 0.046, 0.072, 0.100];
        const trailOpBase = isFlashy ? [0.64, 0.45, 0.28, 0.14] : [0.56, 0.38, 0.23, 0.11];
        const trailScales = isFlashy ? [0.48, 0.38, 0.28, 0.20] : [0.40, 0.31, 0.23, 0.16];

        const effCount = count > 0 ? Math.min(edge.packets.length, count) : 0;
        activePacketCount += effCount;
        for (let k = 0; k < edge.packets.length; k++) {
          const pkt = edge.packets[k];
          if (k >= effCount) {
            pkt.core.visible = false;
            pkt.halo.visible = false;
            for (let ti = 0; ti < pkt.trails.length; ti++) {
              pkt.trails[ti].sprite.visible = false;
            }
            continue;
          }
          const isInbound = (k % 2) === 1;
          const phase = (t * speed + edge.seed + k / effCount) % 1;
          const u = isInbound ? (1 - phase) : phase;
          const pos = edge.curve.getPoint(u);
          pkt.core.position.copy(pos);
          pkt.halo.position.copy(pos);
          pkt.coreMat.color.setHex(p.isLight ? pktColor : 0xffffff);
          pkt.haloMat.color.setHex(pktColor);
          pkt.haloMat.blending = p.isLight ? THREE.NormalBlending : THREE.AdditiveBlending;
          pkt.haloMat.opacity = isFlashy ? (p.isLight ? 0.58 : 0.94) : (p.isLight ? 0.38 : 0.72);
          pkt.halo.scale.setScalar(isFlashy ? 0.72 : (is2D ? 0.58 : 0.52));

          pkt.core.visible = true;
          pkt.halo.visible = true;

          // Luminous comet tail (4 fading trailing particles behind each lead packet, outbound & inbound)
          for (let ti = 0; ti < pkt.trails.length; ti++) {
            const tr = pkt.trails[ti];
            const uTrail = isInbound ? ((u + trailOffsets[ti]) % 1) : ((u - trailOffsets[ti] + 1) % 1);
            tr.sprite.position.copy(edge.curve.getPoint(uTrail));
            tr.mat.color.setHex(pktColor);
            tr.mat.blending = p.isLight ? THREE.NormalBlending : THREE.AdditiveBlending;
            tr.mat.opacity = p.isLight ? trailOpBase[ti] * 0.65 : trailOpBase[ti];
            tr.sprite.scale.setScalar(trailScales[ti]);
            tr.sprite.visible = true;
          }
        }
      }
      lastActivePacketCount = activePacketCount;

      if (oState.tween && dt > 0) {
        oState.tween.elapsed += dt;
        const rawT = Math.min(1, oState.tween.elapsed / oState.tween.duration);
        const ease = 1 - Math.pow(1 - rawT, 3);
        camera.position.lerpVectors(oState.tween.startPos, oState.tween.endPos, ease);
        controls.target.lerpVectors(oState.tween.startTarget, oState.tween.endTarget, ease);
        camera.fov = oState.tween.startFov + (oState.tween.endFov - oState.tween.startFov) * ease;
        camera.updateProjectionMatrix();
        if (rawT >= 1) oState.tween = null;
      }

      if (is2D) {
        if (controls) controls.enabled = false;
        if (!oState.tween) {
          if (view2d.tween && dt > 0) {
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
          }
          if (dom.stageWrap) {
            dom.stageWrap.setAttribute("data-pan-x", view2d.panX.toFixed(2));
            dom.stageWrap.setAttribute("data-pan-y", view2d.panY.toFixed(2));
            dom.stageWrap.setAttribute("data-zoom", view2d.zoom.toFixed(3));
          }
          apply2DCameraImmediate();
        }
      } else {
        if (controls) {
          controls.enabled = true;
          controls.autoRotate = oState.autoOrbit && !oState.userInteracting && !oState.tween && !isAnimationPaused();
          controls.autoRotateSpeed = isFlashy ? 0.85 : 0.48;
          controls.enableRotate = true;
          updateOrbitControls();
        }
      }

      renderer.render(scene, camera);
      updateHtmlLabels();
      updateCamHud();
    }

    function isOrbisTabActive() {
      if (!oState.isActive || document.hidden === true) return false;
      const tabEl = document.getElementById("tab-constellation") || document.getElementById("tab-orbis");
      return !tabEl || tabEl.classList.contains("is-active");
    }

    function isAnimationPaused() {
      return !isOrbisTabActive() || oState.manualPaused || oState.docHidden || oState.reducedMotion;
    }

    function startLoop() {
      if (oState.mode === "flowchart") return;
      if (oState.rafId || isAnimationPaused() || !oState.webglActive) return;
      oState.lastFrameTs = performance.now();
      oState.rafId = requestAnimationFrame(tick);
    }

    function stopLoop() {
      if (oState.rafId) {
        cancelAnimationFrame(oState.rafId);
        oState.rafId = 0;
      }
      if (view2d && view2d.svgRaf) {
        cancelAnimationFrame(view2d.svgRaf);
        view2d.svgRaf = 0;
      }
    }

    function tick(ts) {
      oState.rafId = 0;
      if (oState.mode === "flowchart") return;
      if (isAnimationPaused() || !oState.webglActive) {
        updateMotionUi();
        return;
      }
      const dt = Math.min(0.05, Math.max(0.001, (ts - oState.lastFrameTs) / 1000));
      oState.lastFrameTs = ts;
      oState.time += dt;

      const instFps = 1 / dt;
      oState.fpsSmooth = oState.fpsSmooth * 0.92 + instFps * 0.08;
      if (Math.floor(oState.time * 3) !== Math.floor((oState.time - dt) * 3)) {
        dom.hudFps.textContent = Math.round(oState.fpsSmooth) + " FPS";
      }

      renderWebGLFrame(dt);
      if (!isAnimationPaused() && oState.webglActive) {
        oState.rafId = requestAnimationFrame(tick);
      }
    }

    function requestRenderOnce() {
      if (!isOrbisTabActive()) return;
      if (oState.mode === "flowchart") return;
      if (!oState.webglActive) {
        if (dom.svgFallback.classList.contains("is-visible")) renderSvgFallback();
        return;
      }
      if (isAnimationPaused()) {
        renderWebGLFrame(0);
      } else if (!oState.rafId) {
        startLoop();
      }
    }

    let resizeStageRafId = 0;
    function scheduleResizeStage() {
      if (resizeStageRafId || !isOrbisTabActive()) return;
      resizeStageRafId = requestAnimationFrame(() => {
        resizeStageRafId = 0;
        if (isOrbisTabActive()) resizeStage();
      });
    }
    if (dom.stageWrap) {
      new ResizeObserver(scheduleResizeStage).observe(dom.stageWrap);
      window.addEventListener("fw-ui-scale-change", scheduleResizeStage);
      window.visualViewport?.addEventListener("resize", scheduleResizeStage);
    }
    function resizeStage() {
      if (!isOrbisTabActive()) return;
      measureStage();
      if (oState.webglActive && renderer && camera) {
        camera.aspect = viewW / viewH;
        camera.updateProjectionMatrix();
        renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
        renderer.setSize(viewW, viewH, false);
        renderWebGLFrame(0);
      }
    }

    function updateModeHudLabels() {
      const labels = {
        "2d": "2D MOTION · " + nodes.length + " NODES",
        "3d": "3D ORBIS · " + nodes.length + " NODES",
        flashy: "3D FLASHY · " + nodes.length + " NODES",
        flowchart: "PM FLOWCHART"
      };
      dom.hudRenderer.textContent = oState.webglActive ? labels[oState.mode] : ("FALLBACK SVG · " + nodes.length + " NODES");
      dom.hudHint.textContent = oState.mode === "2d"
        ? "DRAG PAN · WHEEL/PINCH ZOOM · TAP NODE"
        : "DRAG ORBIS · PINCH ZOOM · TAP NODE";
    }

    const FLOWCHART_IS_DEMO = false;

    function renderFlowchartView(data) {
      const mount = dom.flowchartMount;
      const render = window.renderPmAnimatedFlowchart ?? window.renderOrbisFlowchart;
      if (!mount || typeof render !== "function") return;
      let snap = data || lastLiveData;
      if (!snap) {
        try { snap = liveData; } catch (_) { snap = null; }
      }
      if (!snap) return;
      try {
        render(mount, snap, FLOWCHART_IS_DEMO);
      } catch (err) {
        console.warn("Orbis flowchart render failed", err);
      }
    }

    function setFlowchartVisible(on) {
      if (dom.flowchartMount) dom.flowchartMount.hidden = !on;
      if (dom.stageWrap) dom.stageWrap.classList.toggle("is-flowchart", on);
    }

    /* Orbis toolbar taxonomy: Type (Visualizer | Flow Chart) x Dimension (2D | 3D | 3D Flashy).
     * Both selects resolve to the single oState.mode value that setMode already owns. */
    const ORB_TYPE_FLOWCHART = "flowchart";
    const ORB_DEFAULT_VISUALIZER_MODE = "3d";
    let orbLastVisualizerMode = ORB_DEFAULT_VISUALIZER_MODE;

    function syncOrbTaxonomySelects(mode) {
      const typeSel = $("orb-type-select");
      const dimSel = $("orb-dim-select");
      const isFlow = mode === ORB_TYPE_FLOWCHART;
      if (!isFlow) orbLastVisualizerMode = mode;
      if (typeSel) typeSel.value = isFlow ? ORB_TYPE_FLOWCHART : "constellation";
      if (dimSel) {
        if (!isFlow) dimSel.value = mode;
        dimSel.disabled = isFlow;
        dimSel.hidden = isFlow;
      }
    }

