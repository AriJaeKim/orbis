      inspFocusBtn.className = "fw-oto-btn";
      inspFocusBtn.appendChild(createSvgIcon("follow"));
      const inspFocusLbl = document.createElement("span");
      inspFocusLbl.textContent = "Focus Node";
      inspFocusBtn.appendChild(inspFocusLbl);
      inspActions.appendChild(inspFocusBtn);

      inspector.append(inspHead, inspStatusPill, inspGrid, inspSnippetWrap, inspActions);

      viewport.append(canvasWrap, staticView, consoleView, inspector);
      root.append(header, stageRail, viewport);

      this.container.replaceChildren(root);

      this.dom = {
        root: root,
        beacon: beacon,
        titleEl: titleEl,
        elapsedEl: elapsedEl,
        subtitleEl: subtitleEl,
        followBtn: followBtn,
        followIconWrap: followIconWrap,
        followLabel: followLabel,
        zoomGroup: zoomGroup,
        zoomOutBtn: zoomOutBtn,
        zoomReadout: zoomReadout,
        zoomInBtn: zoomInBtn,
        viewToggleBtn: viewToggleBtn,
        viewIconWrap: viewIconWrap,
        viewLabel: viewLabel,
        stageRail: stageRail,
        stageButtons: stageButtons,
        viewport: viewport,
        canvasWrap: canvasWrap,
        canvas: canvas,
        ctx: canvas.getContext("2d"),
        cameraPill: cameraPill,
        workersPill: workersPill,
        emptyHint: emptyHint,
        staticView: staticView,
        staticDiagram: staticDiagram,
        staticSatsWrap: staticSatsWrap,
        staticSatGrid: staticSatGrid,
        consoleView: consoleView,
        consoleStats: consoleStats,
        copyBtn: copyBtn,
        copyBtnText: copyBtnText,
        consoleList: consoleList,
        inspector: inspector,
        inspIconWrap: inspIconWrap,
        inspTitle: inspTitle,
        inspKind: inspKind,
        inspCloseBtn: inspCloseBtn,
        inspStatusPill: inspStatusPill,
        inspGrid: inspGrid,
        inspSnippetWrap: inspSnippetWrap,
        inspSnippet: inspSnippet,
        inspActions: inspActions,
        inspFocusBtn: inspFocusBtn
      };
    }

    /* ── Event Wiring & Observers ──────────────────────────────────────── */

    _listen(target, eventName, handler, options) {
      if (!target || typeof target.addEventListener !== "function") return;
      target.addEventListener(eventName, handler, options);
      this.cleanups.push(() => {
        try { target.removeEventListener(eventName, handler, options); } catch (_) {}
      });
    }

    _bindEvents() {
      const dom = this.dom;

      /* Toolbar buttons */
      this._listen(dom.followBtn, "click", () => {
        if (this.cameraMode === CAMERA_MODES.AUTO) {
          this.setCameraMode(CAMERA_MODES.FIT);
        } else {
          this.setCameraMode(CAMERA_MODES.AUTO);
        }
      });

      this._listen(dom.zoomInBtn, "click", () => {
        this.setZoom(this.camera.targetZoom * CAMERA_CONFIG.ZOOM_STEP_FACTOR);
      });

      this._listen(dom.zoomOutBtn, "click", () => {
        this.setZoom(this.camera.targetZoom / CAMERA_CONFIG.ZOOM_STEP_FACTOR);
      });

      this._listen(dom.viewToggleBtn, "click", () => {
        const nextView = this.view === VIEWS.ORBIT ? VIEWS.CONSOLE : VIEWS.ORBIT;
        this.setView(nextView, true);
      });

      this._listen(dom.copyBtn, "click", () => {
        this._copyRawTrace();
      });

      this._listen(dom.inspCloseBtn, "click", () => {
        this.selectedNodeId = null;
        this._renderInspector();
        this._renderStageRail();
        this.needsRender = true;
        this._scheduleFrame();
      });

      this._listen(dom.inspFocusBtn, "click", () => {
        if (this.selectedNodeId) {
          this.focusNode(this.selectedNodeId);
        }
      });

      /* Stage quick-focus rail */
      this._listen(dom.stageRail, "click", (ev) => {
        const btn = ev.target && typeof ev.target.closest === "function"
          ? ev.target.closest("[data-stage-id]")
          : null;
        if (!btn) return;
        const stageId = btn.getAttribute("data-stage-id");
        if (!stageId) return;
        this.selectedNodeId = stageId;
        if (this.view === VIEWS.ORBIT && !this.reducedMotion) {
          this.focusNode(stageId);
        }
        this._renderInspector();
        this._renderStageRail();
        if (typeof this.opts.onSelectNode === "function") {
          const node = this._findNodeById(stageId);
          if (node) this.opts.onSelectNode(node);
        }
      });

      /* Escape closes inspector */
      this._listen(document, "keydown", (ev) => {
        if (ev.key === "Escape" && this.selectedNodeId && !ev.defaultPrevented && !window.__fwLayerOccluded?.(dom.root)) {
          ev.preventDefault();
          this.selectedNodeId = null;
          this._renderInspector();
          this._renderStageRail();
          this.needsRender = true;
          this._scheduleFrame();
        }
      });

      /* Canvas wheel zoom */
      this._listen(dom.canvas, "wheel", (ev) => {
        if (this.view !== VIEWS.ORBIT || this.reducedMotion) return;
        ev.preventDefault();
        const factor = Math.exp(-ev.deltaY * CAMERA_CONFIG.WHEEL_ZOOM_SENSITIVITY);
        this.cameraMode = CAMERA_MODES.MANUAL;
        this.camera.targetZoom = clamp(
          this.camera.targetZoom * factor,
          CAMERA_CONFIG.MIN_ZOOM,
          CAMERA_CONFIG.MAX_ZOOM
        );
        this._updateCameraButtons();
        this.needsRender = true;
        this._scheduleFrame();
      }, { passive: false });

      /* Canvas pointer drag pan, pinch zoom & tap-to-inspect */
      this._listen(dom.canvas, "pointerdown", (ev) => {
        if (this.view !== VIEWS.ORBIT || this.reducedMotion) return;
        if (typeof dom.canvas.setPointerCapture === "function") {
          try { dom.canvas.setPointerCapture(ev.pointerId); } catch (_) {}
        }
        this.activePointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });

        if (this.activePointers.size === TWO) {
          const pts = Array.from(this.activePointers.values());
          const dist = Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y);
          this.pinchState = {
            startDist: Math.max(CAMERA_CONFIG.PINCH_MIN_DIST_PX, dist),
            startZoom: this.camera.targetZoom,
            midX: (pts[0].x + pts[1].x) * HALF,
            midY: (pts[0].y + pts[1].y) * HALF,
            startPanX: this.camera.targetPanX,
            startPanY: this.camera.targetPanY
          };
          this.dragState = null;
          this.cameraMode = CAMERA_MODES.MANUAL;
          this._updateCameraButtons();
        } else if (this.activePointers.size === ONE) {
          this.dragState = {
            pointerId: ev.pointerId,
            startX: ev.clientX,
            startY: ev.clientY,
            startPanX: this.camera.targetPanX,
            startPanY: this.camera.targetPanY,
            moved: false
          };
        }
      });

      this._listen(dom.canvas, "pointermove", (ev) => {
        if (this.view !== VIEWS.ORBIT || this.reducedMotion) return;

        if (this.activePointers.has(ev.pointerId)) {
          this.activePointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
        }

        if (this.pinchState && this.activePointers.size >= TWO) {
          const pts = Array.from(this.activePointers.values());
          const dist = Math.max(CAMERA_CONFIG.PINCH_MIN_DIST_PX, Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y));
          const ratio = dist / this.pinchState.startDist;
          this.camera.targetZoom = clamp(
            this.pinchState.startZoom * ratio,
            CAMERA_CONFIG.MIN_ZOOM,
            CAMERA_CONFIG.MAX_ZOOM
          );
          this._updateCameraButtons();
          this.needsRender = true;
          this._scheduleFrame();
          return;
        }

        if (this.dragState && this.dragState.pointerId === ev.pointerId) {
          const dx = ev.clientX - this.dragState.startX;
          const dy = ev.clientY - this.dragState.startY;
          if (!this.dragState.moved && Math.hypot(dx, dy) >= CAMERA_CONFIG.DRAG_THRESHOLD_PX) {
            this.dragState.moved = true;
            this.cameraMode = CAMERA_MODES.MANUAL;
            dom.canvas.classList.add("is-dragging");
            this._updateCameraButtons();
          }
          if (this.dragState.moved) {
            const worldDiv = Math.max(HALF, this.camera.zoom);
            this.camera.targetPanX = clamp(
              this.dragState.startPanX - dx / worldDiv,
              -CAMERA_CONFIG.PAN_LIMIT_WORLD,
              CAMERA_CONFIG.PAN_LIMIT_WORLD
            );
            this.camera.targetPanY = clamp(
              this.dragState.startPanY - dy / worldDiv,
              -CAMERA_CONFIG.PAN_LIMIT_WORLD,
              CAMERA_CONFIG.PAN_LIMIT_WORLD
            );
            this.needsRender = true;
            this._scheduleFrame();
          }
          return;
        }

        /* Hover hit test */
        const hit = this._hitTestCanvas(ev.clientX, ev.clientY);
        const nextHover = hit ? hit.id : null;
        if (nextHover !== this.hoveredNodeId) {
          this.hoveredNodeId = nextHover;
          dom.canvas.classList.toggle("is-hovering-node", Boolean(nextHover));
          this.needsRender = true;
          this._scheduleFrame();
        }
      });

      const handlePointerEnd = (ev) => {
        if (this.activePointers.has(ev.pointerId)) {
          this.activePointers.delete(ev.pointerId);
        }
        if (this.activePointers.size < TWO) {
          this.pinchState = null;
        }
        if (this.dragState && this.dragState.pointerId === ev.pointerId) {
          const wasClick = !this.dragState.moved;
          this.dragState = null;
          dom.canvas.classList.remove("is-dragging");
          if (wasClick) {
            const hit = this._hitTestCanvas(ev.clientX, ev.clientY);
            if (hit) {
              this.selectedNodeId = hit.id;
              this._renderInspector();
              this._renderStageRail();
              this.needsRender = true;
              this._scheduleFrame();
              if (typeof this.opts.onSelectNode === "function") {
                const node = this._findNodeById(hit.id);
                if (node) this.opts.onSelectNode(node);
              }
            } else if (this.selectedNodeId) {
              this.selectedNodeId = null;
              this._renderInspector();
              this._renderStageRail();
              this.needsRender = true;
              this._scheduleFrame();
            }
          }
        }
      };

      this._listen(dom.canvas, "pointerup", handlePointerEnd);
      this._listen(dom.canvas, "pointercancel", handlePointerEnd);
      this._listen(dom.canvas, "pointerleave", () => {
        if (this.hoveredNodeId) {
          this.hoveredNodeId = null;
          dom.canvas.classList.remove("is-hovering-node");
          this.needsRender = true;
          this._scheduleFrame();
        }
      });

      /* Visibility pause/resume */
      this._listen(document, "visibilitychange", () => {
        if (document.hidden) {
          this._stopRaf();
        } else {
          this.lastFrameMs = ZERO;
          this.needsRender = true;
          this._scheduleFrame();
        }
      });

      /* Reduced motion live listener */
      if (this.reducedMotionMql) {
        const onMotionChange = (ev) => {
          this.reducedMotion = Boolean(ev.matches);
          this._syncLayoutMode();
          this._renderAllViews();
        };
        if (typeof this.reducedMotionMql.addEventListener === "function") {
          this.reducedMotionMql.addEventListener("change", onMotionChange);
          this.cleanups.push(() => {
            try { this.reducedMotionMql.removeEventListener("change", onMotionChange); } catch (_) {}
          });
        }
      }

      /* ResizeObserver for responsive DPR-sharp canvas */
      if (typeof window !== "undefined" && typeof window.ResizeObserver === "function") {
        this.resizeObserver = new window.ResizeObserver(() => {
          this._resizeCanvas();
          this.needsRender = true;
          this._scheduleFrame();
        });
        this.resizeObserver.observe(dom.canvasWrap);
      } else {
        this._listen(window, "resize", () => {
          this._resizeCanvas();
          this.needsRender = true;
          this._scheduleFrame();
        });
      }

      /* MutationObserver for live CSS theme & data-mode updates */
      if (typeof window !== "undefined" && typeof window.MutationObserver === "function" && document.documentElement) {
        this.themeObserver = new window.MutationObserver((mutations) => {
          let themeDirty = false;
          let modeDirty = false;
          for (let i = ZERO; i < mutations.length; i += ONE) {
            const attr = mutations[i].attributeName;
            if (attr === "data-mode") modeDirty = true;
            if (attr === "data-theme" || attr === "style" || attr === "class") themeDirty = true;
          }
          if (modeDirty && !this.opts.mode) {
            this.setMode(readDocumentMode());
          }
          if (themeDirty) {
            this._refreshTheme();
          }
        });
        this.themeObserver.observe(document.documentElement, {
          attributes: true,
          attributeFilter: ["data-theme", "data-mode", "style", "class"]
        });
      }

      this._resizeCanvas();
    }

    /* ── Public Methods ────────────────────────────────────────────────── */

    updateTrace(traceSnapshot) {
      if (this.destroyed) return;
      this.traceSnapshotRaw = traceSnapshot && typeof traceSnapshot === "object" ? traceSnapshot : null;

      if (this.opts.connectTraceStream && this.traceSnapshotRaw) {
        const nextPromptId = this.traceSnapshotRaw.prompt_id || this.traceSnapshotRaw.promptId || null;
        if (nextPromptId && String(nextPromptId) !== this.ssePromptId && !this.traceSnapshotRaw.done) {
          this._connectTraceSse(String(nextPromptId));
        }
      }

      this._recomputeModel();
    }

    ingestEvent(event) {
      if (this.destroyed || !event || typeof event !== "object") return;
      const base = this.traceSnapshotRaw && typeof this.traceSnapshotRaw === "object"
        ? Object.assign({}, this.traceSnapshotRaw)
        : { prompt_id: event.promptId || event.prompt_id || "", events: [], done: false };
      const nextEvents = Array.isArray(base.events) ? base.events.slice() : [];
      nextEvents.push(event);
      if (nextEvents.length > LIMITS_CONFIG.MAX_CONSOLE_EVENTS) {
        nextEvents.splice(ZERO, nextEvents.length - LIMITS_CONFIG.MAX_CONSOLE_EVENTS);
      }
      base.events = nextEvents;
      const kind = String(event.kind || event.type || "").toLowerCase();
      if (kind === "done" || kind === "prompt_end") {
        base.done = true;
      }
      if (event.provider && !base.provider) base.provider = event.provider;
      if (event.model && !base.model) base.model = event.model;
      this.updateTrace(base);
    }

    setZoom(level) {
      if (this.destroyed) return;
      if (level === CAMERA_MODES.AUTO) {
        this.setCameraMode(CAMERA_MODES.AUTO);
        return;
      }
      if (level === CAMERA_MODES.FIT) {
        this.setCameraMode(CAMERA_MODES.FIT);
        return;
      }
      const num = Number(level);
      if (!Number.isFinite(num)) return;
      this.cameraMode = CAMERA_MODES.MANUAL;
      this.camera.targetZoom = clamp(num, CAMERA_CONFIG.MIN_ZOOM, CAMERA_CONFIG.MAX_ZOOM);
      this._updateCameraButtons();
      this.needsRender = true;
      this._scheduleFrame();
    }

    setCameraMode(nextMode) {
      if (this.destroyed) return;
      if (nextMode !== CAMERA_MODES.AUTO && nextMode !== CAMERA_MODES.FIT && nextMode !== CAMERA_MODES.MANUAL) {
        return;
      }
      this.cameraMode = nextMode;
      if (nextMode === CAMERA_MODES.FIT) {
        this.camera.targetPanX = ZERO;
        this.camera.targetPanY = ZERO;
        this.camera.targetZoom = CAMERA_CONFIG.ZOOM_FIT_ALL;
      } else if (nextMode === CAMERA_MODES.AUTO) {
        this._computeAutoCameraTarget();
      }
      this._updateCameraButtons();
      this.needsRender = true;
      this._scheduleFrame();
    }

    setView(nextView, isUserAction) {
      if (this.destroyed) return;
      const valid = nextView === VIEWS.CONSOLE ? VIEWS.CONSOLE : VIEWS.ORBIT;
      if (isUserAction) this.userPinnedView = true;
      this.view = valid;
      this._syncLayoutMode();
      this._renderAllViews();
      if (valid === VIEWS.ORBIT && !this.reducedMotion) {
        this._resizeCanvas();
        this.needsRender = true;
        this._scheduleFrame();
      } else {
        this._stopRaf();
      }
