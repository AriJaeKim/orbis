const { test } = require("node:test");
const assert = require("node:assert/strict");
const { existsSync, readFileSync } = require("node:fs");
const { join } = require("node:path");
const { bundle, stylesheetImports } = require("./support/web_page.cjs");

const ROOT = join(__dirname, "..");
const html = readFileSync(join(ROOT, "web", "index.html"), "utf8");
const embeddedAssetsRs = readFileSync(
  join(ROOT, "rust", "crates", "fw-daemon", "src", "web_host_routes", "web_ui", "embedded_assets.rs"),
  "utf8",
);
const embeddedBundlesRs = readFileSync(
  join(ROOT, "rust", "crates", "fw-daemon", "src", "web_host_routes", "web_ui", "embedded_bundles.rs"),
  "utf8",
);
const entries = [...html.matchAll(/<link\b[^>]*rel="stylesheet"[^>]*href="\/?(assets\/[^"]+)"[^>]*>/g)];
const styles = entries.flatMap(([, path]) => [...stylesheetImports(path), path]);
const imported = entries.flatMap(([, path]) => stylesheetImports(path)).map(path => '"/' + path + '"').join("\n");
const bundleNames = [...(html + imported).matchAll(/["']\/assets\/bundles\/([^"']+)["']/g)].map(m => m[1]);

