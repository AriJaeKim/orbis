
(function () {
  var root = document.documentElement;
  root.classList.add("fw-booting");
  var bootDone = false;
  function finishBoot() {
    if (bootDone) return;
    bootDone = true;
    if (window.__fwBootFailSafeTimer) {
      window.clearTimeout(window.__fwBootFailSafeTimer);
      window.__fwBootFailSafeTimer = 0;
    }
    root.classList.remove("fw-booting");
  }
  window.__fwFinishBoot = finishBoot;
  var BOOT_FAILSAFE_TIMEOUT_MS = 12000;
  var BOOT_ABSOLUTE_MAX_MS = 20000;
  var bootStartMs = Date.now();
  function checkBootFailsafe() {
    if (bootDone) return;
    var elapsed = Date.now() - bootStartMs;
    if (document.readyState === "loading" && elapsed < BOOT_ABSOLUTE_MAX_MS) {
      window.__fwBootFailSafeTimer = window.setTimeout(checkBootFailsafe, 1500);
      return;
    }
    finishBoot();
  }
  window.__fwBootFailSafeTimer = window.setTimeout(checkBootFailsafe, BOOT_FAILSAFE_TIMEOUT_MS);

  var PREFS_KEY = "fw_live_prefs";
  function readCookie(name) {
    try {
      var parts = (document.cookie || "").split(";");
      for (var i = 0; i < parts.length; i++) {
        var pair = parts[i].trim();
        if (pair.indexOf(name + "=") === 0) {
          return decodeURIComponent(pair.slice(name.length + 1));
        }
      }
    } catch (_) {}
    return "";
  }
  function parseSafe(raw) {
    if (!raw) return null;
    try {
      var obj = JSON.parse(raw);
      return (obj && typeof obj === "object") ? obj : null;
    } catch (_) {
      return null;
    }
  }
  function normalizeMode(raw) {
    if (raw === "new" || raw === "new-to-ai") return "default";
    if (raw === "simple") return "vibe";
    if (raw === "pro") return "complex";
    if (raw === "default" || raw === "vibe" || raw === "engineer" || raw === "complex") return raw;
    return "";
  }
  function normalizeTab(raw) {
    if (raw === "chats" || raw === "overview") return "overview";
    if (raw === "work" || raw === "project" || raw === "timeline" || raw === "quotas") return "quotas";
    if (raw === "orbit" || raw === "constellation") return "constellation";
    if (raw === "monitor" || raw === "limits" || raw === "usage" || raw === "devices" || raw === "queues" || raw === "pipeline") return "monitor";
    if (raw === "safety" || raw === "fleet") return "fleet";
    return "home";
  }
  var prefs = null;
  try {
    prefs = parseSafe(window.localStorage.getItem(PREFS_KEY));
  } catch (_) {}
  if (!prefs) {
    prefs = parseSafe(readCookie(PREFS_KEY));
  }
  var m = normalizeMode(prefs && prefs.mode);
  if (!m) {
    try {
      var ob = parseSafe(window.localStorage.getItem("fw_live_onboarding_v1"));
      m = normalizeMode(ob && ob.mode);
    } catch (_) {}
  }
  if (m) {
    root.setAttribute("data-mode", m);
  }
  if (prefs) {
    var th = prefs.theme;
    var thId = prefs.themeId || "";
    if (th === "contrast") th = "high-contrast";
    if (thId === "alabaster") th = "light";
    else if (thId === "high-contrast") th = "high-contrast";
    else if (thId && thId !== "custom") th = "dark";
    if (th === "dark" || th === "light" || th === "high-contrast") {
      root.setAttribute("data-theme", th);
    }
    if (thId) {
      root.setAttribute("data-theme-id", thId);
    }
    if (prefs.backgroundStyle) {
      root.setAttribute("data-bg-style", prefs.backgroundStyle);
    }
    if (prefs.customTheme && prefs.customTheme.bg) {
      root.style.setProperty("--bg", prefs.customTheme.bg);
      root.style.setProperty("--gem-bg", prefs.customTheme.bg);
    }
    if (prefs.orbit === "flashy" || prefs.flashy === true) {
      root.setAttribute("data-visual", "flashy");
    }
    window.__fwBootPrefs = prefs;
  }
  try {
    var dt = window.localStorage.getItem("fw.designTheme") || "";
    if (dt === "gallery" || dt === "instrument" || dt === "glass" || dt === "material") {
      root.setAttribute("data-design-theme", dt);
      root.setAttribute("data-interface-style", dt);
    }
  } catch (_) {}
  try {
    var surf = window.localStorage.getItem("fw_surface_style_v1") || "ultra_clear";
    if (surf === "transparent" || surf === "ultra_clear") {
      root.dataset.fwSurface = surf;
    }
  } catch (_) {}
  window.__fwBootTab = normalizeTab(prefs && prefs.tab);
})();
