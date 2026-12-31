/* ==========================================================================
   Fleet Watch — Orbis 3D Trace-Follow Request Orbit
   Standalone zero-conflict module exposing window.FwOrbisTraceOrbit:
     - mount(container, opts)
     - updateTrace(traceSnapshot)
     - setZoom(level)
     - destroy()
   100% real data only (PromptTraceStore, AdHocStore /v1/adhoc, subagents).
   Lightweight Canvas 2D with 3D perspective projection, zero WebGL, zero
   emojis, live CSS theme variables, pauses when document.hidden, and honors
   prefers-reduced-motion: reduce.
   ========================================================================== */

(function (globalScope) {
  "use strict";

  const SVG_NS = "http://www.w3.org/2000/svg";
  const FULL_TURN_RAD = Math.PI * 2;
  const HALF_TURN_RAD = Math.PI;
  const QUARTER_TURN_RAD = Math.PI / 2;
  const HALF = 0.5;
  const ZERO = 0;
  const ONE = 1;
  const TWO = 2;
  const TEN = 10;
  const WORKERS_STAGE_INDEX = 3;
  const DECIMAL_PLACES_ALPHA = 3;
  const DEFAULT_ACCENT_RGB = Object.freeze({ r: 138, g: 180, b: 248 });
  const HEX_PARSE = Object.freeze({
    SHORT_LEN: 4,
    FULL_LEN: 7,
    RADIX: 16,
    RGB_MAX: 255,
    SHORT_R: 1,
    SHORT_G: 2,
    SHORT_B: 3,
    FULL_R_START: 1,
    FULL_R_END: 3,
    FULL_G_START: 3,
    FULL_G_END: 5,
    FULL_B_START: 5,
    FULL_B_END: 7,
    MATCH_R: 1,
    MATCH_G: 2,
    MATCH_B: 3
  });

  const MODES = Object.freeze({
    DEFAULT: "default",
    VIBE: "vibe",
    ENGINEER: "engineer",
    COMPLEX: "complex"
  });

  const ORBIT_PRIMARY_MODES = Object.freeze([MODES.DEFAULT, MODES.VIBE]);

  const VIEWS = Object.freeze({
    ORBIT: "orbit",
    CONSOLE: "console"
  });

  const CAMERA_MODES = Object.freeze({
    AUTO: "auto",
    FIT: "fit",
    MANUAL: "manual"
  });

  const NODE_STATUS = Object.freeze({
    ACTIVE: "active",
    COMPLETED: "completed",
    PENDING: "pending",
    PENDING_CONNECTION: "pending_connection",
    UNKNOWN: "unknown",
    SKIPPED: "skipped",
    NEEDS_INPUT: "needs_input",
    FAILED: "failed"
  });

  const STATUS_LABELS = Object.freeze({
    active: "Active",
    completed: "Completed",
    pending: "Pending",
    pending_connection: "Pending send · waiting for connection",
    unknown: "Unknown",
    skipped: "Skipped",
    needs_input: "Needs Input",
    failed: "Failed"
  });

  const STAGE_IDS = Object.freeze({
    PROMPT: "prompt",
    AUTO_ROUTE: "auto_route",
    DYNAMIC_RAG: "dynamic_rag",
    WORKERS: "workers",
    BUILD_LINT: "build_lint",
    TESTS: "tests",
    VERIFICATION: "verification",
    REPLY: "reply"
  });

  const STAGE_DEFS = Object.freeze([
    Object.freeze({
      id: STAGE_IDS.PROMPT,
      index: 0,
      label: "Prompt",
      plainLabel: "User Request Intake",
      shortLabel: "Prompt",
      angleRad: -Math.PI * 0.88,
      elevationFactor: 0.24
    }),
    Object.freeze({
      id: STAGE_IDS.AUTO_ROUTE,
      index: 1,
      label: "Auto-Route",
      plainLabel: "Auto-Route & Pacing Policy",
      shortLabel: "Route",
      angleRad: -Math.PI * 0.62,
      elevationFactor: 0.50
    }),
    Object.freeze({
      id: STAGE_IDS.DYNAMIC_RAG,
      index: 2,
      label: "Dynamic RAG",
      plainLabel: "Dynamic Context Retrieval",
      shortLabel: "RAG",
      angleRad: -Math.PI * 0.36,
      elevationFactor: 0.32
    }),
    Object.freeze({
      id: STAGE_IDS.WORKERS,
      index: 3,
      label: "Active Workers",
      plainLabel: "Active Workers & Subagents",
      shortLabel: "Workers",
      angleRad: -Math.PI * 0.08,
      elevationFactor: -0.06
    }),
    Object.freeze({
      id: STAGE_IDS.BUILD_LINT,
      index: 4,
      label: "Build & Lint",
      plainLabel: "Compile, Clippy & Typecheck",
      shortLabel: "Lint",
      angleRad: Math.PI * 0.18,
      elevationFactor: -0.34
    }),
    Object.freeze({
      id: STAGE_IDS.TESTS,
      index: 5,
      label: "Tests",
      plainLabel: "Unit, Integration & Smoke Tests",
      shortLabel: "Tests",
      angleRad: Math.PI * 0.44,
      elevationFactor: -0.46
    }),
    Object.freeze({
      id: STAGE_IDS.VERIFICATION,
      index: 6,
      label: "Gate & Review",
      plainLabel: "CORE Gate & Safety Review",
      shortLabel: "Gate",
      angleRad: Math.PI * 0.68,
      elevationFactor: -0.30
    }),
    Object.freeze({
      id: STAGE_IDS.REPLY,
      index: 7,
      label: "Reply",
      plainLabel: "Response Delivery",
      shortLabel: "Reply",
      angleRad: Math.PI * 0.90,
      elevationFactor: -0.08
    })
  ]);

  const CAMERA_CONFIG = Object.freeze({
    MIN_ZOOM: 0.62,
    MAX_ZOOM: 2.45,
    DEFAULT_ZOOM: 1.0,
    ZOOM_FIT_ALL: 0.94,
    ZOOM_FOCUS_STAGE: 1.68,
    ZOOM_FOCUS_WORKER: 1.84,
    ZOOM_CONSTELLATION_PARALLEL: 0.84,
    PARALLEL_WORKER_ZOOM_OUT_THRESHOLD: 2,
    SPRING_RATE_PER_SEC: 5.5,
    SETTLE_POS_EPSILON: 0.35,
    SETTLE_ZOOM_EPSILON: 0.004,
    ZOOM_STEP_FACTOR: 1.22,
    WHEEL_ZOOM_SENSITIVITY: 0.0014,
    PINCH_MIN_DIST_PX: 8,
    PAN_LIMIT_WORLD: 320,
    BASE_TILT_X_RAD: 0.44,
    BASE_YAW_Y_RAD: -0.14,
    YAW_DRIFT_AMPLITUDE_RAD: 0.06,
    YAW_DRIFT_SPEED_RAD: 0.22,
    PERSPECTIVE_FOCAL_LENGTH: 620,
    CAMERA_DEPTH_Z: 560,
    MIN_PROJ_DEPTH: 80,
    DRAG_THRESHOLD_PX: 5,
    AUTO_FOLLOW_PAN_FRACTION: 0.88
  });

  const ORBIT_GEOMETRY = Object.freeze({
    CORE_RADIUS: 22,
    CORE_HALO_MULTIPLIER: 2.35,
    STAGE_RING_RADIUS_X: 168,
    STAGE_RING_RADIUS_Z: 112,
    STAGE_RING_ELEVATION_Y: 36,
    STAGE_NODE_RADIUS: 14,
    STAGE_HALO_MULTIPLIER: 2.15,
    WORKER_ORBIT_BASE_RADIUS: 58,
    WORKER_ORBIT_RING_STEP: 24,
    WORKER_OUTER_RING_RADIUS_X: 238,
    WORKER_OUTER_RING_RADIUS_Z: 162,
    WORKER_ORBIT_INCLINATION_RAD: 0.34,
    WORKER_ORBIT_BASE_SPEED_RAD: 0.72,
    WORKER_ORBIT_SPEED_STEP_RAD: 0.14,
    WORKER_NODE_RADIUS: 9.5,
    WORKER_HALO_MULTIPLIER: 2.1,
    WORKER_SETTLED_RADIUS_FACTOR: 0.84,
    SATELLITES_PER_LOCAL_RING: 4,
    MAX_VISIBLE_SATELLITES: 12,
    ARC_SEGMENTS: 22,
    ARC_CONTROL_LIFT: 24,
    PULSE_SPEED_PER_SEC: 0.65,
    PULSE_ARC_PHASE_OFFSET: 0.21,
    PULSE_MAX_SCALE: 1.6,
    PULSE_DOT_RADIUS: 3.4,
    RING_ELLIPSE_SEGMENTS: 72,
    OUTER_GRID_SCALE: 1.42,
    INNER_GRID_SCALE: 0.56,
    HIT_PADDING_PX: 10,
    MIN_HIT_RADIUS_PX: 12,
    MIN_SPHERE_RADIUS_PX: 5,
    SPHERE_MID_STOP: 0.36,
    MAX_DPR: 2,
    BASE_VIEWPORT_SCALE_REF: 460,
    MIN_VIEWPORT_SCALE: 0.58,
    MAX_VIEWPORT_SCALE: 1.35,
    LABEL_OFFSET_Y_PX: 12,
    LABEL_PAD_X_PX: 7,
    LABEL_PAD_Y_PX: 3,
    LABEL_HEIGHT_PX: 18,
    LABEL_RADIUS_PX: 9,
    MAX_LABEL_CHARS: 22,
    LINE_WIDTH_THIN: 1.0,
    LINE_WIDTH_ARC: 1.75,
    LINE_WIDTH_ACTIVE_ARC: 2.5,
    LINE_WIDTH_RING: 1.5,
    LINE_WIDTH_SELECTED: 2.4,
    SELECTED_RING_PAD_PX: 5,
    FONT_SIZE_STAGE_PX: 11,
    FONT_SIZE_CORE_PX: 11.5,
    FONT_SIZE_SAT_PX: 10,
    DASH_SEG_PX: 4,
    DASH_GAP_PX: 4,
    SPECULAR_OFFSET_RATIO: 0.32,
    SPECULAR_INNER_RATIO: 0.12
  });

  const ALPHA_LEVELS = Object.freeze({
    GRID_RING: 0.13,
    STAGE_TRACK: 0.24,
    SAT_TRACK: 0.22,
    ARC_IDLE: 0.20,
    ARC_COMPLETED: 0.62,
    ARC_ACTIVE: 0.92,
    HALO_ACTIVE: 0.44,
    HALO_IDLE: 0.18,
    HALO_COMPLETED: 0.28,
    NODE_FILL_SOFT: 0.24,
    NODE_FILL_SOLID: 0.92,
    LABEL_BG: 0.80,
    LABEL_BORDER: 0.24,
    SPECULAR_HIGHLIGHT: 0.52,
    PULSE_GLOW: 0.85,
    DIM_PENDING: 0.58
  });

  const TIMING_CONFIG = Object.freeze({
    MAX_FRAME_DT_SEC: 0.05,
    ADHOC_POLL_INTERVAL_MS: 4500,
    HOST_SYNC_INTERVAL_MS: 2500,
    ELAPSED_TICK_MS: 250,
    COPY_FEEDBACK_MS: 1600,
    PULSE_PHASE_SPEED_RAD: 3.1,
    PULSE_HALO_SWING: 0.18,
    MS_PER_SECOND: 1000,
    SECONDS_PER_MINUTE: 60,
    DECIMAL_PLACES_SEC: 1,
    DECIMAL_PLACES_ZOOM: 1
  });

  const LIMITS_CONFIG = Object.freeze({
    MAX_SNIPPET_CHARS: 360,
    MAX_CONSOLE_EVENTS: 120,
    MAX_TITLE_CHARS: 96,
    MAX_DETAIL_CHARS: 280,
    MAX_SUBTITLE_CHARS: 64,
    MAX_RAG_SOURCES_PREVIEW: 5,
    MAX_RAG_SOURCES_META: 6,
    MIN_CANVAS_WIDTH_PX: 240,
    MIN_CANVAS_HEIGHT_PX: 240
  });

  const DEFAULT_THEME_FALLBACKS = Object.freeze({
    bg: "#131314",
    surface: "#1e1f20",
    surface2: "#282a2c",
    accent: "#8ab4f8",
    ink: "#e3e3e3",
    ink2: "#c4c7c5",
    ink3: "#8e918f",
    ok: "#34b37e",
    amber: "#e89b3c",
    danger: "#e05252"
  });

  const REDACT_RULES = Object.freeze([
    Object.freeze({ pattern: /\b(Bearer\s+)[A-Za-z0-9._~+/-]{10,}\b/gi, replacement: "$1[REDACTED]" }),
    Object.freeze({ pattern: /\b(sk-[A-Za-z0-9_-]{12,})\b/g, replacement: "[REDACTED_KEY]" }),
    Object.freeze({ pattern: /\b(gh[pousr]_[A-Za-z0-9_]{12,})\b/g, replacement: "[REDACTED_TOKEN]" }),
    Object.freeze({ pattern: /\b(AIza[0-9A-Za-z_-]{20,})\b/g, replacement: "[REDACTED_KEY]" }),
    Object.freeze({ pattern: /\b(xox[baprs]-[0-9A-Za-z-]{10,})\b/g, replacement: "[REDACTED_TOKEN]" }),
    Object.freeze({ pattern: /((?:api[_-]?key|token|secret|password|passwd|auth)\s*[:=]\s*["']?)([^\s"',;]{6,})/gi, replacement: "$1[REDACTED]" })
  ]);

  const REGEX_STAGE = Object.freeze({
    ROUTE: /\b(route|routing|auto[-_ ]?route|auto[-_ ]?policy|classif|tier|pace|pacing|quota|select(?:ed|ing)?\s+model|provider)\b/i,
    RAG: /\b(rag|bm25|retriev|symbols\.sqlite3|docs\.sqlite3|thread_rag|rag_search|rag_inject|vector|hybrid|rrf|embedding|context\s+inject)\b/i,
    BUILD_LINT: /\b(clippy|lint|typecheck|tsc\b|node\s+--check|compile|cargo\s+check|cargo\s+build|fmt|syntax)\b/i,
    TESTS: /\b(pytest|cargo\s+test|npm\s+test|vitest|jest|unittest|soak|smoke\s+test|spec|test(?:s|ing)?)\b/i,
    VERIFY: /\b(verify|verification|review|audit|opus|core\s+gate|gate[_ ]queue|safety\s+hook|privacy|receipt|hook|check(?:s|ed|ing)?)\b/i,
    SUBAGENT: /\b(subagent|delegate|worker|adhoc|ad-hoc|spawn|thread)\b/i,
    NEEDS_INPUT: /\b(needs[_ -]?input|waiting[_ -]?for[_ -]?user|clarif|approval|blocked|question)\b/i
  });

  /* ── Pure Utility Helpers ────────────────────────────────────────────── */

  function clamp(value, minVal, maxVal) {
    if (typeof value !== "number" || Number.isNaN(value)) return minVal;
    return Math.min(maxVal, Math.max(minVal, value));
  }

  function truncateText(text, maxChars) {
    const str = String(text == null ? "" : text).trim();
    if (!str) return "";
    if (str.length <= maxChars) return str;
    const ELLIPSIS = "...";
    return str.slice(ZERO, Math.max(ZERO, maxChars - ELLIPSIS.length)).trimEnd() + ELLIPSIS;
  }

  function redactSnippet(rawText, maxChars) {
    let text = String(rawText == null ? "" : rawText);
    if (!text) return "";
    for (let i = ZERO; i < REDACT_RULES.length; i += ONE) {
      text = text.replace(REDACT_RULES[i].pattern, REDACT_RULES[i].replacement);
    }
    const limit = typeof maxChars === "number" ? maxChars : LIMITS_CONFIG.MAX_SNIPPET_CHARS;
    return truncateText(text, limit);
  }

  function formatElapsedMs(ms) {
    if (typeof ms !== "number" || !Number.isFinite(ms) || ms < ZERO) {
      return "Not reported";
    }
    if (ms < TIMING_CONFIG.MS_PER_SECOND) {
      return Math.round(ms) + "ms";
    }
    const totalSec = ms / TIMING_CONFIG.MS_PER_SECOND;
    if (totalSec < TIMING_CONFIG.SECONDS_PER_MINUTE) {
      return totalSec.toFixed(TIMING_CONFIG.DECIMAL_PLACES_SEC) + "s";
    }
    const mins = Math.floor(totalSec / TIMING_CONFIG.SECONDS_PER_MINUTE);
    const remSec = Math.floor(totalSec % TIMING_CONFIG.SECONDS_PER_MINUTE);
    const padSec = remSec < TEN ? "0" + remSec : String(remSec);
    return mins + "m " + padSec + "s";
  }

  function normalizeMode(rawMode) {
    const val = String(rawMode || "").trim().toLowerCase();
    if (val === "simple" || val === "vibe" || val === "vibe_coders" || val === "vibe coders") {
      return MODES.VIBE;
    }
    if (val === MODES.ENGINEER) return MODES.ENGINEER;
    if (val === MODES.COMPLEX) return MODES.COMPLEX;
    return MODES.DEFAULT;
  }

  function isOrbitPrimaryMode(rawMode) {
    return ORBIT_PRIMARY_MODES.indexOf(normalizeMode(rawMode)) !== -ONE;
  }

  function readDocumentMode() {
    if (typeof document === "undefined" || !document.documentElement) {
      return MODES.DEFAULT;
    }
    return normalizeMode(document.documentElement.getAttribute("data-mode"));
  }

  function normalizeStatus(rawStatus, fallbackStatus) {
    const val = String(rawStatus || "").trim().toLowerCase();
    if (val === "running" || val === "active" || val === "working" || val === "starting" || val === "in_progress" || val === "streaming") {
      return NODE_STATUS.ACTIVE;
    }
    if (val === "ok" || val === "done" || val === "completed" || val === "complete" || val === "passed" || val === "injected" || val === "hit" || val === "success") {
      return NODE_STATUS.COMPLETED;
    }
    if (val === "skipped" || val === "none" || val === "disabled" || val === "off") {
      return NODE_STATUS.SKIPPED;
    }
    if (val === "needs_input" || val === "waiting" || val === "blocked" || val === "clarify" || val === "paused") {
      return NODE_STATUS.NEEDS_INPUT;
    }
    if (val === "error" || val === "failed" || val === "fail" || val === "timeout" || val === "aborted") {
      return NODE_STATUS.FAILED;
    }
    if (val === "pending_connection" || val === "pending_send" || val === "waiting_for_connection" || val === "offline_queued" || val === "offline") {
      return NODE_STATUS.PENDING_CONNECTION;
    }
    if (val === "pending" || val === "queued" || val === "idle") {
      return NODE_STATUS.PENDING;
    }
    if (val === "unknown" || val === "unavailable") {
      return NODE_STATUS.UNKNOWN;
    }
    return fallbackStatus || NODE_STATUS.UNKNOWN;
  }

