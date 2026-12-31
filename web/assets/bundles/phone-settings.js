
(function initFwPhoneSettings() {
  "use strict";
  function bridge() {
    try { return (window.FleetWatchPhone && typeof window.FleetWatchPhone === "object") ? window.FleetWatchPhone : null; } catch (_) { return null; }
  }
  function toast(msg) {
    try {
      if (typeof window.showToast === "function") { window.showToast(msg); return; }
      var el = document.getElementById("toast");
      if (el) { el.textContent = msg; el.classList.add("is-open"); setTimeout(function () { el.classList.remove("is-open"); }, 2600); }
    } catch (_) {}
  }
  function call(name) {
    var b = bridge();
    if (!b || typeof b[name] !== "function") return { ok: false };
    try { return { ok: true, value: b[name].apply(b, Array.prototype.slice.call(arguments, 1)) }; } catch (_) { return { ok: false }; }
  }
  function init() {
    var group = document.getElementById("fwPhoneSettingsGroup");
    if (!group) return;
    var envTag = document.getElementById("fwPhoneEnvTag");
    var desc = document.getElementById("fwPhoneBubblesDesc");
    var toggle = document.getElementById("fwPhoneBubblesToggle");
    var pipRow = document.getElementById("fwPhonePipRow");
    var pipDesc = document.getElementById("fwPhonePipDesc");
    var pipToggle = document.getElementById("fwPhonePipToggle");
    var pipEnterBtn = document.getElementById("fwPhoneEnterPipBtn");

    function syncBridgeState() {
      var b = bridge();
      group.hidden = !b && !window.FleetWatchAndroid;
      if (envTag) { envTag.textContent = group.hidden ? "Browser" : "Android app"; envTag.classList.toggle("ok", !group.hidden); }
      if (pipRow) {
        var pipSup = call("isPipSupported");
        var supported = pipSup.ok && (pipSup.value === true || pipSup.value === "true");
        pipRow.hidden = !supported;
        if (pipToggle) {
          var pipEn = supported ? call("getPipEnabled") : { ok: false };
          if (pipEn.ok) pipToggle.setAttribute("aria-checked", (pipEn.value === true || pipEn.value === "true") ? "true" : "false");
          pipToggle.disabled = !supported;
        }
        if (pipEnterBtn) pipEnterBtn.disabled = !supported;
        if (pipDesc) pipDesc.textContent = supported ? "Keep Orbis in a floating mini window when you switch apps." : "Android app only";
      }
      if (!toggle) return;
      var r = call("getPageBubblesEnabled");
      if (r.ok) toggle.setAttribute("aria-checked", (r.value === true || r.value === "true") ? "true" : "false");
      toggle.disabled = !r.ok;
      if (desc) desc.textContent = r.ok ? "Show floating page bubbles over other apps." : "Android app only";
    }
    syncBridgeState();
    window.addEventListener("fleetwatchphoneready", syncBridgeState);
    window.addEventListener("fleetwatchandroidready", syncBridgeState);
    setTimeout(syncBridgeState, 400);
    setTimeout(syncBridgeState, 1500);
    var settingsBd = document.getElementById("settingsBackdrop");
    if (settingsBd && typeof MutationObserver === "function") {
      new MutationObserver(function () {
        if (settingsBd.classList.contains("is-open")) syncBridgeState();
      }).observe(settingsBd, { attributes: true, attributeFilter: ["class"] });
    }

    var urlBtn = document.getElementById("fwPhoneServerUrlBtn");
    if (urlBtn) urlBtn.addEventListener("click", function () {
      if (!call("openServerUrl").ok) {
        var inp = document.getElementById("fwServerUrlInput");
        if (inp) {
          try { inp.scrollIntoView({ behavior: "smooth", block: "center" }); inp.focus(); } catch (_) {}
          toast("Edit Server URL in App & Connection");
        } else {
          toast("Server URL is available in the Android app only");
        }
      }
    });
    var reloadBtn = document.getElementById("fwPhoneReloadBtn");
    if (reloadBtn) reloadBtn.addEventListener("click", function () {
      if (!call("reloadPage").ok) { try { location.reload(); } catch (_) {} }
    });
    var apkBtn = document.getElementById("fwPhoneUpdateApkBtn");
    if (apkBtn) apkBtn.addEventListener("click", function () {
      if (!call("updateApk").ok) {
        try { window.open("https://github.com/AriJaeKim/orbis/releases/latest", "_blank", "noopener,noreferrer"); } catch (_) {}
        toast("Opening latest Orbis Android APK release");
      }
    });
    var androidBtn = document.getElementById("fwPhoneAndroidSettingsBtn");
    if (androidBtn) androidBtn.addEventListener("click", function () {
      if (!call("openPhoneSettings").ok) toast("Android Settings is available in the Android app only");
    });
    if (pipEnterBtn) pipEnterBtn.addEventListener("click", function () {
      var r = call("enterPip");
      if (!r.ok || r.value !== true) toast("Picture-in-Picture is unavailable right now");
    });
    if (pipToggle) pipToggle.addEventListener("click", function () {
      syncBridgeState();
      if (pipToggle.disabled) { toast("Picture-in-Picture is available in the Android app only"); return; }
      var next = pipToggle.getAttribute("aria-checked") !== "true";
      var r = call("setPipEnabled", next);
      if (r.ok) { pipToggle.setAttribute("aria-checked", next ? "true" : "false"); }
      else toast("Picture-in-Picture is available in the Android app only");
      syncBridgeState();
    });
    if (toggle) toggle.addEventListener("click", function () {
      syncBridgeState();
      if (toggle.disabled) { toast("Page Bubbles is available in the Android app only"); return; }
      var next = toggle.getAttribute("aria-checked") !== "true";
      var r = call("setPageBubblesEnabled", next);
      if (r.ok) { toggle.setAttribute("aria-checked", next ? "true" : "false"); }
      else toast("Page Bubbles is available in the Android app only");
      syncBridgeState();
    });
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();
})();
