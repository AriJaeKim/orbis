
(function initFwPolishBatch10Items() {
  "use strict";
  function getActiveStream() {
    const orchPage = document.getElementById("orchPage");
    const orchStream = document.getElementById("orchStream");
    if (orchPage && orchPage.classList.contains("is-docked-main") && orchStream) return orchStream;
    return document.getElementById("chatsMessageStream");
  }

  const SUBS_TOP_THRESHOLD_PX = 48;
  const BOTTOM_THRESHOLD_PX = 48;
  function syncScrollBottomBtn() {
    const btn = document.getElementById("fwScrollBottomBtn");
    const stream = getActiveStream();
    if (!btn || !stream) return;
    const dist = stream.scrollHeight - stream.clientHeight - stream.scrollTop;
    btn.hidden = dist <= BOTTOM_THRESHOLD_PX;
    const top = document.getElementById("fwSubsScrollTopBtn");
    if (top) top.hidden = window.__fwActiveChatThreadId !== "subs-console" || stream.scrollTop <= SUBS_TOP_THRESHOLD_PX;
  }
  window.__fwSyncScrollBottomBtn = syncScrollBottomBtn;

  function initScrollBottom() {
    const btn = document.getElementById("fwScrollBottomBtn");
    const orchStream = document.getElementById("orchStream");
    const chatStream = document.getElementById("chatsMessageStream");
    if (!btn) return;

    document.getElementById("fwSubsScrollTopBtn")?.addEventListener("click", () => {
      const stream = getActiveStream();
      if (!stream || window.__fwActiveChatThreadId !== "subs-console") return;
      try { stream.scrollTo({ top: 0, behavior: "smooth" }); }
      catch (_) { stream.scrollTop = 0; }
    });
    let frame = null;
    function scheduleScrollButtons() {
      if (!window.requestAnimationFrame) return syncScrollBottomBtn();
      if (frame !== null) return;
      frame = window.requestAnimationFrame(() => {
        frame = null;
        syncScrollBottomBtn();
      });
    }
    let scrollLiveFeedObserved = null;
    const scrollLiveFeedObserver = typeof MutationObserver === "function"
      ? new MutationObserver(scheduleScrollButtons)
      : null;
    function bindScrollLiveFeedObserver() {
      if (!scrollLiveFeedObserver || !orchStream) return;
      const feed = orchStream.querySelector(":scope > #fwMainConsoleLiveFeed");
      if (feed && feed !== scrollLiveFeedObserved) {
        scrollLiveFeedObserved = feed;
        scrollLiveFeedObserver.observe(feed, { childList: true });
      }
    }
    [orchStream, chatStream].forEach((el) => {
      if (!el) return;
      el.addEventListener("scroll", scheduleScrollButtons, { passive: true });
      if (typeof ResizeObserver === "function") {
        new ResizeObserver(scheduleScrollButtons).observe(el);
      }
      if (typeof MutationObserver === "function") {
        new MutationObserver(() => {
          if (el === orchStream) bindScrollLiveFeedObserver();
          scheduleScrollButtons();
        }).observe(el, { childList: true });
      }
    });
    bindScrollLiveFeedObserver();
    window.addEventListener("resize", scheduleScrollButtons, { passive: true });

    btn.addEventListener("click", (e) => {
      e.preventDefault();
      const stream = getActiveStream();
      if (!stream) return;
      try {
        stream.scrollTo({ top: stream.scrollHeight, behavior: "smooth" });
      } catch (_) {
        stream.scrollTop = stream.scrollHeight;
      }
      const chip = document.getElementById("orchNew");
      if (chip) chip.hidden = true;
      window.setTimeout(syncScrollBottomBtn, 360);
    });
    syncScrollBottomBtn();
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", initScrollBottom);
  else initScrollBottom();
})();
