const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const nav = fs.readFileSync(path.join(__dirname, "../web/assets/collapsible_bottom_nav.js"), "utf8");
const start = nav.indexOf("  const ORB_POS_KEY =");
const source = nav.slice(start, nav.indexOf("})();", start));
const pill = { left: 12, top: 330, width: 400, height: 130 };

function fixture(bubble, reduced = false) {
  const classes = new Set();
  const animations = [];
  let expanded = "false", reads = 0, scale = 1, drawerChanged;
  const timers = new Map(), body = new Set(), styles = {};
  const element = { addEventListener() {}, setAttribute() {}, querySelector() {} };
  const sidebar = { classList: new Set(["is-open"]) };
  sidebar.classList.contains = name => sidebar.classList.has(name);
  function animate(frames, timing) {
    const animation = { frames, timing, reverse() { this.reversed = true; }, cancel() { this.cancelled = true; } };
    animations.push(animation);
    return animation;
  }
  const orb = { ...element, animate, setAttribute(_, value) { expanded = value; }, getAttribute() { return expanded; } };
  const nav = {
    ...element, addEventListener(name, handler) { this[name] = handler; }, querySelector: () => element,
    style: { setProperty(key, value) { styles[key] = parseFloat(value); } },
    animate, children: [orb, { animate }],
    classList: {
      add(...names) { names.forEach(name => classes.add(name)); },
      contains: name => classes.has(name),
      remove(name) { classes.delete(name); },
      toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
    },
    getBoundingClientRect() { reads++; return classes.has("is-pill-open") ? pill : bubble; },
  };
  const win = {
    innerWidth: 424, innerHeight: 800, CSS: { supports: () => true }, matchMedia: () => ({ matches: reduced }),
    addEventListener(name, handler) { this[name] = handler; },
  };
  const inspector = { getBoundingClientRect: () => ({ width: 0 }) };
  const doc = {
    querySelector: selector => selector === "#orbInspectorPanel .fw-head-right" ? inspector : null,
    body: { classList: { toggle() {}, add: name => body.add(name), remove: name => body.delete(name) } },
    getElementById: id => id === "fwChatsSidebar" ? sidebar : id === "orchCompose" ? null : element,
    addEventListener: win.addEventListener,
  };
  const env = {
    window: win, document: doc, nav, orbBtn: orb, closeBtn: element,
    getComputedStyle: () => ({ getPropertyValue: key => key === "--fw-menu-scale" ? String(scale) : "" }),
    localStorage: { getItem: () => null, setItem() {} },
    MutationObserver: class { constructor(fn) { drawerChanged = fn; } observe() {} },
    setTimeout(fn, ms) { timers.set(fn, ms); return fn; },
    clearTimeout(fn) { timers.delete(fn); },
  };
  const api = new Function(...Object.keys(env), source + "\nreturn { set: setPillOpen, clampOrbPos, loadSavedOrbPos };")(
    ...Object.values(env));
  return { ...api, nav, classes, animations, resize: win.resize, reads: () => reads,
    win, doc, body, timers, styles, sidebar, inspector, drawerChanged, storage: env.localStorage,
    zoom(value) { scale = value; } };
}

