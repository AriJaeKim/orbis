(function initFwLiveWallpaper() {
  "use strict";

  const STORAGE_KEY = "fw.liveWallpaper.v1";
  const DB_NAME = "fwLiveWallpaperDb";
  const DB_VERSION = 1;
  const STORE_NAME = "wallpapers";
  const RECORD_ID = "current";
  const MAX_CUSTOM_BYTES = 64 * 1024 * 1024;
  const VALID_PRESETS = ["off", "aurora", "particles", "waves", "stars", "calm", "custom"];
  const PRESET_LABELS = {
    off: "Off",
    aurora: "Aurora Drift",
    particles: "Ambient Particles",
    waves: "Wave Mesh",
    stars: "Starfield",
    calm: "Calm Gradient",
    custom: "Custom"
  };
  const VIDEO_EXTS = [".mp4", ".webm"];
  const IMAGE_EXTS = [".gif", ".webp", ".png", ".jpg", ".jpeg"];

  const layer = document.getElementById("fwLiveBgLayer");
  if (!layer) return;

  const badgeEl = document.getElementById("fwLiveBgBadge");
  const presetGroupEl = document.getElementById("fwLiveBgPresetGroup");
  const opacityInput = document.getElementById("fwLiveBgOpacityInput");
  const opacityVal = document.getElementById("fwLiveBgOpacityVal");
  const blurInput = document.getElementById("fwLiveBgBlurInput");
  const blurVal = document.getElementById("fwLiveBgBlurVal");
  const motionBtn = document.getElementById("fwLiveBgMotionBtn");
  const motionDesc = document.getElementById("fwLiveBgMotionDesc");
  const fileMetaEl = document.getElementById("fwLiveBgFileMeta");
  const uploadBtn = document.getElementById("fwLiveBgUploadBtn");
  const fileInput = document.getElementById("fwLiveBgFileInput");
  const clearBtn = document.getElementById("fwLiveBgClearBtn");

  const reducedMotionMQ = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;

  function clamp(num, min, max, fallback) {
    const n = Number(num);
    if (!Number.isFinite(n)) return fallback;
    return Math.min(max, Math.max(min, Math.round(n)));
  }

  function normalizePreset(raw) {
    const s = String(raw || "").trim().toLowerCase();
    return VALID_PRESETS.indexOf(s) !== -1 ? s : "off";
  }

  function loadState() {
    const defaults = {
      preset: "off",
      opacity: 30,
      blur: 2,
      paused: false,
      userMotionOverride: false,
      customMeta: null
    };
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (!raw) return defaults;
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return defaults;
      return {
        preset: normalizePreset(parsed.preset),
        opacity: clamp(parsed.opacity, 5, 80, 30),
        blur: clamp(parsed.blur, 0, 20, 2),
        paused: Boolean(parsed.paused),
        userMotionOverride: Boolean(parsed.userMotionOverride),
        customMeta: parsed.customMeta && typeof parsed.customMeta === "object"
          ? {
              name: String(parsed.customMeta.name || "custom-wallpaper"),
              type: String(parsed.customMeta.type || ""),
              size: Number(parsed.customMeta.size || 0)
            }
          : null
      };
    } catch (_) {
      return defaults;
    }
  }

  let state = loadState();
  let customRecord = null; // { id, blob, name, type, size, updatedAt }
  let currentObjectUrl = "";
  let activeMediaKey = "";
  let renderedPreset = "";

  function saveState() {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify({
        preset: state.preset,
        opacity: state.opacity,
        blur: state.blur,
        paused: state.paused,
        userMotionOverride: state.userMotionOverride,
        customMeta: state.customMeta
      }));
    } catch (_) {}
  }

  function isReducedMotion() {
    return Boolean(reducedMotionMQ && reducedMotionMQ.matches);
  }

  function isEffectivelyPaused() {
    if (isReducedMotion() && !state.userMotionOverride) return true;
    return Boolean(state.paused);
  }

  function formatBytes(bytes) {
    const n = Number(bytes || 0);
    if (n >= 1024 * 1024) return (n / (1024 * 1024)).toFixed(1) + " MB";
    if (n >= 1024) return Math.round(n / 1024) + " KB";
    return n + " B";
  }

  function isVideoMedia(name, type) {
    const t = String(type || "").toLowerCase();
    if (t.indexOf("video/") === 0) return true;
    const low = String(name || "").toLowerCase();
    return VIDEO_EXTS.some((ext) => low.endsWith(ext));
  }

  function isAllowedMediaFile(file) {
    if (!file) return false;
    const t = String(file.type || "").toLowerCase();
    const low = String(file.name || "").toLowerCase();
    if (t.indexOf("video/mp4") === 0 || t.indexOf("video/webm") === 0) return true;
    if (t === "image/gif" || t === "image/webp" || t === "image/png" || t === "image/jpeg" || t === "image/jpg") return true;
    return VIDEO_EXTS.concat(IMAGE_EXTS).some((ext) => low.endsWith(ext));
  }

  /* ── IndexedDB Persistence (fwLiveWallpaperDb) ─────────────────────────── */
  function openWallpaperDb() {
    return new Promise((resolve, reject) => {
      if (!window.indexedDB) {
        reject(new Error("IndexedDB unavailable"));
        return;
      }
      const req = window.indexedDB.open(DB_NAME, DB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          db.createObjectStore(STORE_NAME, { keyPath: "id" });
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => reject(req.error || new Error("Failed to open IndexedDB"));
    });
  }

  async function idbGetWallpaper() {
    const db = await openWallpaperDb();
    return new Promise((resolve, reject) => {
      try {
        const tx = db.transaction(STORE_NAME, "readonly");
        const store = tx.objectStore(STORE_NAME);
        const req = store.get(RECORD_ID);
        req.onsuccess = () => resolve(req.result || null);
        req.onerror = () => reject(req.error || new Error("IndexedDB read failed"));
        tx.oncomplete = () => { try { db.close(); } catch (_) {} };
      } catch (err) {
        try { db.close(); } catch (_) {}
        reject(err);
      }
    });
  }

  async function idbPutWallpaper(record) {
    const db = await openWallpaperDb();
    return new Promise((resolve, reject) => {
      try {
        const tx = db.transaction(STORE_NAME, "readwrite");
        const store = tx.objectStore(STORE_NAME);
        const req = store.put(record);
        req.onsuccess = () => resolve(record);
        req.onerror = () => reject(req.error || new Error("IndexedDB write failed"));
        tx.oncomplete = () => { try { db.close(); } catch (_) {} };
      } catch (err) {
        try { db.close(); } catch (_) {}
        reject(err);
      }
    });
  }

  async function idbClearWallpaper() {
    const db = await openWallpaperDb();
    return new Promise((resolve, reject) => {
      try {
        const tx = db.transaction(STORE_NAME, "readwrite");
        const store = tx.objectStore(STORE_NAME);
        const req = store.delete(RECORD_ID);
        req.onsuccess = () => resolve();
        req.onerror = () => reject(req.error || new Error("IndexedDB delete failed"));
        tx.oncomplete = () => { try { db.close(); } catch (_) {} };
      } catch (err) {
        try { db.close(); } catch (_) {}
        reject(err);
      }
    });
  }

  function revokeCurrentUrl() {
    if (currentObjectUrl) {
      try { URL.revokeObjectURL(currentObjectUrl); } catch (_) {}
      currentObjectUrl = "";
    }
    activeMediaKey = "";
  }

  /* ── Ambient Particles Engine (<= 45 particles, 30fps cap, pause on hidden) ── */
  const coarsePointer = window.matchMedia?.("(pointer: coarse)")?.matches;
  const particleEngine = (function createParticleEngine() {
    const MAX_COUNT = 42;
    const DESKTOP_FPS = 30;
    const MOBILE_FPS = 15;
    const FRAME_MS = 1000 / (coarsePointer ? MOBILE_FPS : DESKTOP_FPS);
    let canvas = null;
    let ctx = null;
    let particles = [];
    let rafId = 0;
    let lastDraw = 0;
    let running = false;
    let width = 0;
    let height = 0;
    let palette = ["#5A8DEE", "#9A7DF0", "#34D399"];

    function readThemePalette() {
      try {
        const cs = window.getComputedStyle(document.documentElement);
        const c1 = cs.getPropertyValue("--accent").trim() || "#5A8DEE";
        const c2 = cs.getPropertyValue("--violet").trim() || "#9A7DF0";
        const c3 = cs.getPropertyValue("--ok").trim() || "#34D399";
        palette = [c1, c2, c3];
      } catch (_) {}
    }

    function seedParticles() {
      const target = Math.min(MAX_COUNT, Math.max(20, Math.floor((width * height) / 38000)));
      particles = [];
      for (let i = 0; i < target; i++) {
        particles.push({
          x: Math.random() * width,
          y: Math.random() * height,
          vx: (Math.random() - 0.5) * 0.48,
          vy: (Math.random() - 0.5) * 0.42,
          r: 1.6 + Math.random() * 2.8,
          alpha: 0.35 + Math.random() * 0.55,
          colorIdx: i % 3
        });
      }
    }

    function resize() {
      if (!canvas) return;
      const dpr = Math.min(window.devicePixelRatio || 1, 1.5);
      width = Math.max(320, (window.innerWidth || 1280) + 56);
      height = Math.max(320, (window.innerHeight || 800) + 56);
      const bitmapW = Math.round(width * dpr);
      const bitmapH = Math.round(height * dpr);
      // Assigning width/height clears the bitmap even when the value is unchanged, so only
      // touch them on a real size change and repaint synchronously in the same task.
      if (canvas.width !== bitmapW) canvas.width = bitmapW;
      if (canvas.height !== bitmapH) canvas.height = bitmapH;
      if (ctx) ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      if (!particles.length) seedParticles();
      drawFrame(false);
    }

    function drawFrame(advance) {
      if (!ctx || !width || !height) return;
      ctx.clearRect(0, 0, width, height);
      const count = particles.length;
      if (advance) {
        const speed = (Number(document.documentElement.style.getPropertyValue("--studio-speed")) || 1)
          * (coarsePointer ? DESKTOP_FPS / MOBILE_FPS : 1);
        for (let i = 0; i < count; i++) {
          const p = particles[i];
          p.x += p.vx * speed;
          p.y += p.vy * speed;
          if (p.x < -12) p.x = width + 12;
          else if (p.x > width + 12) p.x = -12;
          if (p.y < -12) p.y = height + 12;
          else if (p.y > height + 12) p.y = -12;
        }
      }

      const maxDist = 128;
      const maxDistSq = maxDist * maxDist;
      ctx.lineWidth = 1;
      for (let i = 0; i < count; i++) {
        const a = particles[i];
        for (let j = i + 1; j < count; j++) {
          const b = particles[j];
          const dx = a.x - b.x;
          const dy = a.y - b.y;
          const d2 = dx * dx + dy * dy;
          if (d2 < maxDistSq) {
            const alpha = (1 - Math.sqrt(d2) / maxDist) * 0.24;
            ctx.strokeStyle = palette[a.colorIdx];
            ctx.globalAlpha = alpha;
            ctx.beginPath();
            ctx.moveTo(a.x, a.y);
            ctx.lineTo(b.x, b.y);
            ctx.stroke();
          }
        }
      }

      for (let i = 0; i < count; i++) {
        const p = particles[i];
        ctx.globalAlpha = p.alpha;
        ctx.fillStyle = palette[p.colorIdx];
        ctx.beginPath();
        ctx.arc(p.x, p.y, p.r, 0, Math.PI * 2);
        ctx.fill();
      }
      ctx.globalAlpha = 1;
    }

    function tick(now) {
      if (!running) return;
      rafId = window.requestAnimationFrame(tick);
      if (document.hidden) return;
      if (now - lastDraw < FRAME_MS) return;
      lastDraw = now;
      drawFrame(true);
    }

    function mount(stageEl) {
      readThemePalette();
      canvas = document.createElement("canvas");
      canvas.className = "fw-live-bg-canvas";
      canvas.setAttribute("aria-hidden", "true");
      stageEl.appendChild(canvas);
      ctx = canvas.getContext("2d");
      resize();
    }

    function start() {
      if (running || !canvas) return;
      running = true;
      lastDraw = 0;
      rafId = window.requestAnimationFrame(tick);
    }

    function stop() {
      running = false;
      if (rafId) {
        window.cancelAnimationFrame(rafId);
        rafId = 0;
      }
    }

    function destroy() {
      stop();
      canvas = null;
      ctx = null;
      particles = [];
    }

    return {
      mount,
      start,
      stop,
      destroy,
      resize,
      refreshPalette() {
        readThemePalette();
        if (canvas) drawFrame(false);
      }
    };
  })();

  // Capture nested scrollers and momentum without intercepting touch input.
  const SCROLL_IDLE_MS = 160;
  let scrollIdleTimer = 0;
  function resumeAmbientMotion() {
    scrollIdleTimer = 0;
    layer.classList.remove("is-scrolling");
    if (state.preset === "particles") syncMediaPlayback();
  }
  if (coarsePointer) {
    document.addEventListener("scroll", () => {
      if (state.preset === "off" || state.preset === "custom") return;
      if (!scrollIdleTimer) {
        layer.classList.add("is-scrolling");
        particleEngine.stop();
      } else window.clearTimeout(scrollIdleTimer);
      scrollIdleTimer = window.setTimeout(resumeAmbientMotion, SCROLL_IDLE_MS);
    }, { capture: true, passive: true });
  }

  function syncMediaPlayback() {
    const paused = isEffectivelyPaused() || Boolean(document.hidden);
    const vid = layer.querySelector("video.fw-live-bg-media");
    if (vid) {
      if (paused) {
        try { vid.pause(); } catch (_) {}
      } else {
        try {
          const p = vid.play();
          if (p && typeof p.catch === "function") p.catch(() => {});
        } catch (_) {}
      }
    }
    if (state.preset === "particles") {
      if (paused || scrollIdleTimer) particleEngine.stop();
      else particleEngine.start();
    } else {
      particleEngine.stop();
    }
  }

  function applyLayerStyles() {
    const active = state.preset !== "off";
    const paused = isEffectivelyPaused();
    layer.classList.toggle("is-active", active);
    layer.classList.toggle("is-paused", paused);
    layer.setAttribute("data-live-preset", state.preset);
    layer.setAttribute("data-live-motion", paused ? "paused" : "playing");
    layer.setAttribute("data-motion-override", state.userMotionOverride ? "1" : "0");
    layer.style.setProperty("--fw-live-opacity", (state.opacity / 100).toFixed(2));
    layer.style.setProperty("--fw-live-blur", state.blur + "px");
  }

