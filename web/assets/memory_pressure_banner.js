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
      .filter((kind) => doctor?.[kind]?.level in SEVERITY)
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

  const sample = createPressureTracker();
  const banner = document.createElement("div");
  banner.id = "fwPressureBanner";
  banner.setAttribute("role", "status");
  banner.hidden = true;
  banner.style.cssText = "position:fixed;left:50%;bottom:16px;transform:translateX(-50%);z-index:60;max-width:92vw;" +
    "padding:8px 14px;border-radius:10px;background:#7a4b00;color:#fff;font-size:13px;display:flex;gap:12px;align-items:center";
  const text = document.createElement("span"), dismiss = document.createElement("button");
  dismiss.type = "button";
  dismiss.textContent = "Dismiss";
  banner.append(text, dismiss);
  let current = null;

  const dismissed = (key) => {
    try { return host.sessionStorage.getItem(DISMISS_KEY + key) === "1"; } catch (_) { return false; }
  };

  function render(pressure) {
    current = pressure;
    banner.hidden = !pressure || dismissed(pressure.key);
    // `hidden` loses to the inline display above.
    banner.style.display = banner.hidden ? "none" : "flex";
    if (banner.hidden) return;
    text.textContent = message(pressure);
    banner.style.background = pressure.level === "critical" ? "#8b1d1d" : "#7a4b00";
  }

  dismiss.addEventListener("click", () => {
    try { if (current) host.sessionStorage.setItem(DISMISS_KEY + current.key, "1"); } catch (_) {}
    banner.style.display = "none";
    banner.hidden = true;
  });

  let busy = false;
  async function poll() {
    if (document.hidden || busy) return;
    busy = true;
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const response = await host.fetch(V1_ROUTES.getDoctor, {
        credentials: "same-origin", cache: "no-store", redirect: "error", signal: AbortSignal.timeout(10_000)
      });
      render(sample(response.ok ? await response.json() : null));
    } catch (_) {
      render(sample(null));
    } finally {
      busy = false;
    }
  }

  document.body.appendChild(banner);
  render(null);
  poll();
  host.setInterval(poll, POLL_MS);
  document.addEventListener("visibilitychange", poll);
})(typeof window === "object" ? window : globalThis);
