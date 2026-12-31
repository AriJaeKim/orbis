
/* Appearance > Font Size + Menu Size: shared config and boot-time apply (UI lives in #fwScaleControls).
   Saved per device in localStorage fw_ui_scale_v1 = {"font": 1, "menu": 1}.
   Off switch: localStorage fw_ui_scale_disabled_v1 = "1" (controls hidden, everything at 100%). */
(function () {
  "use strict";
  var CFG = {
    key: "fw_ui_scale_v1",
    offKey: "fw_ui_scale_disabled_v1",
    font: {
      prop: "--fw-font-scale", min: 0.9, max: 1.4, step: 0.01, def: 1,
      presets: [{ label: "Small", value: 0.9 }, { label: "Default", value: 1 }, { label: "Large", value: 1.15 }, { label: "XL", value: 1.3 }]
    },
    menu: {
      prop: "--fw-menu-scale", min: 0.9, max: 1.3, step: 0.01, def: 1,
      presets: [{ label: "Compact", value: 0.9 }, { label: "Standard", value: 1 }, { label: "Large", value: 1.15 }, { label: "XL", value: 1.3 }]
    }
  };
  function enabled() {
    try { return localStorage.getItem(CFG.offKey) !== "1"; } catch (_) { return true; }
  }
  function clamp(kind, v) {
    var c = CFG[kind], n = Number(v);
    if (!isFinite(n)) return c.def;
    n = Math.min(c.max, Math.max(c.min, n));
    return Number((Math.round(n / c.step) * c.step).toFixed(4)); /* drop float noise (1.3000000000000003) */
  }
  function read() {
    var out = { font: CFG.font.def, menu: CFG.menu.def };
    try {
      var v = JSON.parse(localStorage.getItem(CFG.key) || "null");
      if (v && typeof v === "object") {
        if (v.font != null) out.font = clamp("font", v.font);
        if (v.menu != null) out.menu = clamp("menu", v.menu);
      }
    } catch (_) {}
    return out;
  }
  function applyAll(state) {
    var st = document.documentElement.style;
    ["font", "menu"].forEach(function (k) {
      var v = state && state[k] != null ? clamp(k, state[k]) : CFG[k].def;
      if (v === CFG[k].def) st.removeProperty(CFG[k].prop); else st.setProperty(CFG[k].prop, String(+v.toFixed(2)));
    });
    window.dispatchEvent(new Event("fw-ui-scale-change"));
  }
  if (enabled()) applyAll(read());
  window.FW_UI_SCALE = { CFG: CFG, enabled: enabled, clamp: clamp, read: read, applyAll: applyAll };
})();
