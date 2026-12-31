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
     THEMES (8 CURATED, CANONICAL OKLCH + DUAL WCAG/APCA),
     BACKGROUNDS (5 + WALLPAPER), "VIBE A THEME" GENERATOR
     & OPT-IN COMPANION WIDGET
     ────────────────────────────────────────────────────────── */
  const CURATED_THEMES = {
    obsidian: {
      id: "obsidian",
      label: "Obsidian",
      baseMode: "dark",
      bg: "#080A0E",
      shell: "#0D1014",
      card: "#12151A",
      raised: "#181B21",
      hover: "#1E2228",
      ink: "#EDF0F6",
      ink2: "#C9D0D9",
      ink3: "#B3BAC2",
      line: "rgba(255, 255, 255, 0.08)",
      lineStrong: "rgba(255, 255, 255, 0.15)",
      lineFocus: "rgba(255, 255, 255, 0.26)",
      accent: "#7DC9FC",
      ok: "#68DDA4",
      amber: "#F7BE58",
      danger: "#F9A19E",
      violet: "#BDB1F8",
      track: "#1E2228",
      orbAccent: "#FF7A1A",
      orbRingInner: "#F7BE58",
      orbRingMid: "#7DC9FC",
      orbRingOuter: "#BDB1F8"
    },
    alabaster: {
      id: "alabaster",
      label: "Alabaster",
      baseMode: "light",
      bg: "#F2F0EA",
      shell: "#F8F6F2",
      card: "#FDFCF9",
      raised: "#F4F3EE",
      hover: "#EBEAE2",
      ink: "#10151D",
      ink2: "#3F4550",
      ink3: "#5B616B",
      line: "rgba(16, 21, 29, 0.10)",
      lineStrong: "rgba(16, 21, 29, 0.19)",
      lineFocus: "rgba(16, 21, 29, 0.34)",
      accent: "#1159B8",
      ok: "#14744D",
      amber: "#86581D",
      danger: "#B02429",
      violet: "#5E47A9",
      track: "#EBEAE2",
      orbAccent: "#D94E00",
      orbRingInner: "#86581D",
      orbRingMid: "#1159B8",
      orbRingOuter: "#5E47A9"
    },
    "midnight-neon": {
      id: "midnight-neon",
      label: "Midnight Neon",
      baseMode: "dark",
      bg: "#060816",
      shell: "#0B0D1E",
      card: "#101327",
      raised: "#16192F",
      hover: "#1B1F38",
      ink: "#EDF2FA",
      ink2: "#C7D2E4",
      ink3: "#B0BBCE",
      line: "rgba(116, 224, 255, 0.14)",
      lineStrong: "rgba(116, 224, 255, 0.28)",
      lineFocus: "rgba(116, 224, 255, 0.45)",
      accent: "#62D5F9",
      ok: "#5AE6AF",
      amber: "#FAC757",
      danger: "#FD9DA6",
      violet: "#CCAEF2",
      track: "#1B1F38",
      orbAccent: "#FF4FD8",
      orbRingInner: "#FF4FD8",
      orbRingMid: "#62D5F9",
      orbRingOuter: "#CCAEF2"
    },
    "forest-calm": {
      id: "forest-calm",
      label: "Forest Calm",
      baseMode: "dark",
      bg: "#050F0A",
      shell: "#08150F",
      card: "#0D1B14",
      raised: "#112119",
      hover: "#16271F",
      ink: "#ECF3EF",
      ink2: "#C5D6CC",
      ink3: "#AFC0B6",
      line: "rgba(154, 224, 187, 0.12)",
      lineStrong: "rgba(154, 224, 187, 0.24)",
      lineFocus: "rgba(154, 224, 187, 0.40)",
      accent: "#7DDF9A",
      ok: "#69E2AC",
      amber: "#EFC75F",
      danger: "#FAA39D",
      violet: "#75D8CF",
      track: "#16271F",
      orbAccent: "#7DDF9A",
      orbRingInner: "#EFC75F",
      orbRingMid: "#69E2AC",
      orbRingOuter: "#75D8CF"
    },
    "amber-terminal": {
      id: "amber-terminal",
      label: "Amber Terminal",
      baseMode: "dark",
      bg: "#100904",
      shell: "#170F06",
      card: "#1E1409",
      raised: "#261A0D",
      hover: "#2E1F10",
      ink: "#FAF2E2",
      ink2: "#E3CEAF",
      ink3: "#CFB899",
      line: "rgba(255, 186, 82, 0.14)",
      lineStrong: "rgba(255, 186, 82, 0.28)",
      lineFocus: "rgba(255, 186, 82, 0.45)",
      accent: "#FBB74A",
      ok: "#A3DD7C",
      amber: "#FBB682",
      danger: "#FAA39D",
      violet: "#E9CA65",
      track: "#2E1F10",
      orbAccent: "#FBB74A",
      orbRingInner: "#E9CA65",
      orbRingMid: "#FBB74A",
      orbRingOuter: "#FBB682"
    },
    "sakura-anime": {
      id: "sakura-anime",
      label: "Sakura Studio",
      baseMode: "dark",
      bg: "#140912",
      shell: "#1A0E18",
      card: "#21131F",
      raised: "#281825",
      hover: "#2F1D2C",
      ink: "#F9F0F5",
      ink2: "#E3CADA",
      ink3: "#CEB4C6",
      line: "rgba(255, 168, 208, 0.16)",
      lineStrong: "rgba(255, 168, 208, 0.32)",
      lineFocus: "rgba(255, 168, 208, 0.48)",
      accent: "#FAA2C9",
      ok: "#6CE5CC",
      amber: "#F5CE6C",
      danger: "#FDA0A3",
      violet: "#D2B8F6",
      track: "#2F1D2C",
      orbAccent: "#FAA2C9",
      orbRingInner: "#FAA2C9",
      orbRingMid: "#D2B8F6",
      orbRingOuter: "#6CE5CC"
    },
    "high-contrast": {
      id: "high-contrast",
      label: "High Contrast",
      baseMode: "high-contrast",
      bg: "#000000",
      shell: "#030305",
      card: "#07090C",
      raised: "#0F1216",
      hover: "#171B20",
      ink: "#FFFFFF",
      ink2: "#E2E7ED",
      ink3: "#CDD3DB",
      line: "rgba(255, 255, 255, 0.28)",
      lineStrong: "rgba(255, 255, 255, 0.56)",
      lineFocus: "#FFFFFF",
      accent: "#94DFFD",
      ok: "#70F6B0",
      amber: "#FDD674",
      danger: "#FBAFAE",
      violet: "#CDC3FD",
      track: "#171B20",
      orbAccent: "#FDD674",
      orbRingInner: "#FDD674",
      orbRingMid: "#94DFFD",
      orbRingOuter: "#FFFFFF"
    },
    "xreal-hud": {
      id: "xreal-hud",
      label: "XREAL HUD",
      baseMode: "high-contrast",
      bg: "#000000",
      shell: "#010202",
      card: "#040406",
      raised: "#08090C",
      hover: "#0D1013",
      ink: "#F6FBFC",
      ink2: "#DAE5E7",
      ink3: "#C6D2D4",
      line: "rgba(246, 251, 252, 0.42)",
      lineStrong: "rgba(246, 251, 252, 0.72)",
      lineFocus: "#57F4EF",
      accent: "#57F4EF",
      ok: "#7AF7AB",
      amber: "#FEDB6D",
      danger: "#FCB8B3",
      violet: "#D2C6FC",
      track: "#0D1013",
      orbAccent: "#57F4EF",
      orbRingInner: "#FEDB6D",
      orbRingMid: "#57F4EF",
      orbRingOuter: "#F6FBFC"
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
      return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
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
    const bg = core.bg || "#080A0E";
    const bgLum = relativeLuminance(bg);
    const isLight = bgLum > 0.42;
    const baseMode = core.baseMode || (isLight ? "light" : "dark");
    const shell = core.shell || mixHex(bg, isLight ? "#FFFFFF" : "#FFFFFF", isLight ? 0.35 : 0.035);
    const card = core.card || mixHex(bg, isLight ? "#FFFFFF" : "#FFFFFF", isLight ? 0.85 : 0.07);
    const raised = core.raised || mixHex(card, isLight ? "#000000" : "#FFFFFF", isLight ? 0.04 : 0.055);
    const hover = core.hover || mixHex(card, isLight ? "#000000" : "#FFFFFF", isLight ? 0.08 : 0.10);
    const ink = ensureContrast(core.ink || (isLight ? "#10151D" : "#EDF0F6"), card, 7.0);
    const ink2 = ensureContrast(core.ink2 || mixHex(ink, card, 0.30), card, 4.5);
    const ink3 = ensureContrast(core.ink3 || mixHex(ink, card, 0.46), card, 4.5);
    const accent = ensureContrast(core.accent || (isLight ? "#1159B8" : "#7DC9FC"), card, 4.5);
    const orbAccent = core.orbAccent || accent;
    const ok = ensureContrast(core.ok || (isLight ? "#14744D" : "#68DDA4"), card, 4.5);
    const amber = ensureContrast(core.amber || (isLight ? "#86581D" : "#F7BE58"), card, 4.5);
    const danger = ensureContrast(core.danger || (isLight ? "#B02429" : "#F9A19E"), card, 4.5);
    const violet = ensureContrast(core.violet || (isLight ? "#5E47A9" : "#BDB1F8"), card, 4.5);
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

