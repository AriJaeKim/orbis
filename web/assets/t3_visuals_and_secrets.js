(() => {
  "use strict";

  // 1. Delegated interaction handlers for sandboxed visual source toggles and clickable thread chips
  document.addEventListener("click", (ev) => {
    const toggleBtn = ev.target && ev.target.closest ? ev.target.closest(".fw-visual-toggle-btn") : null;
    if (toggleBtn) {
      const card = toggleBtn.closest(".fw-visual-card");
      if (!card) return;
      const iframe = card.querySelector(".fw-visual-iframe");
      const source = card.querySelector(".fw-visual-source");
      if (!iframe || !source) return;
      const showingSource = !source.hidden;
      source.hidden = showingSource;
      iframe.hidden = !showingSource || !iframe.hasAttribute("srcdoc");
      toggleBtn.setAttribute("aria-pressed", String(!showingSource));
      toggleBtn.textContent = showingSource ? "View source" : "Show preview";
      return;
    }

    const threadChip = ev.target && ev.target.closest ? ev.target.closest(".fw-md-thread-chip[data-fw-thread-id]") : null;
    if (threadChip) {
      const tid = String(threadChip.getAttribute("data-fw-thread-id") || "").trim();
      if (!tid) return;
      if (typeof window.__fwIsValidThreadLinkId === "function" && !window.__fwIsValidThreadLinkId(tid)) return;
      ev.preventDefault();
      if (typeof window.__fwLoadChatThread === "function") {
        window.__fwLoadChatThread(tid);
      }
    }
  });

  // 2. Secure request_secret modal + piggybacked pending secrets poller
  const MIN_POLL_GAP_MS = 1800;
  const IDLE_POLL_GAP_MS = 60000;
  let pollInFlight = false;
  let forcedPollWaiting = false;
  let lastPollAtMs = 0;
  let activeRequest = null;
  let opener = null;
  let submitting = false;
  let modalRefs = null;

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
    revealBtn.setAttribute("aria-label", "Toggle visibility");
    revealBtn.addEventListener("click", () => {
      const nextVisible = input.type === "password";
      input.type = nextVisible ? "text" : "password";
      revealBtn.textContent = nextVisible ? "Hide" : "Show";
    });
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
      if (busy && (document.activeElement === cancelBtn || document.activeElement === submitBtn)) {
        input.focus();
      }
      submitting = submitBtn.disabled = cancelBtn.disabled = busy;
    }

    function clearAndClose() {
      input.value = "";
      input.type = "password";
      revealBtn.textContent = "Show";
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
      setSubmitting(true);
      input.value = "";
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const response = await fetch(V1_ROUTES.postSecretsIdCancel.replace("{id}", encodeURIComponent(reqId)), {
          method: "POST",
          credentials: "same-origin",
          cache: "no-store",
          headers: { "Content-Type": "application/json" },
          body: "{}"
        });
        const receipt = await response.json();
        const code = receipt?.error?.code;
        const closed = (response.status === 404 && code === "secret_request_not_found") ||
          (response.status === 409 && code === "secret_request_not_pending");
        if (!closed && (!response.ok || receipt?.ok !== true)) throw Error();
        clearAndClose();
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
      if (ev.key === "Escape") {
        ev.preventDefault();
        handleCancel();
        return;
      }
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
      if (!secretVal) {
        errEl.textContent = "Please enter a value or click Cancel.";
        input.focus();
        return;
      }
      const reqId = activeRequest.request_id;
      setSubmitting(true);
      errEl.textContent = "";
      input.value = "";
      input.type = "password";
      revealBtn.textContent = "Show";
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const resp = await fetch(V1_ROUTES.postSecretsIdSubmit.replace("{id}", encodeURIComponent(reqId)), {
          method: "POST",
          credentials: "same-origin",
          cache: "no-store",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ value: secretVal })
        });
        if (!resp || !resp.ok) {
          errEl.textContent = "Could not deliver secret (HTTP " + (resp ? resp.status : "error") + ").";
          setSubmitting(false);
          input.focus();
          return;
        }
        clearAndClose();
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
    refs.errEl.textContent = "";
    refs.backdrop.classList.add("is-open");
    refs.input.focus();
  }

  async function readPendingSecrets() {
    const requestAtStart = activeRequest;
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const resp = await fetch(V1_ROUTES.getSecretsPending, {
        cache: "no-store",
        credentials: "same-origin"
      }).catch(() => null);
      if (!resp || !resp.ok) return;
      const data = await resp.json().catch(() => null);
      // A successful POST may have closed this prompt while the GET was in flight.
      if (activeRequest !== requestAtStart) return;
      if (data?.ok === false || !Array.isArray(data?.pending) || data.pending.some(p => !p?.request_id)) return;
      const pending = data.pending;
      if (activeRequest) {
        const stillThere = pending.some((p) => p && p.request_id === activeRequest.request_id);
        if (!stillThere && !submitting && modalRefs) {
          modalRefs.clearAndClose();
        }
      }
      if (!activeRequest && pending.length > 0 && pending[0] && pending[0].request_id) {
        showSecretPrompt(pending[0]);
      }
    } catch (_) {}
  }

  // `force` means the event stream reported a change. It skips the poll gap, and waits
  // for a read in flight or a hidden page instead of being dropped.
  async function pollPendingSecrets({ force = false } = {}) {
    if (window.fwDemoActive?.() || window.FW_DEMO) return;
    if (document.hidden || pollInFlight) {
      forcedPollWaiting ||= force;
      return;
    }
    // The event stream forces a read when open requests change; this is the fallback.
    const gap = window.fwBusy?.() === false ? IDLE_POLL_GAP_MS : MIN_POLL_GAP_MS;
    if (!force && Date.now() - lastPollAtMs < gap) return;
    pollInFlight = true;
    do {
      forcedPollWaiting = false;
      lastPollAtMs = Date.now();
      await readPendingSecrets();
    } while (forcedPollWaiting && !document.hidden);
    pollInFlight = false;
  }

  document.addEventListener("visibilitychange", () => {
    if (forcedPollWaiting && !document.hidden) pollPendingSecrets({ force: true });
  });

  window.__fwPollPendingSecrets = pollPendingSecrets;
})();
