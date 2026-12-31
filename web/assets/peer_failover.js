// Navigation always starts a new origin's own login flow. No URLs from the
// current document (path, query or hash) are carried to another computer.
(function (root) {
  "use strict";
  const LIMIT = 8;
  const TIMEOUT_MS = 3000;
  const CACHE = "fw_linked_origins_v1";
  const FROM = "#orbis-from=";
  const RETURN_ORIGIN = "fw_return_origin_v1";

  function create({ win, doc, calls, serverKey, enabled }) {
    const current = win.location.origin;
    const native = /\bOrbisNativeFailover\b/.test(win.navigator?.userAgent);
    let busy = false, navigating = false, revision = 0;
    let linked = [];

    function origin(value) {
      try { return win.serverOrigin(value); } catch (_) { return null; }
    }

    function candidates(values) {
      const result = new Set();
      for (const value of values) {
        const target = origin(value);
        if (target && target !== current) result.add(target);
        if (result.size === LIMIT) break;
      }
      return [...result];
    }

    try {
      const cached = JSON.parse(win.localStorage.getItem(CACHE));
      if (Array.isArray(cached)) linked = candidates(cached.slice(0, LIMIT));
    } catch (_) {}

    function remember(peers) {
      if (!Array.isArray(peers) || native || !enabled()) return;
      const next = candidates(peers.map(peer => {
        if (typeof peer?.node_id !== "string" || !/^[a-z0-9.-]+$/i.test(peer.node_id)
            || !Number.isInteger(peer.port) || peer.port < 1 || peer.port > 65535) return null;
        return "https://" + peer.node_id + ":" + peer.port;
      }));
      if (next.join() !== linked.join()) revision++;
      linked = next;
      try { win.localStorage.setItem(CACHE, JSON.stringify(linked)); } catch (_) {}
    }

    async function refresh() {
      if (!enabled() || native) return;
      const before = revision;
      try {
        const res = await calls.peers({
          mode: "same-origin", credentials: "same-origin", cache: "no-store", redirect: "error",
        });
        if (res.ok) {
          const data = await res.json();
          if (before === revision) remember(data.peers);
        }
      } catch (_) {}
    }

    async function healthy(target) {
      const ctl = new AbortController();
      const timeout = setTimeout(() => ctl.abort(), TIMEOUT_MS);
      try {
        const response = await calls.health(target, {
          mode: "cors", credentials: "omit", redirect: "error", referrerPolicy: "no-referrer",
          headers: { Accept: "application/vnd.orbis.liveness+json" },
          cache: "no-store", signal: ctl.signal,
        });
        return response.status === 200 && !response.redirected;
      } catch (_) { return false; }
      finally { clearTimeout(timeout); }
    }

    async function offline(peers = null) {
      if (!enabled() || busy || navigating) return;
      if (native) {
        win.prompt("FleetWatchAndroid.failover", peers ? "drain" : "offline");
        return;
      }
      if (!origin(current)) return;
      busy = true;
      try {
        let saved;
        try { saved = win.localStorage.getItem(serverKey); } catch (_) {}
        const options = candidates([...(peers || []), ...linked, saved]);
        const before = revision;
        for (const target of options) {
          if (!enabled() || before !== revision) return;
          if (!await healthy(target)) continue;
          if (!enabled() || before !== revision) return;
          navigating = true;
          win.location.assign(target + "/" + FROM + encodeURIComponent(current));
          return;
        }
      } finally { busy = false; }
    }

    async function check() {
      if (enabled() && !busy && !navigating && !await healthy(current)) await offline();
    }

    function start() {
      if (native || !enabled()) return;
      let from;
      if (win.location.hash?.startsWith(FROM)) {
        try { from = origin(decodeURIComponent(win.location.hash.slice(FROM.length))); } catch (_) {}
        win.history.replaceState(win.history.state, "", win.location.pathname + win.location.search);
        // Login reloads the page. Keep the return action in this tab only.
        let saved;
        try { saved = origin(win.localStorage.getItem(serverKey)); } catch (_) {}
        if (!from || from === current || (!linked.includes(from) && from !== saved)) return;
        try { win.sessionStorage.setItem(RETURN_ORIGIN, from); } catch (_) {}
      } else {
        try { from = origin(win.sessionStorage.getItem(RETURN_ORIGIN)); } catch (_) {}
      }
      if (!from || from === current) return;
      const bar = doc.createElement("aside");
      bar.id = "fwPeerSwitch";
      bar.setAttribute("role", "status");
      bar.style.cssText = "position:fixed;top:0;left:0;right:0;z-index:2147483646;" +
        "padding:8px;text-align:center;background:#152331;color:#fff;overflow-wrap:anywhere";
      const label = doc.createElement("span");
      label.textContent = "Switched from " + new URL(from).host + " to " + new URL(current).host;
      const back = doc.createElement("button");
      back.textContent = "Switch back when online";
      back.style.marginInline = "8px";
      back.type = "button";
      back.className = "mini-btn";
      function dismiss() {
        bar.hidden = true;
        try { win.sessionStorage.removeItem(RETURN_ORIGIN); } catch (_) {}
      }
      back.onclick = async () => {
        back.disabled = true;
        if (await healthy(from) && !bar.hidden && !navigating) {
          navigating = true;
          dismiss();
          win.location.assign(from + "/");
        } else {
          back.disabled = false;
          back.textContent = "Still offline. Check again";
        }
      };
      const close = doc.createElement("button");
      close.type = "button";
      close.textContent = "\u00d7";
      close.className = "mini-btn";
      close.setAttribute("aria-label", "Dismiss");
      close.onclick = dismiss;
      bar.append(label, back, close);
      doc.body.appendChild(bar);
    }

    return { start, check, refresh, remember, offline, drain: offline };
  }

  root.fwPeerFailover = { create };
})(globalThis);
