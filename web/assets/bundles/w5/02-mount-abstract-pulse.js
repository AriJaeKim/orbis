  function mountAbstractPulse(container, getTelemetry) {
    if (!container || container.nodeType !== 1) return null;
    injectStyles();

    const root = el("div", "fw-vp-pulse-root");
    const canvas = document.createElement("canvas");
    canvas.className = "fw-vp-pulse-canvas";
    canvas.setAttribute("role", "img");
    canvas.setAttribute("aria-label", "Live telemetry abstract aurora pulse visualizer");

    const hud = el("div", "fw-vp-pulse-hud");
    const hudDot = el("span", "fw-vp-pulse-dot");
    hudDot.dataset.state = "idle";
    const hudBody = el("span", "fw-vp-pulse-metric");
    hud.appendChild(hudDot);
    hud.appendChild(hudBody);

    root.appendChild(canvas);
    root.appendChild(hud);
    container.replaceChildren(root);

    const ctx = canvas.getContext("2d", { alpha: false });
    let telemetrySource = getTelemetry;
    let destroyed = false;
    let rafId = 0;
    let width = 320;
    let height = 240;
    let dpr = 1;
    let lastTs = 0;
    let phase = 0;
    let lastHudSignature = "";
    let lastHudUpdateTs = 0;

    const motionQuery = typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)")
      : null;
    let reducedMotion = Boolean(motionQuery && motionQuery.matches);

    // Smoothed animation state
    const smooth = {
      energy: 0.16,
      amplitude: 0.22,
      cacheShift: 0.35,
      burn: 0,
      queueRipple: 0,
      hueBias: 0
    };

    // Deterministic luminous particles
    const PARTICLE_COUNT = 34;
    const particles = [];
    for (let i = 0; i < PARTICLE_COUNT; i += 1) {
      const seed = (i + 1) * 1.61803398875;
      particles.push({
        x: (seed * 73.17) % 1,
        y: (seed * 41.93) % 1,
        radius: 1.0 + ((i * 37) % 100) / 38,
        depth: 0.35 + ((i * 53) % 100) / 140,
        twinkleOffset: (i * 2.39996) % (Math.PI * 2),
        driftX: (((i * 19) % 100) / 100 - 0.5) * 0.018
      });
    }

    function computeTargets(raw) {
      if (!raw) {
        return {
          available: false,
          activeAgents: null,
          tokensPerMin: null,
          cacheHitPct: null,
          burnMode: false,
          gateQueueDepth: null,
          energy: 0.14,
          amplitude: 0.18,
          cacheShift: 0.25,
          burn: 0,
          queueRipple: 0,
          hueBias: 0
        };
      }
      const activeAgents = nonNegativeNumber(raw.activeAgents);
      const tokensPerMin = nonNegativeNumber(raw.tokensPerMin);
      const cacheHitPct = finiteNumber(raw.cacheHitPct);
      const burnMode = parseBurnMode(raw.burnMode);
      const gateQueueDepth = nonNegativeNumber(raw.gateQueueDepth);

      const agentFactor = activeAgents !== null ? clamp(activeAgents / 6, 0, 1.35) : 0;
      const tokenFactor = tokensPerMin !== null
        ? clamp(Math.log10(1 + tokensPerMin) / 5.2, 0, 1.25)
        : 0;
      const queueFactor = gateQueueDepth !== null ? clamp(gateQueueDepth / 8, 0, 1) : 0;
      const burnBoost = burnMode ? 1 : 0;

      const isIdle = (activeAgents === null || activeAgents === 0) &&
        (tokensPerMin === null || tokensPerMin < 50) &&
        !burnMode;

      const energy = isIdle
        ? 0.16 + queueFactor * 0.12
        : clamp(0.24 + agentFactor * 0.38 + tokenFactor * 0.36 + burnBoost * 0.35, 0.2, 1.45);
      const amplitude = isIdle
        ? 0.20 + queueFactor * 0.1
        : clamp(0.28 + agentFactor * 0.34 + tokenFactor * 0.32 + burnBoost * 0.28, 0.24, 1.35);
      const cacheShift = cacheHitPct !== null ? clamp(cacheHitPct / 100, 0, 1) : 0.3;

      return {
        available: true,
        activeAgents,
        tokensPerMin,
        cacheHitPct,
        burnMode,
        gateQueueDepth,
        energy,
        amplitude,
        cacheShift,
        burn: burnBoost,
        queueRipple: queueFactor,
        hueBias: extractProviderBias(raw.providerMix)
      };
    }

    function updateHud(targets, now) {
      if (now - lastHudUpdateTs < 240 && lastHudSignature) return;
      lastHudUpdateTs = now;

      if (!targets.available) {
        const sig = "unavailable";
        if (sig === lastHudSignature) return;
        lastHudSignature = sig;
        hudDot.dataset.state = "unavailable";
        hudBody.replaceChildren(el("span", "fw-vp-pulse-label", "Telemetry unavailable"));
        return;
      }

      const agentsTxt = formatCount(targets.activeAgents);
      const cacheTxt = formatPct(targets.cacheHitPct);
      const burnTxt = targets.burnMode ? "BURN" : (targets.activeAgents && targets.activeAgents > 0 ? "LIVE" : "CALM");
      const dotState = targets.burnMode
        ? "burn"
        : (targets.cacheHitPct !== null && targets.cacheHitPct >= 65 ? "emerald" : (targets.activeAgents ? "live" : "idle"));

      const sig = dotState + "|" + agentsTxt + "|" + cacheTxt + "|" + burnTxt;
      if (sig === lastHudSignature) return;
      lastHudSignature = sig;

      hudDot.dataset.state = dotState;
      hudBody.replaceChildren(
        el("span", "fw-vp-pulse-label", "Agents"),
        el("span", "fw-vp-pulse-val", agentsTxt),
        el("span", "fw-vp-pulse-sep"),
        el("span", "fw-vp-pulse-label", "Cache"),
        el("span", "fw-vp-pulse-val", cacheTxt),
        el("span", "fw-vp-pulse-sep"),
        el("span", "fw-vp-pulse-val", burnTxt)
      );
    }

    function resize() {
      if (destroyed) return;
      const rect = root.getBoundingClientRect();
      const nextW = Math.max(120, Math.round(rect.width || 320));
      const nextH = Math.max(120, Math.round(rect.height || 240));
      const nextDpr = Math.min(typeof window !== "undefined" ? (window.devicePixelRatio || 1) : 1, 2);
      if (nextW !== width || nextH !== height || nextDpr !== dpr) {
        width = nextW;
        height = nextH;
        dpr = nextDpr;
        canvas.width = Math.round(width * dpr);
        canvas.height = Math.round(height * dpr);
      }
      if (reducedMotion) {
        renderFrame(performance.now(), true);
      }
    }

    function hsla(h, s, l, a) {
      const hue = ((h % 360) + 360) % 360;
      return "hsla(" + hue.toFixed(1) + ", " + s.toFixed(1) + "%, " + l.toFixed(1) + "%, " + a.toFixed(3) + ")";
    }

    function drawFrame(t) {
      if (!ctx) return;
      ctx.save();
      ctx.scale(dpr, dpr);

      // Deep obsidian void backdrop
      const bgGrad = ctx.createRadialGradient(
        width * 0.5, height * 0.48, Math.min(width, height) * 0.04,
        width * 0.5, height * 0.5, Math.max(width, height) * 0.78
      );
      bgGrad.addColorStop(0, "#0b1224");
      bgGrad.addColorStop(0.55, "#050812");
      bgGrad.addColorStop(1, "#020308");
      ctx.globalCompositeOperation = "source-over";
      ctx.fillStyle = bgGrad;
      ctx.fillRect(0, 0, width, height);

      // Compute dynamic Apple-style harmonic palette
      // Low cache -> indigo/violet (248..278); High cache -> cyan/emerald (162..196)
      const baseHue = lerp(252, 174, smooth.cacheShift) + smooth.hueBias;
      const accentHue = lerp(212, 152, smooth.cacheShift) + smooth.hueBias * 0.6;
      const warmHue = lerp(296, 22, smooth.burn);

      // 1. Softly pulsing radial energy orbs
      ctx.globalCompositeOperation = "screen";
      const orbConfigs = [
        {
          cx: width * (0.32 + Math.sin(t * 0.42) * 0.14),
          cy: height * (0.48 + Math.cos(t * 0.35) * 0.14),
          r: Math.min(width, height) * (0.36 + Math.sin(t * 0.9) * 0.05 * smooth.energy),
          hue: baseHue,
          sat: lerp(78, 92, smooth.burn),
          lit: lerp(50, 58, smooth.energy * 0.5),
          alpha: clamp(0.22 + smooth.energy * 0.14, 0.18, 0.44)
        },
        {
          cx: width * (0.68 + Math.cos(t * 0.37) * 0.15),
          cy: height * (0.46 + Math.sin(t * 0.48) * 0.15),
          r: Math.min(width, height) * (0.34 + Math.cos(t * 0.85) * 0.06 * smooth.energy),
          hue: accentHue,
          sat: 84,
          lit: 52,
          alpha: clamp(0.20 + smooth.cacheShift * 0.14 + smooth.energy * 0.1, 0.16, 0.42)
        },
        {
          cx: width * (0.50 + Math.sin(t * 0.61 + 1.4) * 0.18),
          cy: height * (0.54 + Math.cos(t * 0.53 + 0.8) * 0.12),
          r: Math.min(width, height) * (0.28 + smooth.burn * 0.12 + Math.sin(t * 1.3) * 0.04),
          hue: warmHue,
          sat: lerp(72, 95, smooth.burn),
          lit: lerp(48, 58, smooth.burn),
          alpha: clamp(0.14 + smooth.burn * 0.24 + smooth.energy * 0.08, 0.12, 0.46)
        }
      ];

      for (let i = 0; i < orbConfigs.length; i += 1) {
        const orb = orbConfigs[i];
        const grad = ctx.createRadialGradient(orb.cx, orb.cy, 0, orb.cx, orb.cy, orb.r);
        grad.addColorStop(0, hsla(orb.hue, orb.sat, orb.lit + 8, orb.alpha));
        grad.addColorStop(0.45, hsla(orb.hue + 14, orb.sat, orb.lit - 4, orb.alpha * 0.45));
        grad.addColorStop(1, hsla(orb.hue, orb.sat, 20, 0));
        ctx.fillStyle = grad;
        ctx.beginPath();
        ctx.arc(orb.cx, orb.cy, orb.r, 0, Math.PI * 2);
        ctx.fill();
      }

      // 2. Layered translucent glowing aurora ribbons / harmonic sine-mesh waves
      ctx.globalCompositeOperation = "lighter";
      const ribbonCount = 5;
      const steps = Math.max(42, Math.min(96, Math.round(width / 10)));
      const midY = height * 0.52;
      const baseAmp = height * (0.065 + smooth.amplitude * 0.145);

      for (let r = 0; r < ribbonCount; r += 1) {
        const ratio = r / (ribbonCount - 1);
        const ribbonHue = smooth.burn > 0.25 && r === 2
          ? lerp(accentHue, 26, smooth.burn)
          : lerp(baseHue - 18, accentHue + 22, ratio);
        const speed = 0.65 + r * 0.22;
        const freq = 1.45 + r * 0.48 + smooth.queueRipple * 0.65;
        const harmonicFreq = freq * 2.15;
        const ribbonAmp = baseAmp * (0.62 + Math.sin(ratio * Math.PI) * 0.55);
        const ribbonThickness = height * (0.045 + (1 - Math.abs(ratio - 0.5) * 1.4) * 0.055);
        const yOffset = (ratio - 0.5) * height * 0.18;

        const topPts = [];
        const botPts = [];

        for (let s = 0; s <= steps; s += 1) {
          const u = s / steps;
          const x = u * width;
          // Soft envelope tapers waves cleanly at left/right edges like Siri/Apple Music
          const envelope = Math.pow(Math.sin(u * Math.PI), 1.35);
          const primaryWave = Math.sin(u * Math.PI * 2 * freq + t * speed + r * 1.15);
          const secondaryWave = Math.cos(u * Math.PI * 2 * harmonicFreq - t * speed * 1.35 + r * 2.1) * (0.32 + smooth.energy * 0.22);
          const ripple = Math.sin(u * Math.PI * 6 + t * 2.4 + r) * (0.08 + smooth.queueRipple * 0.16);
          const yCenter = midY + yOffset + (primaryWave + secondaryWave + ripple) * ribbonAmp * envelope;
          const halfThick = ribbonThickness * (0.45 + 0.55 * envelope) * (0.85 + 0.25 * Math.sin(u * Math.PI * 3 + t + r));
          topPts.push({ x, y: yCenter - halfThick });
          botPts.push({ x, y: yCenter + halfThick });
        }

        // Translucent aurora ribbon body
        const fillGrad = ctx.createLinearGradient(0, midY - baseAmp * 1.8, width, midY + baseAmp * 1.8);
        const fillAlpha = clamp(0.065 + smooth.energy * 0.045 + smooth.burn * 0.03, 0.05, 0.17);
        fillGrad.addColorStop(0, hsla(ribbonHue - 24, 86, 56, 0));
        fillGrad.addColorStop(0.25, hsla(ribbonHue, 88, 60, fillAlpha));
        fillGrad.addColorStop(0.5, hsla(ribbonHue + 18, 92, 66, fillAlpha * 1.35));
        fillGrad.addColorStop(0.75, hsla(ribbonHue + 34, 86, 58, fillAlpha));
        fillGrad.addColorStop(1, hsla(ribbonHue + 45, 84, 52, 0));

        ctx.beginPath();
        ctx.moveTo(topPts[0].x, topPts[0].y);
        for (let s = 1; s < topPts.length; s += 1) {
          const prev = topPts[s - 1];
          const curr = topPts[s];
          ctx.quadraticCurveTo(prev.x, prev.y, (prev.x + curr.x) * 0.5, (prev.y + curr.y) * 0.5);
        }
        ctx.lineTo(topPts[topPts.length - 1].x, topPts[topPts.length - 1].y);
        for (let s = botPts.length - 1; s >= 0; s -= 1) {
          const curr = botPts[s];
          const next = botPts[Math.max(0, s - 1)];
          ctx.quadraticCurveTo(curr.x, curr.y, (curr.x + next.x) * 0.5, (curr.y + next.y) * 0.5);
        }
        ctx.closePath();
        ctx.fillStyle = fillGrad;
        ctx.fill();

        // Crisp luminous filament crest along ribbon spine
        const strokeGrad = ctx.createLinearGradient(0, 0, width, 0);
        const strokeAlpha = clamp(0.24 + smooth.energy * 0.28 + smooth.burn * 0.16, 0.2, 0.72);
        strokeGrad.addColorStop(0, hsla(ribbonHue - 20, 90, 72, 0));
        strokeGrad.addColorStop(0.2, hsla(ribbonHue, 92, 74, strokeAlpha * 0.75));
        strokeGrad.addColorStop(0.5, hsla(ribbonHue + 18, 96, 80, strokeAlpha));
        strokeGrad.addColorStop(0.8, hsla(ribbonHue + 30, 92, 74, strokeAlpha * 0.75));
        strokeGrad.addColorStop(1, hsla(ribbonHue + 40, 88, 68, 0));

        ctx.beginPath();
        for (let s = 0; s < topPts.length; s += 1) {
          const mx = topPts[s].x;
          const my = (topPts[s].y + botPts[s].y) * 0.5;
          if (s === 0) ctx.moveTo(mx, my);
          else {
            const pmx = topPts[s - 1].x;
            const pmy = (topPts[s - 1].y + botPts[s - 1].y) * 0.5;
            ctx.quadraticCurveTo(pmx, pmy, (pmx + mx) * 0.5, (pmy + my) * 0.5);
          }
        }
        ctx.strokeStyle = strokeGrad;
        ctx.lineWidth = r === 2 ? 1.8 : 1.15;
        ctx.stroke();
      }

      // 3. Luminous drifting bokeh particles
      const driftSpeed = 0.014 + smooth.energy * 0.028 + smooth.burn * 0.02;
      for (let i = 0; i < particles.length; i += 1) {
        const p = particles[i];
        const px = (((p.x + t * p.driftX * (0.7 + smooth.energy)) % 1) + 1) % 1;
        const py = (((p.y - t * driftSpeed * p.depth) % 1) + 1) % 1;
        const twinkle = 0.45 + 0.55 * Math.sin(t * (1.8 + p.depth * 1.4) + p.twinkleOffset);
        const x = px * width;
        const y = py * height;
        const radius = p.radius * (1.0 + smooth.energy * 0.35);
        const pHue = i % 3 === 0 ? accentHue : (i % 3 === 1 ? baseHue : warmHue);
        const alpha = clamp(twinkle * (0.28 + smooth.energy * 0.34), 0.1, 0.78);

        const pGrad = ctx.createRadialGradient(x, y, 0, x, y, radius * 3.2);
        pGrad.addColorStop(0, hsla(pHue, 92, 82, alpha));
        pGrad.addColorStop(0.4, hsla(pHue, 88, 66, alpha * 0.4));
        pGrad.addColorStop(1, hsla(pHue, 80, 50, 0));
        ctx.fillStyle = pGrad;
        ctx.beginPath();
        ctx.arc(x, y, radius * 3.2, 0, Math.PI * 2);
        ctx.fill();
      }

      ctx.restore();
    }

    function renderFrame(now, snapImmediate) {
      if (destroyed) return;
      const raw = readTelemetrySafe(telemetrySource);
      const targets = computeTargets(raw);
      updateHud(targets, now);

      const dt = lastTs ? clamp((now - lastTs) / 1000, 0.001, 0.08) : 0.016;
      lastTs = now;
      const blend = snapImmediate ? 1 : clamp(dt * 4.5, 0.03, 0.25);

      smooth.energy = lerp(smooth.energy, targets.energy, blend);
      smooth.amplitude = lerp(smooth.amplitude, targets.amplitude, blend);
      smooth.cacheShift = lerp(smooth.cacheShift, targets.cacheShift, blend);
      smooth.burn = lerp(smooth.burn, targets.burn, blend);
      smooth.queueRipple = lerp(smooth.queueRipple, targets.queueRipple, blend);
      smooth.hueBias = lerp(smooth.hueBias, targets.hueBias, blend);

      if (!reducedMotion) {
        phase += dt * (0.55 + smooth.energy * 1.15 + smooth.burn * 0.65);
      } else if (phase === 0) {
        phase = 1.25;
      }

      drawFrame(phase);
    }

    function isPulseCanvasActive() {
      if (destroyed || !root.isConnected) return false;
      if (typeof document !== "undefined" && document.hidden) return false;
      const tabPanel = root.closest ? root.closest(".tab-panel") : null;
      if (tabPanel && !tabPanel.classList.contains("is-active")) return false;
      return root.offsetParent !== null;
    }

    function stop() {
      if (rafId) {
        cancelAnimationFrame(rafId);
        rafId = 0;
      }
      lastTs = 0;
    }

    function loop(now) {
      rafId = 0;
      if (!isPulseCanvasActive()) {
        lastTs = 0;
        return;
      }
      renderFrame(now, false);
      if (!reducedMotion && isPulseCanvasActive()) {
        rafId = requestAnimationFrame(loop);
      }
    }

    function start() {
      if (destroyed) return;
      stop();
      if (!isPulseCanvasActive()) return;
      if (reducedMotion) {
        renderFrame(performance.now(), true);
      } else {
        rafId = requestAnimationFrame(loop);
      }
    }

    let resizeRafId = 0;
    const onWindowResize = () => {
      if (resizeRafId || destroyed) return;
      resizeRafId = requestAnimationFrame(() => {
        resizeRafId = 0;
        if (!destroyed && isPulseCanvasActive()) resize();
      });
    };
    const onPulseVisibilityOrTab = () => {
      if (destroyed) return;
      if (isPulseCanvasActive()) {
        resize();
        if (!rafId) start();
      } else {
        stop();
      }
    };

    let resizeObserver = null;
    if (typeof ResizeObserver === "function") {
      resizeObserver = new ResizeObserver(onWindowResize);
      resizeObserver.observe(root);
    }
    let intersectionObserver = null;
    if (typeof IntersectionObserver === "function") {
      intersectionObserver = new IntersectionObserver(onPulseVisibilityOrTab, { threshold: 0.01 });
      intersectionObserver.observe(root);
    }
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onPulseVisibilityOrTab);
    }
