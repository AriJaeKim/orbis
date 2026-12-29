(() => {
  "use strict";

  // 1. Delegated interaction handlers for sandboxed visual source toggles and clickable thread chips
  document.addEventListener("click", (ev) => {
    const toggleBtn = ev.target?.closest?.(".fw-visual-toggle-btn");
    if (toggleBtn) {
      const card = toggleBtn.closest(".fw-visual-card");
      const iframe = card?.querySelector(".fw-visual-iframe");
      const source = card?.querySelector(".fw-visual-source");
      if (!iframe || !source) return;
      const showingSource = !source.hidden;
      source.hidden = showingSource;
      iframe.hidden = !showingSource || !iframe.hasAttribute("srcdoc");
      toggleBtn.setAttribute("aria-pressed", String(!showingSource));
      toggleBtn.textContent = showingSource ? "View source" : "Show preview";
      return;
    }
    const threadChip = ev.target?.closest?.(".fw-md-thread-chip[data-fw-thread-id]");
    if (threadChip) {
      const tid = String(threadChip.getAttribute("data-fw-thread-id") || "").trim();
      if (!tid || (typeof window.__fwIsValidThreadLinkId === "function" && !window.__fwIsValidThreadLinkId(tid))) return;
      ev.preventDefault();
      if (typeof window.__fwLoadChatThread === "function") window.__fwLoadChatThread(tid);
    }
  });

  // 2. Secure request_secret modal + coalesced pending secrets poller
  const MIN_POLL_GAP_MS = 1800;
  const IDLE_POLL_GAP_MS = 60000;
  const OWNER_TIMEOUT_MS = 25000;
  let pollInFlight = false, inFlightPoll = null, forcedPollWaiting = false;
  let lastPollAtMs = 0, pollEpoch = 0, activeRequest = null, opener = null, submitting = false, modalRefs = null;
  const pendingById = new Map();

  function ownerFetchInit(method, body) {
    const init = { method, credentials: "same-origin", cache: "no-store", redirect: "error" };
    if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
      init.signal = AbortSignal.timeout(OWNER_TIMEOUT_MS);
    }
    if (method === "POST") {
      init.headers = { "Content-Type": "application/json" };
      init.body = body;
    }
    return init;
  }

  function mapSecretError(status, code, fallback) {
    if (status === 401 || code === "owner_session_required" || code === "owner_session_ended")
      return "Owner sign-in required. Sign in with your browser session.";
    if (status === 403 && code === "owner_enrollment_required")
      return "Confirm ownership on this computer to answer T3 requests.";
    if (status === 403 && code === "untrusted_connection")
      return "Direct loopback or HTTPS connection required for owner actions.";
    if (status === 503 && code === "replies_stopped")
      return "Replies paused by Emergency Stop. Clear ESTOP to resume.";
    return fallback;
  }

  function ensureSecretModal() {
    if (modalRefs) return modalRefs;
    const backdrop = document.createElement("div");
    backdrop.id = "fwSecretPromptBackdrop";
    backdrop.className = "fw-secret-backdrop";
    backdrop.setAttribute("role", "dialog");
    backdrop.setAttribute("aria-modal", "true");
    backdrop.setAttribute("aria-labelledby", "fwSecretModalTitle");

    const modal = document.createElement("form");
    modal.className = "fw-secret-modal";
    modal.autocomplete = "off";

    const head = document.createElement("div");
    head.className = "fw-secret-head";
    const title = document.createElement("h3");
    title.id = "fwSecretModalTitle";
    title.className = "fw-secret-title";
    title.textContent = "Secret Required";
    const pill = document.createElement("span");
    pill.className = "fw-secret-pill";
    head.append(title, pill);

    const hint = document.createElement("p");
    hint.className = "fw-secret-hint";
    hint.hidden = true;

    const inputRow = document.createElement("div");
    inputRow.className = "fw-secret-input-row";
    const input = document.createElement("input");
    input.type = "password";
    input.className = "fw-secret-input";
    input.placeholder = "Enter secret value…";
    input.autocomplete = "off";
    input.spellcheck = false;
    input.setAttribute("autocorrect", "off");
    input.setAttribute("autocapitalize", "off");
    input.setAttribute("data-1p-ignore", "true");
    input.setAttribute("data-lpignore", "true");
    input.setAttribute("aria-label", "Secret value");

    const revealBtn = document.createElement("button");
    revealBtn.type = "button";
    revealBtn.className = "fw-secret-btn";
    revealBtn.textContent = "Show";
    revealBtn.setAttribute("aria-label", "Hold to reveal");
    revealBtn.setAttribute("aria-pressed", "false");

    const hideSecret = () => { input.type = "password"; revealBtn.textContent = "Show"; revealBtn.setAttribute("aria-pressed", "false"); };
    const showSecret = () => { if (!activeRequest) return; input.type = "text"; revealBtn.textContent = "Hide"; revealBtn.setAttribute("aria-pressed", "true"); };
    const wipeInput = () => { input.value = ""; hideSecret(); };

    for (const evt of ["pointerdown", "mousedown"]) revealBtn.addEventListener(evt, showSecret);
    for (const evt of ["pointerup", "pointerleave", "pointercancel", "mouseup", "blur"]) revealBtn.addEventListener(evt, hideSecret);
    revealBtn.addEventListener("keydown", (ev) => { if (ev.key === " " || ev.key === "Enter") showSecret(); });
    revealBtn.addEventListener("keyup", (ev) => { if (ev.key === " " || ev.key === "Enter") hideSecret(); });
    input.addEventListener("blur", (ev) => { if (activeRequest && ev.relatedTarget && !modal.contains(ev.relatedTarget)) wipeInput(); });
    window.addEventListener("blur", () => { if (activeRequest) wipeInput(); });
    document.addEventListener("visibilitychange", () => { if (document.hidden && activeRequest) wipeInput(); });
    inputRow.append(input, revealBtn);

    const note = document.createElement("p");
    note.className = "fw-secret-note";
    note.textContent = "Delivered securely to the local daemon. Never logged or saved to chat history.";

    const errEl = document.createElement("p");
    errEl.className = "fw-secret-err";
    errEl.setAttribute("role", "alert");

    const actions = document.createElement("div");
    actions.className = "fw-secret-actions";
    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.className = "fw-secret-btn";
    cancelBtn.textContent = "Cancel";
    const submitBtn = document.createElement("button");
    submitBtn.type = "submit";
    submitBtn.className = "fw-secret-btn is-primary";
    submitBtn.textContent = "Submit";
    actions.append(cancelBtn, submitBtn);

    modal.append(head, hint, inputRow, note, errEl, actions);
    backdrop.appendChild(modal);
    document.body.appendChild(backdrop);

    function setSubmitting(busy) {
      if (busy && (document.activeElement === cancelBtn || document.activeElement === submitBtn)) input.focus();
      submitting = submitBtn.disabled = cancelBtn.disabled = busy;
    }

    function clearAndClose() {
      wipeInput();
      errEl.textContent = "";
      setSubmitting(false);
      activeRequest = null;
      backdrop.classList.remove("is-open");
      if (opener?.isConnected) opener.focus?.();
      opener = null;
    }

    async function handleCancel() {
      if (!activeRequest || submitting) return;
      const reqId = activeRequest.request_id;
      wipeInput();
      setSubmitting(true);
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const response = await fetch(
          V1_ROUTES.postSecretsIdCancel.replace("{id}", encodeURIComponent(reqId)),
          ownerFetchInit("POST", "{}"),
        );
        const receipt = await response.json().catch(() => null);
        const code = receipt?.error?.code;
        const closed = (response.status === 404 && code === "secret_request_not_found") ||
          (response.status === 409 && code === "secret_request_not_pending");
        if (!closed && (!response.ok || receipt?.ok !== true)) {
          errEl.textContent = mapSecretError(response.status, code, "Cancellation unconfirmed. Retry Cancel.");
          setSubmitting(false);
          return;
        }
        pollEpoch++;
        pendingById.delete(reqId);
        clearAndClose();
        notifyPendingSecrets();
      } catch (_) {
        errEl.textContent = "Cancellation unconfirmed. Retry Cancel.";
        setSubmitting(false);
      }
    }

    cancelBtn.addEventListener("click", handleCancel);
    // Handle the top prompt before the script preview's document capture listener.
    window.addEventListener("keydown", (ev) => {
      if (!activeRequest || (ev.key !== "Tab" && ev.key !== "Escape") || window.__fwLayerOccluded?.(backdrop)) return;
      ev.stopImmediatePropagation();
      if (ev.defaultPrevented || ev.isComposing) return;
      if (ev.key === "Escape") { ev.preventDefault(); handleCancel(); return; }
      const controls = [input, revealBtn, cancelBtn, submitBtn].filter(el => !el.disabled);
      const index = controls.indexOf(document.activeElement);
      if (index < 0 || index === (ev.shiftKey ? 0 : controls.length - 1)) {
        ev.preventDefault();
        controls[ev.shiftKey ? controls.length - 1 : 0].focus();
      }
    }, true);

    modal.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (!activeRequest || submitting) return;
      const secretVal = input.value;
      if (!secretVal) { errEl.textContent = "Please enter a value or click Cancel."; input.focus(); return; }
      const reqId = activeRequest.request_id;
      wipeInput();
      setSubmitting(true);
      errEl.textContent = "";
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const resp = await fetch(
          V1_ROUTES.postSecretsIdSubmit.replace("{id}", encodeURIComponent(reqId)),
          ownerFetchInit("POST", JSON.stringify({ value: secretVal })),
        );
        const receipt = await resp.json().catch(() => null);
        const code = receipt?.error?.code;
        if (resp && ((resp.status === 404 && code === "secret_request_not_found") ||
          (resp.status === 409 && code === "secret_request_not_pending"))) {
          pollEpoch++;
          pendingById.delete(reqId);
          clearAndClose();
          notifyPendingSecrets();
          return;
        }
        if (!resp || !resp.ok) {
          errEl.textContent = mapSecretError(resp ? resp.status : 0, code, "Could not deliver secret (HTTP " + (resp ? resp.status : "error") + ").");
          setSubmitting(false);
          input.focus();
          return;
        }
        pollEpoch++;
        pendingById.delete(reqId);
        clearAndClose();
        notifyPendingSecrets();
      } catch (_) {
        errEl.textContent = "Network error submitting secret.";
        setSubmitting(false);
      }
    });

    modalRefs = { backdrop, title, pill, hint, input, revealBtn, errEl, clearAndClose };
    return modalRefs;
  }

  function showSecretPrompt(req) {
    const refs = ensureSecretModal();
    opener = document.activeElement;
    activeRequest = req;
    refs.title.textContent = String(req.label || "Secret Required");
    refs.pill.textContent = req.delivery === "token" ? "One-shot token" : "Private 0600 file";
    const hintText = String(req.hint || "").trim();
    refs.hint.textContent = hintText;
    refs.hint.hidden = !hintText;
    refs.input.value = "";
    refs.input.type = "password";
    refs.revealBtn.textContent = "Show";
    refs.revealBtn.setAttribute("aria-pressed", "false");
    refs.errEl.textContent = "";
    refs.backdrop.classList.add("is-open");
    refs.input.focus();
  }

  function notifyPendingSecrets() {
    try {
      window.dispatchEvent?.(new CustomEvent("fw:pending-secrets-changed", {
        detail: { pending: [...pendingById.values()] },
      }));
    } catch (_) {}
  }

  async function readPendingSecrets() {
    const myEpoch = ++pollEpoch;
    const requestAtStart = activeRequest;
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const resp = await fetch(V1_ROUTES.getSecretsPending, ownerFetchInit("GET")).catch(() => null);
      if (myEpoch !== pollEpoch) return;
      if (!resp || !resp.ok) {
        if (resp && (resp.status === 401 || resp.status === 403 || resp.status === 503)) {
          pendingById.clear();
          notifyPendingSecrets();
        }
        return;
      }
      const data = await resp.json().catch(() => null);
      if (myEpoch !== pollEpoch || activeRequest !== requestAtStart) return;
      if (data?.ok === false || !Array.isArray(data?.pending) || data.pending.some(p => !p?.request_id)) return;
      pendingById.clear();
      for (const item of data.pending) pendingById.set(item.request_id, item);
      if (activeRequest && !pendingById.has(activeRequest.request_id) && !submitting && modalRefs) {
        modalRefs.clearAndClose();
      }
      notifyPendingSecrets();
    } catch (_) {}
  }

  // `force` means the event stream reported a change. It skips the poll gap, and waits
  // for a read in flight or a hidden page instead of being dropped.
  async function pollPendingSecrets({ force = false } = {}) {
    if (window.fwDemoActive?.() || window.FW_DEMO) return;
    if (document.hidden) { forcedPollWaiting ||= force; return; }
    if (pollInFlight) { forcedPollWaiting ||= force; return inFlightPoll; }
    const gap = window.fwBusy?.() === false ? IDLE_POLL_GAP_MS : MIN_POLL_GAP_MS;
    if (!force && Date.now() - lastPollAtMs < gap) return;
    pollInFlight = true;
    inFlightPoll = (async () => {
      try {
        do {
          forcedPollWaiting = false;
          lastPollAtMs = Date.now();
          await readPendingSecrets();
        } while (forcedPollWaiting && !document.hidden);
      } finally {
        pollInFlight = false;
        inFlightPoll = null;
      }
    })();
    return inFlightPoll;
  }

  async function openSecretModal(requestId) {
    if (typeof requestId !== "string" || !requestId.trim()) return false;
    const id = requestId.trim();
    if (activeRequest) {
      if (activeRequest.request_id === id && modalRefs) { modalRefs.input.focus(); return true; }
      return false;
    }
    if (!pendingById.has(id)) await pollPendingSecrets({ force: true });
    if (activeRequest || submitting) return false;
    const req = pendingById.get(id);
    if (!req) return false;
    showSecretPrompt(req);
    return true;
  }

  async function cancelSecretPrompt(requestId) {
    if (typeof requestId !== "string" || !requestId.trim()) return { ok: false, message: "Invalid secret request id." };
    const id = requestId.trim();
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const resp = await fetch(
        V1_ROUTES.postSecretsIdCancel.replace("{id}", encodeURIComponent(id)),
        ownerFetchInit("POST", "{}"),
      );
      const receipt = await resp.json().catch(() => null);
      const code = receipt?.error?.code;
      const closed = (resp.status === 404 && code === "secret_request_not_found") ||
        (resp.status === 409 && code === "secret_request_not_pending");
      if (!closed && (!resp.ok || receipt?.ok !== true)) {
        return { ok: false, message: mapSecretError(resp.status, code, "Cancellation unconfirmed. Retry Cancel.") };
      }
      pollEpoch++;
      pendingById.delete(id);
      if (activeRequest?.request_id === id && modalRefs) modalRefs.clearAndClose();
      notifyPendingSecrets();
      return { ok: true };
    } catch (_) {
      return { ok: false, message: "Cancellation unconfirmed. Retry Cancel." };
    }
  }

  document.addEventListener("visibilitychange", () => {
    if (forcedPollWaiting && !document.hidden) pollPendingSecrets({ force: true });
  });

  window.__fwPollPendingSecrets = pollPendingSecrets;
  window.__fwOpenSecretModal = openSecretModal;
  window.__fwGetPendingSecrets = () => [...pendingById.values()];
  window.__fwCancelSecretPrompt = cancelSecretPrompt;
})();
