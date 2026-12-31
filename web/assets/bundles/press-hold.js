
/* fw-press-hold:begin */
// Press-and-hold on Pointer Events: fires once after holdMs within slopPx; the release click is swallowed; ContextMenu / Shift+F10 fire it.
function fwCreatePressHold(opts) {
  const o = opts || {}, root = o.root || document, doc = root.ownerDocument || root, win = o.window || doc.defaultView || window;
  const holdMs = o.holdMs > 0 ? o.holdMs : 450, slopPx = o.slopPx >= 0 ? o.slopPx : 10, clickGraceMs = o.clickGraceMs > 0 ? o.clickGraceMs : 400;
  const pointerTypes = Array.isArray(o.pointerTypes) ? o.pointerTypes : null, nav = win.navigator;
  const find = typeof o.find === "function" ? o.find : () => null, findKey = typeof o.findKey === "function" ? o.findKey : find;
  const onHold = typeof o.onHold === "function" ? o.onHold : () => {}, now = typeof o.now === "function" ? o.now : () => Date.now();
  const timers = o.timers || { set: (fn, ms) => win.setTimeout(fn, ms), clear: (id) => win.clearTimeout(id) };
  const vibrate = o.vibrate === false ? null : (typeof o.vibrate === "function" ? o.vibrate : () => { try { if (nav && nav.vibrate) nav.vibrate(18); } catch (_) {} });
  // swallow: the click that ends a fired hold; cancelledBy: the second pointer's pointerdown that already cancelled.
  let press = null, swallow = null, cancelledBy = null;
  const flashTimers = new Set(), listeners = [];
  const on = (target, type, fn, options) => {
    if (!target || typeof target.addEventListener !== "function") return;
    target.addEventListener(type, fn, options); listeners.push([target, type, fn, options]);
  };
  const setPressing = (el, pressing) => {
    if (!el || !el.classList) return;
    if (pressing && el.style && el.style.setProperty) el.style.setProperty("--fw-hold-ms", holdMs + "ms");
    el.classList[pressing ? "add" : "remove"]("fw-hold-pressing");
  };
  const cancel = () => {
    if (!press) return;
    if (press.timer != null) timers.clear(press.timer);
    setPressing(press.el, false); press = null; watchOthers(false);
  };
  const onOther = (e) => { if (press && e.pointerId !== press.pointerId) { cancelledBy = e; cancel(); } };
  const watchOthers = (add) => doc[add ? "addEventListener" : "removeEventListener"]("pointerdown", onOther, true);
  const fire = (el, source, event) => {
    if (el && el.classList) {
      el.classList.add("fw-hold-fired");
      const id = timers.set(() => { flashTimers.delete(id); el.classList.remove("fw-hold-fired"); }, 400); flashTimers.add(id);
    }
    if (vibrate) vibrate(); onHold(el, { source: source, event: event });
  };
  on(root, "pointerdown", (e) => {
    if (e === cancelledBy) return; // a second finger (pinch, two-finger scroll) is never a hold
    if (press) { if (e.pointerId !== press.pointerId) cancel(); return; }
    swallow = null; // a new gesture: the click that ended the last one is already dispatched
    const type = e.pointerType || "mouse";
    if (e.isPrimary === false || (type === "mouse" && e.button !== 0) || (pointerTypes && pointerTypes.indexOf(type) < 0)) return;
    const el = find(e.target, e); if (!el) return;
    const p = { pointerId: e.pointerId, el: el, x: e.clientX || 0, y: e.clientY || 0, timer: null };
    press = p; watchOthers(true); setPressing(el, true);
    p.timer = timers.set(() => {
      if (press !== p) return;
      press = null; watchOthers(false); setPressing(p.el, false);
      swallow = { pointerId: p.pointerId, until: Infinity };
      fire(p.el, "pointer", e);
    }, holdMs);
  }, { passive: true });
  on(root, "pointermove", (e) => {
    if (!press || e.pointerId !== press.pointerId) return;
    const dx = (e.clientX || 0) - press.x, dy = (e.clientY || 0) - press.y;
    if (dx * dx + dy * dy > slopPx * slopPx) cancel();
  }, { passive: true });
  const onEnd = (e) => {
    if (swallow && swallow.until === Infinity && e.pointerId === swallow.pointerId) swallow.until = now() + clickGraceMs;
    if (press && e.pointerId === press.pointerId) cancel();
  };
  on(root, "pointerup", onEnd, { passive: true }); on(root, "pointercancel", onEnd, { passive: true });
  on(root, "click", (e) => {
    if (!swallow || !(e.detail > 0)) return; // a keyboard click (detail 0) is never the hold's release click
    const live = now() <= swallow.until; swallow = null; if (!live) return;
    e.preventDefault(); e.stopPropagation();
    if (typeof e.stopImmediatePropagation === "function") e.stopImmediatePropagation();
  }, true);
  // Android raises contextmenu on a long touch; while a hold is pending or just fired it is the hold's.
  on(root, "contextmenu", (e) => { if (press || (swallow && now() <= swallow.until)) e.preventDefault(); }, true);
  on(root, "keydown", (e) => {
    if (e.key === "Escape") { cancel(); return; }
    const el = (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) ? findKey(e.target) : null;
    if (!el) return;
    e.preventDefault(); cancel(); fire(el, "keyboard", e);
  }, false);
  on(doc, "scroll", cancel, { passive: true, capture: true });
  on(doc, "visibilitychange", () => { if (!doc.visibilityState || doc.visibilityState === "hidden") cancel(); }, false);
  on(win, "blur", cancel, false);
  return { cancel: cancel, isPressing: () => Boolean(press), destroy() {
    cancel(); swallow = null; flashTimers.forEach((id) => timers.clear(id)); flashTimers.clear();
    while (listeners.length) { const [t, type, fn, options] = listeners.pop(); t.removeEventListener(type, fn, options); }
  } };
}
window.__fwCreatePressHold = fwCreatePressHold;
/* fw-press-hold:end */
