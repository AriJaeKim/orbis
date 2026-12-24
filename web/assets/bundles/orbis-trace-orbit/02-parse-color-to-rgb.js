  function parseColorToRgb(cssColor, fallbackHex) {
    const raw = String(cssColor || "").trim() || String(fallbackHex || DEFAULT_THEME_FALLBACKS.accent);

    if (raw.charAt(ZERO) === "#") {
      if (raw.length === HEX_PARSE.SHORT_LEN) {
        const r = parseInt(raw.charAt(HEX_PARSE.SHORT_R) + raw.charAt(HEX_PARSE.SHORT_R), HEX_PARSE.RADIX);
        const g = parseInt(raw.charAt(HEX_PARSE.SHORT_G) + raw.charAt(HEX_PARSE.SHORT_G), HEX_PARSE.RADIX);
        const b = parseInt(raw.charAt(HEX_PARSE.SHORT_B) + raw.charAt(HEX_PARSE.SHORT_B), HEX_PARSE.RADIX);
        if (!Number.isNaN(r) && !Number.isNaN(g) && !Number.isNaN(b)) return { r, g, b };
      } else if (raw.length >= HEX_PARSE.FULL_LEN) {
        const r = parseInt(raw.slice(HEX_PARSE.FULL_R_START, HEX_PARSE.FULL_R_END), HEX_PARSE.RADIX);
        const g = parseInt(raw.slice(HEX_PARSE.FULL_G_START, HEX_PARSE.FULL_G_END), HEX_PARSE.RADIX);
        const b = parseInt(raw.slice(HEX_PARSE.FULL_B_START, HEX_PARSE.FULL_B_END), HEX_PARSE.RADIX);
        if (!Number.isNaN(r) && !Number.isNaN(g) && !Number.isNaN(b)) return { r, g, b };
      }
    }

    const rgbMatch = raw.match(/rgba?\(\s*([\d.]+)\s*[,\s]\s*([\d.]+)\s*[,\s]\s*([\d.]+)/i);
    if (rgbMatch) {
      return {
        r: clamp(Math.round(Number(rgbMatch[HEX_PARSE.MATCH_R])), ZERO, HEX_PARSE.RGB_MAX),
        g: clamp(Math.round(Number(rgbMatch[HEX_PARSE.MATCH_G])), ZERO, HEX_PARSE.RGB_MAX),
        b: clamp(Math.round(Number(rgbMatch[HEX_PARSE.MATCH_B])), ZERO, HEX_PARSE.RGB_MAX)
      };
    }

    if (fallbackHex && raw !== fallbackHex) {
      return parseColorToRgb(fallbackHex, DEFAULT_THEME_FALLBACKS.accent);
    }
    return { r: DEFAULT_ACCENT_RGB.r, g: DEFAULT_ACCENT_RGB.g, b: DEFAULT_ACCENT_RGB.b };
  }

  function rgbaFromRgb(rgb, alpha) {
    return "rgba(" + rgb.r + "," + rgb.g + "," + rgb.b + "," + clamp(alpha, ZERO, ONE).toFixed(DECIMAL_PLACES_ALPHA) + ")";
  }

  function readLiveThemePalette(rootEl) {
    if (typeof window === "undefined" || typeof window.getComputedStyle !== "function") {
      return {
        bg: parseColorToRgb(DEFAULT_THEME_FALLBACKS.bg),
        surface: parseColorToRgb(DEFAULT_THEME_FALLBACKS.surface),
        surface2: parseColorToRgb(DEFAULT_THEME_FALLBACKS.surface2),
        accent: parseColorToRgb(DEFAULT_THEME_FALLBACKS.accent),
        ink: parseColorToRgb(DEFAULT_THEME_FALLBACKS.ink),
        ink2: parseColorToRgb(DEFAULT_THEME_FALLBACKS.ink2),
        ink3: parseColorToRgb(DEFAULT_THEME_FALLBACKS.ink3),
        ok: parseColorToRgb(DEFAULT_THEME_FALLBACKS.ok),
        amber: parseColorToRgb(DEFAULT_THEME_FALLBACKS.amber),
        danger: parseColorToRgb(DEFAULT_THEME_FALLBACKS.danger)
      };
    }
    const target = rootEl || document.documentElement;
    const cs = window.getComputedStyle(target);
    const rootCs = document.documentElement ? window.getComputedStyle(document.documentElement) : cs;
    const pick = (varNames, fallbackHex) => {
      for (let i = ZERO; i < varNames.length; i += ONE) {
        const val = (cs.getPropertyValue(varNames[i]) || rootCs.getPropertyValue(varNames[i]) || "").trim();
        if (val) return parseColorToRgb(val, fallbackHex);
      }
      return parseColorToRgb(fallbackHex, fallbackHex);
    };
    return {
      bg: pick(["--gem-bg", "--bg"], DEFAULT_THEME_FALLBACKS.bg),
      surface: pick(["--gem-surface", "--bg-card"], DEFAULT_THEME_FALLBACKS.surface),
      surface2: pick(["--gem-surface-2", "--bg-raised"], DEFAULT_THEME_FALLBACKS.surface2),
      accent: pick(["--gem-accent", "--accent"], DEFAULT_THEME_FALLBACKS.accent),
      ink: pick(["--gem-ink", "--ink"], DEFAULT_THEME_FALLBACKS.ink),
      ink2: pick(["--gem-ink-2", "--ink-2"], DEFAULT_THEME_FALLBACKS.ink2),
      ink3: pick(["--gem-ink-3", "--ink-3"], DEFAULT_THEME_FALLBACKS.ink3),
      ok: pick(["--ok"], DEFAULT_THEME_FALLBACKS.ok),
      amber: pick(["--amber"], DEFAULT_THEME_FALLBACKS.amber),
      danger: pick(["--danger"], DEFAULT_THEME_FALLBACKS.danger)
    };
  }

  /* ── Safe Monochrome Inline SVG Icon Builder (Zero Emojis) ───────────── */

  const ICON_SPECS = Object.freeze({
    orbit: Object.freeze([
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "2.5" } },
      { tag: "ellipse", attrs: { cx: "12", cy: "12", rx: "9", ry: "4.2", transform: "rotate(-28 12 12)" } },
      { tag: "ellipse", attrs: { cx: "12", cy: "12", rx: "9", ry: "4.2", transform: "rotate(28 12 12)" } }
    ]),
    console: Object.freeze([
      { tag: "rect", attrs: { x: "3", y: "4", width: "18", height: "16", rx: "2.5" } },
      { tag: "polyline", attrs: { points: "7 9 10 12 7 15" } },
      { tag: "line", attrs: { x1: "12", y1: "15", x2: "17", y2: "15" } }
    ]),
    follow: Object.freeze([
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "6" } },
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "1.6" } },
      { tag: "line", attrs: { x1: "12", y1: "2.5", x2: "12", y2: "5" } },
      { tag: "line", attrs: { x1: "12", y1: "19", x2: "12", y2: "21.5" } },
      { tag: "line", attrs: { x1: "2.5", y1: "12", x2: "5", y2: "12" } },
      { tag: "line", attrs: { x1: "19", y1: "12", x2: "21.5", y2: "12" } }
    ]),
    fit: Object.freeze([
      { tag: "polyline", attrs: { points: "4 9 4 4 9 4" } },
      { tag: "polyline", attrs: { points: "15 4 20 4 20 9" } },
      { tag: "polyline", attrs: { points: "20 15 20 20 15 20" } },
      { tag: "polyline", attrs: { points: "9 20 4 20 4 15" } }
    ]),
    zoomIn: Object.freeze([
      { tag: "line", attrs: { x1: "12", y1: "6", x2: "12", y2: "18" } },
      { tag: "line", attrs: { x1: "6", y1: "12", x2: "18", y2: "12" } }
    ]),
    zoomOut: Object.freeze([
      { tag: "line", attrs: { x1: "6", y1: "12", x2: "18", y2: "12" } }
    ]),
    close: Object.freeze([
      { tag: "line", attrs: { x1: "6", y1: "6", x2: "18", y2: "18" } },
      { tag: "line", attrs: { x1: "18", y1: "6", x2: "6", y2: "18" } }
    ]),
    copy: Object.freeze([
      { tag: "rect", attrs: { x: "9", y: "9", width: "11", height: "11", rx: "2" } },
      { tag: "path", attrs: { d: "M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" } }
    ]),
    prompt: Object.freeze([
      { tag: "path", attrs: { d: "M4 5.5h16a1.5 1.5 0 0 1 1.5 1.5v8a1.5 1.5 0 0 1-1.5 1.5H9l-4.5 3v-3H4A1.5 1.5 0 0 1 2.5 15V7A1.5 1.5 0 0 1 4 5.5z" } }
    ]),
    auto_route: Object.freeze([
      { tag: "circle", attrs: { cx: "5", cy: "12", r: "2" } },
      { tag: "circle", attrs: { cx: "19", cy: "6", r: "2" } },
      { tag: "circle", attrs: { cx: "19", cy: "18", r: "2" } },
      { tag: "path", attrs: { d: "M7 12h4c2 0 2.5-6 6-6M11 12c2 0 2.5 6 6 6" } }
    ]),
    dynamic_rag: Object.freeze([
      { tag: "ellipse", attrs: { cx: "12", cy: "6", rx: "7", ry: "2.8" } },
      { tag: "path", attrs: { d: "M5 6v6c0 1.5 3.1 2.8 7 2.8s7-1.3 7-2.8V6" } },
      { tag: "path", attrs: { d: "M5 12v6c0 1.5 3.1 2.8 7 2.8s7-1.3 7-2.8v-6" } }
    ]),
    workers: Object.freeze([
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "3" } },
      { tag: "circle", attrs: { cx: "5.5", cy: "7.5", r: "2" } },
      { tag: "circle", attrs: { cx: "18.5", cy: "7.5", r: "2" } },
      { tag: "circle", attrs: { cx: "12", cy: "19.5", r: "2" } },
      { tag: "line", attrs: { x1: "9.5", y1: "10.3", x2: "7.2", y2: "8.7" } },
      { tag: "line", attrs: { x1: "14.5", y1: "10.3", x2: "16.8", y2: "8.7" } },
      { tag: "line", attrs: { x1: "12", y1: "15", x2: "12", y2: "17.5" } }
    ]),
    verification: Object.freeze([
      { tag: "path", attrs: { d: "M12 3l7 3v5.5c0 4.5-3 7.8-7 9.5-4-1.7-7-5-7-9.5V6l7-3z" } },
      { tag: "polyline", attrs: { points: "9 12.2 11.2 14.4 15.5 9.8" } }
    ]),
    reply: Object.freeze([
      { tag: "line", attrs: { x1: "4", y1: "12", x2: "19", y2: "12" } },
      { tag: "polyline", attrs: { points: "13 6 19 12 13 18" } }
    ]),
    satellite: Object.freeze([
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "4" } },
      { tag: "line", attrs: { x1: "3", y1: "12", x2: "8", y2: "12" } },
      { tag: "line", attrs: { x1: "16", y1: "12", x2: "21", y2: "12" } }
    ])
  });

  function createSvgIcon(iconName, extraClass) {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");
    svg.setAttribute("class", extraClass ? ("fw-oto-icon " + extraClass) : "fw-oto-icon");
    const shapes = ICON_SPECS[iconName] || ICON_SPECS.orbit;
    for (let i = ZERO; i < shapes.length; i += ONE) {
      const spec = shapes[i];
      const node = document.createElementNS(SVG_NS, spec.tag);
      const keys = Object.keys(spec.attrs);
      for (let k = ZERO; k < keys.length; k += ONE) {
        node.setAttribute(keys[k], spec.attrs[keys[k]]);
      }
      svg.appendChild(node);
    }
    return svg;
  }

  /* ── Real-Data Trace Normalizer (Zero Fabricated Telemetry) ──────────── */

  function classifyEventStage(ev) {
    if (!ev || typeof ev !== "object") return STAGE_IDS.WORKERS;
    const explicitStage = String(ev.stage || "").trim().toLowerCase();
    if (explicitStage === STAGE_IDS.PROMPT || explicitStage === "intake") return STAGE_IDS.PROMPT;
    if (explicitStage === STAGE_IDS.AUTO_ROUTE || explicitStage === "route" || explicitStage === "routing") return STAGE_IDS.AUTO_ROUTE;
    if (explicitStage === STAGE_IDS.DYNAMIC_RAG || explicitStage === "rag") return STAGE_IDS.DYNAMIC_RAG;
    if (explicitStage === STAGE_IDS.WORKERS || explicitStage === "execution" || explicitStage === "subagents" || explicitStage === "agents") return STAGE_IDS.WORKERS;
    if (explicitStage === STAGE_IDS.BUILD_LINT || explicitStage === "lint" || explicitStage === "build" || explicitStage === "typecheck") return STAGE_IDS.BUILD_LINT;
    if (explicitStage === STAGE_IDS.TESTS || explicitStage === "test" || explicitStage === "unit" || explicitStage === "smoke") return STAGE_IDS.TESTS;
    if (explicitStage === STAGE_IDS.VERIFICATION || explicitStage === "verify" || explicitStage === "checks" || explicitStage === "core" || explicitStage === "gate" ||
      explicitStage === "review") return STAGE_IDS.VERIFICATION;
    if (explicitStage === STAGE_IDS.REPLY || explicitStage === "delivery" || explicitStage === "response") return STAGE_IDS.REPLY;

    const kind = String(ev.kind || ev.type || "status").toLowerCase();
    const blob = [ev.title, ev.detail, ev.tool, ev.name, ev.summary].filter(Boolean).join(" ");

    if (kind === "prompt_start") return STAGE_IDS.PROMPT;
    if (kind === "delta" || kind === "done" || kind === "prompt_end") return STAGE_IDS.REPLY;
    if (REGEX_STAGE.RAG.test(blob)) return STAGE_IDS.DYNAMIC_RAG;
    if (REGEX_STAGE.BUILD_LINT.test(blob)) return STAGE_IDS.BUILD_LINT;
    if (REGEX_STAGE.TESTS.test(blob)) return STAGE_IDS.TESTS;
    if (REGEX_STAGE.VERIFY.test(blob)) return STAGE_IDS.VERIFICATION;
    if (REGEX_STAGE.ROUTE.test(blob) && kind !== "tool_call" && kind !== "tool_result") return STAGE_IDS.AUTO_ROUTE;
    if (kind === "error") {
      if (REGEX_STAGE.RAG.test(blob)) return STAGE_IDS.DYNAMIC_RAG;
      if (REGEX_STAGE.BUILD_LINT.test(blob)) return STAGE_IDS.BUILD_LINT;
      if (REGEX_STAGE.TESTS.test(blob)) return STAGE_IDS.TESTS;
      if (REGEX_STAGE.VERIFY.test(blob)) return STAGE_IDS.VERIFICATION;
      if (REGEX_STAGE.ROUTE.test(blob)) return STAGE_IDS.AUTO_ROUTE;
      return STAGE_IDS.REPLY;
    }
    return STAGE_IDS.WORKERS;
  }

  function formatProviderModel(provider, model, effort) {
    const parts = [];
    if (provider && String(provider).trim()) parts.push(String(provider).trim());
    if (model && String(model).trim()) {
      const mStr = String(model).trim();
      if (!parts.length || parts[ZERO].toLowerCase() !== mStr.toLowerCase()) {
        parts.push(mStr);
      }
    }
    if (!parts.length) return null;
    const base = parts.join(" / ");
    return effort && String(effort).trim() ? (base + " (" + String(effort).trim() + ")") : base;
  }

  function normalizeSatelliteRecord(raw, kind, index) {
    if (!raw || typeof raw !== "object") return null;
    const idRaw = raw.id || raw.subagent_id || raw.thread_id || raw.call_id || (kind + "-" + index);
    const id = String(idRaw);
    const titleRaw = raw.role || raw.title || raw.prompt_preview || raw.name || raw.tool || id;
    const label = truncateText(titleRaw, ORBIT_GEOMETRY.MAX_LABEL_CHARS);
    const fullTitle = truncateText(titleRaw, LIMITS_CONFIG.MAX_TITLE_CHARS);
    const provider = raw.provider ? String(raw.provider).trim() : null;
    const model = raw.model ? String(raw.model).trim() : null;
    const effort = raw.effort ? String(raw.effort).trim() : null;
    const statusRaw = raw.status || raw.state || "";
    let status = normalizeStatus(statusRaw, NODE_STATUS.UNKNOWN);
    const snippetSource = raw.error || raw.reply || raw.summary || raw.detail || raw.prompt_preview || "";
    if (status === NODE_STATUS.ACTIVE && REGEX_STAGE.NEEDS_INPUT.test(String(snippetSource))) {
      status = NODE_STATUS.NEEDS_INPUT;
    }

    let elapsedMs = null;
    if (typeof raw.duration_ms === "number" && Number.isFinite(raw.duration_ms)) {
      elapsedMs = raw.duration_ms;
    } else if (typeof raw.elapsed_ms === "number" && Number.isFinite(raw.elapsed_ms)) {
      elapsedMs = raw.elapsed_ms;
    } else if (typeof raw.elapsed_s === "number" && Number.isFinite(raw.elapsed_s)) {
      elapsedMs = raw.elapsed_s * TIMING_CONFIG.MS_PER_SECOND;
    } else if (typeof raw.created_at_ms === "number" && Number.isFinite(raw.created_at_ms)) {
      const endMs = typeof raw.finished_at_ms === "number" && Number.isFinite(raw.finished_at_ms)
        ? raw.finished_at_ms
        : (status === NODE_STATUS.ACTIVE ? Date.now() : (typeof raw.updated_at_ms === "number" ? raw.updated_at_ms : null));
      if (endMs != null && endMs >= raw.created_at_ms) {
        elapsedMs = endMs - raw.created_at_ms;
      }
    }

    const kindLabel = kind === "adhoc"
      ? "Ad-Hoc Detached Worker"
      : (kind === "gate" ? "Verification Runner" : (kind === "tool" ? "Tool Invocation" : "Subagent Worker"));

    return {
      id: "sat:" + kind + ":" + id,
      rawId: id,
      nodeType: "satellite",
      satelliteKind: kind,
      kindLabel: kindLabel,
      label: label,
      plainLabel: fullTitle,
      provider: provider,
      model: model,
      providerModel: formatProviderModel(provider, model, effort),
      status: status,
      elapsedMs: elapsedMs,
      startedAtMs: typeof raw.created_at_ms === "number" ? raw.created_at_ms : null,
      snippet: redactSnippet(snippetSource, LIMITS_CONFIG.MAX_SNIPPET_CHARS),
      project: raw.project ? String(raw.project) : null,
      category: raw.category ? String(raw.category) : null,
      isHighRisk: Boolean(raw.is_high_risk),
      orbitIndex: index
    };
  }

  function createEmptyTraceModel() {
    const stages = STAGE_DEFS.map((def) => ({
      id: def.id,
      nodeType: "stage",
      index: def.index,
      label: def.label,
      plainLabel: def.plainLabel,
      shortLabel: def.shortLabel,
      angleRad: def.angleRad,
      elevationFactor: def.elevationFactor,
      status: NODE_STATUS.PENDING,
      provider: null,
      model: null,
      providerModel: null,
      elapsedMs: null,
      snippet: "",
      eventCount: ZERO,
      meta: null
    }));

    return {
      hasTrace: false,
      promptId: null,
      promptText: "",
      done: false,
      failed: false,
      needsInput: false,
      pendingConnection: false,
      startedAtMs: null,
      finishedAtMs: null,
      elapsedMs: null,
      providerModel: null,
      activeStageId: null,
      core: {
        id: "core",
        nodeType: "core",
        label: "Request Core",
        plainLabel: "Active User Request",
        status: NODE_STATUS.PENDING,
        provider: null,
        model: null,
        providerModel: null,
        elapsedMs: null,
        snippet: ""
      },
      stages: stages,
      stageById: Object.fromEntries(stages.map((st) => [st.id, st])),
      satellites: [],
      runningSatelliteCount: ZERO,
      events: [],
      adhocCount: ZERO,
      subagentCount: ZERO
    };
  }

