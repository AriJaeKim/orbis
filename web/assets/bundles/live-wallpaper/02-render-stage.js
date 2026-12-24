  function renderStage() {
    applyLayerStyles();

    if (state.preset === "off") {
      particleEngine.destroy();
      layer.innerHTML = "";
      renderedPreset = "off";
      activeMediaKey = "";
      return;
    }

    let stage = layer.querySelector(":scope > .fw-live-bg-stage");
    if (!stage || renderedPreset !== state.preset) {
      particleEngine.destroy();
      layer.innerHTML = "";
      stage = document.createElement("div");
      stage.className = "fw-live-bg-stage";
      layer.appendChild(stage);
      renderedPreset = state.preset;
      activeMediaKey = "";

      if (state.preset === "aurora") {
        const aurora = document.createElement("div");
        aurora.className = "fw-live-bg-aurora";
        aurora.innerHTML =
          '<div class="fw-live-aurora-blob fw-live-aurora-blob-1"></div>' +
          '<div class="fw-live-aurora-blob fw-live-aurora-blob-2"></div>' +
          '<div class="fw-live-aurora-blob fw-live-aurora-blob-3"></div>';
        stage.appendChild(aurora);
      } else if (state.preset === "waves") {
        const waves = document.createElement("div");
        waves.className = "fw-live-bg-waves";
        waves.innerHTML =
          '<div class="fw-live-wave fw-live-wave-1"></div>' +
          '<div class="fw-live-wave fw-live-wave-2"></div>';
        stage.appendChild(waves);
      } else if (state.preset === "particles") {
        particleEngine.mount(stage);
      }
    }

    if (state.preset === "custom") {
      if (customRecord && customRecord.blob) {
        const key = String(customRecord.updatedAt || "") + ":" + String(customRecord.name || "") + ":" + String(customRecord.size || 0);
        if (!currentObjectUrl) {
          currentObjectUrl = URL.createObjectURL(customRecord.blob);
        }
        if (activeMediaKey !== key || !stage.querySelector(".fw-live-bg-media")) {
          stage.innerHTML = "";
          if (isVideoMedia(customRecord.name, customRecord.type)) {
            const vid = document.createElement("video");
            vid.className = "fw-live-bg-media";
            vid.src = currentObjectUrl;
            vid.autoplay = !isEffectivelyPaused();
            vid.loop = true;
            vid.muted = true;
            vid.playsInline = true;
            vid.setAttribute("autoplay", "");
            vid.setAttribute("loop", "");
            vid.setAttribute("muted", "");
            vid.setAttribute("playsinline", "");
            stage.appendChild(vid);
          } else {
            const img = document.createElement("img");
            img.className = "fw-live-bg-media";
            img.src = currentObjectUrl;
            img.alt = "";
            stage.appendChild(img);
          }
          activeMediaKey = key;
        }
      } else {
        stage.innerHTML = "";
        activeMediaKey = "";
      }
    }

    syncMediaPlayback();
  }

  function syncControls() {
    const paused = isEffectivelyPaused();
    if (badgeEl) {
      badgeEl.textContent = PRESET_LABELS[state.preset] || "Off";
    }
    if (presetGroupEl) {
      presetGroupEl.querySelectorAll("[data-live-bg-preset]").forEach((btn) => {
        const active = btn.getAttribute("data-live-bg-preset") === state.preset;
        btn.classList.toggle("is-active", active);
        btn.classList.toggle("is-accent", active);
        btn.setAttribute("aria-pressed", String(active));
      });
    }
    if (opacityInput) opacityInput.value = String(state.opacity);
    if (opacityVal) opacityVal.textContent = state.opacity + "%";
    if (blurInput) blurInput.value = String(state.blur);
    if (blurVal) blurVal.textContent = state.blur + "px";

    if (motionBtn) {
      motionBtn.textContent = paused ? "Play Motion" : "Pause Motion";
      motionBtn.setAttribute("aria-pressed", String(paused));
      motionBtn.classList.toggle("is-active", paused);
      motionBtn.classList.toggle("is-accent", !paused);
    }
    if (motionDesc) {
      if (isReducedMotion() && !state.userMotionOverride) {
        motionDesc.textContent = "Auto-paused because prefers-reduced-motion is enabled. Click Play Motion to override.";
      } else if (paused) {
        motionDesc.textContent = "Motion is paused. Click Play Motion to resume animations or video.";
      } else {
        motionDesc.textContent = "Pauses automatically when hidden or when reduced motion is enabled.";
      }
    }

    const meta = (customRecord && { name: customRecord.name, type: customRecord.type, size: customRecord.size }) || state.customMeta;
    const hasCustom = Boolean(meta);
    if (clearBtn) {
      clearBtn.disabled = !hasCustom;
    }
    if (fileMetaEl) {
      if (hasCustom) {
        fileMetaEl.textContent = meta.name + (meta.size ? " (" + formatBytes(meta.size) + ")" : "") + " - saved locally in IndexedDB";
      } else {
        fileMetaEl.textContent = "No custom wallpaper saved (MP4, WebM, GIF, WebP, PNG, JPG)";
      }
    }
  }

  function commitAndRender() {
    saveState();
    syncControls();
    renderStage();
  }

  /* ── Wire Controls ─────────────────────────────────────────────────────── */
  if (presetGroupEl) {
    presetGroupEl.addEventListener("click", (e) => {
      const btn = e.target && e.target.closest ? e.target.closest("[data-live-bg-preset]") : null;
      if (!btn) return;
      const next = normalizePreset(btn.getAttribute("data-live-bg-preset"));
      if (next === "custom" && !customRecord && !state.customMeta) {
        if (typeof window.showToast === "function") {
          window.showToast("Choose a wallpaper file (MP4, WebM, GIF, WebP, PNG, JPG) to activate Custom");
        }
      }
      state.preset = next;
      commitAndRender();
    });
  }

  if (opacityInput) {
    opacityInput.addEventListener("input", () => {
      state.opacity = clamp(opacityInput.value, 5, 80, 30);
      applyLayerStyles();
      if (opacityVal) opacityVal.textContent = state.opacity + "%";
      saveState();
    });
  }

  if (blurInput) {
    blurInput.addEventListener("input", () => {
      state.blur = clamp(blurInput.value, 0, 20, 2);
      applyLayerStyles();
      if (blurVal) blurVal.textContent = state.blur + "px";
      saveState();
    });
  }

  if (motionBtn) {
    motionBtn.addEventListener("click", () => {
      const currentlyPaused = isEffectivelyPaused();
      if (currentlyPaused) {
        state.paused = false;
        if (isReducedMotion()) state.userMotionOverride = true;
      } else {
        state.paused = true;
        state.userMotionOverride = false;
      }
      commitAndRender();
    });
  }

  if (uploadBtn && fileInput) {
    uploadBtn.addEventListener("click", () => {
      fileInput.click();
    });
  }

  if (fileInput) {
    fileInput.addEventListener("change", async () => {
      const file = fileInput.files && fileInput.files[0];
      if (!file) return;
      if (!isAllowedMediaFile(file)) {
        if (typeof window.showToast === "function") {
          window.showToast("Unsupported format. Use MP4, WebM, GIF, WebP, PNG, or JPG.");
        }
        fileInput.value = "";
        return;
      }
      if (file.size > MAX_CUSTOM_BYTES) {
        if (typeof window.showToast === "function") {
          window.showToast("Wallpaper exceeds 64 MB local browser limit.");
        }
        fileInput.value = "";
        return;
      }

      const record = {
        id: RECORD_ID,
        blob: file,
        name: String(file.name || "wallpaper"),
        type: String(file.type || ""),
        size: Number(file.size || 0),
        updatedAt: Date.now()
      };

      try {
        await idbPutWallpaper(record);
      } catch (err) {
        if (typeof window.showToast === "function") {
          window.showToast("Could not persist wallpaper in IndexedDB: " + (err && err.message ? err.message : "storage error"));
        }
      }

      revokeCurrentUrl();
      customRecord = record;
      state.customMeta = { name: record.name, type: record.type, size: record.size };
      state.preset = "custom";
      fileInput.value = "";
      commitAndRender();
      if (typeof window.showToast === "function") {
        window.showToast("Live wallpaper saved locally");
      }
    });
  }

  if (clearBtn) {
    clearBtn.addEventListener("click", async () => {
      try {
        await idbClearWallpaper();
      } catch (_) {}
      revokeCurrentUrl();
      customRecord = null;
      state.customMeta = null;
      if (state.preset === "custom") state.preset = "off";
      commitAndRender();
      if (typeof window.showToast === "function") {
        window.showToast("Custom wallpaper cleared");
      }
    });
  }

  /* ── Visibility, Reduced Motion, Resize, & Theme Sync ────────────────────── */
  document.addEventListener("visibilitychange", () => {
    syncMediaPlayback();
  });

  if (reducedMotionMQ) {
    const onRmChange = () => {
      syncControls();
      applyLayerStyles();
      syncMediaPlayback();
    };
    if (typeof reducedMotionMQ.addEventListener === "function") {
      reducedMotionMQ.addEventListener("change", onRmChange);
    } else if (typeof reducedMotionMQ.addListener === "function") {
      reducedMotionMQ.addListener(onRmChange);
    }
  }

  let resizeTimer = 0;
  window.addEventListener("resize", () => {
    if (state.preset !== "particles") return;
    if (resizeTimer) window.clearTimeout(resizeTimer);
    resizeTimer = window.setTimeout(() => {
      resizeTimer = 0;
      particleEngine.resize();
    }, 120);
  }, { passive: true });

  if (typeof window.MutationObserver === "function") {
    new window.MutationObserver(() => {
      if (state.preset === "particles") particleEngine.refreshPalette();
    }).observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme", "data-theme-preset", "style"]
    });
  }

  /* ── Boot: Render immediately & hydrate custom blob from IndexedDB ─────── */
  syncControls();
  renderStage();

  idbGetWallpaper()
    .then((rec) => {
      if (rec && rec.blob) {
        customRecord = rec;
        state.customMeta = {
          name: String(rec.name || "custom-wallpaper"),
          type: String(rec.type || ""),
          size: Number(rec.size || 0)
        };
        saveState();
        syncControls();
        if (state.preset === "custom") {
          renderStage();
        }
      } else if (state.customMeta) {
        state.customMeta = null;
        if (state.preset === "custom") state.preset = "off";
        commitAndRender();
      }
    })
    .catch(() => {});
})();
