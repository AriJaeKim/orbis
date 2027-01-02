    // Swipe-down-to-close on Settings sheet (touch + pointer fallback)
    (function wireSettingsSwipeToClose() {
      const backdrop = $("settingsBackdrop");
      const sheet = $("settingsSheet") || (backdrop && backdrop.querySelector(".settings-sheet"));
      const handle = $("settingsDragHandle");
      const head = $("settingsSheetHead") || (sheet && sheet.querySelector(".sheet-head"));
      const body = $("settingsSheetBody") || (sheet && sheet.querySelector(".sheet-body"));
      if (!backdrop || !sheet) return;

      const SWIPE_INTERACTIVE = "button, a, input, select, textarea, label";
      let tracking = false;
      let dragging = false;
      let lockedOut = false;
      let fromChrome = false;
      let startX = 0;
      let startY = 0;
      let startTime = 0;
      let lastDy = 0;
      let activePointerId = null;

      function canStartAt(target) {
        if (!backdrop.classList.contains("is-open")) return false;
        if (sheet.classList.contains("is-full-page")) return false;
        const onHandle = !!(handle && handle.contains(target));
        const onHead = !!(head && head.contains(target) && !target.closest(SWIPE_INTERACTIVE));
        fromChrome = onHandle || onHead;
        if (fromChrome) return true;
        if (body && body.contains(target)) {
          return body.scrollTop <= 0;
        }
        return false;
      }

      function onStart(clientX, clientY, target) {
        if (!canStartAt(target)) return false;
        resetSettingsSheetTransform();
        tracking = true;
        dragging = false;
        lockedOut = false;
        startX = clientX;
        startY = clientY;
        startTime = Date.now();
        lastDy = 0;
        return true;
      }

      function onMove(clientX, clientY, ev) {
        if (!tracking || lockedOut) return;
        const dx = clientX - startX;
        const dy = clientY - startY;
        if (!dragging) {
          if (!fromChrome && body && body.scrollTop > 0) {
            lockedOut = true;
            return;
          }
          if (Math.abs(dx) > Math.abs(dy) && Math.abs(dx) > 8) {
            lockedOut = true;
            return;
          }
          if (dy < -6) {
            lockedOut = true;
            return;
          }
          if (dy > 6) {
            dragging = true;
            sheet.style.transition = "none";
          } else {
            return;
          }
        }
        if (ev && ev.cancelable) ev.preventDefault();
        lastDy = Math.max(0, dy);
        sheet.style.transform = "translateY(" + lastDy + "px)";
      }

      function onEnd() {
        if (!tracking) return;
        const wasDragging = dragging;
        const dy = lastDy;
        const elapsed = Math.max(1, Date.now() - startTime);
        const velocity = dy / elapsed;
        tracking = false;
        dragging = false;
        lockedOut = false;
        activePointerId = null;
        if (!wasDragging) return;

        if (dy > 70 || (velocity > 0.45 && dy > 24)) {
          sheet.style.transition = "transform 160ms cubic-bezier(0.22, 1, 0.36, 1)";
          sheet.style.transform = "translateY(100%)";
          settingsSwipeCloseTimer = window.setTimeout(() => {
            closeSettings();
          }, 160);
        } else {
          sheet.style.transition = "transform 180ms cubic-bezier(0.22, 1, 0.36, 1)";
          sheet.style.transform = "translateY(0)";
          settingsSwipeCloseTimer = window.setTimeout(() => {
            resetSettingsSheetTransform();
          }, 190);
        }
      }

      sheet.addEventListener("touchstart", (e) => {
        if (e.touches.length !== 1) return;
        const t = e.touches[0];
        onStart(t.clientX, t.clientY, e.target);
      }, { passive: true });

      sheet.addEventListener("touchmove", (e) => {
        if (!tracking || e.touches.length !== 1) return;
        const t = e.touches[0];
        onMove(t.clientX, t.clientY, e);
      }, { passive: false });

      sheet.addEventListener("touchend", onEnd, { passive: true });
      sheet.addEventListener("touchcancel", onEnd, { passive: true });

      // Pointer fallback for mouse/pen drag on handle or header
      sheet.addEventListener("pointerdown", (e) => {
        if (e.pointerType === "touch" || e.button !== 0) return;
        if (onStart(e.clientX, e.clientY, e.target) && fromChrome) {
          activePointerId = e.pointerId;
        } else {
          tracking = false;
        }
      });

      window.addEventListener("pointermove", (e) => {
        if (activePointerId === null || e.pointerId !== activePointerId) return;
        onMove(e.clientX, e.clientY, e);
      });

      window.addEventListener("pointerup", (e) => {
        if (activePointerId === null || e.pointerId !== activePointerId) return;
        onEnd();
      });

      window.addEventListener("pointercancel", (e) => {
        if (activePointerId === null || e.pointerId !== activePointerId) return;
        onEnd();
      });
    })();

    $("openSettingsBtn").addEventListener("click", () => openSettings());
    window.fwOpenSettings = (page) => openSettings(page);
    if ($("orb-btn-settings")) {
      $("orb-btn-settings").addEventListener("click", openOrbitSettings);
    }
    $("closeSettingsBtn").addEventListener("click", closeSettings);
    $("settingsBackdrop").addEventListener("click", (e) => {
      if (e.target === $("settingsBackdrop")) closeSettings();
    });
    document.addEventListener("keydown", (e) => {
      if (dismissOnEscape(e, $("settingsBackdrop"))) {
        closeSettings();
      }
    });

    // Settings page tabs
    document.querySelectorAll("#settingsPageTabs [data-settings-page]").forEach((tabBtn) => {
      tabBtn.addEventListener("click", () => {
        switchSettingsPage(tabBtn.getAttribute("data-settings-page"));
      });
    });

    // 7 Curated Theme Preset Cards
    document.querySelectorAll("[data-set-theme]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const thId = btn.getAttribute("data-set-theme");
        const applied = applyTheme(thId);
        showToast("Theme: " + (applied.label || thId));
      });
    });

    // Sakura Studio 1-click Companion opt-in prompt
    if ($("sakuraEnableCompanionBtn")) {
      $("sakuraEnableCompanionBtn").addEventListener("click", () => {
        state.companionEnabled = true;
        state.companionAvatar = "sakura";
        renderCompanionWidget();
        saveLivePrefs();
        showToast("Companion enabled (Sakura Anime)");
      });
    }

    mountThemeStudio();
    // "Vibe a Theme" Prompt Generator
    if ($("vibeThemeGenBtn")) {
      $("vibeThemeGenBtn").addEventListener("click", () => {
        const inp = $("vibeThemeInput");
        const val = inp ? inp.value.trim() : "";
        if (!val) {
          showToast("Enter a theme vibe first (e.g. cyberpunk tokyo rain)");
          if (inp) inp.focus();
          return;
        }
        if (applyVibePrompt(val)) refineVibeThemeWithAi(val);
      });
    }
    if ($("vibeThemeInput")) {
      $("vibeThemeInput").addEventListener("keydown", (e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          const val = e.target.value.trim();
          if (val) applyVibePrompt(val);
        }
      });
    }
    document.querySelectorAll("[data-vibe-prompt]").forEach((chip) => {
      chip.addEventListener("click", () => {
        const p = chip.getAttribute("data-vibe-prompt") || "";
        if ($("vibeThemeInput")) $("vibeThemeInput").value = p;
        applyVibePrompt(p);
      });
    });
    if ($("vibeThemeUndoBtn")) {
      $("vibeThemeUndoBtn").addEventListener("click", () => {
        if (!themeUndoSnapshot) return;
        const snap = themeUndoSnapshot;
        themeUndoSnapshot = null;
        state.backgroundStyle = snap.backgroundStyle || "solid";
        applyTheme(snap.themeId, { customTheme: snap.customTheme, skipUndo: true, skipSave: true });
        applyBackgroundSettings({ skipSave: true });
        saveLivePrefs();
        showToast("Reverted previous theme");
      });
    }
    if ($("vibeThemeResetBtn")) {
      $("vibeThemeResetBtn").addEventListener("click", () => {
        state.backgroundStyle = "solid";
        applyTheme("obsidian", { skipSave: true });
        applyBackgroundSettings({ skipSave: true });
        saveLivePrefs();
        if ($("vibeThemeStatus")) $("vibeThemeStatus").textContent = "Reset to Obsidian default + Solid background.";
        if ($("vibeThemeSwatches")) $("vibeThemeSwatches").innerHTML = "";
        showToast("Theme reset to Obsidian");
      });
    }

    // 5 Backgrounds + Local Wallpaper + Blur/Dim Sliders
    document.querySelectorAll("[data-set-bg]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const nextBg = btn.getAttribute("data-set-bg");
        state.backgroundStyle = normalizeBgStyle(nextBg);
        applyBackgroundSettings();
        showToast("Background: " + state.backgroundStyle);
      });
    });
    if ($("settingsBgBlurInput")) {
      $("settingsBgBlurInput").addEventListener("input", (e) => {
        state.bgBlurPx = Number(e.target.value) || 0;
        applyBackgroundSettings();
      });
    }
    if ($("settingsBgDimInput")) {
      $("settingsBgDimInput").addEventListener("input", (e) => {
        state.bgDimPct = Number(e.target.value) || 0;
        applyBackgroundSettings();
      });
    }
    if ($("settingsWallpaperInput")) {
      $("settingsWallpaperInput").addEventListener("change", (e) => {
        const file = e.target.files && e.target.files[0];
        if (!file) return;
        if (file.size > WALLPAPER_MAX_BYTES) {
          showToast("Image exceeds 2 MiB local limit — choose a smaller file");
          if ($("settingsWallpaperStatus")) {
            $("settingsWallpaperStatus").textContent = "Too large (" + (file.size / (1024 * 1024)).toFixed(2) + " MiB) — max 2 MiB local-only";
          }
          e.target.value = "";
          return;
        }
        const reader = new FileReader();
        reader.onload = () => {
          const dataUrl = String(reader.result || "");
          if (!isLocalImage(dataUrl)) {
            showToast("Unsupported image file");
            return;
          }
          try {
            window.localStorage.setItem(WALLPAPER_STORAGE_KEY, dataUrl);
          } catch (_) {
            showToast("Browser storage full — try a smaller image");
            return;
          }
          state.backgroundStyle = "wallpaper";
          applyBackgroundSettings();
          showToast("Local wallpaper applied (100% browser-only)");
        };
        reader.readAsDataURL(file);
      });
    }
    if ($("settingsClearWallpaperBtn")) {
      $("settingsClearWallpaperBtn").addEventListener("click", () => {
        try { window.localStorage.removeItem(WALLPAPER_STORAGE_KEY); } catch (_) {}
        if ($("settingsWallpaperInput")) $("settingsWallpaperInput").value = "";
        if (state.backgroundStyle === "wallpaper") state.backgroundStyle = "solid";
        applyBackgroundSettings();
        showToast("Local wallpaper cleared");
      });
    }

    // Custom Color Pickers
    function applyCustomColorPickerChange() {
      const cur = getActiveResolvedTheme();
      const customCore = {
        label: "Custom Colors",
        vibePrompt: cur.vibePrompt || "",
        bg: ($("settingsColorBg") && $("settingsColorBg").value) || cur.bg,
        card: ($("settingsColorCard") && $("settingsColorCard").value) || cur.card,
        ink: ($("settingsColorInk") && $("settingsColorInk").value) || cur.ink,
        accent: ($("settingsColorAccent") && $("settingsColorAccent").value) || cur.accent,
        orbAccent: ($("settingsColorOrb") && $("settingsColorOrb").value) || cur.orbAccent
      };
      applyTheme("custom", { customTheme: customCore });
    }
    ["settingsColorAccent", "settingsColorBg", "settingsColorCard", "settingsColorInk", "settingsColorOrb"].forEach((id) => {
      if ($(id)) $(id).addEventListener("input", applyCustomColorPickerChange);
    });
    if ($("settingsResetColorsBtn")) {
      $("settingsResetColorsBtn").addEventListener("click", () => {
        applyTheme("obsidian");
        showToast("Colors reset to Obsidian");
      });
    }

    // Saved Custom Themes (localStorage)
    const SAVED_THEMES_KEY = "fw_saved_themes_v1";
    function loadSavedThemes() {
      try {
        const raw = window.localStorage.getItem(SAVED_THEMES_KEY);
        const arr = raw ? JSON.parse(raw) : [];
        return Array.isArray(arr) ? arr.filter((t) => t && typeof t === "object" && t.name && t.bg && t.accent) : [];
      } catch (_) {
        return [];
      }
    }
    function persistSavedThemes(list) {
      try { window.localStorage.setItem(SAVED_THEMES_KEY, JSON.stringify(list)); } catch (_) {}
    }
    function safeSwatchColor(raw, fallback) {
      const val = String(raw || "").trim();
      return /^(?:#[0-9a-fA-F]{3,8}|rgba?\(\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}(?:\s*,\s*(?:0|1|0?\.\d+))?\s*\))$/.test(val)
        ? val
        : (fallback || "#080A0E");
    }
    function renderSavedThemes() {
      const grid = $("settingsSavedThemesGrid");
      const countEl = $("settingsSavedThemesCount");
      if (!grid) return;
      const list = loadSavedThemes();
      if (countEl) countEl.textContent = list.length + " saved";
      if (list.length === 0) {
        grid.innerHTML = '<div class="setting-desc" style="grid-column:1 / -1;">Save your active palette, background style, and flashy mode for one-tap switching.</div>';
        return;
      }
      const activeLabel = (getActiveResolvedTheme() && getActiveResolvedTheme().label) || "";
      grid.innerHTML = list.map((t, idx) => {
        const isAct = state.theme === "custom" && activeLabel === t.name;
        const bg = safeSwatchColor(t.bg, "#080A0E");
        const cardBg = safeSwatchColor(t.card, bg);
        const acc = safeSwatchColor(t.accent, "#7DC9FC");
        const orb = safeSwatchColor(t.orbAccent, acc);
        return '<div class="theme-card' + (isAct ? ' is-active' : '') + '" data-saved-theme-idx="' + idx + '" role="group" aria-label="' + escapeHtml(t.name) +
          '" tabindex="0" style="cursor:pointer;">' +
          '<div class="theme-card-top">' +
            '<span class="theme-card-name">' + escapeHtml(t.name) + '</span>' +
            '<button class="mini-btn" type="button" data-delete-saved-theme="' + idx + '" aria-label="Delete ' + escapeHtml(t.name) +
              '" style="padding:1px 6px; font-size:11px; line-height:1.2;">&times;</button>' +
          '</div>' +
          '<div class="theme-swatches">' +
            '<span class="theme-swatch" style="background:' + bg + '"></span>' +
            '<span class="theme-swatch" style="background:' + cardBg + '"></span>' +
            '<span class="theme-swatch" style="background:' + acc + '"></span>' +
            '<span class="theme-swatch" style="background:' + orb + '"></span>' +
          '</div>' +
        '</div>';
      }).join("");
      grid.querySelectorAll("[data-delete-saved-theme]").forEach((btn) => {
        btn.addEventListener("click", (e) => {
          e.stopPropagation();
          const idx = Number(btn.getAttribute("data-delete-saved-theme"));
          const next = loadSavedThemes();
          const removed = next.splice(idx, 1)[0];
          persistSavedThemes(next);
          renderSavedThemes();
          if (removed) showToast("Deleted theme \"" + removed.name + "\"");
        });
      });
      grid.querySelectorAll("[data-saved-theme-idx]").forEach((card) => {
        const activate = () => {
          const idx = Number(card.getAttribute("data-saved-theme-idx"));
          const t = loadSavedThemes()[idx];
          if (!t) return;
          applyTheme("custom", {
            customTheme: {
              label: t.name,
              vibePrompt: t.vibePrompt || "",
              bg: t.bg,
              card: t.card || t.bg,
              ink: t.ink || "#EDEFF2",
              accent: t.accent,
              orbAccent: t.orbAccent || t.accent
            }
          });
          if (t.backgroundStyle) {
            state.backgroundStyle = t.backgroundStyle;
            if (typeof applyBackgroundSettings === "function") applyBackgroundSettings();
          }
          if (typeof t.flashy === "boolean" && typeof setVisualMode === "function") {
            setVisualMode(t.flashy ? "flashy" : "calm");
          }
          renderSavedThemes();
          showToast("Applied saved theme \"" + t.name + "\"");
        };
        const isDeleteTarget = (e) => !!(e && e.target && (
          (typeof e.target.closest === "function" && e.target.closest("[data-delete-saved-theme]")) ||
          (typeof e.target.hasAttribute === "function" && e.target.hasAttribute("data-delete-saved-theme"))
        ));
        card.addEventListener("click", (e) => {
          if (isDeleteTarget(e)) return;
          activate();
        });
        card.addEventListener("keydown", (e) => {
          if (isDeleteTarget(e)) return;
          if (e.key === "Enter" || e.key === " ") { e.preventDefault(); activate(); }
        });
      });
    }
    if ($("settingsSaveThemeBtn")) {
      $("settingsSaveThemeBtn").addEventListener("click", () => {
        const cur = getActiveResolvedTheme();
        const input = $("settingsSaveThemeName");
        const list = loadSavedThemes();
        const rawName = (input && input.value ? input.value.trim() : "") || ("My Theme " + (list.length + 1));
        const entry = {
          name: rawName,
          vibePrompt: cur.vibePrompt || "",
          bg: cur.bg,
          card: cur.card,
          ink: cur.ink,
          accent: cur.accent,
          orbAccent: cur.orbAccent || cur.accent,
          backgroundStyle: state.backgroundStyle || "solid",
          flashy: state.visual === "flashy"
        };
        const existingIdx = list.findIndex((x) => x.name.toLowerCase() === rawName.toLowerCase());
        if (existingIdx >= 0) list[existingIdx] = entry;
        else list.unshift(entry);
        persistSavedThemes(list);
        if (input) input.value = "";
        applyTheme("custom", { customTheme: entry });
        renderSavedThemes();
        showToast("Saved theme \"" + rawName + "\"");
      });
    }
    renderSavedThemes();

    // Opt-In Companion Widget controls
    if ($("settingsCompanionToggle")) {
      $("settingsCompanionToggle").addEventListener("click", () => {
        state.companionEnabled = !state.companionEnabled;
        renderCompanionWidget();
        saveLivePrefs();
        showToast(state.companionEnabled ? "Companion widget enabled on Overview" : "Companion widget hidden");
      });
    }
    document.querySelectorAll("[data-companion-avatar]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.companionAvatar = normalizeCompanionAvatar(btn.getAttribute("data-companion-avatar"));
        renderCompanionWidget();
        saveLivePrefs();
      });
    });
