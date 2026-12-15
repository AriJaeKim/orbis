const { test } = require("node:test");
const assert = require("node:assert/strict");
const { existsSync, readFileSync } = require("node:fs");
const { join } = require("node:path");

const ROOT = join(__dirname, "..");
const html = readFileSync(join(ROOT, "web", "index.html"), "utf8");
const embeddedAssetsRs = readFileSync(
  join(ROOT, "rust", "crates", "fw-daemon", "src", "web_host_routes", "web_ui", "embedded_assets.rs"),
  "utf8",
);

test("every linked web/assets/styles/*.css exists, respects 600-line cap, and is embedded in web_ui/embedded_assets.rs", () => {
  const links = [...html.matchAll(/<link\b[^>]*rel="stylesheet"[^>]*href="assets\/(styles\/[^"]+)"[^>]*>/g)]
    .map((m) => m[1]);
  assert.ok(links.length >= 26, `expected >= 26 extracted CSS links, got ${links.length}`);
  const unique = new Set(links);
  assert.equal(unique.size, links.length, "duplicate extracted stylesheet links in web/index.html");
  for (const rel of links) {
    const filePath = join(ROOT, "web", "assets", ...rel.split("/"));
    assert.ok(existsSync(filePath), `missing stylesheet on disk: ${rel}`);
    const body = readFileSync(filePath, "utf8");
    const lines = body.split(/\r?\n/).length - (body.endsWith("\n") ? 1 : 0);
    assert.ok(lines > 0 && lines <= 600, `${rel} has ${lines} lines (must be 1..=600)`);
    assert.ok(
      embeddedAssetsRs.includes(`"${rel}"`),
      `${rel} must be registered in EMBEDDED_WEB_UI_ASSETS in web_ui/embedded_assets.rs for single-file installs`,
    );
  }
});
