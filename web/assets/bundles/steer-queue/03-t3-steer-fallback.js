  function isFullAccessT3(chat = window.__fwCurrentT3?.()) {
    return (chat?.tail?.runtime_mode ?? chat?.runtime_mode ?? chat?.snapshot?.runtime_mode) === "full-access";
  }

  let fallbackChat = null;
  const sending = new Set();
  let mounted = false;
  const banner = document.createElement("div");
  banner.className = "fw-sq-t3-fallback";
  banner.dataset.fwT3SteerFallback = "";
  banner.setAttribute("role", "status");
  banner.setAttribute("aria-live", "polite");
  banner.hidden = true;
  const explanation = document.createElement("span");
  explanation.textContent = "Steer is unavailable on full-access T3 threads. Send after the current turn instead?";
  const queueButton = document.createElement("button");
  queueButton.type = "button";
  queueButton.className = "fw-sq-mini fw-sq-primary";
  queueButton.dataset.fwT3SendQueue = "";
  queueButton.textContent = "Send as Queue";
  const dismiss = document.createElement("button");
  dismiss.type = "button";
  dismiss.className = "fw-sq-mini";
  dismiss.dataset.fwT3Dismiss = "";
  dismiss.textContent = "Dismiss";
  banner.append(explanation, queueButton, dismiss);

  function clearT3QueueFallback(chat) {
    if (!fallbackChat || (chat && chat !== fallbackChat)) return;
    fallbackChat = null;
    banner.hidden = true;
    render();
  }

  function activeT3Fallback() {
    if (fallbackChat && window.__fwCurrentT3?.()?.id !== fallbackChat.id) {
      fallbackChat = null;
      banner.hidden = true;
    }
    return Boolean(fallbackChat);
  }

  function showT3QueueFallback(chat) {
    if (!chat?.id || chat.id !== window.__fwCurrentT3?.()?.id) return;
    if (!mounted) {
      bar.insertBefore(banner, row);
      mounted = true;
    }
    fallbackChat = chat;
    banner.hidden = false;
    queueButton.disabled = sending.has(chat.id);
    render();
  }

  async function sendFallbackQueue() {
    const chat = window.__fwCurrentT3?.();
    if (!chat || sending.has(chat.id)) return;
    sending.add(chat.id);
    queueButton.disabled = true;
    try {
      if (await window.__fwSendT3?.("queue") === true) clearT3QueueFallback(chat);
    } finally {
      sending.delete(chat.id);
      if (fallbackChat?.id === chat.id) queueButton.disabled = false;
    }
  }

  queueButton.addEventListener("click", () => {
    if (activeT3Fallback()) sendFallbackQueue();
  });
  dismiss.addEventListener("click", () => clearT3QueueFallback());
  window.addEventListener("fw:active-thread-changed", () => clearT3QueueFallback());

  // Event-driven when idle; polls at RUN_STATE_POLL_MS only while a run or queued work is active.
  onStateChange();
})();
