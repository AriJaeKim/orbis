/* One banner for host memory or disk pressure, from GET /v1/doctor. Unknown
 * readings never raise it. Mirrors desktop/src/components/MemoryPressureBanner.tsx. */
(function (host) {
  "use strict";
  const POLL_MS = 60_000;
  const SEVERITY = { critical: 0, warning: 1 };
  const DISMISS_KEY = "fwPressureDismissed:";

  /** The worst pressure in one doctor reply, or null. Memory wins a tie. */
  function worstPressure(doctor) {
    return ["memory", "disk"]
      .filter((kind) => Object.hasOwn(SEVERITY, doctor?.[kind]?.level))
      .map((kind) => ({ kind, level: doctor[kind].level }))
      .sort((a, b) => SEVERITY[a.level] - SEVERITY[b.level])[0] || null;
  }

  /** Changes what is shown only after two samples in a row agree. */
  function createPressureTracker() {
    let last, shown = null;
    return (doctor) => {
      const pressure = worstPressure(doctor);
      const trigger = pressure ? pressure.kind + ":" + pressure.level : "";
      if (trigger === last) shown = pressure && { ...pressure, key: trigger + ":" + (doctor.daemon?.started_at_ms ?? "unknown") };
      last = trigger;
      return shown;
    };
  }

  function message({ kind, level }) {
    const what = kind === "memory" ? "Host memory" : "Daemon disk space";
    return level === "critical" ? what + " is critically low. New work may fail." : what + " is running low.";
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { worstPressure, createPressureTracker, message };
    return;
  }

  // Lower numbers win. Fixed source order breaks ties independently of poll,
  // SSE and browser event arrival order.
  function createStatusSlot(doc, el, banner, text, action, more) {
    const inbox = doc.getElementById("fwRightPaneInbox") || doc.getElementById("inboxList")?.parentElement;
    doc.getElementById("fwActiveAlerts")?.remove();
    const list = el("ul", { id: "fwActiveAlerts", hidden: true });
    list.setAttribute("aria-label", "Active alerts");
    list.style.overflowY = "auto";
    list.style.maxHeight = "40vh";
    inbox?.prepend(list);
    const badge = doc.getElementById("demoBrandBadge");
    const loops = ["fwLoopsBanner", "fwEngineLoopsStatusBanner"].map(id => doc.getElementById(id)).filter(Boolean);
    const orbit = doc.getElementById("orb-fallback-banner");
    let estop = "", pressure = [], offline = host.navigator?.onLine === false;
    let current = [], disconnected = false, rendered;
    function openAlerts() {
      if (host.__fwOpenRightDrawer) host.__fwOpenRightDrawer("inbox");
      else doc.getElementById("openInboxBtn")?.click();
      if (!inbox) host.alert?.(current.map(item => item.text).join("\n"));
    }
    more.addEventListener("click", openAlerts);
    text.addEventListener("click", openAlerts);
    action.addEventListener("click", () => current[0]?.run?.());

    function render() {
      const alerts = [];
      if (estop) alerts.push({ priority: 0, text: estop });
      for (const item of pressure) {
        alerts.push({ priority: item.critical ? 1 : 3, text: item.text, key: item.key, label: "Dismiss", run: item.dismiss });
      }
      const status = badge?.textContent.trim() || "";
      if (offline || disconnected || /RECONNECTING|CACHED|STALE|OFFLINE|ERROR/i.test(status) || badge?.classList.contains("is-err")) {
        alerts.push({ priority: 2, text: offline ? "Connection offline" : disconnected ? "Daemon disconnected" : "Daemon status · " + status });
      }
      for (const node of loops) {
        const message = node.textContent.trim();
        const active = !!message && (node.classList.contains("is-warn") || node.classList.contains("is-err"));
        if (active && !node.hidden) {
          node.hidden = true;
          node.dataset.fwInSlot = "1";
        } else if (!active && node.dataset.fwInSlot) {
          node.hidden = false;
          delete node.dataset.fwInSlot;
        }
        if (active && !alerts.some(item => item.text === message)) alerts.push({ priority: 3, text: message });
      }
      if (orbit) {
        const fallback = orbit.classList.contains("is-visible");
        orbit.style.display = fallback ? "none" : "";
        if (fallback) alerts.push({
          priority: 3, text: doc.getElementById("orb-fallback-msg")?.textContent || "Orbit is in 2D mode",
          label: "Retry WebGL", run: () => doc.getElementById("orb-btn-retry-webgl")?.click(),
        });
      }
      current = alerts.sort((left, right) => left.priority - right.priority);
      const key = JSON.stringify(current);
      if (key === rendered) return;
      rendered = key;
      const first = current[0];
      const count = current.length - 1;
      doc.documentElement.style.setProperty("--fw-status-height", first ? banner.style.height : "0px");
      banner.hidden = !first;
      banner.style.display = first ? "flex" : "none";
      text.textContent = first?.text || "";
      text.title = text.textContent;
      more.hidden = count < 1;
      more.textContent = count > 0 ? "+" + count + (count === 1 ? " alert" : " alerts") : "";
      action.hidden = !first?.run;
      // The dashboard's .mini-btn display rule otherwise overrides hidden.
      for (const button of [action, more]) button.style.display = button.hidden ? "none" : "inline-flex";
      action.textContent = first?.label || "";
      const urgent = first?.priority <= 1;
      banner.className = "fw-status-slot " + (urgent ? "is-bad" : "is-warn") + (estop ? " fw-estop-banner" : "");
      banner.style.borderLeftColor = urgent ? "var(--fw-bad, var(--danger))" : "var(--fw-warn, var(--amber))";
      banner.setAttribute("role", urgent ? "alert" : "status");
      banner.setAttribute("aria-live", urgent ? "assertive" : "polite");
      if (inbox) {
        list.hidden = !first;
        list.replaceChildren(...current.map(item => {
          const row = el("li", { textContent: item.text });
          if (item.run) {
            const button = el("button", { type: "button", className: "mini-btn", textContent: item.label });
            button.addEventListener("click", item.run);
            row.append(button);
          }
          return row;
        }));
      }
    }
    const events = ["online", "offline", "fw:live-connected", "fw:live-disconnected"];
    function connection({ type }) {
      if (type.startsWith("fw:")) disconnected = type === "fw:live-disconnected";
      else offline = type === "offline";
      render();
    }
    for (const name of events) host.addEventListener(name, connection);
    const observer = host.MutationObserver && new host.MutationObserver(render);
    for (const node of [badge, ...loops, orbit]) {
      if (node) observer?.observe(node, {
        childList: true, characterData: true, subtree: true, attributes: true, attributeFilter: ["class"],
      });
    }
    return {
      setEstop(value) { estop = value; render(); },
      setPressure(items) { pressure = items; render(); },
      disconnect() {
        observer?.disconnect();
        for (const name of events) host.removeEventListener(name, connection);
      },
    };
  }

  // Track both independently so a critical disk alert cannot conceal a
  // simultaneous memory warning in the Inbox (or reset its sample history).
  const trackers = ["memory", "disk"].map(kind => ({ kind, sample: createPressureTracker() }));
  let current = [];
  let slot;
  const dismissed = key => {
    try { return host.sessionStorage.getItem(DISMISS_KEY + key) === "1"; } catch (_) { return false; }
  };

  function dismiss(pressure) {
    try { host.sessionStorage.setItem(DISMISS_KEY + pressure.key, "1"); } catch (_) {}
    current = current.filter(item => item.key !== pressure.key);
    render();
  }

  // This script can run before the deferred ESTOP module or on its own.
  // Hand off the existing readings synchronously when the shared slot mounts.
  const fallback = document.createElement("div");
  fallback.className = "fw-status-slot";
  fallback.setAttribute("role", "status");
  const text = document.createElement("span"), button = document.createElement("button");
  button.type = "button";
  button.textContent = "Dismiss";
  button.addEventListener("click", () => { if (current.length) dismiss(current[0]); });
  fallback.append(text, button);
  if (document.body.prepend) document.body.prepend(fallback);
  else document.body.appendChild(fallback);

  function render() {
    if (slot) {
      slot.setPressure(current.map(item => ({
        key: item.key, critical: item.level === "critical", text: message(item),
        dismiss: () => dismiss(item),
      })));
      return;
    }
    const first = current[0];
    fallback.hidden = !first;
    fallback.style.display = first ? "flex" : "none";
    fallback.className = "fw-status-slot " + (first?.level === "critical" ? "is-bad" : "is-warn");
    text.textContent = first ? message(first) : "";
  }
  host.fwPressureBanner = {
    connect(doc, el, banner, text, action, more) {
      fallback.remove();
      slot?.disconnect();
      slot = createStatusSlot(doc, el, banner, text, action, more);
      slot.setEstop(text.textContent);
      render();
      return slot;
    },
  };
  host.fwEstopBanner?.connectStatus?.();

  function update(doctor) {
    current = trackers.map(({ kind, sample }) => sample({ [kind]: doctor?.[kind], daemon: doctor?.daemon }))
      .filter(item => item && !dismissed(item.key))
      .sort((a, b) => SEVERITY[a.level] - SEVERITY[b.level]);
    render();
  }

  let busy = false;
  async function poll() {
    if (document.hidden || busy) return;
    busy = true;
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const response = await host.fetch(V1_ROUTES.getDoctor, {
        credentials: "same-origin", cache: "no-store", redirect: "error", signal: AbortSignal.timeout(10_000)
      });
      update(response.ok ? await response.json() : null);
    } catch (_) {
      update(null);
    } finally {
      busy = false;
    }
  }

  render();
  poll();
  host.setInterval(poll, POLL_MS);
  document.addEventListener("visibilitychange", poll);
})(typeof window === "object" ? window : globalThis);
