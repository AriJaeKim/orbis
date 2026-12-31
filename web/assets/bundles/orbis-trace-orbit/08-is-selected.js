      /* Traveling energy pulse dot on active or completed transitions */
      if (isActive || isDone) {
        const progress = (this.simTimeSec * ORBIT_GEOMETRY.PULSE_SPEED_PER_SEC + arcIndex * ORBIT_GEOMETRY.PULSE_ARC_PHASE_OFFSET) % ONE;
        const idx = clamp(Math.floor(progress * ORBIT_GEOMETRY.ARC_SEGMENTS), ZERO, points.length - ONE);
        const p = points[idx];
        ctx.save();
        ctx.beginPath();
        ctx.arc(p.sx, p.sy, ORBIT_GEOMETRY.PULSE_DOT_RADIUS * clamp(p.scale, HALF, ORBIT_GEOMETRY.PULSE_MAX_SCALE), ZERO, FULL_TURN_RAD);
        ctx.fillStyle = rgbaFromRgb(rgb, ALPHA_LEVELS.PULSE_GLOW);
        ctx.fill();
        ctx.restore();
      }
    }

    _drawNodeSphere(ctx, item, pulseWave) {
      const rgb = this._statusRgb(item.status);
      const t = this.theme;
      const isSelected = this.selectedNodeId === item.id;
      const isHovered = this.hoveredNodeId === item.id;
      const isActive = item.status === NODE_STATUS.ACTIVE || item.status === NODE_STATUS.NEEDS_INPUT || item.status === NODE_STATUS.PENDING_CONNECTION;
      const isPendingConn = item.status === NODE_STATUS.PENDING_CONNECTION;
      const isPending = item.status === NODE_STATUS.PENDING || item.status === NODE_STATUS.UNKNOWN || item.status === NODE_STATUS.SKIPPED;
      const r = Math.max(ORBIT_GEOMETRY.MIN_SPHERE_RADIUS_PX, item.baseRadius * item.proj.scale);

      ctx.save();

      /* Soft atmospheric halo */
      const haloScale = item.haloMultiplier * (isActive ? (ONE + pulseWave * TIMING_CONFIG.PULSE_HALO_SWING) : ONE);
      const haloR = r * haloScale;
      const haloGrad = ctx.createRadialGradient(item.proj.sx, item.proj.sy, r * HALF, item.proj.sx, item.proj.sy, haloR);
      const haloAlpha = isActive
        ? ALPHA_LEVELS.HALO_ACTIVE
        : (item.status === NODE_STATUS.COMPLETED ? ALPHA_LEVELS.HALO_COMPLETED : ALPHA_LEVELS.HALO_IDLE);
      haloGrad.addColorStop(ZERO, rgbaFromRgb(rgb, haloAlpha));
      haloGrad.addColorStop(ONE, rgbaFromRgb(rgb, ZERO));
      ctx.beginPath();
      ctx.arc(item.proj.sx, item.proj.sy, haloR, ZERO, FULL_TURN_RAD);
      ctx.fillStyle = haloGrad;
      ctx.fill();

      /* 3D shaded sphere body */
      const specX = item.proj.sx - r * ORBIT_GEOMETRY.SPECULAR_OFFSET_RATIO;
      const specY = item.proj.sy - r * ORBIT_GEOMETRY.SPECULAR_OFFSET_RATIO;
      const bodyGrad = ctx.createRadialGradient(specX, specY, r * ORBIT_GEOMETRY.SPECULAR_INNER_RATIO, item.proj.sx, item.proj.sy, r);
      bodyGrad.addColorStop(ZERO, rgbaFromRgb(t.ink, isPending ? ALPHA_LEVELS.NODE_FILL_SOFT : ALPHA_LEVELS.SPECULAR_HIGHLIGHT));
      bodyGrad.addColorStop(ORBIT_GEOMETRY.SPHERE_MID_STOP, rgbaFromRgb(rgb, isPending ? ALPHA_LEVELS.DIM_PENDING : ALPHA_LEVELS.NODE_FILL_SOLID));
      bodyGrad.addColorStop(ONE, rgbaFromRgb(t.surface, ALPHA_LEVELS.NODE_FILL_SOLID));

      ctx.beginPath();
      ctx.arc(item.proj.sx, item.proj.sy, r, ZERO, FULL_TURN_RAD);
      ctx.fillStyle = bodyGrad;
      ctx.fill();

      ctx.strokeStyle = rgbaFromRgb(rgb, isPending ? ALPHA_LEVELS.DIM_PENDING : ONE);
      ctx.lineWidth = isSelected || isHovered ? ORBIT_GEOMETRY.LINE_WIDTH_SELECTED : ORBIT_GEOMETRY.LINE_WIDTH_RING;
      ctx.stroke();

      /* Amber pulsing ring for pending_connection (offline / waiting for connection) */
      if (isPendingConn) {
        const ringPad = 4 + pulseWave * 7;
        const ringAlpha = 0.88 - pulseWave * 0.56;
        ctx.save();
        ctx.beginPath();
        ctx.arc(item.proj.sx, item.proj.sy, r + ringPad, ZERO, FULL_TURN_RAD);
        ctx.strokeStyle = rgbaFromRgb(t.amber, ringAlpha);
        ctx.lineWidth = 2.2;
        ctx.stroke();

        ctx.beginPath();
        ctx.setLineDash([ORBIT_GEOMETRY.DASH_SEG_PX, ORBIT_GEOMETRY.DASH_GAP_PX]);
        ctx.arc(item.proj.sx, item.proj.sy, r + 4.5, ZERO, FULL_TURN_RAD);
        ctx.strokeStyle = rgbaFromRgb(t.amber, 0.72);
        ctx.lineWidth = 1.4;
        ctx.stroke();
        ctx.restore();
      }

      /* Selection or active focus ring */
      if (isSelected || isHovered) {
        ctx.beginPath();
        ctx.arc(item.proj.sx, item.proj.sy, r + ORBIT_GEOMETRY.SELECTED_RING_PAD_PX, ZERO, FULL_TURN_RAD);
        ctx.strokeStyle = rgbaFromRgb(t.accent, ALPHA_LEVELS.ARC_ACTIVE);
        ctx.lineWidth = ORBIT_GEOMETRY.LINE_WIDTH_RING;
        ctx.stroke();
      }

      if (!item._deferLabel) {
        const placed = this._measureLabelCandidate(ctx, item, r);
        if (placed) this._drawLabelPill(ctx, placed, placed.defaultX, placed.defaultY);
      }

      ctx.restore();
    }

    _measureLabelCandidate(ctx, item, r) {
      const isSelected = this.selectedNodeId === item.id;
      const isHovered = this.hoveredNodeId === item.id;
      const isActive = item.status === NODE_STATUS.ACTIVE;
      const isCalmDefault = isOrbitPrimaryMode(this.mode);
      const isSatellite = String(item.id || "").indexOf("sat:") === ZERO;
      const showLabel = isSelected || isHovered
        ? true
        : (!isSatellite && item.id !== "core" && (isCalmDefault ? isActive : true));
      if (!showLabel) return null;
      const fontSize = item.fontSize;
      ctx.font = "600 " + fontSize + "px system-ui, -apple-system, BlinkMacSystemFont, sans-serif";
      const compactFn = typeof window.__fwCompactThreadLabel === "function"
        ? window.__fwCompactThreadLabel : null;
      const formattedLabel = compactFn
        ? compactFn(item.label, item.id, isSatellite ? "subagent" : "thread")
        : item.label;
      const labelTxt = truncateText(formattedLabel, Math.min(ORBIT_GEOMETRY.MAX_LABEL_CHARS, 14));
      const textW = ctx.measureText(labelTxt).width;
      const pillW = textW + ORBIT_GEOMETRY.LABEL_PAD_X_PX * TWO;
      const pillH = ORBIT_GEOMETRY.LABEL_HEIGHT_PX;
      const gap = ORBIT_GEOMETRY.LABEL_OFFSET_Y_PX * HALF;
      const priority = isSelected ? 4 : isHovered ? 3 : isActive ? 2
        : (item.status === NODE_STATUS.FAILED ? 1.5 : (isSatellite ? 0 : 1));
      return {
        item,
        r,
        fontSize,
        labelTxt,
        pillW,
        pillH,
        gap,
        priority,
        depth: item.proj.depth,
        forceShow: isSelected || isHovered,
        defaultX: item.proj.sx - pillW * HALF,
        defaultY: item.proj.sy + r + gap
      };
    }

    _resolveOrbitLabelPlacements(candidates, boundsW, boundsH) {
      const LABEL_PAD_PX = 4;
      const EDGE_MARGIN_PX = 4;
      const sorted = candidates.slice().sort((a, b) =>
        (b.priority - a.priority) || (a.depth - b.depth)
      );
      const placed = [];
      const overlaps = (ax, ay, aw, ah, b) =>
        ax < b.x + b.w + LABEL_PAD_PX && ax + aw + LABEL_PAD_PX > b.x &&
        ay < b.y + b.h + LABEL_PAD_PX && ay + ah + LABEL_PAD_PX > b.y;
      const clampX = (x, w) => clamp(x, EDGE_MARGIN_PX, Math.max(EDGE_MARGIN_PX, boundsW - w - EDGE_MARGIN_PX));
      const clampY = (y, h) => clamp(y, EDGE_MARGIN_PX, Math.max(EDGE_MARGIN_PX, boundsH - h - EDGE_MARGIN_PX));

      for (const c of sorted) {
        const sx = c.item.proj.sx;
        const sy = c.item.proj.sy;
        const r = c.r;
        const g = c.gap;
        const w = c.pillW;
        const h = c.pillH;
        const offsets = [
          [sx - w * HALF, sy + r + g],
          [sx - w * HALF, sy - r - g - h],
          [sx + r + g, sy - h * HALF],
          [sx - r - g - w, sy - h * HALF],
          [sx - w * HALF, sy + r + g + h + LABEL_PAD_PX],
          [sx - w * HALF, sy - r - g - h * TWO - LABEL_PAD_PX]
        ];
        let chosen = null;
        for (const [rawX, rawY] of offsets) {
          const cx = clampX(rawX, w);
          const cy = clampY(rawY, h);
          if (!placed.some((p) => overlaps(cx, cy, w, h, p))) {
            chosen = { x: cx, y: cy };
            break;
          }
        }
        if (!chosen && c.forceShow) {
          chosen = { x: clampX(c.defaultX, w), y: clampY(c.defaultY, h) };
        }
        if (chosen) {
          placed.push({ cand: c, x: chosen.x, y: chosen.y, w, h });
        }
      }
      return placed;
    }

    _drawLabelPill(ctx, cand, pillX, pillY) {
      const t = this.theme;
      const item = cand.item;
      const isSelected = this.selectedNodeId === item.id;
      const isActive = item.status === NODE_STATUS.ACTIVE;
      const isPending = item.status === NODE_STATUS.PENDING;
      const rgb = this._statusRgb(item.status);
      ctx.save();
      ctx.font = "600 " + cand.fontSize + "px system-ui, -apple-system, BlinkMacSystemFont, sans-serif";
      this._drawRoundedRect(ctx, pillX, pillY, cand.pillW, cand.pillH, ORBIT_GEOMETRY.LABEL_RADIUS_PX);
      ctx.fillStyle = rgbaFromRgb(t.surface, ALPHA_LEVELS.LABEL_BG);
      ctx.fill();
      const borderRgb = isActive || isSelected ? rgb : t.ink;
      const borderAlpha = isActive || isSelected ? ALPHA_LEVELS.ARC_COMPLETED : ALPHA_LEVELS.LABEL_BORDER;
      ctx.strokeStyle = rgbaFromRgb(borderRgb, borderAlpha);
      ctx.lineWidth = ORBIT_GEOMETRY.LINE_WIDTH_THIN;
      ctx.stroke();
      ctx.fillStyle = rgbaFromRgb(isPending ? t.ink2 : t.ink, ONE);
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(cand.labelTxt, pillX + cand.pillW * HALF, pillY + cand.pillH * HALF);
      ctx.restore();
    }

    _drawRoundedRect(ctx, x, y, w, h, radius) {
      const r = Math.min(radius, w * HALF, h * HALF);
      ctx.beginPath();
      ctx.moveTo(x + r, y);
      ctx.lineTo(x + w - r, y);
      ctx.quadraticCurveTo(x + w, y, x + w, y + r);
      ctx.lineTo(x + w, y + h - r);
      ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h);
      ctx.lineTo(x + r, y + h);
      ctx.quadraticCurveTo(x, y + h, x, y + h - r);
      ctx.lineTo(x, y + r);
      ctx.quadraticCurveTo(x, y, x + r, y);
      ctx.closePath();
    }

    _renderCanvas3D() {
      const ctx = this.dom.ctx;
      if (!ctx) return;

      const w = this.canvasWidth;
      const h = this.canvasHeight;
      const t = this.theme;
      const m = this.model;

      ctx.clearRect(ZERO, ZERO, w, h);

      const isAnimated = Boolean(m.activeStageId || m.runningSatelliteCount > ZERO);
      const yawDrift = isAnimated
        ? Math.sin(this.simTimeSec * CAMERA_CONFIG.YAW_DRIFT_SPEED_RAD) * CAMERA_CONFIG.YAW_DRIFT_AMPLITUDE_RAD
        : ZERO;
      const yawRad = CAMERA_CONFIG.BASE_YAW_Y_RAD + yawDrift;
      const tiltRad = CAMERA_CONFIG.BASE_TILT_X_RAD;
      const pulseWave = Math.sin(this.simTimeSec * TIMING_CONFIG.PULSE_PHASE_SPEED_RAD) * HALF + HALF;

      const origin = { x: ZERO, y: ZERO, z: ZERO };

      /* 1. Ambient 3D orbital reference rings */
      this._draw3DEllipse(
        ctx,
        origin,
        ORBIT_GEOMETRY.STAGE_RING_RADIUS_X * ORBIT_GEOMETRY.INNER_GRID_SCALE,
        ORBIT_GEOMETRY.STAGE_RING_RADIUS_Z * ORBIT_GEOMETRY.INNER_GRID_SCALE,
        ZERO,
        yawRad,
        tiltRad,
        rgbaFromRgb(t.ink, ALPHA_LEVELS.GRID_RING),
        ORBIT_GEOMETRY.LINE_WIDTH_THIN,
        true
      );
      this._draw3DEllipse(
        ctx,
        origin,
        ORBIT_GEOMETRY.STAGE_RING_RADIUS_X,
        ORBIT_GEOMETRY.STAGE_RING_RADIUS_Z,
        ZERO,
        yawRad,
        tiltRad,
        rgbaFromRgb(t.accent, ALPHA_LEVELS.STAGE_TRACK),
        ORBIT_GEOMETRY.LINE_WIDTH_THIN,
        false
      );
      if (m.satellites.length > ORBIT_GEOMETRY.SATELLITES_PER_LOCAL_RING) {
        this._draw3DEllipse(
          ctx,
          origin,
          ORBIT_GEOMETRY.WORKER_OUTER_RING_RADIUS_X,
          ORBIT_GEOMETRY.WORKER_OUTER_RING_RADIUS_Z,
          ZERO,
          yawRad,
          tiltRad,
          rgbaFromRgb(t.accent, ALPHA_LEVELS.SAT_TRACK),
          ORBIT_GEOMETRY.LINE_WIDTH_THIN,
          true
        );
      }

      /* 2. Stage world coordinates & pipeline progression arcs */
      const stageWorlds = STAGE_DEFS.map((def) => computeStageWorldPos(def));
      for (let i = ZERO; i < STAGE_DEFS.length - ONE; i += ONE) {
        const fromSt = m.stages[i];
        const toSt = m.stages[i + ONE];
        let arcStatus = NODE_STATUS.PENDING;
        if (toSt.status === NODE_STATUS.FAILED || fromSt.status === NODE_STATUS.FAILED) {
          arcStatus = NODE_STATUS.FAILED;
        } else if (toSt.status === NODE_STATUS.ACTIVE || fromSt.status === NODE_STATUS.ACTIVE) {
          arcStatus = NODE_STATUS.ACTIVE;
        } else if (toSt.status === NODE_STATUS.COMPLETED || fromSt.status === NODE_STATUS.COMPLETED) {
          arcStatus = NODE_STATUS.COMPLETED;
        }
        this._drawStageArc(ctx, stageWorlds[i], stageWorlds[i + ONE], arcStatus, yawRad, tiltRad, i);
      }

      /* 3. Worker satellite local orbital tracks & tethers */
      const isCalmDefault = isOrbitPrimaryMode(this.mode);
      const visibleSatellites = isCalmDefault
        ? m.satellites.filter((s) => s.status === NODE_STATUS.ACTIVE)
        : m.satellites;
      const workerAnchor = stageWorlds[WORKERS_STAGE_INDEX];
      const satWorlds = [];
      if (visibleSatellites.length > ZERO) {
        if (visibleSatellites.length <= ORBIT_GEOMETRY.SATELLITES_PER_LOCAL_RING) {
          this._draw3DEllipse(
            ctx,
            workerAnchor,
            ORBIT_GEOMETRY.WORKER_ORBIT_BASE_RADIUS,
            ORBIT_GEOMETRY.WORKER_ORBIT_BASE_RADIUS,
            ORBIT_GEOMETRY.WORKER_ORBIT_INCLINATION_RAD,
            yawRad,
            tiltRad,
            rgbaFromRgb(t.accent, ALPHA_LEVELS.SAT_TRACK),
            ORBIT_GEOMETRY.LINE_WIDTH_THIN,
            true
          );
        }

        const workerProj = projectPoint3D(workerAnchor, this.camera, w, h, yawRad, tiltRad);
        for (let i = ZERO; i < visibleSatellites.length; i += ONE) {
          const sat = visibleSatellites[i];
          const sWorld = computeSatelliteWorldPos(sat, workerAnchor, this.simTimeSec, visibleSatellites.length);
          const sProj = projectPoint3D(sWorld, this.camera, w, h, yawRad, tiltRad);
          satWorlds.push({ sat: sat, world: sWorld, proj: sProj });

          ctx.save();
          ctx.beginPath();
          ctx.moveTo(workerProj.sx, workerProj.sy);
          ctx.lineTo(sProj.sx, sProj.sy);
          ctx.strokeStyle = rgbaFromRgb(
            this._statusRgb(sat.status),
            sat.status === NODE_STATUS.ACTIVE ? ALPHA_LEVELS.ARC_COMPLETED : ALPHA_LEVELS.ARC_IDLE
          );
          ctx.lineWidth = ORBIT_GEOMETRY.LINE_WIDTH_THIN;
          ctx.stroke();
          ctx.restore();
        }
      }

      /* 3b. Luminous thrown light ball traveling from previous node to next node */
      if (this._lightBallThrow) {
        const elapsedThrow = this.simTimeSec - this._lightBallThrow.startSec;
        const rawT = clamp(elapsedThrow / this._lightBallThrow.durationSec, ZERO, ONE);
        const easeT = rawT < HALF ? 4 * rawT * rawT * rawT : ONE - Math.pow(-TWO * rawT + TWO, 3) * HALF;
        const fw = this._lightBallThrow.fromWorld;
        const tw = this._lightBallThrow.toWorld;
        const mx = (fw.x + tw.x) * HALF;
        const mz = (fw.z + tw.z) * HALF;
        const my = (fw.y + tw.y) * HALF - ORBIT_GEOMETRY.ARC_CONTROL_LIFT;
        const evalArc = (u) => {
          const inv = ONE - u;
          return projectPoint3D(
            {
              x: inv * inv * fw.x + TWO * inv * u * mx + u * u * tw.x,
              y: inv * inv * fw.y + TWO * inv * u * my + u * u * tw.y,
              z: inv * inv * fw.z + TWO * inv * u * mz + u * u * tw.z
            },
            this.camera,
            w,
            h,
            yawRad,
            tiltRad
          );
        };
        const tailSteps = 8;
        ctx.save();
        for (let k = tailSteps; k >= ONE; k -= ONE) {
          const u = clamp(easeT - k * 0.035, ZERO, ONE);
          const pt = evalArc(u);
          const fade = (ONE - k / (tailSteps + ONE)) * 0.55;
          const tr = Math.max(2, (6.5 - k * 0.55) * clamp(pt.scale, HALF, 1.8));
          ctx.beginPath();
          ctx.arc(pt.sx, pt.sy, tr, ZERO, FULL_TURN_RAD);
          ctx.fillStyle = rgbaFromRgb(t.accent, fade);
          ctx.fill();
        }
        const head = evalArc(easeT);
        const headR = 7.5 * clamp(head.scale, HALF, 1.8);
        const glow = ctx.createRadialGradient(head.sx, head.sy, 1, head.sx, head.sy, headR * 3.2);
        glow.addColorStop(ZERO, "rgba(255, 255, 255, 0.98)");
        glow.addColorStop(0.32, rgbaFromRgb(t.accent, 0.92));
        glow.addColorStop(ONE, rgbaFromRgb(t.accent, ZERO));
        ctx.beginPath();
        ctx.arc(head.sx, head.sy, headR * 3.2, ZERO, FULL_TURN_RAD);
        ctx.fillStyle = glow;
        ctx.fill();
        ctx.restore();
      }

      /* 4. Depth-sort all 3D spheres (back to front) and render */
      const renderQueue = [];

      const coreProj = projectPoint3D(origin, this.camera, w, h, yawRad, tiltRad);
      renderQueue.push({
        id: "core",
        label: m.hasTrace ? "Request Core" : "Ready",
        status: m.core.status,
        baseRadius: ORBIT_GEOMETRY.CORE_RADIUS,
        haloMultiplier: ORBIT_GEOMETRY.CORE_HALO_MULTIPLIER,
        fontSize: ORBIT_GEOMETRY.FONT_SIZE_CORE_PX,
        proj: coreProj
      });

      for (let i = ZERO; i < m.stages.length; i += ONE) {
        const st = m.stages[i];
        const stProj = projectPoint3D(stageWorlds[i], this.camera, w, h, yawRad, tiltRad);
        renderQueue.push({
          id: st.id,
          label: st.label,
          status: st.status,
          baseRadius: ORBIT_GEOMETRY.STAGE_NODE_RADIUS,
          haloMultiplier: ORBIT_GEOMETRY.STAGE_HALO_MULTIPLIER,
          fontSize: ORBIT_GEOMETRY.FONT_SIZE_STAGE_PX,
          proj: stProj
        });
      }

      for (let i = ZERO; i < satWorlds.length; i += ONE) {
        const entry = satWorlds[i];
        renderQueue.push({
          id: entry.sat.id,
          label: entry.sat.label,
          status: entry.sat.status,
          baseRadius: ORBIT_GEOMETRY.WORKER_NODE_RADIUS,
          haloMultiplier: ORBIT_GEOMETRY.WORKER_HALO_MULTIPLIER,
          fontSize: ORBIT_GEOMETRY.FONT_SIZE_SAT_PX,
          proj: entry.proj
        });
      }

      renderQueue.sort((a, b) => b.proj.depth - a.proj.depth);

      this.hitNodes = [];
      const labelCandidates = [];
      for (let i = ZERO; i < renderQueue.length; i += ONE) {
        const item = renderQueue[i];
        item._deferLabel = true;
        this._drawNodeSphere(ctx, item, pulseWave);
        const r = Math.max(
          ORBIT_GEOMETRY.MIN_NODE_RADIUS_PX,
          item.baseRadius * clamp(item.proj.scale, HALF, ORBIT_GEOMETRY.MAX_NODE_SCALE)
        );
        const cand = this._measureLabelCandidate(ctx, item, r);
        if (cand) labelCandidates.push(cand);
        this.hitNodes.push({
          id: item.id,
          sx: item.proj.sx,
          sy: item.proj.sy,
          hitRadius: Math.max(ORBIT_GEOMETRY.MIN_HIT_RADIUS_PX, item.baseRadius * item.proj.scale + ORBIT_GEOMETRY.HIT_PADDING_PX)
        });
      }
      const placedLabels = this._resolveOrbitLabelPlacements(labelCandidates, w, h);
