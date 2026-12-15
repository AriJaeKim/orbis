/* FW Engine runtime badges.
   Saved settings say what is enabled. These badges say what the daemon is actually running:
   worker and runner state from GET /v1/capabilities (runtime) and host hook registration from
   GET /v1/live (hooks). Refreshes when the page loads and when the Engine settings tab opens.
   Uses createElement/textContent only. */
(function () {
  "use strict";

  const HOLDER_CLASS = "fw-runtime-badges";
  // Each group lists the daemon workers whose state decides whether its settings take effect.
  const GROUPS = [
    { group: "fwEngineLoopsGroup", anchor: "#fwEngineLoopsStatusTag",
      caps: [["schedules", "Schedule runner"], ["delegates", "Delegate runner"]] },
    { group: "settingsAutomationGroup", anchor: "summary", caps: [["hook_timers", "Timer worker"]] },
    { group: "fwxLimitsGroup", anchor: ".setting-group-label", caps: [["slot_refill", "Refill loop"]] },
    { group: "settingsEngineSafetyGroup", anchor: "#uthHooksSummaryTag", hooks: true },
  ];
  const STATUS = {
    active: ["running", "ok"],
    disabled: ["off", ""],
    unconfigured: ["not set up", "amber"],
    unavailable: ["not running", "amber"],
  };

  function capabilityBadge(name, cap) {
    if (!cap || typeof cap !== "object" || !STATUS[cap.status]) {
      return { text: name + ": unknown", tone: "amber", title: "The daemon did not report this worker." };
    }
    const [word, tone] = STATUS[cap.status];
    const hint = typeof cap.setup_hint === "string" ? cap.setup_hint : "";
    return { text: name + ": " + word, tone, title: hint || "Reported by the daemon for this process." };
  }

  function hooksBadge(hooks) {
    if (!hooks || typeof hooks !== "object" || hooks.available !== true) {
      return { text: "Host hooks: unknown", tone: "amber", title: "The daemon could not read the hook status." };
    }
    const selected = Number.isInteger(hooks.selected_count) ? hooks.selected_count + " selected" : "";
    const last = typeof hooks.last_invocation === "string" ? "Last ran " + hooks.last_invocation + "." : "No run observed yet.";
    if (hooks.host_registered === true) {
      return { text: "Host hooks: registered" + (selected ? " · " + selected : ""), tone: "ok", title: last };
    }
    if (hooks.host_registered === false) {
      return { text: "Host hooks: not registered", tone: "amber",
        title: "Saved switches do nothing until a client registers the FW hook shims." };
    }
    return { text: "Host hooks: unknown", tone: "amber", title: "No client hook file was found to check registration." };
  }

  // Returns {group id: [badge, ...]} from the two daemon replies (either may be null).
  function badgesFor(caps, live) {
    const runtime = caps && typeof caps.runtime === "object" ? caps.runtime : null;
    const out = {};
    for (const spec of GROUPS) {
      if (spec.hooks) {
        out[spec.group] = [live ? hooksBadge(live.hooks)
          : { text: "Host hooks: unknown", tone: "amber", title: "The daemon could not be reached." }];
      } else if (!runtime) {
        out[spec.group] = [{ text: "Runtime: unknown", tone: "amber", title: "The daemon could not be reached." }];
      } else {
        out[spec.group] = spec.caps.map(([key, name]) => capabilityBadge(name, runtime[key]));
      }
    }
    return out;
  }

  function holderFor(doc, spec) {
    const group = doc.getElementById(spec.group);
    if (!group) return null;
    const existing = group.querySelector("." + HOLDER_CLASS);
    if (existing) return existing;
    const anchor = group.querySelector(spec.anchor);
    if (!anchor) return null;
    const holder = doc.createElement("span");
    holder.className = HOLDER_CLASS;
    holder.dataset.runtimeFor = spec.group;
    holder.style.cssText = "display:inline-flex;gap:6px;flex-wrap:wrap;margin-left:6px;";
    if (String(anchor.tagName).toUpperCase() === "SUMMARY") anchor.append(holder);
    else anchor.after(holder);
    return holder;
  }

  function render(doc, badges) {
    for (const spec of GROUPS) {
      const holder = holderFor(doc, spec);
      if (!holder) continue;
      holder.replaceChildren(...(badges[spec.group] || []).map((b) => {
        const tag = doc.createElement("span");
        tag.className = "tag mono" + (b.tone ? " " + b.tone : "");
        tag.textContent = b.text;
        tag.title = b.title;
        return tag;
      }));
    }
  }

  async function getJson(fetchFn, url) {
    try {
      const res = await fetchFn(url, { credentials: "same-origin", redirect: "error", cache: "no-store" });
      if (!res.ok) return null;
      const body = await res.json().catch(() => null);
      return body && typeof body === "object" ? body : null;
    } catch (_) {
      return null;
    }
  }

  function createRuntimeBadges(doc, fetchFn) {
    let inflight = null;
    function refresh() {
      if (inflight) return inflight;
      inflight = import("./generated/v1-routes.js")
        .then(({ V1_ROUTES }) => Promise.all([
          getJson(fetchFn, V1_ROUTES.getCapabilities),
          getJson(fetchFn, V1_ROUTES.getLive),
        ]))
        .catch(() => [null, null])
        .then(([caps, live]) => { render(doc, badgesFor(caps, live)); })
        .finally(() => { inflight = null; });
      return inflight;
    }
    function start() {
      refresh();
      const tab = doc.querySelector('[data-settings-page="engine"]');
      if (tab) tab.addEventListener("click", () => { refresh(); });
    }
    return { refresh, start };
  }

  const exported = { createRuntimeBadges, badgesFor, render, GROUPS };
  if (typeof module !== "undefined" && module.exports) module.exports = exported;
  if (typeof window !== "undefined" && typeof document !== "undefined" && typeof fetch === "function") {
    const badges = createRuntimeBadges(document, (url, opts) => fetch(url, opts));
    window.fwRuntimeBadges = badges;
    if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", badges.start);
    else badges.start();
  }
})();
