/* T3-style text threads for the Web Chats sidebar and conversation.
 * - Persisted layout preference (text-first default, "cards" fallback) applied as a body class.
 * - Compact thread rows: relative age and an unread dot decorated onto the existing rows.
 * - Keyboard navigation in the thread list (Arrow/j/k/Home/End, "/" focuses the search).
 * Rendering of rows stays in index.html (renderThreadList); this module only decorates them.
 */
(function () {
  "use strict";

  const DENSITY_KEY = "fw.threadDensity.v1";
  const SEEN_KEY = "fw.threadSeen.v1";
  const DENSITIES = ["text", "cards"];
  const DEFAULT_DENSITY = "text";
  const DENSITY_LABEL = { text: "Text", cards: "Cards" };
  const SEEN_MAX_ENTRIES = 500;
  const AGE_REFRESH_MS = 30000;
  const ROW_SELECTOR = "[data-chat-tid], .fw-chats-thread-item";

  function parseDensity(raw) {
    return raw === "cards" ? "cards" : DEFAULT_DENSITY;
  }

  function otherDensity(density) {
    return density === "cards" ? "text" : "cards";
  }

  function safeGet(storage, key) {
    try { return storage ? storage.getItem(key) : null; } catch (_) { return null; }
  }

  function safeSet(storage, key, value) {
    try { if (storage) storage.setItem(key, value); return true; } catch (_) { return false; }
  }

  function loadDensity(storage) {
    return parseDensity(safeGet(storage, DENSITY_KEY));
  }

  /** "12s" / "5m" / "3h" / "2d"; "" when the timestamp is missing, invalid or in the future. */
  function formatRelativeAge(nowMs, thenMs) {
    if (!Number.isFinite(nowMs) || !Number.isFinite(thenMs) || thenMs <= 0) return "";
    const diffS = Math.floor((nowMs - thenMs) / 1000);
    if (diffS < 0) return "";
    if (diffS < 60) return diffS + "s";
    if (diffS < 3600) return Math.floor(diffS / 60) + "m";
    if (diffS < 86400) return Math.floor(diffS / 3600) + "h";
    return Math.floor(diffS / 86400) + "d";
  }

  function parseTimestampMs(raw) {
    if (raw == null || raw === "") return NaN;
    const text = String(raw).trim();
    if (/^\d+(\.\d+)?$/.test(text)) {
      const n = Number(text);
      return n < 1e12 ? n * 1000 : n; // epoch seconds or milliseconds
    }
    return Date.parse(text);
  }

  /** Parse the last-seen map; drop anything that is not tid -> finite epoch ms. */
  function parseSeen(raw) {
    const out = {};
    if (!raw) return out;
    let data;
    try { data = JSON.parse(raw); } catch (_) { return out; }
    if (!data || typeof data !== "object" || Array.isArray(data)) return out;
    for (const key of Object.keys(data)) {
      const value = Number(data[key]);
      if (key && key.length <= 256 && Number.isFinite(value) && value > 0) out[key] = value;
    }
    return out;
  }

  /** Keep the newest SEEN_MAX_ENTRIES entries. */
  function pruneSeen(seen, max) {
    const limit = max || SEEN_MAX_ENTRIES;
    const keys = Object.keys(seen);
    if (keys.length <= limit) return seen;
    const kept = {};
    keys.sort((a, b) => seen[b] - seen[a]).slice(0, limit).forEach((key) => { kept[key] = seen[key]; });
    return kept;
  }

  /** Unread when the thread changed after it was last seen and it is not the open thread. */
  function isUnread(seen, tid, updatedMs, activeTid, baselineMs) {
    if (!tid || tid === activeTid || !Number.isFinite(updatedMs)) return false;
    const last = Object.prototype.hasOwnProperty.call(seen, tid) ? seen[tid] : baselineMs;
    return Number.isFinite(last) && updatedMs > last;
  }

  function nextFocusIndex(count, current, key) {
    if (!(count > 0)) return null;
    const from = current >= 0 && current < count ? current : -1;
    switch (key) {
      case "ArrowDown":
      case "j":
        return from < 0 ? 0 : Math.min(count - 1, from + 1);
      case "ArrowUp":
      case "k":
        return from < 0 ? count - 1 : Math.max(0, from - 1);
      case "Home":
        return 0;
      case "End":
        return count - 1;
      default:
        return null;
    }
  }

  function createController(doc, win) {
    const storage = (() => { try { return win.localStorage; } catch (_) { return null; } })();
    let density = loadDensity(storage);
    let seen = parseSeen(safeGet(storage, SEEN_KEY));
    // First run: everything already listed counts as seen, so nothing floods as unread.
    let baselineMs = Number(safeGet(storage, SEEN_KEY + ".baseline"));
    if (!Number.isFinite(baselineMs) || baselineMs <= 0) {
      baselineMs = Date.now();
      safeSet(storage, SEEN_KEY + ".baseline", String(baselineMs));
    }

    function applyDensity() {
      const body = doc.body;
      if (body && body.classList) {
        DENSITIES.forEach((d) => body.classList.toggle("fw-thread-density-" + d, d === density));
      }
      const btn = doc.getElementById("chatsDensityToggleBtn");
      if (btn) {
        const next = otherDensity(density);
        btn.textContent = DENSITY_LABEL[next];
        btn.setAttribute("aria-label", "Switch to " + DENSITY_LABEL[next] + " layout");
        btn.setAttribute("title", "Layout: " + DENSITY_LABEL[density]);
        btn.setAttribute("data-density", density);
      }
    }

    function setDensity(next) {
      density = parseDensity(next);
      safeSet(storage, DENSITY_KEY, density);
      applyDensity();
    }

    function saveSeen() {
      seen = pruneSeen(seen);
      safeSet(storage, SEEN_KEY, JSON.stringify(seen));
    }

    function markSeen(tid, atMs) {
      if (!tid) return;
      const at = Number.isFinite(atMs) ? atMs : Date.now();
      if (!(seen[tid] >= at)) { seen[tid] = at; saveSeen(); }
    }

    function activeTid() {
      const list = doc.getElementById("chatsThreadList");
      const active = list ? list.querySelector("[data-chat-tid].is-active, .fw-chats-thread-item.is-active") : null;
      return active ? active.getAttribute("data-chat-tid") : null;
    }

    function decorateRow(row, nowMs, openTid) {
      const tid = row.getAttribute("data-chat-tid") || "";
      const updatedMs = parseTimestampMs(row.getAttribute("data-chat-updated"));
      const line = row.querySelector(".fw-chats-thread-row1");
      if (!line) return;
      let age = line.querySelector(".fw-t3-row-age");
      let dot = line.querySelector(".fw-t3-row-unread");
      const unread = isUnread(seen, tid, updatedMs, openTid, baselineMs);
      if (unread && !dot) {
        dot = doc.createElement("span");
        dot.className = "fw-t3-row-unread";
        dot.setAttribute("role", "img");
        dot.setAttribute("aria-label", "Unread");
        line.appendChild(dot);
      } else if (!unread && dot) {
        dot.remove();
      }
      row.classList.toggle("is-unread", unread);
      const label = formatRelativeAge(nowMs, updatedMs);
      if (!label) { if (age) age.remove(); return; }
      if (!age) {
        age = doc.createElement("span");
        age.className = "fw-t3-row-age";
        line.appendChild(age);
      } else if (age !== line.lastElementChild) {
        line.appendChild(age);
      }
      if (age.textContent !== label) age.textContent = label;
      age.setAttribute("data-relative-age", label);
    }

    function decorate() {
      const list = doc.getElementById("chatsThreadList");
      if (!list) return;
      const nowMs = Date.now();
      const openTid = activeTid();
      if (openTid) markSeen(openTid, nowMs);
      list.querySelectorAll(ROW_SELECTOR).forEach((row) => decorateRow(row, nowMs, openTid));
    }

    function onListKeyDown(event) {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      const list = event.currentTarget;
      if (event.key === "/") {
        const search = doc.getElementById("chatsRagSearchInput");
        if (search) { event.preventDefault(); search.focus(); }
        return;
      }
      const rows = Array.from(list.querySelectorAll(ROW_SELECTOR));
      const current = rows.indexOf(doc.activeElement);
      if (current < 0) return;
      const next = nextFocusIndex(rows.length, current, event.key);
      if (next === null) return;
      event.preventDefault();
      rows[next].focus();
    }

    function onListClick(event) {
      const row = event.target && event.target.closest ? event.target.closest(ROW_SELECTOR) : null;
      if (!row) return;
      markSeen(row.getAttribute("data-chat-tid"), Date.now());
      decorateRow(row, Date.now(), row.getAttribute("data-chat-tid"));
    }

    function mountToggle() {
      if (doc.getElementById("chatsDensityToggleBtn")) return;
      const newBtn = doc.getElementById("chatsNewThreadBtn");
      if (!newBtn || !newBtn.parentNode) return;
      const btn = doc.createElement("button");
      btn.type = "button";
      btn.id = "chatsDensityToggleBtn";
      btn.className = "mini-btn fw-t3-density-toggle";
      btn.setAttribute("data-action", "toggle-density");
      btn.addEventListener("click", () => setDensity(otherDensity(density)));
      newBtn.parentNode.insertBefore(btn, newBtn);
    }

    let initialized = false;
    function init() {
      if (initialized) return;
      initialized = true;
      mountToggle();
      applyDensity();
      const list = doc.getElementById("chatsThreadList");
      if (list) {
        list.setAttribute("data-keyboard-nav", "true");
        list.addEventListener("keydown", onListKeyDown);
        list.addEventListener("click", onListClick, true);
        if (typeof win.MutationObserver === "function") {
          // Only direct children: renderThreadList swaps them via innerHTML; our own edits are deeper.
          new win.MutationObserver(decorate).observe(list, { childList: true });
        }
      }
      decorate();
      win.addEventListener("storage", (event) => {
        if (event.key === DENSITY_KEY) { density = parseDensity(event.newValue); applyDensity(); }
        if (event.key === SEEN_KEY) { seen = parseSeen(event.newValue); decorate(); }
      });
      const interval = typeof win.fwVisibleInterval === "function" ? win.fwVisibleInterval
        : (typeof fwVisibleInterval === "function" ? fwVisibleInterval : null); // eslint-disable-line no-undef
      if (interval) interval(decorate, AGE_REFRESH_MS);
    }

    return {
      init, decorate, setDensity, markSeen,
      get density() { return density; },
      get seen() { return Object.assign({}, seen); },
    };
  }

  const exported = {
    DENSITY_KEY, SEEN_KEY, DEFAULT_DENSITY, SEEN_MAX_ENTRIES,
    parseDensity, otherDensity, loadDensity, formatRelativeAge, parseTimestampMs,
    parseSeen, pruneSeen, isUnread, nextFocusIndex, createController,
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  } else if (typeof window !== "undefined" && typeof document !== "undefined") {
    window.FwT3TextThreads = exported;
    const start = () => { window.FwT3TextThreads.controller = createController(document, window); window.FwT3TextThreads.controller.init(); };
    if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start, { once: true });
    else start();
  }
})();
