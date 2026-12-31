    function wireCanvasInteraction() {
      if (interactionWired) return;
      interactionWired = true;
      wire2DInteraction(dom.canvas, false);
      let downX = 0;
      let downY = 0;
      let downTime = 0;
      let lastEmptyTap = 0;

      function getHitNodeId(clientX, clientY) {
        if (!raycaster || !camera || !THREE) return null;
        const rect = dom.canvas.getBoundingClientRect();
        if (!rect.width || !rect.height) return null;
        const ndc = new THREE.Vector2(
          ((clientX - rect.left) / rect.width) * 2 - 1,
          -((clientY - rect.top) / rect.height) * 2 + 1
        );
        raycaster.setFromCamera(ndc, camera);
        const hits = raycaster.intersectObjects(hitMeshes, false);
        return hits.length > 0 ? hits[0].object.userData.nodeId : null;
      }

      dom.canvas.addEventListener("pointerdown", (ev) => {
        downX = ev.clientX;
        downY = ev.clientY;
        downTime = performance.now();
      });

      dom.canvas.addEventListener("pointermove", (ev) => {
        if (!oState.isActive || oState.userInteracting || ev.pointerType === "touch") return;
        const hitId = getHitNodeId(ev.clientX, ev.clientY);
        if (hitId !== oState.hoveredId) {
          oState.hoveredId = hitId;
          dom.canvas.classList.toggle("is-hovering", !!hitId);
          if (isAnimationPaused()) renderWebGLFrame(0);
        }
      });

      dom.canvas.addEventListener("pointerleave", () => {
        if (oState.hoveredId) {
          oState.hoveredId = null;
          dom.canvas.classList.remove("is-hovering");
          if (oState.isActive && isAnimationPaused()) renderWebGLFrame(0);
        }
      });

      dom.canvas.addEventListener("pointerup", (ev) => {
        const moved = Math.hypot(ev.clientX - downX, ev.clientY - downY);
        const elapsed = performance.now() - downTime;
        const maxTapDist = oState.mode === "2d" ? 6 : 8;
        if (moved < maxTapDist && elapsed < 450) {
          const hitId = getHitNodeId(ev.clientX, ev.clientY);
          if (hitId) {
            selectNode(hitId, true);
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
      });
    }

    function applyThemeToScene() {
      if (!oState.webglActive || !renderer || !THREE) return;
      const p = pal();
      renderer.setClearColor(p.clearHex, p.clearAlpha);
      if (ambientLight) ambientLight.intensity = p.ambientIntensity;
      if (hemiLight) {
        hemiLight.color.setHex(p.isLight ? 0xffffff : 0xcbe2ff);
        hemiLight.groundColor.setHex(p.isLight ? 0xd8d8d0 : 0x1a1e2e);
        hemiLight.intensity = p.isLight ? 0.95 : 0.72;
      }
      if (corePointLight) {
        corePointLight.color.setHex(p.gold);
        corePointLight.intensity = p.isLight ? 1.8 : 3.8;
      }

      orbitalRings.forEach((r) => {
        const col = r.spec.key === "inner"
          ? p.ringInner
          : (r.spec.key === "mid" ? p.ringMid : (r.spec.key === "projects" ? p.violet : p.ringOuter));
        r.torusMat.color.setHex(col);
        r.loopMat.color.setHex(col);
        r.tickMat.color.setHex(col);
        r.sweepMat.color.setHex(r.spec.key === "inner" ? p.gold : (r.spec.key === "mid" ? p.info : p.ok));
      });

      if (starDustPoints) {
        starDustPoints.material.blending = p.isLight ? THREE.NormalBlending : THREE.AdditiveBlending;
        starDustPoints.material.needsUpdate = true;
      }

      if (selectionReticle) {
        selectionReticle.userData.rMat.color.setHex(p.accent);
        selectionReticle.userData.rMat2.color.setHex(p.gold);
      }
    }

    function syncSceneStyles() {
      if (!oState.webglActive || !THREE) {
        if (dom.svgFallback.classList.contains("is-visible")) renderSvgFallback();
        return;
      }
      const p = pal();
      const isFlashy = oState.mode === "flashy";
      const is2D = oState.mode === "2d";
      const isCalm = oState.density === "calm";

      for (let i = 0; i < nodes.length; i++) {
        const node = nodes[i];
        const rd = getNodeReading(node);
        const colHex = p[rd.colorKey] !== undefined ? p[rd.colorKey] : p.info;
        const isSel = node.id === oState.selectedId;
        const isCore = node.shell === "core";
        const moving2D = is2D && isNodeMovingIn2D(node);
        const idle2D = is2D && !moving2D && !rd.isOff && !rd.isUnknown;
        const mutedOff = isNodeMutedOffline(node, rd);
        const isAlertOrActive = isSel || isCore || moving2D || rd.tone === "crit" || rd.isUnknown || (node.ringGroup === "providers" && !rd.isOff && rd.load > 35);
        const calmQuiet = isCalm && !isAlertOrActive && !mutedOff;

        if (mutedOff) {
          node.coreMesh.material.color.setHex(p.edgeOff);
          node.coreMesh.material.emissive.setHex(0x000000);
          node.coreMesh.material.emissiveIntensity = 0.0;
          node.coreMesh.material.transparent = true;
          node.coreMesh.material.opacity = 0.28;

          node.haloMesh.material.color.setHex(p.edgeOff);
          node.haloMesh.material.opacity = 0.0;
          node.haloMesh.visible = false;

          node.glowSprite.material.opacity = 0.0;
          node.glowSprite.visible = false;

          node.pulseRing.visible = false;
        } else {
          node.coreMesh.material.color.setHex(rd.isOff ? p.edgeOff : colHex);
          node.coreMesh.material.emissive.setHex(rd.isOff ? 0x000000 : colHex);
          node.coreMesh.material.emissiveIntensity = rd.isOff
            ? 0.05
            : (rd.isUnknown
              ? 0.25
              : (is2D
                ? (moving2D ? (isCore ? 1.8 : 1.45) : 0.22)
                : (isCore ? (isFlashy ? 1.95 : 1.35) : (isFlashy ? 1.15 : 0.72))));
          node.coreMesh.material.opacity = 1.0;

          node.haloMesh.visible = true;
          node.haloMesh.material.color.setHex(rd.isOff ? p.edgeOff : colHex);
          node.haloMesh.material.opacity = rd.isOff
            ? 0.12
            : (rd.isUnknown
              ? 0.16
              : (is2D
                ? (moving2D ? 0.44 : 0.08)
                : (isCore ? 0.34 : 0.24)));

          node.glowSprite.visible = true;
          node.glowSprite.material.color.setHex(colHex);
          node.glowSprite.material.blending = p.isLight ? THREE.NormalBlending : THREE.AdditiveBlending;
          node.glowSprite.material.opacity = rd.isOff
            ? 0.0
            : (calmQuiet
              ? (p.isLight ? 0.05 : 0.09)
              : (rd.isUnknown
                ? 0.14
                : (is2D
                  ? (moving2D ? (p.isLight ? 0.42 : 0.72) : (p.isLight ? 0.04 : 0.07))
                  : (p.isLight ? (isCore ? 0.34 : 0.18) : (isCore ? (isFlashy ? 0.96 : 0.78) : (isFlashy ? 0.62 : 0.38))))));
          if (calmQuiet) {
            node.pulseRing.visible = false;
            node.haloMesh.material.opacity = 0.08;
          }
        }

        node.pulseRing.material.color.setHex(colHex);
        node.pulseRing.material.blending = p.isLight ? THREE.NormalBlending : THREE.AdditiveBlending;

        if (node.labelEl) {
          node.labelDotEl.style.background = hexToCss(mutedOff ? p.edgeOff : colHex);
          node.labelEl.classList.toggle("is-selected", isSel);
          node.labelEl.classList.toggle("is-unknown", rd.isUnknown);
          node.labelEl.classList.toggle("is-crit", !mutedOff && rd.tone === "crit");
          node.labelEl.classList.toggle("is-off", rd.isOff);
          node.labelEl.classList.toggle("is-muted-offline", mutedOff);
          node.labelEl.setAttribute("data-muted-offline", mutedOff ? "true" : "false");
          node.labelEl.classList.toggle("is-moving-2d", !mutedOff && moving2D);
          node.labelEl.classList.toggle("is-idle-2d", !mutedOff && idle2D);

          let txt = node.label;
          if (!isCalm || isSel) {
            if (rd.isUnknown) txt += " [?]";
            else if (rd.isOff) txt += " [OFF]";
            else if (oState.scenario === "catchup" && (node.id === "claude" || node.id === "pace")) txt += " " + rd.loadText;
            else if (oState.scenario === "hookblock" && (node.id === "hooks" || node.id === "worktrees")) txt += " !";
          } else if (rd.tone === "crit") {
            txt += " !";
          }
          node.labelTextEl.textContent = txt;
        }
      }

      const sel = oState.selectedId;
      for (let i = 0; i < edges.length; i++) {
        const edge = edges[i];
        const unk = isEdgeUnknown(edge);
        const active = isEdgeActive(edge);
        const isRel = edge.a.id === sel || edge.b.id === sel;

        if (unk) {
          edge.solidLine.visible = false;
          edge.dashedLine.visible = true;
          edge.dashedLine.material.color.setHex(p.edgeUnknown);
          edge.dashedLine.material.opacity = isRel ? 0.92 : 0.58;
          edge.dashedLine.computeLineDistances();
        } else {
          edge.dashedLine.visible = false;
          edge.solidLine.visible = true;

          const moving2DEdge = is2D && isEdgeMovingIn2D(edge);
          let col = isRel || moving2DEdge ? p.edgeHi : p.edgeBase;
          let op = isRel ? 0.80 : (is2D ? (moving2DEdge ? 0.72 : 0.10) : 0.22);

          if (!active) {
            col = p.edgeOff;
            op = 0.10;
          } else if (oState.scenario === "rag" && edge.kind === "rag") {
            col = p.info;
            op = isFlashy ? 0.85 : 0.65;
          } else if (oState.scenario === "catchup" && (edge.kind === "pace" || edge.a.id === "claude" || edge.b.id === "claude")) {
            col = p.crit;
            op = isRel ? 0.88 : 0.58;
          } else if (oState.scenario === "hookblock" && edge.kind === "guard") {
            col = p.crit;
            op = 0.88;
          } else if (isFlashy && edge.kind === "rag") {
            col = p.info;
            op = isRel ? 0.72 : 0.38;
          } else if (isFlashy && edge.kind === "provider") {
            col = p.gold;
            op = isRel ? 0.75 : 0.34;
          }

          edge.solidLine.material.color.setHex(col);
          edge.solidLine.material.opacity = isCalm && !isRel ? op * 0.48 : op;
        }

        if (edge.arrowMesh && edge.arrowMat) {
          const movingEdge = active && !unk && isEdgeFiring(edge);
          edge.arrowMesh.visible = movingEdge;
          if (edge.arrowMeshRev) edge.arrowMeshRev.visible = movingEdge;
          if (movingEdge) {
            let arrowCol = p.edgeHi;
            if (oState.scenario === "hookblock" && edge.kind === "guard") arrowCol = p.crit;
            else if (oState.scenario === "catchup" && (edge.kind === "pace" || edge.a.id === "claude" || edge.b.id === "claude")) arrowCol = p.crit;
            else if (edge.kind === "rag") arrowCol = p.info;
            else if (edge.kind === "provider") arrowCol = p.gold;
            else if (edge.kind === "control" || edge.kind === "guard") arrowCol = p.ok;
            else if (edge.kind === "pace") arrowCol = p.warn;
            edge.arrowMat.color.setHex(arrowCol);
            edge.arrowMat.opacity = isRel ? 0.92 : (isFlashy ? 0.84 : 0.72);
            edge.arrowMesh.scale.setScalar(isRel ? 1.15 : (is2D ? 0.95 : 1.0));
            if (edge.arrowMeshRev) edge.arrowMeshRev.scale.setScalar(isRel ? 1.05 : (is2D ? 0.88 : 0.92));
          }
        }
      }

      const anyFiringNow = anyNodeFiring();
      orbitalRings.forEach((r) => {
        const calmMul = isCalm ? 0.48 : 1.0;
        r.torusMat.opacity = (isFlashy ? p.ringOpacity * 1.45 : (is2D ? p.ringOpacity * 0.85 : p.ringOpacity)) * calmMul;
        r.loopMat.opacity = (isFlashy ? 0.36 : 0.20) * (isCalm ? 0.4 : 1.0);
        r.tickMat.opacity = (isFlashy ? 0.34 : 0.14) * (isCalm ? 0.35 : 1.0);
        r.sweepMesh.visible = isFlashy && !isCalm && anyFiringNow;
        r.sweepMat.opacity = (isFlashy && !isCalm && anyFiringNow) ? (p.isLight ? 0.48 : 0.78) : 0.0;
      });

      if (starDustPoints) {
        starDustPoints.visible = !is2D;
        starDustPoints.material.opacity = (isFlashy ? p.dustOpacity : (p.isLight ? 0.0 : 0.16)) * (isCalm ? 0.35 : 1.0);
        starDustPoints.material.size = isFlashy ? 0.52 : 0.32;
      }
    }

    // Label pass tuning: tier gaps (>= 40) exceed the online bonus + depth term so tiers never reorder.
    const LABEL_PRIO = {
      hovered: 1000, selected: 990, hub: 900, active: 860, alert: 790, inner: 710,
      neighbor: 590, mid: 480, outer: 300, onlineBonus: 30, depthPerUnit: 0.25
    };
    const LABEL_SIDE_ORDER = ["right", "above", "below", "left"];

    function updateHtmlLabels() {
      if (!oState.webglActive || !camera || !THREE) return;
      if (oState.labelMode === "off") {
        for (let i = 0; i < nodes.length; i++) {
          if (nodes[i].labelEl) {
            nodes[i].labelEl.style.opacity = "0";
            nodes[i].labelEl.style.visibility = "hidden";
          }
        }
        return;
      }
      camera.updateMatrixWorld();
      const selNode = nodeMap[oState.selectedId];
      const compact = viewW < 480;
      const isFull = oState.labelMode === "full";
      const projList = [];
      const tmpV = new THREE.Vector3();

      // Project origin (0,0,0) so non-core labels offset radially outward away from center-to-node routes
      const centerV = new THREE.Vector3(0, 0, 0).project(camera);
      const centerX = (centerV.x * 0.5 + 0.5) * viewW;
      const centerY = (-centerV.y * 0.5 + 0.5) * viewH;

      const bottomHudEl = dom.stageWrap ? dom.stageWrap.querySelector(".orb-stage-hud-bottom") : null;
      const topHudEl = dom.stageWrap ? dom.stageWrap.querySelector(".orb-stage-hud-top") : null;
      const safeTop = Math.max(54, (topHudEl ? topHudEl.offsetHeight + 18 : 58));
      const safeBottom = viewH - Math.max(compact ? 74 : 54, (bottomHudEl ? bottomHudEl.offsetHeight + 16 : 56));

      for (let i = 0; i < nodes.length; i++) {
        const node = nodes[i];
        tmpV.set(node.cur.x, node.cur.y, node.cur.z);
        tmpV.project(camera);

        if (tmpV.z > 1.0 || tmpV.z < -1.0) {
          node.labelEl.style.opacity = "0";
          node.labelEl.style.visibility = "hidden";
          continue;
        }

        const sx = (tmpV.x * 0.5 + 0.5) * viewW;
        const sy = (-tmpV.y * 0.5 + 0.5) * viewH;

        if (sx < 6 || sx > viewW - 6 || sy < 28 || sy > viewH - 28) {
          node.labelEl.style.opacity = "0";
          node.labelEl.style.visibility = "hidden";
          continue;
        }

        const rd = getNodeReading(node);
        const isSel = node.id === oState.selectedId;
        const isHov = node.id === oState.hoveredId;
        const isMoving = isNodeMovingIn2D(node);
        const isNeighbor = selNode && selNode.neighbors.indexOf(node.id) !== -1;

        // Priority: hovered -> selected -> hub -> active/moving -> alerts -> inner -> neighbours -> mid -> outer.
        // Online nodes beat offline ones in the same tier; camera distance breaks ties (front-most first).
        let priority = LABEL_PRIO.outer;
        if (isHov) priority = LABEL_PRIO.hovered;
        else if (isSel) priority = LABEL_PRIO.selected;
        else if (node.shell === "core") priority = LABEL_PRIO.hub;
        else if (isMoving) priority = LABEL_PRIO.active;
        else if (rd.isUnknown || rd.tone === "crit") priority = LABEL_PRIO.alert;
        else if (node.shell === "inner") priority = LABEL_PRIO.inner;
        else if (isNeighbor) priority = LABEL_PRIO.neighbor;
        else if (node.shell === "mid") priority = LABEL_PRIO.mid;
        if (!rd.isOff && !rd.isUnknown) priority += LABEL_PRIO.onlineBonus;
        const camDist = Math.hypot(node.cur.x - camera.position.x, node.cur.y - camera.position.y, node.cur.z - camera.position.z);
        priority -= camDist * LABEL_PRIO.depthPerUnit;
        projList.push({ node, rd, sx, sy, ndcZ: tmpV.z, priority, isSel, isHov, isMoving, isNeighbor });
      }

      projList.sort((a, b) => b.priority - a.priority);

      const placed = [];
      const pad = isFull ? (compact ? 6 : 8) : (compact ? 4 : 6);

      function collides(box) {
        for (let i = 0; i < placed.length; i++) {
          const o = placed[i];
          if (
            box.x < o.x + o.w + pad &&
            box.x + box.w + pad > o.x &&
            box.y < o.y + o.h + pad &&
            box.y + box.h + pad > o.y
          ) {
            return true;
          }
        }
        return false;
      }

      for (let i = 0; i < projList.length; i++) {
        const item = projList[i];
        const node = item.node;
        const rd = item.rd;
        const mustShow = item.isSel || item.isHov || node.shell === "core" || rd.isUnknown || rd.tone === "crit";
        const isCalmLbl = oState.density === "calm";
        const allowShow = isCalmLbl
          ? (mustShow || item.isMoving)
          : (mustShow ||
            item.isMoving ||
            node.shell === "inner" ||
            (!compact && (node.shell === "mid" || item.isNeighbor || item.ndcZ < 0.965)) ||
            (compact && (node.shell === "mid" || item.isNeighbor || isFull)));

        if (!allowShow) {
          node.labelEl.style.opacity = "0";
          node.labelEl.style.visibility = "hidden";
          continue;
        }

        const charPx = isFull ? (compact ? 5.1 : 6.0) : 5.4;
        const w = Math.max(36, Math.ceil(node.labelEl.offsetWidth || (node.label.length * charPx + (isFull ? 16 : 10))));
        const h = Math.max(14, Math.ceil(node.labelEl.offsetHeight || (isFull ? (compact ? 15 : 18) : 15)));
        const offset = node.shell === "core" ? 21 : (isFull ? 16 : 14);
        const anchor = {x:item.sx - w / 2, y:item.sy + offset, w, h};
        const chosen = !collides(anchor) || item.isSel || item.isHov ? anchor : null;
        if (!chosen) {
          node.labelEl.style.opacity = "0";
          node.labelEl.style.visibility = "hidden";
          continue;
        }

        placed.push(chosen);
        const depthFade = oState.mode === "2d" ? 1.0 : clamp(1.15 - (item.ndcZ - 0.86) * 2.4, 0.58, 1.0);
        node.labelEl.style.visibility = "visible";
        node.labelEl.style.transform = "translate3d(" + chosen.x.toFixed(1) + "px, " + chosen.y.toFixed(1) + "px, 0)";
        node.labelEl.style.opacity = (item.isSel || item.isHov ? 1.0 : depthFade * 0.94).toFixed(2);
      }
    }

    // OrbitControls dispatches change synchronously during update.
    let updatingControls = false;
    function updateOrbitControls() {
      updatingControls = true;
      try { controls.update(); } finally { updatingControls = false; }
    }

    function finishCameraMotion() {
      if (view2d.tween) {
        const { endPanX, endPanY, endZoom } = view2d.tween;
        Object.assign(view2d, { panX: endPanX, panY: endPanY, zoom: endZoom, tween: null });
        sync2DStageVisual();
      }
      if (controls) {
        controls.autoRotate = false;
        controls.enableDamping = !oState.reducedMotion;
      }
      if (!oState.tween || !camera || !controls) return;
      camera.position.copy(oState.tween.endPos);
      controls.target.copy(oState.tween.endTarget);
      camera.fov = oState.tween.endFov;
      camera.updateProjectionMatrix();
      oState.tween = null;
      updateOrbitControls();
    }

    function startCameraTween(targetPosArr, targetLookArr, targetFov, duration) {
      if (!oState.webglActive || !camera || !controls || !THREE) return;
      oState.tween = {
        elapsed: 0,
        duration: duration || 0.65,
        startPos: camera.position.clone(),
        endPos: new THREE.Vector3(targetPosArr[0], targetPosArr[1], targetPosArr[2]),
        startTarget: controls.target.clone(),
        endTarget: new THREE.Vector3(targetLookArr[0], targetLookArr[1], targetLookArr[2]),
        startFov: camera.fov,
        endFov: targetFov
      };
      if (isAnimationPaused()) {
        finishCameraMotion();
        if (oState.isActive) renderWebGLFrame(0);
      }
    }

