    if (typeof window !== "undefined") {
      window.addEventListener("resize", onWindowResize, { passive: true });
      window.addEventListener("fw-ui-scale-change", onWindowResize);
      window.addEventListener("fw-tab-change", onPulseVisibilityOrTab);
      window.visualViewport?.addEventListener("resize", onWindowResize);
    }

    const onMotionChange = (event) => {
      reducedMotion = Boolean(event.matches);
      start();
    };
    if (motionQuery && typeof motionQuery.addEventListener === "function") {
      motionQuery.addEventListener("change", onMotionChange);
    }

    resize();
    start();

    return Object.freeze({
      resize,
      renderFrame: () => renderFrame(performance.now(), reducedMotion),
      setTelemetryGetter(nextGetter) {
        telemetrySource = nextGetter;
        if (reducedMotion && isPulseCanvasActive()) renderFrame(performance.now(), true);
      },
      destroy() {
        if (destroyed) return;
        destroyed = true;
        stop();
        if (resizeRafId) { cancelAnimationFrame(resizeRafId); resizeRafId = 0; }
        if (resizeObserver) resizeObserver.disconnect();
        if (intersectionObserver) intersectionObserver.disconnect();
        if (typeof document !== "undefined") {
          document.removeEventListener("visibilitychange", onPulseVisibilityOrTab);
        }
        if (typeof window !== "undefined") {
          window.removeEventListener("resize", onWindowResize);
          window.removeEventListener("fw-ui-scale-change", onWindowResize);
          window.removeEventListener("fw-tab-change", onPulseVisibilityOrTab);
          window.visualViewport?.removeEventListener("resize", onWindowResize);
        }
        if (motionQuery && typeof motionQuery.removeEventListener === "function") {
          motionQuery.removeEventListener("change", onMotionChange);
        }
        if (root.parentElement) root.remove();
      }
    });
  }

  // =========================================================================
  // 2. Obsidian Graph Pan/Zoom Canvas
  // =========================================================================

  function parseTranslate(transformStr) {
    if (typeof transformStr !== "string") return { x: 0, y: 0, rest: "" };
    const match = transformStr.match(/translate\(\s*([+-]?\d*\.?\d+(?:e[+-]?\d+)?)\s*(?:[\s,]\s*([+-]?\d*\.?\d+(?:e[+-]?\d+)?))?\s*\)/i);
    if (!match) return { x: 0, y: 0, rest: transformStr.trim() };
    const x = parseFloat(match[1]) || 0;
    const y = match[2] !== undefined ? (parseFloat(match[2]) || 0) : 0;
    const rest = (transformStr.slice(0, match.index) + " " + transformStr.slice(match.index + match[0].length)).trim();
    return { x, y, rest };
  }

  function isInteractiveControl(target) {
    if (!target || typeof target.closest !== "function") return false;
    return Boolean(target.closest("button, input, select, textarea, a, [data-pz-ignore]"));
  }

  function attachObsidianPanZoom(svgOrWrapEl, viewportGroupEl) {
    if (!svgOrWrapEl || svgOrWrapEl.nodeType !== 1) return null;
    injectStyles();

    const isSvgHost = svgOrWrapEl.namespaceURI === SVG_NS && svgOrWrapEl.tagName.toLowerCase() === "svg";
    const svgElNode = isSvgHost ? svgOrWrapEl : svgOrWrapEl.querySelector("svg");
    const targetViewport = viewportGroupEl || (svgElNode ? svgElNode.querySelector("g") : null);
    if (!targetViewport) return null;

    const isSvgViewport = targetViewport.namespaceURI === SVG_NS;
    const MIN_SCALE = 0.20;
    const MAX_SCALE = 2.20;

    const state = { x: 0, y: 0, scale: 1 };
    let destroyed = false;

    // Active gesture state
    let mode = null; // "pan" | "node" | "pinch" | null
    let activePointerId = null;
    let lastClientX = 0;
    let lastClientY = 0;
    let draggedNode = null;
    let nodeTx = 0;
    let nodeTy = 0;
    let nodeRestTransform = "";
    const touchPointers = new Map();
    let lastPinchDist = 0;
    let lastPinchMidX = 0;
    let lastPinchMidY = 0;

    svgOrWrapEl.classList.add("fw-vp-pz-host");

    function getHostRect() {
      return (svgElNode || svgOrWrapEl).getBoundingClientRect();
    }

    function clientToHostLocal(clientX, clientY) {
      const rect = getHostRect();
      if (svgElNode && isSvgViewport) {
        const vb = svgElNode.viewBox && svgElNode.viewBox.baseVal;
        if (vb && vb.width > 0 && vb.height > 0 && rect.width > 0 && rect.height > 0) {
          return {
            x: vb.x + ((clientX - rect.left) / rect.width) * vb.width,
            y: vb.y + ((clientY - rect.top) / rect.height) * vb.height,
            scaleX: vb.width / rect.width,
            scaleY: vb.height / rect.height
          };
        }
      }
      return {
        x: clientX - rect.left,
        y: clientY - rect.top,
        scaleX: 1,
        scaleY: 1
      };
    }

    function applyTransform() {
      if (isSvgViewport) {
        targetViewport.setAttribute(
          "transform",
          "translate(" + state.x.toFixed(2) + " " + state.y.toFixed(2) + ") scale(" + state.scale.toFixed(4) + ")"
        );
      } else {
        targetViewport.style.transformOrigin = "0 0";
        targetViewport.style.transform =
          "translate(" + state.x.toFixed(2) + "px, " + state.y.toFixed(2) + "px) scale(" + state.scale.toFixed(4) + ")";
      }
      svgOrWrapEl.dispatchEvent(new CustomEvent("fw-viz-transform", {
        bubbles: true,
        detail: {
          x: state.x,
          y: state.y,
          scale: state.scale,
          zoomPct: Math.round(state.scale * 100)
        }
      }));
    }

    function zoomAroundLocalPoint(nextScaleRaw, localX, localY) {
      const nextScale = clamp(nextScaleRaw, MIN_SCALE, MAX_SCALE);
      if (Math.abs(nextScale - state.scale) < 0.0001) return;
      const ratio = nextScale / state.scale;
      state.x = localX - (localX - state.x) * ratio;
      state.y = localY - (localY - state.y) * ratio;
      state.scale = nextScale;
      applyTransform();
    }

    function getViewportCenter() {
      const rect = getHostRect();
      return clientToHostLocal(rect.left + rect.width * 0.5, rect.top + rect.height * 0.5);
    }

    function zoomIn(factor) {
      const step = finiteNumber(factor) && factor > 1 ? factor : 1.22;
      const center = getViewportCenter();
      zoomAroundLocalPoint(state.scale * step, center.x, center.y);
      return getTransform();
    }

    function zoomOut(factor) {
      const step = finiteNumber(factor) && factor > 1 ? factor : 1.22;
      const center = getViewportCenter();
      zoomAroundLocalPoint(state.scale / step, center.x, center.y);
      return getTransform();
    }

    function fitAll(padding) {
      const pad = nonNegativeNumber(padding) ?? 28;
      const rect = getHostRect();
      if (rect.width <= 0 || rect.height <= 0) return reset();

      let hostW = rect.width;
      let hostH = rect.height;
      let hostX = 0;
      let hostY = 0;
      if (svgElNode && isSvgViewport) {
        const vb = svgElNode.viewBox && svgElNode.viewBox.baseVal;
        if (vb && vb.width > 0 && vb.height > 0) {
          hostX = vb.x;
          hostY = vb.y;
          hostW = vb.width;
          hostH = vb.height;
        }
      }

      let bbox = null;
      if (isSvgViewport && typeof targetViewport.getBBox === "function") {
        try {
          bbox = targetViewport.getBBox();
        } catch {
          bbox = null;
        }
      } else {
        const w = targetViewport.scrollWidth || targetViewport.offsetWidth;
        const h = targetViewport.scrollHeight || targetViewport.offsetHeight;
        if (w > 0 && h > 0) bbox = { x: 0, y: 0, width: w, height: h };
      }

      if (!bbox || bbox.width <= 0 || bbox.height <= 0) {
        return reset();
      }

      const availW = Math.max(20, hostW - pad * 2);
      const availH = Math.max(20, hostH - pad * 2);
      const nextScale = clamp(Math.min(availW / bbox.width, availH / bbox.height), MIN_SCALE, MAX_SCALE);

      const contentCenterX = bbox.x + bbox.width * 0.5;
      const contentCenterY = bbox.y + bbox.height * 0.5;
      state.scale = nextScale;
      state.x = hostX + hostW * 0.5 - contentCenterX * nextScale;
      state.y = hostY + hostH * 0.5 - contentCenterY * nextScale;
      applyTransform();
      return getTransform();
    }

    function reset() {
      state.x = 0;
      state.y = 0;
      state.scale = 1;
      applyTransform();
      return getTransform();
    }

    function setTransform(next) {
      if (!next || typeof next !== "object") return getTransform();
      if (finiteNumber(next.x) !== null) state.x = next.x;
      if (finiteNumber(next.y) !== null) state.y = next.y;
      if (finiteNumber(next.scale) !== null) state.scale = clamp(next.scale, MIN_SCALE, MAX_SCALE);
      applyTransform();
      return getTransform();
    }

    function getTransform() {
      return {
        x: state.x,
        y: state.y,
        scale: state.scale,
        zoomPct: Math.round(state.scale * 100)
      };
    }

    function applyNodePosition(node, tx, ty, rest) {
      const isSvgNode = node.namespaceURI === SVG_NS;
      if (isSvgNode) {
        const nextTransform = "translate(" + tx.toFixed(2) + " " + ty.toFixed(2) + ")" + (rest ? " " + rest : "");
        node.setAttribute("transform", nextTransform);
      } else {
        node.style.transform = "translate(" + tx.toFixed(2) + "px, " + ty.toFixed(2) + "px)" + (rest ? " " + rest : "");
      }
      node.dataset.vizTx = String(tx);
      node.dataset.vizTy = String(ty);
    }

    function clearGestureState() {
      if (draggedNode) {
        delete draggedNode.dataset.pzDragging;
        draggedNode.dispatchEvent(new CustomEvent("fw-viz-node-dragend", {
          bubbles: true,
          detail: { node: draggedNode, tx: nodeTx, ty: nodeTy, scale: state.scale }
        }));
      }
      delete svgOrWrapEl.dataset.pzPanning;
      mode = null;
      activePointerId = null;
      draggedNode = null;
    }

    function onPointerDown(event) {
      if (destroyed) return;
      if (event.pointerType === "mouse" && event.button !== 0 && event.button !== 1) return;
      if (isInteractiveControl(event.target)) return;

      if (event.pointerType === "touch") {
        touchPointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
        if (touchPointers.size === 2) {
          clearGestureState();
          const pts = Array.from(touchPointers.values());
          lastPinchDist = Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y) || 1;
          lastPinchMidX = (pts[0].x + pts[1].x) * 0.5;
          lastPinchMidY = (pts[0].y + pts[1].y) * 0.5;
          mode = "pinch";
          event.preventDefault();
          return;
        }
      }

      const nodeHit = event.target && typeof event.target.closest === "function"
        ? event.target.closest("[data-viz-node]")
        : null;

      if (nodeHit && svgOrWrapEl.contains(nodeHit) && event.button !== 1) {
        mode = "node";
        draggedNode = nodeHit;
        activePointerId = event.pointerId;
        lastClientX = event.clientX;
        lastClientY = event.clientY;
        const rawTransform = nodeHit.namespaceURI === SVG_NS
          ? (nodeHit.getAttribute("transform") || "")
          : (nodeHit.style.transform || "");
        const parsed = parseTranslate(rawTransform);
        nodeTx = parsed.x;
        nodeTy = parsed.y;
        nodeRestTransform = parsed.rest;
        nodeHit.dataset.pzDragging = "1";
        nodeHit.dispatchEvent(new CustomEvent("fw-viz-node-dragstart", {
          bubbles: true,
          detail: { node: nodeHit, tx: nodeTx, ty: nodeTy, scale: state.scale }
        }));
      } else {
        mode = "pan";
        activePointerId = event.pointerId;
        lastClientX = event.clientX;
        lastClientY = event.clientY;
        svgOrWrapEl.dataset.pzPanning = "1";
      }

      if (typeof svgOrWrapEl.setPointerCapture === "function") {
        try {
          svgOrWrapEl.setPointerCapture(event.pointerId);
        } catch {
          // Ignore capture failures on synthetic events
        }
      }
      event.preventDefault();
    }

    function onPointerMove(event) {
      if (destroyed) return;
      if (event.pointerType === "touch" && touchPointers.has(event.pointerId)) {
        touchPointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
      }

      if (mode === "pinch" && touchPointers.size >= 2) {
        const pts = Array.from(touchPointers.values());
        const dist = Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y) || 1;
        const midX = (pts[0].x + pts[1].x) * 0.5;
        const midY = (pts[0].y + pts[1].y) * 0.5;
        const localMid = clientToHostLocal(midX, midY);
        const dx = (midX - lastPinchMidX) * localMid.scaleX;
        const dy = (midY - lastPinchMidY) * localMid.scaleY;
        state.x += dx;
        state.y += dy;
        const scaleFactor = dist / Math.max(lastPinchDist, 1);
        zoomAroundLocalPoint(state.scale * scaleFactor, localMid.x, localMid.y);
        lastPinchDist = dist;
        lastPinchMidX = midX;
        lastPinchMidY = midY;
        event.preventDefault();
        return;
      }

      if (activePointerId !== event.pointerId || !mode) return;
      const local = clientToHostLocal(event.clientX, event.clientY);
      const rawDx = (event.clientX - lastClientX) * local.scaleX;
      const rawDy = (event.clientY - lastClientY) * local.scaleY;
      lastClientX = event.clientX;
      lastClientY = event.clientY;

      if (mode === "pan") {
        state.x += rawDx;
        state.y += rawDy;
        applyTransform();
      } else if (mode === "node" && draggedNode) {
        const graphDx = rawDx / state.scale;
        const graphDy = rawDy / state.scale;
        nodeTx += graphDx;
        nodeTy += graphDy;
        applyNodePosition(draggedNode, nodeTx, nodeTy, nodeRestTransform);
        draggedNode.dispatchEvent(new CustomEvent("fw-viz-node-move", {
          bubbles: true,
          detail: {
            node: draggedNode,
            dx: graphDx,
            dy: graphDy,
            tx: nodeTx,
            ty: nodeTy,
            scale: state.scale
          }
        }));
      }
      event.preventDefault();
    }

    function onPointerUpOrCancel(event) {
      if (event.pointerType === "touch") {
        touchPointers.delete(event.pointerId);
      }
      if (typeof svgOrWrapEl.releasePointerCapture === "function") {
        try {
          if (svgOrWrapEl.hasPointerCapture && svgOrWrapEl.hasPointerCapture(event.pointerId)) {
            svgOrWrapEl.releasePointerCapture(event.pointerId);
          }
        } catch {
          // Ignore release failures
        }
      }
      if (mode === "pinch" && touchPointers.size < 2) {
        clearGestureState();
      } else if (activePointerId === event.pointerId) {
        clearGestureState();
      }
    }

    function onWheel(event) {
      if (destroyed) return;
      event.preventDefault();
      const local = clientToHostLocal(event.clientX, event.clientY);
      // Normalize pixel/line/page deltas; support smooth trackpad pinch (ctrlKey)
      let delta = event.deltaY;
      if (event.deltaMode === 1) delta *= 16;
      else if (event.deltaMode === 2) delta *= 120;
      const sensitivity = event.ctrlKey ? 0.0085 : 0.0018;
      const zoomFactor = Math.exp(-clamp(delta, -240, 240) * sensitivity);
      zoomAroundLocalPoint(state.scale * zoomFactor, local.x, local.y);
    }

    function onDblClick(event) {
      if (destroyed) return;
      if (isInteractiveControl(event.target)) return;
      const nodeHit = event.target && typeof event.target.closest === "function"
        ? event.target.closest("[data-viz-node]")
        : null;
      if (nodeHit && svgOrWrapEl.contains(nodeHit)) return;
      event.preventDefault();
      fitAll();
    }

    svgOrWrapEl.addEventListener("pointerdown", onPointerDown);
    svgOrWrapEl.addEventListener("pointermove", onPointerMove);
    svgOrWrapEl.addEventListener("pointerup", onPointerUpOrCancel);
    svgOrWrapEl.addEventListener("pointercancel", onPointerUpOrCancel);
    svgOrWrapEl.addEventListener("wheel", onWheel, { passive: false });
    svgOrWrapEl.addEventListener("dblclick", onDblClick);

    applyTransform();

