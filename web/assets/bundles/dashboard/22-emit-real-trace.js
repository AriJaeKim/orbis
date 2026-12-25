    function emitRealTrace(event) {
      if (!event || typeof event !== "object") return;
      const now = Date.now();
      const kind = String(event.kind || event.type || "status").toLowerCase();
      window.__fwOrbitTraceTs = now;
      window.__fwOrbitLastTraceKind = kind;

      // Recompute sustained runtime firing first (prompt active / subagents / running gates)
      computeSustainedFiringFromRuntime(lastLiveData);

      if (kind === "prompt_end" || kind === "done" || kind === "idle" || event.active === false) {
        if (event.title) recordLiveTelemetryEvent(["mcp-mesh"], event.title, event.detail || "");
        else renderLiveTelemetryFeed();
        syncSceneStyles();
        if (oState.mode === "flowchart") renderFlowchartView(lastLiveData);
        if (oState.isActive && !oState.webglActive && dom.svgFallback.classList.contains("is-visible")) renderSvgFallback();
        if (oState.isActive && oState.webglActive) requestRenderOnce();
        updateOrbitLauncherSummary();
        return;
      }

      if (kind === "subagents_sync") {
        const running = Array.isArray(event.subs) ? event.subs.filter((s) => s && s.status === "running") : [];
        if (running.length > 0) {
          const hitNodes = ["agent-loops", "mcp-mesh"];
          running.forEach((s) => {
            const pn = resolveProviderNodeId((s.provider || "") + " " + (s.model || ""));
            if (pn && hitNodes.indexOf(pn) === -1) hitNodes.push(pn);
          });
          hitNodes.forEach((nid) => { liveFireUntil[nid] = now + ORBIT_FIRE_WINDOW_MS; });
          scheduleFireExpiryCheck();
        }
        renderLiveTelemetryFeed();
        syncSceneStyles();
        if (oState.mode === "flowchart") renderFlowchartView(lastLiveData);
        if (oState.isActive && !oState.webglActive && dom.svgFallback.classList.contains("is-visible")) renderSvgFallback();
        if (oState.isActive && oState.webglActive) requestRenderOnce();
        updateOrbitLauncherSummary();
        return;
      }

      // Map real trace/tool/provider event 1:1 to Orbit node(s)
      const matchedNodes = [];
      const addNode = (nid) => { if (nid && nodeMap[nid] && matchedNodes.indexOf(nid) === -1) matchedNodes.push(nid); };
      const textBlob = [event.provider, event.model, event.tool, event.title, event.detail, event.stage].filter(Boolean).join(" ").toLowerCase();
      const explicitProv = resolveProviderNodeId(event.provider || event.model || "");
      const statusProv = resolveProviderNodeId((window.__fwLastOrchStatus && (window.__fwLastOrchStatus.provider || window.__fwLastOrchStatus.model)) || "");
      if (explicitProv) addNode(explicitProv);
      else if (statusProv) addNode(statusProv);
      else {
        const inferredProv = resolveProviderNodeId(textBlob);
        if (inferredProv) addNode(inferredProv);
      }

      if (/\b(hook|guard|policy|redact)\b/.test(textBlob)) addNode("hooks");
      if (/\b(rag|bm25|search|retriev|vector|index|pr\s*#)\b/.test(textBlob)) addNode("rag");
      if (/\b(gate|verify|pytest|cargo|test|check|build)\b/.test(textBlob)) { addNode("gate-queue"); addNode("verify-runner"); }
      if (/\b(worktree|branch|git|diff)\b/.test(textBlob)) addNode("worktrees");
      if (/\b(memory|collab|handoff|ledger)\b/.test(textBlob)) addNode("memory-sync");
      if (/\b(skill|playbook)\b/.test(textBlob)) addNode("skills");
      if (/\b(subagent|delegate|worker)\b/.test(textBlob)) addNode("agent-loops");
      if (/\b(pace|quota|usage)\b/.test(textBlob)) addNode("pace");
      if (/\b(colab|gpu)\b/.test(textBlob)) addNode("colab-gpu");
      addNode("mcp-mesh");

      const exp = now + ORBIT_FIRE_WINDOW_MS;
      matchedNodes.forEach((nid) => { liveFireUntil[nid] = exp; });
      scheduleFireExpiryCheck();
      if (kind !== "delta") {
        recordLiveTelemetryEvent(matchedNodes, event.title || kind, event.detail || "");
      } else {
        renderLiveTelemetryFeed();
      }

      syncSceneStyles();
      if (oState.mode === "flowchart") renderFlowchartView(lastLiveData);
      if (oState.isActive && !oState.webglActive && dom.svgFallback.classList.contains("is-visible")) renderSvgFallback();
      if (oState.isActive && oState.webglActive) requestRenderOnce();
      updateOrbitLauncherSummary();
    }
    window.fwOrbitEmitRealTrace = emitRealTrace;

    function isNodeFiring(node) {
      if (!node || node.id === ORBIT_HUB_ID) return false;
      if (liveFiringNow[node.id]) return true;
      if (String(node.id).indexOf("thread-gate-run-") === 0 || String(node.id).indexOf("remote-task-") === 0) return true;
      const until = liveFireUntil[node.id];
      return !!until && until > Date.now();
    }
    function anyNodeFiring() {
      for (const k in liveFiringNow) { if (liveFiringNow[k]) return true; }
      const now = Date.now();
      for (const k in liveFireUntil) { if (liveFireUntil[k] > now) return true; }
      return nodes.some((n) => !!n.isThread && isNodeFiring(n));
    }
    function isEdgeFiring(edge) {
      return isNodeFiring(edge.a) || isNodeFiring(edge.b);
    }
    let liveOrbitKpis = {
      hasLiveData: false,
      quotaText: null,
      quotaTone: "",
      hookText: null,
      hookTone: "",
      flowText: null,
      activeStreams: null,
      hooksSummary: null,
      badgeText: "LIVE · CONNECTING",
      badgeTone: ""
    };

    let lastLiveData = null;
    let threadGeomCache = null;

    function clearThreadNodes() {
      for (let i = edges.length - 1; i >= 0; i--) {
        const edge = edges[i];
        if (!edge.isThread) continue;
        if (edge.a && Array.isArray(edge.a.neighbors)) {
          const idx = edge.a.neighbors.indexOf(edge.b.id);
          if (idx !== -1) edge.a.neighbors.splice(idx, 1);
        }
        if (scene) {
          if (edge.solidLine) {
            scene.remove(edge.solidLine);
            if (edge.solidLine.geometry) edge.solidLine.geometry.dispose();
            if (edge.solidLine.material) edge.solidLine.material.dispose();
          }
          if (edge.dashedLine) {
            scene.remove(edge.dashedLine);
            if (edge.dashedLine.geometry) edge.dashedLine.geometry.dispose();
            if (edge.dashedLine.material) edge.dashedLine.material.dispose();
          }
          if (edge.arrowMesh) {
            scene.remove(edge.arrowMesh);
            if (edge.arrowMeshRev) scene.remove(edge.arrowMeshRev);
            if (edge.arrowMat) edge.arrowMat.dispose();
          }
          if (Array.isArray(edge.packets)) {
            edge.packets.forEach((pk) => {
              if (pk.core) scene.remove(pk.core);
              if (pk.coreMat) pk.coreMat.dispose();
              if (pk.halo) scene.remove(pk.halo);
              if (pk.haloMat) pk.haloMat.dispose();
              if (Array.isArray(pk.trails)) {
                pk.trails.forEach((tr) => {
                  if (tr.sprite) scene.remove(tr.sprite);
                  if (tr.mat) tr.mat.dispose();
                });
              }
            });
          }
        }
        edges.splice(i, 1);
      }

      for (let i = nodes.length - 1; i >= 0; i--) {
        const n = nodes[i];
        if (!n.isThread) continue;
        if (scene && n.group) {
          scene.remove(n.group);
          if (n.coreMesh && n.coreMesh.material) n.coreMesh.material.dispose();
          if (n.haloMesh && n.haloMesh.material) n.haloMesh.material.dispose();
          if (n.glowSprite && n.glowSprite.material) n.glowSprite.material.dispose();
          if (n.pulseRing && n.pulseRing.material) n.pulseRing.material.dispose();
          if (n.hitMesh) {
            const hi = hitMeshes.indexOf(n.hitMesh);
            if (hi !== -1) hitMeshes.splice(hi, 1);
            if (n.hitMesh.geometry) n.hitMesh.geometry.dispose();
            if (n.hitMesh.material) n.hitMesh.material.dispose();
          }
        }
        if (n.labelEl && n.labelEl.parentElement) {
          n.labelEl.parentElement.removeChild(n.labelEl);
        }
        delete nodeMap[n.id];
        delete liveNodeState[n.id];
        nodes.splice(i, 1);
      }

      if (!nodeMap[oState.selectedId]) {
        oState.selectedId = "fw-daemon";
      }
    }

    function ensureThreadGeomCache() {
      if (threadGeomCache || !THREE) return threadGeomCache;
      const pulseGeoUnit = new THREE.RingGeometry(1.38, 1.56, 32);
      pulseGeoUnit.rotateX(-Math.PI * 0.5);
      threadGeomCache = {
        coreGeoUnit: new THREE.SphereGeometry(1, 20, 16),
        haloGeoUnit: new THREE.SphereGeometry(1, 18, 14),
        pulseGeoUnit,
        packetGeo: new THREE.SphereGeometry(0.088, 8, 8),
        arrowGeo: new THREE.ConeGeometry(0.115, 0.32, 5)
      };
      return threadGeomCache;
    }

    function attachThreadNode3D(node) {
      if (!sceneBuilt || !THREE || !scene) return;
      const cache = ensureThreadGeomCache();
      const baseR = SHELL_META[node.shell].size;
      const group = new THREE.Group();
      group.position.set(node.cur.x, node.cur.y, node.cur.z);

      const coreMat = new THREE.MeshStandardMaterial({
        color: 0xffffff,
        emissive: 0x4da6ff,
        emissiveIntensity: 0.85,
        roughness: 0.24,
        metalness: 0.18,
        transparent: true,
        opacity: 1.0
      });
      const coreMesh = new THREE.Mesh(cache.coreGeoUnit, coreMat);
      coreMesh.scale.setScalar(baseR * 0.68);
      group.add(coreMesh);

      const haloMat = new THREE.MeshPhysicalMaterial({
        color: 0xffffff,
        emissive: 0x000000,
        transparent: true,
        opacity: 0.24,
        roughness: 0.12,
        metalness: 0.08,
        clearcoat: 1.0,
        clearcoatRoughness: 0.1,
        depthWrite: false
      });
      const haloMesh = new THREE.Mesh(cache.haloGeoUnit, haloMat);
      haloMesh.scale.setScalar(baseR * 1.18);
      group.add(haloMesh);

      const spriteMat = new THREE.SpriteMaterial({
        map: glowTex,
        color: 0x4da6ff,
        transparent: true,
        opacity: 0.45,
        blending: THREE.AdditiveBlending,
        depthWrite: false
      });
      const glowSprite = new THREE.Sprite(spriteMat);
      glowSprite.scale.setScalar(baseR * 3.0);
      group.add(glowSprite);

      const pulseMat = new THREE.MeshBasicMaterial({
        color: 0x4da6ff,
        side: THREE.DoubleSide,
        transparent: true,
        opacity: 0.0,
        blending: THREE.AdditiveBlending,
        depthWrite: false
      });
      const pulseRing = new THREE.Mesh(cache.pulseGeoUnit, pulseMat);
      pulseRing.scale.setScalar(baseR);
      group.add(pulseRing);

      const hitGeo = new THREE.SphereGeometry(Math.max(0.65, baseR * 2.2), 10, 8);
      const hitMat = new THREE.MeshBasicMaterial({ visible: false });
      const hitMesh = new THREE.Mesh(hitGeo, hitMat);
      hitMesh.userData.nodeId = node.id;
      group.add(hitMesh);
      hitMeshes.push(hitMesh);

      scene.add(group);
      node.group = group;
      node.coreMesh = coreMesh;
      node.haloMesh = haloMesh;
      node.glowSprite = glowSprite;
      node.pulseRing = pulseRing;
      node.hitMesh = hitMesh;

      if (dom.labelLayer) {
        const el = document.createElement("div");
        el.className = "orb-node-label";
        el.style.opacity = "0";
        const dot = document.createElement("span");
        dot.className = "orb-nl-dot";
        const txt = document.createElement("span");
        txt.textContent = node.label;
        el.appendChild(dot);
        el.appendChild(txt);
        dom.labelLayer.appendChild(el);
        node.labelEl = el;
        node.labelDotEl = dot;
        node.labelTextEl = txt;
      }
    }

    function attachThreadEdge3D(edge) {
      if (!sceneBuilt || !THREE || !scene) return;
      const cache = ensureThreadGeomCache();
      const arrowUp = new THREE.Vector3(0, 1, 0);
      const pts = computeBezierPoints(edge, oState.modeMix);

      const solidGeo = new THREE.BufferGeometry().setFromPoints(pts);
      const solidMat = new THREE.LineBasicMaterial({
        color: 0x4da6ff,
        transparent: true,
        opacity: 0.45,
        depthWrite: false
      });
      const solidLine = new THREE.Line(solidGeo, solidMat);
      scene.add(solidLine);

      const dashedGeo = new THREE.BufferGeometry().setFromPoints(pts);
      const dashedMat = new THREE.LineDashedMaterial({
        color: 0x757e8f,
        dashSize: 0.35,
        gapSize: 0.28,
        transparent: true,
        opacity: 0.65,
        depthWrite: false
      });
      const dashedLine = new THREE.Line(dashedGeo, dashedMat);
      dashedLine.computeLineDistances();
      dashedLine.visible = false;
      scene.add(dashedLine);

      const arrowMat = new THREE.MeshBasicMaterial({
        color: 0x4da6ff,
        transparent: true,
        opacity: 0.72,
        depthWrite: false
      });
      const arrowMesh = new THREE.Mesh(cache.arrowGeo, arrowMat);
      const arrowMeshRev = new THREE.Mesh(cache.arrowGeo, arrowMat);
      if (edge.curve) {
        arrowMesh.position.copy(edge.curve.getPoint(0.58));
        const tan = edge.curve.getTangent(0.58).normalize();
        arrowMesh.quaternion.setFromUnitVectors(arrowUp, tan);
        arrowMeshRev.position.copy(edge.curve.getPoint(0.42));
        const tanRev = edge.curve.getTangent(0.42).normalize().negate();
        arrowMeshRev.quaternion.setFromUnitVectors(arrowUp, tanRev);
      }
      arrowMesh.visible = false;
      arrowMeshRev.visible = false;
      scene.add(arrowMesh, arrowMeshRev);

      edge.solidLine = solidLine;
      edge.dashedLine = dashedLine;
      edge.arrowMesh = arrowMesh;
      edge.arrowMeshRev = arrowMeshRev;
      edge.arrowMat = arrowMat;
      edge.packets = [];
    }

