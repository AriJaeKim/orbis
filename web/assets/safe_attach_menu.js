(function () {
  "use strict";
  let activeTarget = "overview";

  function captureDraft() {
    return { thread: window.__fwActiveChatThreadId, draft: window.__fwAttachmentDraft?.() };
  }

  function isCurrent(origin) {
    return origin && origin.thread === window.__fwActiveChatThreadId
      && origin.draft === window.__fwAttachmentDraft?.();
  }

  function checkDraft(origin) {
    if (isCurrent(origin)) return true;
    window.showToast?.("Draft changed. Nothing added. Return to the original thread and try again.");
    return false;
  }

  async function handlePickedFiles(files, origin) {
    if (!files.length || !checkDraft(origin)) return;
    try {
      await window.fwAttachFiles(files);
    } catch (_) {
      if (typeof window.showToast === "function") {
        window.showToast("Could not read selected file — try Paste from Clipboard");
      }
    }
  }

  for (const composer of document.querySelectorAll("#promptComposer, .orch-compose-card")) {
    composer.addEventListener("dragover", (ev) => {
      if (ev.dataTransfer?.types.includes("Files")) ev.preventDefault();
    });
    for (const event of ["drop", "paste"]) {
      composer.addEventListener(event, (ev) => {
        const files = (ev.dataTransfer || ev.clipboardData)?.files;
        if (!files?.length) return;
        ev.preventDefault();
        handlePickedFiles(files, captureDraft());
      });
    }
  }

  // Mount file inputs on document.body (never inside <dialog> or backdrop-filter popover)
  const imgInput = document.createElement("input");
  imgInput.id = "fwSafeImageInput";
  imgInput.type = "file";
  imgInput.accept = "image/*";
  imgInput.multiple = true;
  imgInput.tabIndex = -1;
  imgInput.style.cssText = "position:fixed;left:-9999px;top:0;width:1px;height:1px;opacity:0;pointer-events:none;";
  document.body.appendChild(imgInput);

  const fileInput = document.createElement("input");
  fileInput.id = "fwSafeFileInput";
  fileInput.type = "file";
  fileInput.multiple = true;
  fileInput.tabIndex = -1;
  fileInput.style.cssText = "position:fixed;left:-9999px;top:0;width:1px;height:1px;opacity:0;pointer-events:none;";
  document.body.appendChild(fileInput);

  [imgInput, fileInput].forEach(bindPicker);
  function bindPicker(inp) {
    inp.addEventListener("cancel", () => { inp.pendingDraft = null; });
    inp.addEventListener("change", (ev) => {
      closePopover();
      const origin = inp.pendingDraft;
      inp.pendingDraft = null;
      const files = Array.from(ev.target.files || []);
      try { ev.target.value = ""; } catch (_) {}
      handlePickedFiles(files, origin);
    });
  }

  function safeTriggerPicker(id) {
    closePopover();
    let inp = document.getElementById(id);
    // A WebView may still deliver the previous chooser's change event.
    if (inp.pendingDraft && !isCurrent(inp.pendingDraft)) {
      inp.pendingDraft = null;
      const next = inp.cloneNode(false);
      bindPicker(next);
      inp.replaceWith(next);
      inp = next;
    }
    inp.pendingDraft = captureDraft();
    try {
      inp.value = "";
      inp.click();
    } catch (_) {
      inp.pendingDraft = null;
      if (typeof window.showToast === "function") {
        window.showToast("File picker blocked in this WebView — use Paste from Clipboard or install the updated APK");
      }
    }
  }

  const pop = document.createElement("div");
  pop.id = "fwSafeAttachPopover";
  pop.className = "fw-attach-popover";
  pop.hidden = true;
  pop.setAttribute("role", "menu");
  pop.innerHTML =
    '<button type="button" class="fw-attach-opt" id="fwAttachPhotosBtn" role="menuitem">' +
      '<svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden="true">' +
        '<rect x="2.2" y="3.2" width="13.6" height="11.6" rx="2.4" stroke="currentColor" stroke-width="1.45"/>' +
        '<circle cx="6.4" cy="7.1" r="1.35" stroke="currentColor" stroke-width="1.35"/>' +
        '<path d="M3.2 13l3.6-3.4 2.6 2.4 2.2-2.1 3.2 3.1" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>' +
      '</svg>' +
      '<span>Photos</span>' +
    '</button>' +
    '<button type="button" class="fw-attach-opt" id="fwAttachFilesBtn" role="menuitem">' +
      '<svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden="true">' +
        '<path d="M12.8 6.4 7.7 11.5a2 2 0 1 1-2.8-2.8l5.8-5.8a3.2 3.2 0 0 1 4.5 4.5l-6 6a4.4 4.4 0 0 1-6.2-6.2l5.4-5.4" ' +
        'stroke="currentColor" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round"/>' +
      '</svg>' +
      '<span>Files</span>' +
    '</button>' +
    '<button type="button" class="fw-attach-opt" id="fwAttachPasteBtn" role="menuitem">' +
      '<svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden="true">' +
        '<rect x="5" y="3.5" width="9.5" height="12" rx="2" stroke="currentColor" stroke-width="1.45"/>' +
        '<path d="M7.5 3.5V2.6a1 1 0 0 1 1-1h2.5a1 1 0 0 1 1 1v.9M7.5 8h4.5M7.5 11h3.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/>' +
      '</svg>' +
      '<span>Paste from Clipboard</span>' +
    '</button>';
  document.body.appendChild(pop);

  function closePopover() {
    pop.hidden = true;
  }

  pop.querySelector("#fwAttachPhotosBtn").addEventListener("click", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    safeTriggerPicker(imgInput.id);
  });
  pop.querySelector("#fwAttachFilesBtn").addEventListener("click", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    safeTriggerPicker(fileInput.id);
  });

  function openPopoverNear(btn) {
    try {
      const dlg = btn.closest("dialog[open]");
      const host = dlg || document.body;
      if (pop.parentElement !== host) host.appendChild(pop);
      activeTarget = btn.id === "orchAttachBtn" ? "orch" : "overview";
      pop.hidden = false;
      const r = btn.getBoundingClientRect();
      const popH = pop.offsetHeight || 138;
      const popW = pop.offsetWidth || 220;
      const left = Math.max(10, Math.min(window.innerWidth - popW - 10, r.left));
      const spaceAbove = r.top - 72;
      const spaceBelow = window.innerHeight - r.bottom - 88;
      const top = (spaceAbove < popH + 10 && spaceBelow >= spaceAbove)
        ? Math.min(window.innerHeight - popH - 10, r.bottom + 8)
        : Math.max(10, r.top - popH - 10);
      pop.style.left = left + "px";
      pop.style.top = top + "px";
    } catch (_) {
      closePopover();
    }
  }

  pop.querySelector("#fwAttachPasteBtn").addEventListener("click", async (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    closePopover();
    const ta = document.getElementById(activeTarget === "orch" ? "orchDraft" : "composerTextarea");
    if (!ta) return;
    const origin = captureDraft();
    try {
      if (navigator.clipboard?.read) {
        const items = await navigator.clipboard.read().catch(() => []);
        if (!checkDraft(origin)) return;
        const images = [];
        for (const item of items) {
          const type = item.types.find((mime) => mime.startsWith("image/"));
          if (!type) continue;
          const blob = await item.getType(type);
          if (!checkDraft(origin)) return;
          images.push(new File([blob], "clipboard-" + (images.length + 1) + "." + type.split("/")[1], { type }));
        }
        if (images.length) return handlePickedFiles(images, origin);
      }
      if (navigator.clipboard && navigator.clipboard.readText) {
        const txt = await navigator.clipboard.readText();
        if (!checkDraft(origin)) return;
        if (txt) {
          const cur = ta.value || "";
          ta.value = cur ? (cur + (cur.endsWith("\n") ? "" : "\n") + txt) : txt;
          ta.dispatchEvent(new Event("input", { bubbles: true }));
          ta.focus();
          if (typeof window.showToast === "function") window.showToast("Pasted from clipboard");
          return;
        }
      }
      if (typeof window.showToast === "function") window.showToast("Clipboard is empty or blocked by browser");
    } catch (_) {
      if (!checkDraft(origin)) return;
      if (typeof window.showToast === "function") window.showToast("Tap and hold in the text box to paste");
    }
  });

  document.addEventListener("click", (ev) => {
    const btn = ev.target && ev.target.closest ? ev.target.closest("#orchAttachBtn, #composerAttachBtn") : null;
    if (btn) {
      ev.preventDefault();
      ev.stopImmediatePropagation();
      if (!pop.hidden) closePopover();
      else openPopoverNear(btn);
      return;
    }
    if (!pop.hidden && !pop.contains(ev.target)) {
      closePopover();
    }
  }, true);
})();
