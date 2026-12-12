const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const source = html.slice(html.indexOf("  const PINCH_MS ="), html.indexOf("  // Smooth pointer-driven dragging"));
const pill = { left: 12, top: 330, width: 400, height: 130 };

function fixture(bubble, reduced = false) {
  const classes = new Set();
  const animations = [];
  let expanded = "false", resize, reads = 0;
  function animate(frames, timing) {
    const animation = { frames, timing, reverse() { this.reversed = true; }, cancel() { this.cancelled = true; } };
    animations.push(animation);
    return animation;
  }
  const orb = { animate, setAttribute(_, value) { expanded = value; }, getAttribute() { return expanded; } };
  const nav = {
    animate, children: [orb, { animate }],
    classList: {
      add(...names) { names.forEach(name => classes.add(name)); },
      remove(name) { classes.delete(name); },
      toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
    },
    getBoundingClientRect() { reads++; return classes.has("is-pill-open") ? pill : bubble; },
  };
  const win = {
    innerWidth: 424, CSS: { supports: () => true }, matchMedia: () => ({ matches: reduced }),
    addEventListener(_, handler) { resize = handler; },
  };
  const doc = { body: { classList: { toggle() {} } }, getElementById: () => ({ textContent: "Auto" }) };
  const set = new Function("window", "document", "nav", "orbBtn", "mode", source + "\nreturn setPillOpen;")(
    win, doc, nav, orb, { setAttribute() {} });
  return { nav, classes, animations, set, resize, reads: () => reads };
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
