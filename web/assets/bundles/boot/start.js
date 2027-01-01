// The live Now page and the full dashboard use the same cockpit and action registry.
// The remaining bundle parts share this private scope, never the dashboard's globals.
(function () {
  "use strict";
  const root = document.documentElement;
  if (root?.dataset?.fwBoot !== "now") return;
  const $ = id => document.getElementById(id);
  const state = { tab: "home" };
  const liveUsingCachedSnapshot = false;
  const homeAuxState = {};
  const fwDemoActive = () => root.dataset.fwDemoMode === "true";
  let liveFetchErr = null;
  function fmtClockShort(iso) {
    return new Date(iso).toLocaleTimeString([], {hour: "2-digit", minute: "2-digit"});
  }
