    $("composerTextarea").addEventListener("keydown", (e) => {
      if (e.isComposing || e.keyCode === 229 || e.defaultPrevented) return;
      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        submitComposer();
      }
    });
    document.querySelectorAll("[data-goal-starter]").forEach((chip) => {
      chip.addEventListener("click", () => {
        const key = chip.getAttribute("data-goal-starter");
        const tpl = key === "idea"
          ? GOAL_IDEAS[(goalIdeaIdx++) % GOAL_IDEAS.length]
          : GOAL_STARTERS[key];
        if (!tpl) return;
        const ta = $("composerTextarea");
        ta.value = tpl;
        document.querySelectorAll("[data-goal-starter]").forEach((c) => {
          c.classList.toggle("is-selected", c === chip);
        });
        updateGoalClarity();
        ta.focus();
        const firstBracket = tpl.indexOf("[");
        const firstClose = tpl.indexOf("]");
        if (firstBracket !== -1 && firstClose > firstBracket) {
          ta.setSelectionRange(firstBracket, firstClose + 1);
        } else {
          ta.setSelectionRange(tpl.length, tpl.length);
        }
      });
    });
    $("composerOutputClose").addEventListener("click", () => {
      $("composerOutput").classList.remove("is-open");
    });

    async function ingestAttachedFiles(fileList) {
      const owner = window.__fwAttachmentDraft?.() || state;
      const visible = () => owner === (window.__fwAttachmentDraft?.() || state);
      const notifyUpload = message => { if (visible()) showToast(message); };
      const files = Array.from(fileList || []);
      if (!files.length) return 0;
      const MAX_FILES = 8;
      const MAX_UPLOAD_BYTES = 12 * 1024 * 1024;
      const UPLOAD_CONCURRENCY = 3;
      const MAX_IMAGE_EDGE_PX = 2048;
      // A phone photo near 1 MB is resized before upload instead of being sent whole.
      const MIN_DOWNSCALE_BYTES = 768 * 1024;
      // Without an uploads folder an image travels inside the 64 KiB prompt body.
      const MAX_INLINE_IMAGE_DATA_URL_CHARS = 48 * 1024;
      const IMAGE_DECODE_TIMEOUT_MS = 1500;
      const IMAGE_DOWNSCALE_QUALITY = 0.88;
      async function maybeDownscaleImageDataUrl(file, dataUrl, item) {
        if (!dataUrl || typeof Image !== "function" || typeof document === "undefined") return dataUrl;
        if (typeof document.createElement !== "function") return dataUrl;
        if (Number(file?.size || 0) < MIN_DOWNSCALE_BYTES) return dataUrl;
        const mime = String(file?.type || "").toLowerCase();
        const name = String(file?.name || "");
        const isScalable = /^image\/(jpeg|jpg|png|webp)$/.test(mime)
          || /\.(jpe?g|png|webp)$/i.test(name);
        if (!isScalable) return dataUrl;
        try {
          const img = await new Promise((resolve, reject) => {
            const el = new Image();
            let settled = false;
            const timer = typeof setTimeout === "function" ? setTimeout(() => { if (!settled) { settled = true; reject(new Error("decode_timeout")); } }, IMAGE_DECODE_TIMEOUT_MS) : null;
            el.onload = () => { if (!settled) { settled = true; if (timer && typeof clearTimeout === "function") clearTimeout(timer); resolve(el); } };
            el.onerror = () => { if (!settled) { settled = true; if (timer && typeof clearTimeout === "function") clearTimeout(timer); reject(new Error("decode_failed")); } };
            el.src = dataUrl;
          });
          if (!item.cancelUpload) return "";
          const w = Number(img.naturalWidth || img.width || 0);
          const h = Number(img.naturalHeight || img.height || 0);
          const maxEdge = Math.max(w, h);
          if (!w || !h || maxEdge <= MAX_IMAGE_EDGE_PX) return dataUrl;
          const scale = MAX_IMAGE_EDGE_PX / maxEdge;
          const targetW = Math.max(1, Math.round(w * scale));
          const targetH = Math.max(1, Math.round(h * scale));
          const canvas = document.createElement("canvas");
          canvas.width = targetW;
          canvas.height = targetH;
          const ctx = canvas.getContext && canvas.getContext("2d");
          if (!ctx) return dataUrl;
          ctx.drawImage(img, 0, 0, targetW, targetH);
          const outType = mime === "image/png" ? "image/png" : "image/jpeg";
          const scaledUrl = outType === "image/jpeg"
            ? canvas.toDataURL(outType, IMAGE_DOWNSCALE_QUALITY)
            : canvas.toDataURL(outType);
          return scaledUrl && scaledUrl.startsWith("data:image/") && scaledUrl.length < dataUrl.length ? scaledUrl : dataUrl;
        } catch (_) {
          return dataUrl;
        }
      }
      const slotsLeft = Math.max(0, MAX_FILES - owner.attachments.length);
      if (slotsLeft === 0) {
        notifyUpload("Max " + MAX_FILES + " attachments reached");
        return 0;
      }
      const hitCap = files.length > slotsLeft;
      const batch = files.slice(0, slotsLeft);
      let remaining = batch.length;
      let photoError = "";
      owner.attachmentUploads++;
      const progress = owner.attachmentUploadProgress ??= { completed: 0, total: 0 };
      progress.total += batch.length;
      const active = owner.activeAttachmentWorkers ??= new Set();
      if (batch.length > 1) notifyUpload("Uploading " + batch.length + " files\u2026");
      const isImage = file => file.type?.startsWith("image/")
        || /\.(avif|bmp|gif|heic|heif|jpe?g|png|svg|webp)$/i.test(file.name);
      // Reserve the slots before the first await. Concurrent picks retain selection
      // order and removing a preview while it uploads cannot bring it back later.
      const pending = batch.map(file => {
        let previewUrl = "";
        if (isImage(file) && file.size <= MAX_UPLOAD_BYTES) {
          try { previewUrl = URL.createObjectURL(file); } catch { /* text chip until staged */ }
        }
        return { name: file.name, size: file.size, type: file.type, previewUrl, pending: true };
      });
      owner.attachments.push(...pending);
      function paintDraft() {
        if (!visible()) return;
        if (typeof renderAttachments === "function") renderAttachments();
        else window.__fwSyncComposerButtons?.();
      }
      function discard(item) {
        const at = owner.attachments.indexOf(item);
        if (at < 0) return;
        owner.attachments.splice(at, 1);
        if (item.previewUrl) {
          URL.revokeObjectURL(item.previewUrl);
          delete item.previewUrl;
        }
      }
      async function processOne(file, item, signal) {
        const image = isImage(file);
        const textLike = !image && isTextLikeFile(file) && file.size <= 512 * 1024;
        const binaryUploadable = !textLike && file.size > 0 && file.size <= MAX_UPLOAD_BYTES;
        let content = "";
        let dataUrl = "";
        let truncated = false;
        if (textLike) {
          try {
            const raw = await file.text();
            truncated = raw.length > 4000;
            content = raw.slice(0, 4000);
          } catch (_) {
            content = "";
          }
        } else if (binaryUploadable) {
          try {
            dataUrl = await new Promise((resolve) => {
              const reader = new FileReader();
              reader.onload = () => resolve(String(reader.result || ""));
              reader.onerror = () => resolve("");
              reader.onabort = () => resolve("");
              signal?.addEventListener("abort", () => reader.abort?.(), { once: true });
              reader.readAsDataURL(file);
            });
          } catch (_) {
            dataUrl = "";
          }
          if (!item.cancelUpload) return;
          if (image && dataUrl) {
            dataUrl = await maybeDownscaleImageDataUrl(file, dataUrl, item);
          }
          if (!item.cancelUpload) return;
        }
        let uploadId = "";
        let rejected = false;
        let uploadsOff = false;
        let uploadError = "";
        if (dataUrl) {
          const isT3Draft = Boolean(window.__fwCurrentT3?.());
          try {
            const V1_ROUTES = window.V1_ROUTES || (await import("/assets/generated/v1-routes.js")).V1_ROUTES;
            const sendUpload = typeof window.fwPrivateFetch === "function" ? window.fwPrivateFetch : fetch;
            const up = await sendUpload(V1_ROUTES.postAttachments, {
              method: "POST",
              signal,
              credentials: "same-origin",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ data_url: dataUrl, name: file.name }),
            });
            if (!item.cancelUpload) return;
            if (up.ok) {
              const ub = await up.json();
              if (ub && typeof ub.upload_id === "string") uploadId = ub.upload_id;
            } else if (up.status === 401) {
              window.__fwCheckAuthGate?.();
              uploadError = "Sign in or reconnect, then retry attaching " + file.name + ".";
            } else if (up.status === 503) {
              uploadsOff = true;
              if (isT3Draft) uploadError = "Upload service unavailable for " + file.name + ". Retry attaching it.";
            } else if (up.status >= 500) {
              uploadError = "Upload failed (HTTP " + up.status + ") for " + file.name + ". Retry attaching it.";
            } else {
              rejected = [400, 413, 415, 422].includes(up.status);
            }
          } catch (_) {
            if (isT3Draft) uploadError = "Could not upload " + file.name + ". Check your connection and retry.";
          }
          if (uploadId) dataUrl = "";
        }
        if (uploadError) return { error: uploadError };
        if (image && uploadsOff && dataUrl.length > MAX_INLINE_IMAGE_DATA_URL_CHARS) {
          return { error: "Photo uploads are not set up on this daemon. Configure an uploads folder, then attach " + file.name + " again." };
        }
        if (image && ((!dataUrl && !uploadId) || rejected)) {
          return {
            error: file.size > MAX_UPLOAD_BYTES
              ? "Images must be 12 MB or smaller"
              : "Could not attach " + file.name + ". Try a PNG, JPEG, WebP or GIF.",
          };
        }
        return {
          item: {
            name: file.name,
            type: file.type || "application/octet-stream",
            size: file.size || 0,
            content,
            data_url: dataUrl,
            upload_id: uploadId,
            truncated,
            binary: !textLike && !dataUrl && !uploadId,
          },
        };
      }
      async function run(item, idx) {
        const controller = typeof AbortController === "function" ? new AbortController() : null;
        let wake;
        const cancelled = new Promise(resolve => { wake = resolve; });
        // Settle the draft synchronously. A reader or fetch may ignore abort indefinitely.
        function settle() {
          delete item.cancelUpload;
          remaining--;
          if (remaining) return;
          owner.attachmentUploads--;
          if (!owner.attachmentUploads) owner.attachmentUploadProgress = null;
        }
        function cancelUpload() {
          progress.total--;
          settle();
          wake();
          controller?.abort();
          // Release can also be called directly, before or after detaching the chip.
          if (owner.attachments.includes(item)) {
            owner.attachments = owner.attachments.filter(other => other !== item);
            paintDraft();
          } else if (visible()) window.__fwSyncComposerButtons?.();
        }
        Object.defineProperty(item, "cancelUpload", { configurable: true, value: cancelUpload });
        // Overlapping picks share the draft's three slots. Queued items can cancel too.
        while (item.cancelUpload && active.size >= UPLOAD_CONCURRENCY) {
          await Promise.race([...active, cancelled]);
        }
        if (!item.cancelUpload) return;
        const work = Promise.race([processOne(batch[idx], item, controller?.signal), cancelled]);
        active.add(work);
        try {
          const res = await work;
          if (!item.cancelUpload || !owner.attachments.includes(item)) return;
          if (res.error) {
            photoError = res.error;
          } else {
            Object.assign(item, res.item);
            delete item.pending;
          }
          progress.completed++;
          if (progress.completed < progress.total) {
            notifyUpload("Uploaded " + progress.completed + "/" + progress.total + " files\u2026");
          }
        } finally {
          active.delete(work);
          if (item.cancelUpload) {
            settle();
            if (item.pending) discard(item);
            if (item.pending || !remaining) paintDraft();
            else if (visible()) window.__fwSyncComposerButtons?.();
          }
        }
      }
      const workers = pending.map(run);
      paintDraft();
      await Promise.all(workers);
      const added = pending.filter(item => !item.pending && owner.attachments.includes(item)).length;
      if (photoError) notifyUpload(photoError);
      else if (hitCap) notifyUpload("Max " + MAX_FILES + " attachments reached");
      else if (added > 0) notifyUpload("Attached " + added + (added === 1 ? " file" : " files"));
      return added;
    }
    window.fwAttachFiles = ingestAttachedFiles;

    // Composer Ask Clarifying Questions toggle
    $("composerClarifyToggle").addEventListener("click", () => {
      setAskClarify(!getAskClarify());
    });
    if ($("newAdvClarifyToggle")) {
      $("newAdvClarifyToggle").addEventListener("click", () => {
        setAskClarify(!getAskClarify());
      });
    }

    // New to AI Quotas Advanced collapse toggle
    if ($("newAdvancedQuotasToggle") && $("maximizeUsageCard")) {
      $("newAdvancedQuotasToggle").addEventListener("click", () => {
        const card = $("maximizeUsageCard");
        const isCollapsed = card.classList.toggle("is-collapsed-in-new");
        $("newAdvancedQuotasToggle").setAttribute("aria-expanded", String(!isCollapsed));
      });
    }

    // Cascaded Computer -> Provider -> Model -> Effort selectors
    if ($("composerFamily")) {
      $("composerFamily").addEventListener("change", (e) => {
        const nextProv = normalizeComposerProvider(e.target.value);
        const list = getModelsForProvider(nextProv);
        syncComposerModelCascade(nextProv, list[0]);
      });
    }
    if ($("composerModel")) {
      $("composerModel").addEventListener("change", (e) => {
        const val = e.target.value;
        const famEl = $("composerFamily");
        if (state && state.composer) {
          state.composer.provider = famEl ? famEl.value : "Auto";
          state.composer.model = val;
        }
        populateComposerEfforts(famEl ? famEl.value : "Auto", val);
        syncOrbitPrompterFromOverview();
        saveLivePrefs();
      });
    }
    if ($("composerEffort")) {
      $("composerEffort").addEventListener("change", (e) => {
        if (state && state.composer) {
          state.composer.effort = normalizeComposerEffort(e.target.value);
        }
        window.fwThreadMainModel?.saveEffort?.(e.target.value);
        syncOrbitPrompterFromOverview();
        saveLivePrefs();
      });
    }
    if ($("composerEnv")) {
      $("composerEnv").addEventListener("change", (e) => {
        setComposerComputer(e.target.value);
      });
    }

    // (7) Orbit Prompt Composer bi-directional sync & shared submit handler
    if ($("orbitFamily")) {
      $("orbitFamily").addEventListener("change", (e) => {
        const nextProv = normalizeComposerProvider(e.target.value);
        const list = getModelsForProvider(nextProv);
        syncComposerModelCascade(nextProv, list[0]);
      });
    }
    if ($("orbitModel")) {
      $("orbitModel").addEventListener("change", (e) => {
        const val = e.target.value;
        const famEl = $("composerFamily");
        const modEl = $("composerModel");
        if (modEl) modEl.value = val;
        if (state && state.composer) {
          state.composer.provider = famEl ? famEl.value : "Auto";
          state.composer.model = val;
        }
        populateComposerEfforts(famEl ? famEl.value : "Auto", val);
        syncOrbitPrompterFromOverview();
        saveLivePrefs();
      });
    }
    if ($("orbitEffort")) {
      $("orbitEffort").addEventListener("change", (e) => {
        const norm = normalizeComposerEffort(e.target.value);
        if ($("composerEffort")) $("composerEffort").value = norm;
        if (state && state.composer) state.composer.effort = norm;
        window.fwThreadMainModel?.saveEffort?.(norm);
        syncOrbitPrompterFromOverview();
        saveLivePrefs();
      });
    }
    if ($("orbitEnv")) {
      $("orbitEnv").addEventListener("change", (e) => {
        setComposerComputer(e.target.value);
      });
    }
    if ($("orbitPromptSendBtn")) {
      $("orbitPromptSendBtn").addEventListener("click", () => {
        const val = $("orbitPromptInput") ? $("orbitPromptInput").value : "";
        submitComposer(val);
      });
    }
    if ($("orbitPromptInput")) {
      $("orbitPromptInput").addEventListener("keydown", (e) => {
        if (e.isComposing || e.keyCode === 229 || e.defaultPrevented) return;
        if (e.key === "Enter" && !e.shiftKey) {
          e.preventDefault();
          submitComposer($("orbitPromptInput").value);
        }
      });
    }
    if ($("orbitPromptReceiptClose")) {
      $("orbitPromptReceiptClose").addEventListener("click", () => {
        $("orbitPromptReceipt").classList.remove("is-open");
      });
    }

    // Complex Mode: optional "Create technical spec first" toggle persisted in local preferences.
    (function initComplexTechSpecFirst() {
      const STORAGE_KEY = "fw_complex_tech_spec_first_v1";
      const PREFIX =
        "[Complex Mode — Create technical spec first] Before implementing any code changes, " +
        "first draft a concise technical specification covering scope, interfaces, edge cases, " +
        "and verification plan.\n\n";
      const getPreference = () => {
        try { return localStorage.getItem(STORAGE_KEY) === "1"; } catch (_) { return false; }
      };
      const syncUi = (enabled) => {
        const box = $("composerTechSpecToggle");
        const wrap = $("composerTechSpecWrap");
        if (box) {
          box.checked = Boolean(enabled);
          box.setAttribute("aria-checked", String(Boolean(enabled)));
        }
        if (wrap) wrap.classList.toggle("is-on", Boolean(enabled));
      };
      const setPreference = (enabled) => {
        const val = Boolean(enabled);
        try { localStorage.setItem(STORAGE_KEY, val ? "1" : "0"); } catch (_) {}
        syncUi(val);
        return val;
      };
      const isEnabled = (mode) => {
        const currentMode = typeof mode === "string" ? mode : (document.documentElement.getAttribute("data-mode") || "default").trim();
        return currentMode === "complex" && getPreference();
      };
      const applyPrefix = (promptText, mode) => {
        const text = String(promptText ?? "");
        if (!text.trim() || !isEnabled(mode)) return text;
        return text.startsWith(PREFIX) ? text : PREFIX + text;
      };
      const box = $("composerTechSpecToggle");
      syncUi(getPreference());
      if (box) {
        box.addEventListener("change", () => setPreference(box.checked));
      }
      window.fwComplexTechSpecFirst = Object.freeze({
        STORAGE_KEY,
        PREFIX,
        getPreference,
        setPreference,
        isEnabled,
        applyPrefix,
      });
    })();

    // Pro Composer Auto-Delegate quick-switch popover (viewport-clamped on open & resize)
    const delBtn = $("composerDelegatePill");
    const delMenu = $("composerDelegateMenu");