test("every bundle the page names is embedded with the parts its list gives, in order", () => {
  const embedded = new Map([...embeddedBundlesRs.matchAll(/\("bundles\/([^"]+)", (?:JS|CSS), ([\s\S]*?)\.as_bytes\(\)\)/g)]
    .map(([, name, parts]) => [name, [...parts.matchAll(/web\/assets\/bundles\/([^"]+)"/g)].map(m => m[1])]));
  assert.equal(new Set(bundleNames).size, bundleNames.length, "a bundle is loaded twice");
  assert.deepEqual([...embedded.keys()].sort(), [...bundleNames].sort());
  for (const name of bundleNames) {
    const list = readFileSync(join(ROOT, "web/assets/bundles", name), "utf8");
    const parts = [...list.matchAll(/^(?:\/\/|\/\*)#part ([\w./-]+?)(?:\*\/)?\r?$/gm)].map(m => m[1]);
    assert.deepEqual(embedded.get(name), parts.length ? parts : [name], name);
    assert.ok(bundle(name).trim(), "empty bundle " + name);
  }
});

test("the embedded dashboard includes every local stylesheet, script and dynamic import", () => {
  const source = join(ROOT, "rust", "crates", "fw-daemon", "src", "web_host_routes", "web_ui");
  const index = embeddedAssetsRs.match(/EMBEDDED_WEB_UI_INDEX:\s*&\[u8\]\s*=\s*include_bytes!\(\s*"([^"]+)"/);
  assert.ok(index, "missing embedded entry page");
  assert.equal(join(source, index[1]), join(ROOT, "web", "index.html"));

  // Check complete tuples so a test-only string or a mismatched include cannot satisfy coverage.
  const tuple = /\(\s*"([^"]+)",\s*WEB_UI_CONTENT_TYPE_(JS|CSS),\s*include_bytes!\(\s*"([^"]+)"\s*\),?\s*\)/g;
  const assets = new Map();
  for (const [, name, type, file] of embeddedAssetsRs.matchAll(tuple)) {
    assert.ok(!assets.has(name), 'duplicate asset ' + name);
    assets.set(name, { type, file: join(source, file) });
  }
  const text = html + imported + bundleNames.map(name => bundle(name)).join("\n");
  const refs = new Set([...text.matchAll(/["'](?:\.?\/)?assets\/(?!bundles\/)([^"']+)["']/g)].map(m => m[1]));
  for (const name of ["peer_nodes.js", "project_pools.js", "generated/pacing-modes.js", "generated/v1-routes.js", "styles/projects-overhaul.css"]) {
    assert.ok(refs.has(name), "expected dashboard dependency " + name);
  }
  for (const name of refs) {
    const file = join(ROOT, "web", "assets", name);
    const type = name.split(".").at(-1).toUpperCase();
    assert.deepEqual(assets.get(name), { type, file }, "incorrect or missing embedded asset " + name);
    assert.ok(readFileSync(file).length > 0, "empty asset " + name);
  }
});

test("every linked web/assets/styles/*.css exists, respects 600-line cap, and is embedded in web_ui/embedded_assets.rs", () => {
  assert.ok(entries.length <= 18);
  assert.ok(entries.every(m => m.index < html.indexOf("</head>")));
  assert.equal(new Set(styles).size, styles.length);
  const links = styles.filter(path => path.startsWith("assets/styles/")).map(path => path.slice(7));
  assert.ok(links.length >= 34, `expected >= 34 extracted CSS links, got ${links.length}`);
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

test("BL-0015 wave 3 stylesheets (ui-polish-pass2 deferred: its removal makes the base diff exceed the file-size gate) load through the dashboard cascade and stay non-empty", () => {
  const expected = [
    ["fwWaveABCLogoStyle", "wave-abc-logo-a.css"],
    ["fwWaveABCLogoStyleB", "wave-abc-logo-b.css"],
    ["fwOrchThinkingPipelineCss", "orch-thinking-pipeline-a.css"],
    ["fwOrchThinkingPipelineCssB", "orch-thinking-pipeline-b.css"],
    ["fwChatMainDesignSystemCss", "chat-main-design-system-a.css"],
    ["fwChatMainDesignSystemCssB", "chat-main-design-system-b.css"],
    ["fwThemeAndSurfaceParity20261211Css", "theme-surface-parity-20261211-a.css"],
    ["fwThemeAndSurfaceParity20261211CssB", "theme-surface-parity-20261211-b.css"],
  ];
  for (const [id, file] of expected) {
    assert.ok(
      styles.includes(`assets/styles/${file}`),
      `${id} must link assets/styles/${file}`,
    );
    assert.ok(!html.includes(`<style id="${id}">`), `${id} must no longer be an inline <style>`);
    const body = readFileSync(join(ROOT, "web", "assets", "styles", file), "utf8");
    assert.ok(body.trim().length > 0, `${file} must be non-empty`);
  }
});

test("Waves 4 through 6 keep the original IDs, synchronous scripts and embedded dashboard assets", () => {
  const assets = [
    ["paceGoalScript", "pace_goal.js"],
    ["fwAiRoutingScript", "ai_routing.js"],
    ["fwNotifyBubblePrefs", "notify_bubble_prefs.js"],
    ["fwModelSheetAndMobileFixCss", "styles/model-sheet-and-mobile-fix.css"],
    ["fwPinnedBlocksScript", "pinned_blocks.js"],
    ["fwClarifyFlowScript", "clarify_flow.js"],
    ["fwDefaultOverviewSpecScript", "default_overview.js"],
    ["fwOrbisUxFixesScript", "orbis_ux_fixes.js"],
    ["fwSafeAttachMenuScript", "safe_attach_menu.js"],
    ["", "collapsible_bottom_nav.js"],
    ["fwWebviewQuickWinsScript", "webview_quick_wins.js"],
    ["fwOrchThinkingPipelineScript", "orch_thinking_pipeline.js"],
    ["fwPass4PhonePolishCss", "styles/pass4-phone-polish.css"],
    ["fwToolsMicAttach20261210Script", "tools_mic_attach.js"],
    ["fwHeaderAndGesturesPolish20261210Script", "header_and_gestures_polish.js"],
    ["fwEightItemPolish20261210Script", "eight_item_polish.js"],
    ["fwT3VisualsAndSecretsScript", "t3_visuals_and_secrets.js"],
  ];
  let previous = -1;
  let previousCss = -1;
  for (const [id, file] of assets) {
    const attr = id ? ` id="${id}"` : "";
    const isCss = file.endsWith(".css");
    const tag = isCss
      ? `assets/${file}`
      : id === "fwAiRoutingScript"
        ? '<script id="fwAiRoutingScript" defer src="/assets/ai_routing.js" data-auth-url="/v1/providers/auth" data-prompt-url="/v1/prompt"></script>'
        : `<script${attr} defer src="assets/${file}"></script>`;
    const pos = isCss ? styles.indexOf(tag) : html.indexOf(tag);
    if (isCss) {
      assert.equal(styles.filter(path => path === tag).length, 1, tag);
      assert.ok(pos > previousCss, tag);
      previousCss = pos;
    } else {
      assert.equal(html.split(tag).length, 2, tag);
      assert.ok(pos > previous, tag);
      previous = pos;
    }
    if (id && !isCss) assert.equal(html.split(attr).length, 2, id);
    assert.ok(embeddedAssetsRs.includes(`"${file}"`), file);
    const body = readFileSync(join(ROOT, "web", "assets", file), "utf8");
    assert.doesNotMatch(body, /(?<!\r)\n|\r(?!\n)/, file);
    const lines = body.split("\r\n");
    if (lines.at(-1) === "") lines.pop();
    assert.ok(body.trim() && lines.length <= 400, file);
    assert.ok(lines.every(line => line.length <= 200), file);
  }
});

test("BL-0790 keeps all stylesheets and inline styles in <head> and lazy-loads tour and trace orbit CSS", () => {
  const headEnd = html.indexOf("</head>");
  assert.ok(headEnd > 0, "</head> missing");
  const head = html.slice(0, headEnd);
  const body = html.slice(headEnd);
  assert.equal((body.match(/<link\b[^>]*rel=["']stylesheet["']/gi) || []).length, 0, "no body stylesheet links");
  assert.equal((body.match(/<style\b/gi) || []).length, 0, "no body inline style blocks");
  for (const [id, href] of [
    ["fwTourStyle", "/assets/bundles/tour.css"],
    ["fwOrbisTraceOrbitCss", "assets/styles/orbis-trace-orbit-a.css"],
    ["fwOrbisTraceOrbitCssB", "assets/styles/orbis-trace-orbit-b.css"],
  ]) {
    assert.ok(
      head.includes(`<link id="${id}" rel="lazy-style" href="${href}">`),
      `${id} must be rel="lazy-style" in <head>`,
    );
  }
});
