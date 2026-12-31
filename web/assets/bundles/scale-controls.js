
/* Appearance > Font Size + Menu Size controls. Config, clamp and boot apply live in #fwScaleBoot (window.FW_UI_SCALE). */
(function () {
  "use strict";
  const S = window.FW_UI_SCALE;
  const groups = Array.from(document.querySelectorAll(".fw-scale-group[data-fw-scale]"));
  if (!S || !groups.length) return;
  if (!S.enabled()) { groups.forEach((g) => { g.hidden = true; }); S.applyAll(null); return; }
  const PCT = 100;
  const pct = (v) => Math.round(v * PCT) + "%";
  let state = S.read();
  const views = {};

  function save() {
    try { localStorage.setItem(S.CFG.key, JSON.stringify({ font: state.font, menu: state.menu })); } catch (_) {}
  }
  function paint(kind) {
    const v = views[kind];
    if (!v) return;
    const val = state[kind];
    v.badge.textContent = pct(val);
    v.out.textContent = pct(val);
    v.range.value = String(Math.round(val * PCT));
    v.range.setAttribute("aria-valuetext", pct(val));
    v.buttons.forEach((b) => {
      const on = Math.abs(Number(b.dataset.value) - val) < S.CFG[kind].step / 2;
      b.classList.toggle("is-active", on);
      b.setAttribute("aria-pressed", on ? "true" : "false");
    });
    v.reset.disabled = val === S.CFG[kind].def;
  }
  function set(kind, value, persist) {
    if (!S.CFG[kind]) return;
    state[kind] = S.clamp(kind, value);
    S.applyAll(state);
    paint(kind);
    if (persist !== false) save();
  }

  groups.forEach((g) => {
    const kind = g.dataset.fwScale;
    const cfg = S.CFG[kind];
    if (!cfg) return;
    const host = g.querySelector("[data-fw-scale-presets]");
    const buttons = cfg.presets.map((p) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "seg-btn";
      b.dataset.value = String(p.value);
      const name = document.createElement("span");
      name.textContent = p.label;
      const sub = document.createElement("span");
      sub.className = "seg-btn-sub";
      sub.textContent = pct(p.value);
      b.append(name, sub);
      b.setAttribute("aria-label", p.label + " " + pct(p.value));
      b.addEventListener("click", () => set(kind, p.value));
      host.appendChild(b);
      return b;
    });
    const range = g.querySelector("[data-fw-scale-range]");
    range.min = String(Math.round(cfg.min * PCT));
    range.max = String(Math.round(cfg.max * PCT));
    range.step = String(Math.round(cfg.step * PCT)) || "1";
    range.addEventListener("input", () => set(kind, Number(range.value) / PCT));
    const reset = g.querySelector("[data-fw-scale-reset]");
    reset.addEventListener("click", () => set(kind, cfg.def));
    views[kind] = { badge: g.querySelector("[data-fw-scale-badge]"), out: g.querySelector("[data-fw-scale-val]"), range, buttons, reset };
    paint(kind);
  });

  // Another tab changed the setting: follow it.
  window.addEventListener("storage", (ev) => {
    if (ev.key !== S.CFG.key && ev.key !== S.CFG.offKey) return;
    if (!S.enabled()) { S.applyAll(null); return; }
    state = S.read();
    S.applyAll(state);
    Object.keys(views).forEach(paint);
  });

  S.set = set;
  S.get = () => ({ font: state.font, menu: state.menu });
})();
