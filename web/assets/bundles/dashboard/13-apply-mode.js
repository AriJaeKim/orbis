  function applyMode(nextMode, opts) {
    const valid = normalizePrefMode(nextMode) || "default";
    const label = MODE_LABELS[valid] || "Default";
    state.mode = valid;
    if (document.documentElement.getAttribute("data-mode") !== valid) {
      document.documentElement.setAttribute("data-mode", valid);
    }
    if (typeof pcUpdateLogCount === "function") {
      try { pcUpdateLogCount(); } catch (_) { /* console not mounted yet */ }
    }
    document.querySelectorAll("[data-set-mode]").forEach((btn) => {
      const isMatch = btn.getAttribute("data-set-mode") === valid;
      btn.classList.toggle("is-active", isMatch);
      btn.setAttribute("aria-pressed", String(isMatch));
      if (btn.getAttribute("role") === "menuitemradio") {
        btn.setAttribute("aria-checked", String(isMatch));
      }
    });
    if ($("headerModeLabel")) {
      $("headerModeLabel").textContent = label;
    }
    if ($("headerModeLed")) {
      $("headerModeLed").className = "led " + (valid === "complex" ? "amber" : valid === "engineer" ? "accent" : "ok");
    }
    if ($("customizeCurrentModeTag")) {
      $("customizeCurrentModeTag").textContent = "Mode: " + label;
    }
    if ($("settingsModeDesc")) {
      $("settingsModeDesc").textContent = MODE_DESCRIPTIONS[valid];
    }
    document.querySelectorAll("[data-compare-mode]").forEach((row) => {
      const isMatch = row.getAttribute("data-compare-mode") === valid;
      row.classList.toggle("is-active", isMatch);
      row.setAttribute("aria-pressed", String(isMatch));
    });
    if (typeof syncPlainEnglishLabels === "function") {
      syncPlainEnglishLabels(valid);
    }
    if (!state.orbitDensityManual && typeof applyOrbitDensity === "function") {
      const defaultDensity = (valid === "engineer" || valid === "complex") ? "detailed" : "calm";
      applyOrbitDensity(defaultDensity, { manual: false, skipSave: true });
    }
    closeHeaderModeMenu();
    if (!opts || !opts.skipOnboardingSync) {
      const cached = readOnboardingCache();
      if (cached && cached.completed) {
        cached.mode = valid;
        cached.updatedAt = Date.now();
        writeOnboardingCache(cached);
      }
    }
    saveLivePrefs();
    if (!opts || !opts.initialHydrate) {
      mountComposer();
      renderClarifyControl();
      renderOverviewStatus();
      renderQuotas();
    }
    if (typeof syncMachineCardDefaultPanes === "function") {
      syncMachineCardDefaultPanes(true);
      window.requestAnimationFrame(() => syncMachineCardDefaultPanes(false));
    }
    if (state.tab === "constellation" && orbitEngine) {
      orbitEngine.resize();
    }
  }

  function setMode(nextMode, opts) {
    return applyMode(nextMode, opts);
  }
  window.fwApplyMode = applyMode;

  /* ──────────────────────────────────────────────────────────
     THEMES (7 CURATED), BACKGROUNDS (5 + WALLPAPER),
     "VIBE A THEME" GENERATOR & OPT-IN COMPANION WIDGET
     ────────────────────────────────────────────────────────── */
  const CURATED_THEMES = {
    obsidian: {
      id: "obsidian",
      label: "Obsidian",
      baseMode: "dark",
      bg: "#07080A",
      shell: "#0E0F12",
      card: "#14161A",
      raised: "#1B1E24",
      hover: "#21252D",
      ink: "#EDEFF2",
      ink2: "#98A0AD",
      ink3: "#757E8F",
      line: "rgba(255, 255, 255, 0.08)",
      lineStrong: "rgba(255, 255, 255, 0.15)",
      lineFocus: "rgba(255, 255, 255, 0.26)",
      accent: "#5A8DEE",
      ok: "#34B37E",
      amber: "#E89B3C",
      danger: "#E05252",
      violet: "#9A7DF0",
      track: "#1F232B",
      orbAccent: "#FF7A1A",
      orbRingInner: "#FFB536",
      orbRingMid: "#4DA6FF",
      orbRingOuter: "#6E7B94"
    },
    alabaster: {
      id: "alabaster",
      label: "Alabaster",
      baseMode: "light",
      bg: "#ECECE7",
      shell: "#F5F5F2",
      card: "#FFFFFF",
      raised: "#F7F7F4",
      hover: "#EFEFEA",
      ink: "#111317",
      ink2: "#4A505C",
      ink3: "#606775",
      line: "rgba(15, 17, 21, 0.10)",
      lineStrong: "rgba(15, 17, 21, 0.19)",
      lineFocus: "rgba(15, 17, 21, 0.34)",
      accent: "#225CE0",
      ok: "#168458",
      amber: "#B46E10",
      danger: "#C93030",
      violet: "#6D4AD8",
      track: "#E4E4DD",
      orbAccent: "#D94E00",
      orbRingInner: "#D96800",
      orbRingMid: "#175CD3",
      orbRingOuter: "#6C7585"
    },
    "midnight-neon": {
      id: "midnight-neon",
      label: "Midnight Neon",
      baseMode: "dark",
      bg: "#060714",
      shell: "#0B0D21",
      card: "#11142D",
      raised: "#181C3E",
      hover: "#202550",
      ink: "#EEF4FF",
      ink2: "#A5B4DA",
      ink3: "#8292BD",
      line: "rgba(116, 224, 255, 0.14)",
      lineStrong: "rgba(116, 224, 255, 0.28)",
      lineFocus: "rgba(116, 224, 255, 0.45)",
      accent: "#38BDF8",
      ok: "#34F5B5",
      amber: "#FFBE3B",
      danger: "#FF5C77",
      violet: "#C084FC",
      track: "#1C2147",
      orbAccent: "#FF4FD8",
      orbRingInner: "#FF4FD8",
      orbRingMid: "#38BDF8",
      orbRingOuter: "#A855F7"
    },
    "forest-calm": {
      id: "forest-calm",
      label: "Forest Calm",
      baseMode: "dark",
      bg: "#08110D",
      shell: "#0E1A15",
      card: "#14231C",
      raised: "#1B2F26",
      hover: "#223A30",
      ink: "#ECF5F0",
      ink2: "#A3BEB0",
      ink3: "#7E9E8E",
      line: "rgba(154, 224, 187, 0.12)",
      lineStrong: "rgba(154, 224, 187, 0.24)",
      lineFocus: "rgba(154, 224, 187, 0.40)",
      accent: "#4ADE80",
      ok: "#34D399",
      amber: "#EAB308",
      danger: "#F87171",
      violet: "#86EFAC",
      track: "#1D3127",
      orbAccent: "#4ADE80",
      orbRingInner: "#A3E635",
      orbRingMid: "#34D399",
      orbRingOuter: "#5EEAD4"
    },
    "amber-terminal": {
      id: "amber-terminal",
      label: "Amber Terminal",
      baseMode: "dark",
      bg: "#0E0A05",
      shell: "#161008",
      card: "#1E160B",
      raised: "#281E10",
      hover: "#332614",
      ink: "#FFF3DB",
      ink2: "#D4B483",
      ink3: "#B39262",
      line: "rgba(255, 186, 82, 0.14)",
      lineStrong: "rgba(255, 186, 82, 0.28)",
      lineFocus: "rgba(255, 186, 82, 0.45)",
      accent: "#F59E0B",
      ok: "#84CC16",
      amber: "#FB923C",
      danger: "#F87171",
      violet: "#FBBF24",
      track: "#2E2212",
      orbAccent: "#FFB020",
      orbRingInner: "#FFD166",
      orbRingMid: "#F59E0B",
      orbRingOuter: "#C97A1E"
    },
    "sakura-anime": {
      id: "sakura-anime",
      label: "Sakura Studio",
      baseMode: "dark",
      bg: "#130B14",
      shell: "#1B101D",
      card: "#241627",
      raised: "#2E1D32",
      hover: "#39253E",
      ink: "#FFF2F7",
      ink2: "#E0B8CB",
      ink3: "#C295AC",
      line: "rgba(255, 168, 208, 0.16)",
      lineStrong: "rgba(255, 168, 208, 0.32)",
      lineFocus: "rgba(255, 168, 208, 0.48)",
      accent: "#FF85B3",
      ok: "#5EEAD4",
      amber: "#FCD34D",
      danger: "#FB7185",
      violet: "#D8B4FE",
      track: "#332038",
      orbAccent: "#FF85B3",
      orbRingInner: "#FF85B3",
      orbRingMid: "#C084FC",
      orbRingOuter: "#7DD3FC"
    },
    "high-contrast": {
      id: "high-contrast",
      label: "High Contrast",
      baseMode: "high-contrast",
      bg: "#000000",
      shell: "#060709",
      card: "#0D0F14",
      raised: "#171B24",
      hover: "#232936",
      ink: "#FFFFFF",
      ink2: "#E2E7F0",
      ink3: "#C0C9D9",
      line: "rgba(255, 255, 255, 0.28)",
      lineStrong: "rgba(255, 255, 255, 0.56)",
      lineFocus: "#FFFFFF",
      accent: "#74B9FF",
      ok: "#3DF5AD",
      amber: "#FFC93C",
      danger: "#FF6473",
      violet: "#C8B0FF",
      track: "#262C3A",
      orbAccent: "#FFD000",
      orbRingInner: "#FFD000",
      orbRingMid: "#00E5FF",
      orbRingOuter: "#FFFFFF"
    }
  };

  let themeUndoSnapshot = null;

  function fwClamp(v, lo, hi) {
    return v < lo ? lo : (v > hi ? hi : v);
  }

  function hexToRgb(hex) {
    const clean = String(hex || "").replace(/^#/, "").trim();
    const full = clean.length === 3
      ? clean[0] + clean[0] + clean[1] + clean[1] + clean[2] + clean[2]
      : clean;
    if (!/^[0-9a-fA-F]{6}$/.test(full)) return { r: 16, g: 18, b: 22 };
    return {
      r: parseInt(full.slice(0, 2), 16),
      g: parseInt(full.slice(2, 4), 16),
      b: parseInt(full.slice(4, 6), 16)
    };
  }

  function rgbToHex(r, g, b) {
    const h = (n) => fwClamp(Math.round(n), 0, 255).toString(16).padStart(2, "0");
    return "#" + h(r) + h(g) + h(b);
  }

  function hexToInt(hex) {
    const c = hexToRgb(hex);
    return (c.r << 16) | (c.g << 8) | c.b;
  }

  function rgbaFromHex(hex, alpha) {
    const c = hexToRgb(hex);
    return "rgba(" + c.r + ", " + c.g + ", " + c.b + ", " + alpha + ")";
  }

  function mixHex(hexA, hexB, weightB) {
    const a = hexToRgb(hexA);
    const b = hexToRgb(hexB);
    const w = fwClamp(weightB, 0, 1);
    return rgbToHex(
      a.r + (b.r - a.r) * w,
      a.g + (b.g - a.g) * w,
      a.b + (b.b - a.b) * w
    );
  }

  function hslToHex(h, s, l) {
    const hh = ((h % 360) + 360) % 360;
    const ss = fwClamp(s, 0, 100) / 100;
    const ll = fwClamp(l, 0, 100) / 100;
    const c = (1 - Math.abs(2 * ll - 1)) * ss;
    const x = c * (1 - Math.abs(((hh / 60) % 2) - 1));
    const m = ll - c / 2;
    let r = 0, g = 0, b = 0;
    if (hh < 60) { r = c; g = x; }
    else if (hh < 120) { r = x; g = c; }
    else if (hh < 180) { g = c; b = x; }
    else if (hh < 240) { g = x; b = c; }
    else if (hh < 300) { r = x; b = c; }
    else { r = c; b = x; }
    return rgbToHex((r + m) * 255, (g + m) * 255, (b + m) * 255);
  }

  function relativeLuminance(hex) {
    const c = hexToRgb(hex);
    const toLin = (ch) => {
      const s = ch / 255;
      return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    };
    return 0.2126 * toLin(c.r) + 0.7152 * toLin(c.g) + 0.0722 * toLin(c.b);
  }

  function contrastRatio(hexA, hexB) {
    const l1 = relativeLuminance(hexA);
    const l2 = relativeLuminance(hexB);
    const hi = Math.max(l1, l2);
    const lo = Math.min(l1, l2);
    return (hi + 0.05) / (lo + 0.05);
  }

  function ensureContrast(fgHex, bgHex, minRatio) {
    const target = minRatio || 4.5;
    if (contrastRatio(fgHex, bgHex) >= target) return fgHex;
    const bgLum = relativeLuminance(bgHex);
    const pole = bgLum > 0.35 ? "#0B0D12" : "#F8FAFC";
    for (let step = 1; step <= 14; step++) {
      const cand = mixHex(fgHex, pole, step / 14);
      if (contrastRatio(cand, bgHex) >= target) return cand;
    }
    return pole;
  }

  function buildDerivedThemeFromCore(core) {
    const bg = core.bg || "#07080A";
    const bgLum = relativeLuminance(bg);
    const isLight = bgLum > 0.42;
    const baseMode = core.baseMode || (isLight ? "light" : "dark");
    const shell = core.shell || mixHex(bg, isLight ? "#FFFFFF" : "#FFFFFF", isLight ? 0.35 : 0.035);
    const card = core.card || mixHex(bg, isLight ? "#FFFFFF" : "#FFFFFF", isLight ? 0.85 : 0.07);
    const raised = core.raised || mixHex(card, isLight ? "#000000" : "#FFFFFF", isLight ? 0.04 : 0.055);
    const hover = core.hover || mixHex(card, isLight ? "#000000" : "#FFFFFF", isLight ? 0.08 : 0.10);
    const ink = ensureContrast(core.ink || (isLight ? "#111317" : "#EDEFF2"), card, 7.0);
    const ink2 = ensureContrast(core.ink2 || mixHex(ink, card, 0.30), card, 4.5);
    const ink3 = ensureContrast(core.ink3 || mixHex(ink, card, 0.46), card, 3.6);
    const accent = ensureContrast(core.accent || (isLight ? "#225CE0" : "#5A8DEE"), card, 4.5);
    const orbAccent = core.orbAccent || accent;
    const ok = ensureContrast(core.ok || (isLight ? "#168458" : "#34D399"), card, 3.8);
    const amber = ensureContrast(core.amber || (isLight ? "#B46E10" : "#F59E0B"), card, 3.8);
    const danger = ensureContrast(core.danger || (isLight ? "#C93030" : "#F87171"), card, 4.2);
    const violet = ensureContrast(core.violet || (isLight ? "#6D4AD8" : "#C084FC"), card, 3.8);
    const line = core.line || rgbaFromHex(isLight ? "#111317" : "#FFFFFF", isLight ? 0.10 : 0.11);
    const lineStrong = core.lineStrong || rgbaFromHex(isLight ? "#111317" : "#FFFFFF", isLight ? 0.20 : 0.22);
    const lineFocus = core.lineFocus || rgbaFromHex(accent, 0.55);
    const track = core.track || mixHex(card, isLight ? "#000000" : "#FFFFFF", 0.10);
    const orbRingInner = core.orbRingInner || orbAccent;
    const orbRingMid = core.orbRingMid || accent;
    const orbRingOuter = core.orbRingOuter || violet;
    return {
      id: core.id || "custom",
      label: core.label || "Custom",
      vibePrompt: core.vibePrompt || "",
      baseMode,
      bg,
      shell,
      card,
      raised,
      hover,
      ink,
      ink2,
      ink3,
      line,
      lineStrong,
      lineFocus,
      accent,
      ok,
      amber,
      danger,
      violet,
      track,
      orbAccent,
      orbRingInner,
      orbRingMid,
      orbRingOuter
    };
  }