test("pinches in place, then lands on the current dragged orb even after menu zoom", () => {
  const bubble = { left: 340, top: 600, width: 65, height: 65 };
  const f = fixture(bubble);
  f.set(true);
  assert.equal(f.animations[0].timing.direction, "reverse");
  f.animations[0].onfinish();
  bubble.left = 15;
  bubble.top = 20;
  f.set(false);
  const motion = f.animations[3];
  const [start, pinch, end] = motion.frames;
  assert.equal(start.translate, pinch.translate);
  assert.equal(pinch.scale, "1");
  assert.ok(pinch.offset > 0 && pinch.offset < 1);
  const inset = frame => parseFloat(frame.clipPath.match(/inset\(0 ([\d.]+)% round/)[1]) / 100;
  assert.ok(inset(pinch) > 0 && inset(pinch) < inset(end));
  const [x, y] = end.translate.split(" ").map(parseFloat);
  assert.ok(Math.abs(pill.left + pill.width * (0.5 + x / 100) - bubble.left - bubble.width / 2) < 1e-6);
  assert.ok(Math.abs(pill.top + pill.height * (0.5 + y / 100) - bubble.top - bubble.height / 2) < 1e-6);
  assert.equal(pill.height * end.scale, bubble.height);
  assert.ok(Math.abs(pill.width * (1 - 2 * inset(end)) * end.scale - bubble.width) < 1e-6);
  assert.equal(f.nav.inert, true);
  motion.onfinish();
  assert.equal(f.nav.inert, false);
  assert.equal(f.classes.size, 0);
  assert.ok(f.animations.every(a => a.cancelled));
  assert.equal(f.reads(), 4);
});

test("interrupting an open reverses in place and resize clears every effect", () => {
  const f = fixture({ left: 320, top: 500, width: 50, height: 50 });
  f.set(true);
  f.set(false);
  assert.ok(f.animations.every(a => a.reversed));
  assert.equal(f.reads(), 2);
  f.resize();
  assert.ok(f.animations.every(a => a.cancelled));
  assert.equal(f.classes.size, 0);
  f.set(true);
  f.animations[0].oncancel();
  assert.ok(f.classes.has("is-pill-morphing"));
});

test("reduced motion switches immediately without measuring or animating", () => {
  const f = fixture(null, true);
  f.set(true);
  assert.ok(f.classes.has("is-pill-open"));
  f.set(false);
  assert.equal(f.classes.size, 0);
  assert.equal(f.reads(), 0);
  assert.equal(f.animations.length, 0);
});

test("zoomed saved positions stay visible through viewport changes and dragging", () => {
  const f = fixture({ left: 100, top: 200, width: 62.5, height: 62.5 });
  const scale = 1.25;
  f.zoom(scale);
  const { x, y } = f.clampOrbPos(999, 999);
  assert.ok((x + 50) * scale <= f.win.innerWidth);
  assert.ok((y + 50) * scale <= f.win.innerHeight);
  f.storage.getItem = () => '{"rx":1,"ry":1}';
  f.loadSavedOrbPos();
  for (const event of ["fw-ui-scale-change", "orientationchange", "pageshow", "resize"]) {
    f.win.innerWidth -= 20;
    f.win.innerHeight -= 30;
    f.win[event]();
    assert.ok((f.styles["--fw-orb-x"] + 50) * scale <= f.win.innerWidth);
    assert.ok((f.styles["--fw-orb-y"] + 50) * scale <= f.win.innerHeight);
  }
  f.nav.pointerdown({ clientX: 110, clientY: 210 });
  f.win.pointermove({ clientX: 135, clientY: 235, preventDefault() {} });
  f.win.pointerup({});
  f.win.pageshow();
  assert.equal(f.styles["--fw-orb-x"], 100);
  assert.equal(f.styles["--fw-orb-y"], 180);
  f.zoom(0);
  assert.deepEqual(f.clampOrbPos(999, 999), { x: f.win.innerWidth - 60, y: f.win.innerHeight - 60 });
});

test("Orbit keeps the inspector controls clear on drop, restore, scroll and zoom", () => {
  const f = fixture({ left: 290, top: 680, width: 50, height: 50 });
  f.win.innerWidth = 360;
  const controls = { left: 173, right: 279, top: 750, bottom: 780, width: 106 };
  f.inspector.getBoundingClientRect = () => controls;
  const clear = (scale = 1) => {
    const x = f.styles["--fw-orb-x"] * scale, y = f.styles["--fw-orb-y"] * scale;
    assert.ok(x >= 0 && x + 50 * scale <= f.win.innerWidth);
    assert.ok(x >= controls.right || x + 50 * scale <= controls.left ||
      y >= controls.bottom || y + 50 * scale <= controls.top);
  };
  f.nav.pointerdown({ clientX: 315, clientY: 705 });
  f.win.pointermove({ clientX: 210, clientY: 765, preventDefault() {} });
  f.win.pointerup({});
  clear();
  f.storage.getItem = () => '{"rx":0.6,"ry":0.99}';
  f.loadSavedOrbPos();
  f.win.pageshow();
  clear();
  controls.top = 500;
  controls.bottom = 530;
  f.doc.scroll({ target: { contains: () => true } });
  assert.equal(f.styles["--fw-orb-x"], 186);
  controls.top = 750;
  controls.bottom = 780;
  f.doc.scroll({ target: { contains: () => true } });
  clear();
  f.zoom(1.3);
  f.win.resize();
  clear(1.3);
});

test("a dropped finish callback cannot leave the closing orb hidden or inert", () => {
  for (const event of ["watchdog", "visibilitychange", "pageshow", "fw-tab-change", "drawer"]) {
    const f = fixture({ left: 320, top: 500, width: 50, height: 50 });
    f.set(true);
    f.set(false);
    assert.equal(f.nav.inert, true);
    assert.deepEqual([...f.timers.values()], [610]);
    if (event === "watchdog") [...f.timers.keys()][0]();
    else if (event === "visibilitychange") {
      f.doc.hidden = true;
      f.doc.visibilitychange();
    } else {
      f.classes.add("is-scroll-hidden");
      if (event === "drawer") {
        f.sidebar.classList.delete("is-open");
        f.drawerChanged();
      } else f.win[event]();
    }
    assert.equal(f.nav.inert, false, event);
    assert.ok(f.animations.every(a => a.cancelled), event);
    assert.equal(f.classes.size, 0, event);
    assert.equal(f.timers.size, 0, event);
  }
});

test("missing focusout recovers without revealing the orb over an active draft", () => {
  const f = fixture(null, true);
  for (const event of [f.doc.visibilitychange, f.win["fw-tab-change"], f.resize, f.doc.pointerdown]) {
    f.doc.activeElement = { id: "orchDraft" };
    f.doc.focusin({ target: f.doc.activeElement });
    f.resize();
    assert.ok(f.body.has("fw-composer-focused"));
    f.doc.activeElement = null;
    event({ target: { closest: () => null } });
    assert.ok(!f.body.has("fw-composer-focused"));
  }
});
