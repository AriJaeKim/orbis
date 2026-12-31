// Chat scroll position, bounded transcript mounting and frame-batched DOM writes.
(function (root) {
  "use strict";
  const TAIL = 40, PAGE = 30, NEAR_PX = 64, TOP_PX = 80;

  const nearBottom = stream => !stream || stream.scrollHeight - stream.scrollTop - stream.clientHeight <= NEAR_PX;

  // Late image loads grow the transcript; scrolling near the top reveals older rows.
  function watch(stream) {
    if (stream._fwWatched || !stream.addEventListener) return;
    stream._fwWatched = true;
    stream.addEventListener("scroll", () => {
      stream._fwPinned = nearBottom(stream);
      if (!stream._fwPinned && stream.scrollTop < TOP_PX) {
        stream.querySelector(".fw-chat-window-bar button")?.click();
      }
    }, { passive: true });
    stream.addEventListener("load", () => { if (stream._fwPinned) pin(stream); }, true);
  }

  // Instant even where CSS asks for smooth scrolling, so a chat never travels from the top.
  function pin(stream) {
    watch(stream);
    const behavior = stream.style?.scrollBehavior;
    if (stream.style) stream.style.scrollBehavior = "auto";
    stream.scrollTop = stream.scrollHeight;
    if (stream.style) stream.style.scrollBehavior = behavior || "";
    stream._fwPinned = true;
  }

  // Call before rebuilding a transcript, then call the result afterwards.
  function hold(stream, tid) {
    const stick = stream._fwViewTid !== String(tid) || nearBottom(stream);
    const top = stream.scrollTop, edge = stick ? 0 : stream.getBoundingClientRect().top;
    const anchor = !stick && Array.from(stream.children).find(row =>
      row.matches(".orch-entry") && row.getBoundingClientRect().bottom > edge);
    const offset = anchor && anchor.getBoundingClientRect().top;
    return () => {
      stream._fwViewTid = String(tid);
      if (stick) return pin(stream);
      watch(stream);
      stream._fwPinned = false;
      if (anchor && anchor.parentNode === stream) stream.scrollTop += anchor.getBoundingClientRect().top - offset;
      else stream.scrollTop = top;
    };
  }

  function reset(stream) {
    if (!stream) return;
    delete stream._fwViewTid;
    delete stream._fwWindow;
    stream._fwPinned = false;
  }

  const key = m => String(m.id ?? m.message_id ?? m.activity?.[0]?.id ??
    JSON.stringify([m.role, m.created_at, String(m.content ?? "").slice(0, 80)]));

  /** The next render mounts one more tail of older rows (after a server page was prepended). */
  function reveal(stream) {
    if (stream?._fwWindow) stream._fwWindow.reveal = true;
  }

  // Index of the first message to mount. A reader who scrolled up keeps the same first row.
  function start(stream, tid, msgs, force) {
    if (!stream.insertBefore) return 0;
    const old = stream._fwWindow;
    const tail = Math.max(0, msgs.length - TAIL);
    const same = old && old.tid === String(tid);
    const at = same ? msgs.findIndex(m => key(m) === old.anchor) : -1;
    let from = tail;
    if (at >= 0 && old.reveal) from = Math.max(0, at - TAIL);
    else if (at >= 0 && !nearBottom(stream)) from = Math.min(at, tail);
    if (force) {
      const forced = msgs.findIndex(force);
      if (forced >= 0) from = Math.min(from, forced);
    }
    stream._fwWindow = { tid: String(tid), anchor: msgs[from] && key(msgs[from]), reveal: false };
    watch(stream);
    return from;
  }

  // The local "Load older messages" row. `build` returns { row, version } for one message.
  function olderBar(stream, msgs, from, build) {
    const doc = stream.ownerDocument;
    const bar = doc.createElement("div"), button = doc.createElement("button");
    bar.className = "live-empty-note fw-chat-window-bar";
    button.type = "button";
    button.className = "mini-btn";
    button.textContent = "Load older messages";
    bar.appendChild(button);
    button.addEventListener("click", () => {
      if (!from || bar.parentNode !== stream) return;
      const next = Math.max(0, from - TAIL);
      const before = bar.nextSibling, top = stream.scrollTop, height = stream.scrollHeight;
      for (const message of msgs.slice(next, from)) {
        const { row, version } = build(message);
        stream.insertBefore(row, before);
        root.fwThreadTranscript?.remember(row, version);
      }
      from = next;
      if (stream._fwWindow) stream._fwWindow.anchor = key(msgs[from]);
      if (!from) {
        bar.remove();
        // state_classes.js clears this after the click; the height below must already include the bar.
        stream.querySelector(".fw-thread-older-bar")?.classList.remove("fw-before-window");
      }
      stream.scrollTop = top + stream.scrollHeight - height;
      root.fwThreadMedia?.remount?.(stream);
    });
    return bar;
  }

  // Mount the first `size` items of a long sidebar group, with "Show N more".
  const limits = new Map();
  function paged(container, items, build, id, size = PAGE) {
    const button = container.ownerDocument.createElement("button");
    button.type = "button";
    button.className = "mini-btn fw-show-more";
    let shown = 0;
    const grow = count => {
      for (const item of items.slice(shown, count)) container.insertBefore(build(item), button);
      shown = Math.min(count, items.length);
      if (shown >= items.length) button.remove();
      else button.textContent = "Show " + Math.min(size, items.length - shown) + " more";
    };
    container.appendChild(button);
    button.addEventListener("click", () => {
      limits.set(id, shown + size);
      grow(shown + size);
    });
    grow(Math.max(size, limits.get(id) || 0));
  }

  // One DOM commit per frame: the latest job per key wins. Hidden pages get no frames.
  const jobs = new Map();
  let queued = false, handle = null;
  function flush() {
    // An early flush must cancel the scheduled one, or it would commit the next batch mid-frame.
    if (handle !== null) {
      if (root.requestAnimationFrame) root.cancelAnimationFrame?.(handle);
      else root.clearTimeout(handle);
    }
    handle = null;
    queued = false;
    const run = [...jobs.values()];
    jobs.clear();
    for (const job of run) {
      try { job(); } catch (error) { console.error(error); }
    }
  }
  function frame(id, job) {
    jobs.set(id, job);
    if (queued) return;
    queued = true;
    handle = root.requestAnimationFrame ? root.requestAnimationFrame(flush) : root.setTimeout(flush, 16);
  }

  // Background refreshes of a hidden page or panel are kept as one dirty job until it shows.
  const dirty = new Map();
  function visible(el) {
    if (root.document?.visibilityState === "hidden") return false;
    const panel = el?.closest?.(".tab-panel");
    return !panel || panel.classList.contains("is-active");
  }
  function defer(el, id, job) {
    if (visible(el)) {
      dirty.delete(id);
      return false;
    }
    dirty.set(id, [el, job]);
    return true;
  }
  function wake() {
    for (const [id, [el, job]] of [...dirty]) {
      if (!visible(el)) continue;
      dirty.delete(id);
      try { job(); } catch (error) { console.error(error); }
    }
  }
  root.document?.addEventListener("visibilitychange", wake);
  root.addEventListener?.("fw-tab-change", wake);

  root.fwChatViewport = { nearBottom, pin, hold, reset, reveal, start, olderBar, paged, frame, flush, defer };
})(globalThis);
