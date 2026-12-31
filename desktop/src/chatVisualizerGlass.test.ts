// @vitest-environment jsdom
import { expect, it } from "vitest";
import { html as dashboardHtml } from "./webDashboardFixture";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);
const html = dashboardHtml;
const themeParityCss = (fs.readFileSync("../web/assets/styles/theme-surface-parity-20261211-a.css", "utf8") as string)
  + "\n" + (fs.readFileSync("../web/assets/styles/theme-surface-parity-20261211-b.css", "utf8") as string);
const layer = themeParityCss.split("@layer ultra-clear {")[1];

it.each(["ultra_clear", "transparent"])("keeps Chats and Visualizer glass on %s", mode => {
  const root = document.documentElement;
  root.dataset.fwSurface = mode;
  const rules = [...layer.matchAll(/([^{}]+)\{([^{}]+)\}/g)].filter(([, selectors]) =>
    selectors.includes(" body :where(") && root.matches(selectors.slice(selectors.indexOf(":root"), selectors.indexOf(" body ")))
  );
  const findRule = (selector: string) => rules.find(([, list]) =>
    list.split("body :where(")[1].split(/,\s*|\s+:is\(|\s*\)+/).map(s => s.trim()).includes(selector)
  )?.[2];
  for (const target of ["#orchPage .orch-top", ".fw-chats-header", ".fw-chats-main",
    ".orb-stage-canvas-wrap", ".orb-stage-footer", ".orb-legend-badge", ".orb-mode-btn",
    ".orb-node-row", "#orbInspectorPanel", "#fwOrbDirectoryDetails"]) {
    const style = findRule(target);
    expect(style, target).toContain("background: var(--u-card) !important");
    expect(style).toContain("border: 1px solid var(--u-line) !important");
    expect(style).toMatch(/\sbackdrop-filter: var\(--u-surface-blur\) !important/);
    expect(style).toContain("-webkit-backdrop-filter: var(--u-surface-blur) !important");
  }
  for (const target of [".fw-chats-shell", "#orchPageOverlay", "#orchPage", "#orchStream",
    ".orb-app", ".orb-workspace", ".orb-console", ".orb-stage-canvas-wrap canvas"]) {
    expect(findRule(target), target).toContain("background: transparent !important");
  }
});

it("keeps the selected shell and directory independently collapsible", () => {
  const aside = document.createElement("aside");
  aside.innerHTML = html.split('<aside class="orb-console"')[1].split("</aside>")[0].replace(/^[^>]*>/, "");
  const shell = aside.querySelector(":scope > #orbInspectorPanel")!;
  const toggle = shell.querySelector('button[data-min-target="orbit-inspector"]')!;
  expect(shell.querySelector("#orb-insp-shell")?.textContent).toMatch(/CORE.*SHELL/);
  expect(shell.querySelector("#" + toggle.getAttribute("aria-controls"))).toBeTruthy();
  const directory = aside.querySelector<HTMLDetailsElement>(":scope > details#fwOrbDirectoryDetails")!;
  const summary = directory.querySelector("summary")!;
  expect(summary.textContent).toContain("Fleet Nodes Directory");
  summary.click();
  expect(directory.open).toBe(true);
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
});
