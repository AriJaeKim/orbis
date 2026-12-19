import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import test from "node:test";

test("the visualizer loads pinned Three.js and OrbitControls from the same site", t => {
  const root = new URL("../web/", import.meta.url);
  const html = readFileSync(new URL("index.html", root), "utf8");
  const { imports } = JSON.parse(html.match(/<script type="importmap">([\s\S]*?)<\/script>/)[1]);
  const hooks = registerHooks({
    resolve(specifier, context, next) {
      if (!Object.hasOwn(imports, specifier)) return next(specifier, context);
      const path = imports[specifier];
      assert.match(path, /^\/vendor\/three\/[\w.]+\.js$/);
      return { shortCircuit: true, format: "module", url: new URL(path.slice(1), root).href };
    }
  });
  t.after(() => hooks.deregister());
  return Promise.all([import("three"), import("three/addons/controls/OrbitControls.js")])
    .then(([THREE, { OrbitControls }]) => {
      assert.equal(THREE.REVISION, "170");
      const camera = new THREE.PerspectiveCamera();
      camera.position.z = 5;
      const controls = new OrbitControls(camera);
      assert.ok(controls.target instanceof THREE.Vector3);
      assert.equal(controls.getDistance(), 5);
    });
});
