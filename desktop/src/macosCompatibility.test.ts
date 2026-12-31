import { readCss } from "./__tests__/readCss";
import { beforeAll, expect, it, vi } from "vitest";
import { html as dashboardHtml } from "./webDashboardFixture";

let html: string;
let read: (file: string) => string;
beforeAll(async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  read = (file) => fs.readFileSync(file, "utf8");
  html = dashboardHtml;
});

it.each(["sc", "mount"])("zooms %s with Command or Control and leaves ordinary scrolling alone", (target) => {
  const start = html.indexOf(target + '.addEventListener("wheel", (ev) => {');
  expect(start).toBeGreaterThan(0);
  const end = html.indexOf("}, { passive: false });", start);
  expect(end).toBeGreaterThan(start);
  const handler = html.slice(start, end + 1).split('"wheel", ')[1];
  const zoom = vi.fn();
  const wheel = new Function("applySwimlaneZoom", "set", "swimlaneZoom", "zoom",
    "return " + handler)(zoom, zoom, 1, 1);
  const preventDefault = vi.fn();
  wheel({ deltaY: -1, preventDefault });
  expect(zoom).not.toHaveBeenCalled();
  expect(preventDefault).not.toHaveBeenCalled();
  for (const key of ["metaKey", "ctrlKey"]) {
    wheel({ [key]: true, deltaY: -1, preventDefault });
  }
  expect(preventDefault).toHaveBeenCalledTimes(2);
  expect(zoom).toHaveBeenCalledTimes(2);
  expect(zoom.mock.calls[0][0]).toBeGreaterThan(1);
  expect(zoom.mock.calls[1]).toEqual(zoom.mock.calls[0]);
});

it("pairs backdrop filters with identical WebKit values, including resets", async () => {
  const styles = Array.from(html.matchAll(/<style\b[^>]*>([\s\S]*?)<\/style>/gi), m => m[1]);
  styles.push(await readCss("components/theme-studio/theme-studio.css"),
    read("src/components/orbis-flowchart/orbisFlowchart.css"),
    read("../web/assets/styles/model-sheet-and-mobile-fix.css"),
    read("../web/assets/styles/theme-surface-parity-20261211-a.css"),
    read("../web/assets/styles/theme-surface-parity-20261211-b.css"));
  let checked = 0;
  for (const css of styles) {
    for (const [, block] of css.matchAll(/\{([^{}]+)\}/g)) {
      const value = block.match(/(?:^|;)\s*backdrop-filter:\s*([^;]+)/)?.[1]?.trim();
      if (!value) continue;
      expect(block.match(/-webkit-backdrop-filter:\s*([^;]+)/)?.[1]?.trim(), block).toBe(value);
      checked++;
    }
  }
  expect(checked).toBeGreaterThan(0);
});

it("includes a native macOS icon in the desktop bundle", () => {
  const bundle = JSON.parse(read("src-tauri/tauri.conf.json")).bundle;
  const icon = bundle.icon.find((file: string) => file.endsWith(".icns"));
  expect(read("src-tauri/" + icon).slice(0, 4)).toBe("icns");
});

it("uses the same paired glass recipe for Ultra Clear cards and overlays", () => {
  const themeParityCss = read("../web/assets/styles/theme-surface-parity-20261211-a.css")
    + "\n" + read("../web/assets/styles/theme-surface-parity-20261211-b.css");
  const layer = themeParityCss.split("@layer ultra-clear {")[1];
  const [selectors, declarations] = layer.split("}", 1)[0].split("{");
  const scope = ':root[data-fw-surface="ultra_clear"] body :where(';
  expect(selectors.trim().startsWith(scope)).toBe(true);
  const targets = selectors.trim().slice(scope.length, -1).split(",").map(s => s.trim());
  expect(targets).toEqual(expect.arrayContaining([
    ".panel", ".fw-proj-card", ".setting-group", ".provider-card", "#fwMainConsoleLiveFeed",
    "#fwOrchOutputs", "#promptComposer", ".orch-compose-card", ".fw-chats-sidebar",
    ".inbox-drawer", ".fw-sb-workers-pane", ".settings-sheet", "#fwModelSheet .fw-ms-panel",
    ".fw-cmd-modal", "dialog[open]", ".app-header", ".bottom-nav.is-pill-open", ".attach-chip",
  ]));
  expect(declarations).toContain("background: var(--u-card) !important;");
  expect(declarations).toContain("border: 1px solid var(--u-line) !important;");
  expect(declarations).toMatch(/backdrop-filter: (var\(--u-surface-blur\) !important);\s*-webkit-backdrop-filter: \1;/);
});
