  function applyThemePaletteVars(themeObj) {
    const root = document.documentElement;
    const s = root.style;
    const isLight = themeObj.baseMode === "light";
    const isHighContrast = themeObj.baseMode === "high-contrast";
    const accentSoft = rgbaFromHex(themeObj.accent, isLight ? 0.12 : 0.15);
    const accentLine = rgbaFromHex(themeObj.accent, isLight ? 0.34 : 0.42);
    const pickOnColor = (hex) => contrastRatio(hex, "#0B0D12") >= 4.5 ? "#0B0D12"
      : contrastRatio(hex, "#FFFFFF") >= 4.5 ? "#FFFFFF"
      : (contrastRatio(hex, "#000000") >= contrastRatio(hex, "#FFFFFF") ? "#000000" : "#FFFFFF");
    const accentInk = pickOnColor(themeObj.accent);
    const violet = themeObj.violet || themeObj.accent;
    const orbAccent = themeObj.orbAccent || themeObj.accent;
    const shell = themeObj.shell || themeObj.bg;
    const card = themeObj.card || themeObj.bg;
    const raised = themeObj.raised || card;
    const hover = themeObj.hover || raised;
    const m3MinContrast = isHighContrast ? 7.0 : 4.5;
    const m3PrimaryContainer = isHighContrast ? themeObj.accent : mixHex(card, themeObj.accent, isLight ? 0.20 : 0.28);
    const m3SecondaryContainer = isHighContrast ? raised : mixHex(raised, violet, isLight ? 0.16 : 0.22);
    s.setProperty("--bg", themeObj.bg);
    s.setProperty("--bg-well", themeObj.bg);
    s.setProperty("--bg-shell", themeObj.shell);
    s.setProperty("--bg-inset", themeObj.shell);
    s.setProperty("--bg-card", themeObj.card);
    s.setProperty("--bg-raised", themeObj.raised);
    s.setProperty("--bg-hover", themeObj.hover);
    s.setProperty("--ink", themeObj.ink);
    s.setProperty("--ink-2", themeObj.ink2);
    s.setProperty("--ink-3", themeObj.ink3);
    s.setProperty("--line", themeObj.line);
    s.setProperty("--line-strong", themeObj.lineStrong);
    s.setProperty("--line-focus", themeObj.lineFocus);
    s.setProperty("--accent", themeObj.accent);
    s.setProperty("--accent-ink", accentInk);
    s.setProperty("--accent-soft", accentSoft);
    s.setProperty("--accent-line", accentLine);
    s.setProperty("--u-accent-ink", accentInk);
    s.setProperty("--u-overlay", rgbaFromHex(shell, isLight ? 0.90 : 0.92));
    s.setProperty("--md-sys-color-primary", themeObj.accent);
    s.setProperty("--md-sys-color-on-primary", accentInk);
    s.setProperty("--md-sys-color-primary-container", m3PrimaryContainer);
    s.setProperty("--md-sys-color-on-primary-container", ensureContrast(isHighContrast ? accentInk : themeObj.ink, m3PrimaryContainer, m3MinContrast));
    s.setProperty("--md-sys-color-secondary", violet);
    s.setProperty("--md-sys-color-on-secondary", pickOnColor(violet));
    s.setProperty("--md-sys-color-secondary-container", m3SecondaryContainer);
    s.setProperty("--md-sys-color-on-secondary-container", ensureContrast(themeObj.ink, m3SecondaryContainer, m3MinContrast));
    s.setProperty("--md-sys-color-tertiary", orbAccent);
    s.setProperty("--md-sys-color-on-tertiary", pickOnColor(orbAccent));
    s.setProperty("--md-sys-color-surface", isHighContrast ? themeObj.bg : mixHex(themeObj.bg, themeObj.accent, isLight ? 0.02 : 0.03));
    s.setProperty("--md-sys-color-surface-container-lowest", themeObj.bg);
    s.setProperty("--md-sys-color-surface-container-low", isHighContrast ? shell : mixHex(shell, themeObj.accent, isLight ? 0.03 : 0.04));
    s.setProperty("--md-sys-color-surface-container", isHighContrast ? card : mixHex(card, themeObj.accent, isLight ? 0.04 : 0.05));
    s.setProperty("--md-sys-color-surface-container-high", isHighContrast ? raised : mixHex(raised, themeObj.accent, isLight ? 0.06 : 0.07));
    s.setProperty("--md-sys-color-surface-container-highest", isHighContrast ? hover : mixHex(hover, themeObj.accent, isLight ? 0.08 : 0.10));
    s.setProperty("--md-sys-color-on-surface", themeObj.ink);
    s.setProperty("--md-sys-color-on-surface-variant", themeObj.ink2);
    s.setProperty("--md-sys-color-outline", themeObj.lineStrong);
    s.setProperty("--md-sys-color-outline-variant", themeObj.line);
    s.setProperty("--md-sys-color-error", themeObj.danger);
    s.setProperty("--md-sys-color-success", themeObj.ok);
    s.setProperty("--md-sys-color-warning", themeObj.amber);
    s.setProperty("--gem-bg", themeObj.bg);
    s.setProperty("--gem-surface", themeObj.card);
    s.setProperty("--gem-surface-2", themeObj.raised);
    s.setProperty("--gem-surface-hover", themeObj.hover);
    s.setProperty("--gem-line", themeObj.line);
    s.setProperty("--gem-line-strong", themeObj.lineStrong);
    s.setProperty("--gem-ink", themeObj.ink);
    s.setProperty("--gem-ink-2", themeObj.ink2);
    s.setProperty("--gem-ink-3", themeObj.ink3);
    s.setProperty("--gem-accent", themeObj.accent);
    s.setProperty("--gem-accent-ink", accentInk);
    s.setProperty("--gem-accent-soft", accentSoft);
    s.setProperty("--gem-accent-line", accentLine);
    s.setProperty("--gem-gradient", "linear-gradient(95deg, " + themeObj.accent + " 0%, " + themeObj.violet + " 55%, " + themeObj.orbAccent + " 100%)");
    s.setProperty("--orbis-flow-surface", themeObj.card);
    s.setProperty("--orbis-flow-panel", themeObj.raised);
    s.setProperty("--orbis-flow-canvas", themeObj.bg);
    s.setProperty("--flow-surface", themeObj.card);
    s.setProperty("--flow-panel", themeObj.raised);
    s.setProperty("--flow-canvas", themeObj.bg);
    s.setProperty("--flow-border", themeObj.line);
    s.setProperty("--ok", themeObj.ok);
    s.setProperty("--ok-soft", rgbaFromHex(themeObj.ok, 0.13));
    s.setProperty("--ok-line", rgbaFromHex(themeObj.ok, 0.35));
    s.setProperty("--amber", themeObj.amber);
    s.setProperty("--warn", themeObj.amber);
    s.setProperty("--amber-soft", rgbaFromHex(themeObj.amber, 0.13));
    s.setProperty("--amber-line", rgbaFromHex(themeObj.amber, 0.35));
    s.setProperty("--danger", themeObj.danger);
    s.setProperty("--bad", themeObj.danger);
    s.setProperty("--danger-soft", rgbaFromHex(themeObj.danger, 0.13));
    s.setProperty("--danger-line", rgbaFromHex(themeObj.danger, 0.38));
    s.setProperty("--violet", themeObj.violet);
    s.setProperty("--violet-soft", rgbaFromHex(themeObj.violet, 0.14));
    s.setProperty("--track", themeObj.track);
    s.setProperty("--orbit-accent", themeObj.orbAccent);
    s.setProperty("--orbit-accent-soft", rgbaFromHex(themeObj.orbAccent, 0.15));
    s.setProperty("--orbit-accent-line", rgbaFromHex(themeObj.orbAccent, 0.44));
    s.setProperty("--orbit-glow", rgbaFromHex(themeObj.orbAccent, 0.34));
    s.setProperty("--orb-ring-inner", themeObj.orbRingInner);
    s.setProperty("--orb-ring-mid", themeObj.orbRingMid);
    s.setProperty("--orb-ring-outer", themeObj.orbRingOuter);

    const orbTab = $("tab-constellation");
    if (orbTab) {
      const os = orbTab.style;
      os.setProperty("--orb-bg", themeObj.bg);
      os.setProperty("--orb-bg-elev", themeObj.shell);
      os.setProperty("--orb-bg-panel", themeObj.card);
      os.setProperty("--orb-bg-panel-glass", rgbaFromHex(themeObj.card, isLight ? 0.86 : 0.78));
      os.setProperty("--orb-bg-inset", themeObj.bg);
      os.setProperty("--orb-bg-hover", themeObj.hover);
      os.setProperty("--orb-line", themeObj.line);
      os.setProperty("--orb-line-strong", themeObj.lineStrong);
      os.setProperty("--orb-text", themeObj.ink);
      os.setProperty("--orb-text-muted", themeObj.ink2);
      os.setProperty("--orb-text-dim", themeObj.ink3);
      os.setProperty("--orb-accent", themeObj.accent);
      os.setProperty("--orb-accent-gold", themeObj.orbRingInner);
      os.setProperty("--orb-accent-soft", accentSoft);
      os.setProperty("--orb-ok", themeObj.ok);
      os.setProperty("--orb-warn", themeObj.amber);
      os.setProperty("--orb-crit", themeObj.danger);
      os.setProperty("--orb-info", themeObj.accent);
      os.setProperty("--orb-violet", themeObj.violet);
      os.setProperty("--orb-stage-glow", "radial-gradient(circle at 50% 48%, " + rgbaFromHex(themeObj.accent, isLight ? 0.06 : 0.09) + " 0%, " + rgbaFromHex(themeObj.violet,
        isLight ? 0.03 : 0.05) + " 42%, rgba(0, 0, 0, 0) 74%)");
    }

    // Sync color pickers
    if ($("settingsColorAccent")) $("settingsColorAccent").value = themeObj.accent;
    if ($("settingsColorBg")) $("settingsColorBg").value = themeObj.bg;
    if ($("settingsColorCard")) $("settingsColorCard").value = themeObj.card;
    if ($("settingsColorInk")) $("settingsColorInk").value = themeObj.ink;
    if ($("settingsColorOrb")) $("settingsColorOrb").value = themeObj.orbAccent;

    // Sync Orbit 3D engine colors
    if (orbitEngine && typeof orbitEngine.setTheme === "function") {
      orbitEngine.setTheme(themeObj.baseMode, {
        clearHex: hexToInt(themeObj.bg),
        gold: hexToInt(themeObj.orbRingInner),
        accent: hexToInt(themeObj.orbAccent),
        ok: hexToInt(themeObj.ok),
        warn: hexToInt(themeObj.amber),
        crit: hexToInt(themeObj.danger),
        info: hexToInt(themeObj.orbRingMid),
        violet: hexToInt(themeObj.orbRingOuter),
        ringInner: hexToInt(themeObj.orbRingInner),
        ringMid: hexToInt(themeObj.orbRingMid),
        ringOuter: hexToInt(themeObj.orbRingOuter),
        dustColor: hexToInt(themeObj.accent),
        isLight: isLight
      });
    }
  }

  function updateThemeUiControls(activeThemeObj) {
    const tid = state.themeId || "obsidian";
    document.querySelectorAll("[data-set-theme]").forEach((btn) => {
      const btnId = normalizePrefThemeId(btn.getAttribute("data-set-theme"));
      const isAct = (btnId === tid);
      btn.classList.toggle("is-active", isAct);
      btn.setAttribute("aria-pressed", String(isAct));
    });
    if ($("settingsActiveThemeBadge")) {
      $("settingsActiveThemeBadge").textContent = activeThemeObj.label || tid;
    }
    const nudge = $("sakuraCompanionNudge");
    if (nudge) {
      nudge.classList.toggle("is-visible", tid === "sakura-anime" && !state.companionEnabled);
    }
    const ratio = contrastRatio(activeThemeObj.ink, activeThemeObj.card);
    if ($("vibeContrastBadge")) {
      $("vibeContrastBadge").textContent = "AA " + ratio.toFixed(1) + ":1";
    }
    if ($("vibeThemeUndoBtn")) {
      $("vibeThemeUndoBtn").disabled = !themeUndoSnapshot;
    }
  }

  function captureThemeSnapshot() {
    return {
      themeId: state.themeId,
      customTheme: state.customTheme ? Object.assign({}, state.customTheme) : null,
      backgroundStyle: state.backgroundStyle
    };
  }

  function applyTheme(nextTheme, opts) {
    const o = opts || {};
    if (!o.skipUndo && !prefsHydrating) {
      themeUndoSnapshot = captureThemeSnapshot();
    }
    let tid = normalizePrefThemeId(nextTheme);
    if (!tid && nextTheme && CURATED_THEMES[String(nextTheme).trim().toLowerCase()]) {
      tid = String(nextTheme).trim().toLowerCase();
    }
    if (!tid) tid = "obsidian";

    let resolved;
    if (tid === "custom" && (o.customTheme || state.customTheme)) {
      const rawCustom = o.customTheme || state.customTheme;
      resolved = buildDerivedThemeFromCore(Object.assign({ id: "custom" }, rawCustom));
      state.themeId = "custom";
      state.customTheme = {
        label: resolved.label,
        vibePrompt: resolved.vibePrompt || "",
        baseMode: resolved.baseMode,
        bg: resolved.bg,
        card: resolved.card,
        ink: resolved.ink,
        accent: resolved.accent,
        orbAccent: resolved.orbAccent,
        orbRingInner: resolved.orbRingInner,
        orbRingMid: resolved.orbRingMid,
        orbRingOuter: resolved.orbRingOuter
      };
    } else {
      if (tid === "custom") tid = "obsidian";
      const preset = CURATED_THEMES[tid] || CURATED_THEMES.obsidian;
      const merged = o.daemonTokens && typeof o.daemonTokens === "object"
        ? Object.assign({}, preset, {
            bg: o.daemonTokens.bg || preset.bg,
            shell: o.daemonTokens.shell || preset.shell,
            card: o.daemonTokens.card || preset.card,
            raised: o.daemonTokens.raised || preset.raised,
            hover: o.daemonTokens.hover || preset.hover,
            ink: o.daemonTokens.ink || preset.ink,
            ink2: o.daemonTokens.ink2 || preset.ink2,
            ink3: o.daemonTokens.ink3 || preset.ink3,
            accent: o.daemonTokens.accent || preset.accent,
            ok: o.daemonTokens.ok || preset.ok,
            amber: o.daemonTokens.warn || preset.amber,
            danger: o.daemonTokens.bad || preset.danger,
            violet: o.daemonTokens.violet || preset.violet
          })
        : preset;
      resolved = buildDerivedThemeFromCore(merged);
      state.themeId = preset.id;
      if (!o.keepCustom) state.customTheme = null;
    }

    state.theme = resolved.baseMode;
    if (document.documentElement.getAttribute("data-theme") !== resolved.baseMode) {
      document.documentElement.setAttribute("data-theme", resolved.baseMode);
    }
    if (document.documentElement.getAttribute("data-theme-id") !== state.themeId) {
      document.documentElement.setAttribute("data-theme-id", state.themeId);
    }
    applyThemePaletteVars(resolved);
    updateThemeUiControls(resolved);
    if (!o.skipSave) saveLivePrefs();
    return resolved;
  }
  window.__fwApplyTheme = applyTheme;

  function getActiveResolvedTheme() {
    if (state.themeId === "custom" && state.customTheme) {
      return buildDerivedThemeFromCore(Object.assign({ id: "custom" }, state.customTheme));
    }
    return buildDerivedThemeFromCore(CURATED_THEMES[state.themeId] || CURATED_THEMES.obsidian);
  }

  function mountThemeStudio() {
    const studio = $("themeStudio");
    if (!studio) return;
    const LIBRARY_KEY = "fw.customThemes.v1";
    const DEFAULT_CONTRAST = 75, DEFAULT_SATURATION = 90;
    const HUE_CIRCLE = 360, GLOW_OFFSET = 55;
    const LIGHTNESS = { light: 36, dark: 70 };
    const ACCENT_SATURATION = 85, GLOW_SATURATION = 80, GLOW_LIGHTNESS = 60, CARD_TINT = 0.07;
    const harmonies = {
      Aurora: ["dark", "#70e5c2", "#9985ff"],
      Terracotta: ["light", "#a33921", "#eb9749"],
      Bioluminescence: ["dark", "#24f1ff", "#59ff91"],
      "Paper Ink": ["light", "#252748", "#a36447"],
      "Midnight Slate": ["dark", "#90baff", "#647ca5"]
    };
    const fields = ["Base", "Accent", "Glow", "Contrast", "Saturation"];
    const controls = fields.map(key => $("studio" + key));
    const library = $("studioLibrary"), name = $("studioName"), harmony = $("studioHarmony");
    let saved = [], editing = null;
    try {
      const records = JSON.parse(localStorage.getItem(LIBRARY_KEY) || "[]");
      saved = records.filter(t => t && typeof t.label === "string" && t.label.trim() &&
        t.label.length <= name.maxLength && Array.isArray(t.values) && t.values.length === fields.length &&
        ["light", "dark"].includes(t.values[0]) &&
        t.values.slice(1, 3).every(c => typeof c === "string" && /^#[0-9a-f]{6}$/i.test(c)) &&
        t.values.slice(3).every(n => typeof n === "string" && /^\d{1,3}$/.test(n) && Number(n) <= 100));
    } catch (_) {}
    function palette(values) {
      const [baseMode, primary, secondary, contrast, saturation] = values;
      const light = baseMode === "light";
      const neutral = light ? "#FDFCF9" : "#080A0E";
      const tint = light ? "#EBEAE2" : "#1E2228";
      const bg = mixHex(tint, neutral, contrast / 100);
      const saturate = color => {
        const {r, g, b} = hexToRgb(color);
        const gray = (r + g + b) / 3;
        return mixHex(rgbToHex(gray, gray, gray), color, saturation / 100);
      };
      const orbAccent = saturate(secondary);
      return { baseMode, bg, card: mixHex(bg, orbAccent, CARD_TINT), accent: saturate(primary), orbAccent };
    }
    const read = () => controls.map(input => input.value);
    function preview() {
      const theme = buildDerivedThemeFromCore(palette(read()));
      const sample = $("studioSample");
      Object.assign(sample.style, { background: theme.card, color: theme.ink, borderColor: theme.orbAccent });
      sample.querySelector("span").style.color = theme.accent;
    }
    function load(values) {
      controls.forEach((input, i) => input.value = values[i]);
      preview();
    }
    function refresh(selected) {
      library.replaceChildren(...saved.map(t => new Option(t.label, t.label)));
      if (selected) library.value = selected;
      for (const action of ["Apply", "Edit", "Delete"]) $("studio" + action).disabled = !saved.length;
    }
    function persist(next, selected) {
      try { localStorage.setItem(LIBRARY_KEY, JSON.stringify(next)); }
      catch (_) { showToast("Could not save themes. Check browser storage."); return false; }
      saved = next;
      editing = null;
      refresh(selected);
      return true;
    }
    function apply(t) {
      applyTheme("custom", { customTheme: { label: t.label, ...palette(t.values) } });
    }
    Object.keys(harmonies).forEach(label => harmony.add(new Option(label, label)));
    function preset() {
      editing = null;
      name.value = harmony.value;
      load([...harmonies[harmony.value], DEFAULT_CONTRAST, DEFAULT_SATURATION]);
    }
    harmony.onchange = preset;
    studio.addEventListener("input", preview);
    $("studioGenerate").onclick = () => {
      const hue = Math.random() * HUE_CIRCLE;
      const [base, , , contrast, saturation] = read();
      load([base, hslToHex(hue, ACCENT_SATURATION, LIGHTNESS[base]),
        hslToHex(hue + GLOW_OFFSET, GLOW_SATURATION, GLOW_LIGHTNESS), contrast, saturation]);
      editing = null;
      name.value = "";
    };
    $("studioSave").onclick = () => {
      const label = name.value.trim();
      if (!label || saved.some(t => t.label === label && t !== editing)) {
        showToast("Choose a unique theme name");
        name.focus();
        return;
      }
      const theme = { label, values: read() };
      if (persist([...saved.filter(t => t !== editing), theme], label)) apply(theme);
    };
    const selected = () => saved[library.selectedIndex];
    library.onchange = () => { editing = null; };
    $("studioApply").onclick = () => apply(selected());
    $("studioEdit").onclick = () => {
      editing = selected();
      name.value = editing.label;
      load(editing.values);
      name.focus();
    };
    $("studioDelete").onclick = () => {
      const item = selected();
      if (!persist(saved.filter(t => t !== item))) return;
      if (state.themeId === "custom" && state.customTheme?.label === item.label) {
        applyTheme(item.values[0] === "light" ? "alabaster" : "obsidian");
      }
      preset();
    };
    refresh();
    preset();
  }

  function isLocalImage(url) {
    const MAX_DATA_LENGTH = Math.ceil(WALLPAPER_MAX_BYTES / 3) * 4 + "data:image/jpeg;base64,".length;
    return url.length <= MAX_DATA_LENGTH && /^data:image\/(?:png|jpeg|webp|avif|bmp|gif);base64,[a-z0-9+/]+=*$/i.test(url);
  }

  function readLocalWallpaperDataUrl() {
    try {
      const url = window.localStorage.getItem(WALLPAPER_STORAGE_KEY) || "";
      return isLocalImage(url) ? url : "";
    } catch (_) {
      return "";
    }
  }

  function applyBackgroundSettings(opts) {
    const o = opts || {};
    const style = normalizeBgStyle(state.backgroundStyle);
    const blurPx = fwClamp(Math.round(Number(state.bgBlurPx) || 0), 0, 20);
    const dimPct = fwClamp(Math.round(Number(state.bgDimPct) || 0), 0, 85);
    state.backgroundStyle = style;
    state.bgBlurPx = blurPx;
    state.bgDimPct = dimPct;

    const root = document.documentElement;
    root.setAttribute("data-bg-style", style);
    root.style.setProperty("--fw-bg-blur", blurPx + "px");
    root.style.setProperty("--fw-bg-dim", String(Math.round(dimPct) / 100));

    const layer = $("fwBgLayer");
    const wpUrl = readLocalWallpaperDataUrl();
    if (layer) {
      if (style === "wallpaper" && wpUrl) {
        layer.style.backgroundImage = 'url("' + wpUrl.replace(/\\/g, '\\\\').replace(/"/g, '\\"') + '")';
      } else {
        layer.style.backgroundImage = "";
      }
    }

    const bgLabels = { solid: "Solid", aurora: "Aurora", grid: "Grid", starfield: "Starfield", wallpaper: "Wallpaper" };
    if ($("settingsBgStyleTag")) $("settingsBgStyleTag").textContent = bgLabels[style] || "Solid";
    document.querySelectorAll("[data-set-bg]").forEach((btn) => {
      const isAct = btn.getAttribute("data-set-bg") === style;
      btn.classList.toggle("is-active", isAct);
      btn.setAttribute("aria-pressed", String(isAct));
    });
    if ($("settingsBgBlurInput")) $("settingsBgBlurInput").value = String(blurPx);
    if ($("settingsBgBlurVal")) $("settingsBgBlurVal").textContent = blurPx + "px";
    if ($("settingsBgDimInput")) $("settingsBgDimInput").value = String(dimPct);
    if ($("settingsBgDimVal")) $("settingsBgDimVal").textContent = dimPct + "%";
    if ($("settingsClearWallpaperBtn")) {
      $("settingsClearWallpaperBtn").style.display = wpUrl ? "inline-flex" : "none";
    }
    if ($("settingsWallpaperStatus")) {
      $("settingsWallpaperStatus").textContent = wpUrl
        ? ("Local wallpaper loaded (" + Math.round((wpUrl.length * 0.75) / 1024) + " KiB · browser-only)")
        : "100% local-only image (≤ 2 MiB, never uploaded)";
    }
    if (!o.skipSave) saveLivePrefs();
  }

  function hashStringFnv1a(str) {
    let h = 2166136261;
    for (let i = 0; i < str.length; i++) {
      h ^= str.charCodeAt(i);
      h = Math.imul(h, 16777619);
    }
    return h >>> 0;
  }

