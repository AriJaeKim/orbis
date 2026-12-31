import { vi } from "vitest";

const fs = await vi.importActual<{ readFileSync(path: string, encoding: string): string }>("node:fs");
const { createRequire } = await vi.importActual<{ createRequire(file: string): (id: string) => unknown }>("node:module");
const { dashboardPage, stylesheetImports } = createRequire(import.meta.url)("../../tests/support/web_page.cjs") as {
  dashboardPage(): string;
  stylesheetImports(path: string): string[];
};

export function importedStyles(page: Document, bundleId: string, ...names: string[]): string {
  const href = page.getElementById(bundleId)?.getAttribute("href");
  if (!href) throw new Error("Missing CSS bundle " + bundleId);
  const imports = stylesheetImports(href.replace(/^\//, ""));
  const paths = names.map(name => "assets/styles/" + name + ".css");
  const linked = imports.filter(path => paths.includes(path));
  if (linked.join() !== paths.join()) throw new Error("Unexpected CSS imports in " + bundleId);
  return linked.map(path => fs.readFileSync("../web/" + path, "utf8")).join("\n");
}
// The page with its bundles inline, so tests can cut functions out of it.
export const html: string = dashboardPage();
export function asset(name: string): string {
  return fs.readFileSync("../web/assets/" + name + ".js", "utf8");
}
// Classic scripts share top-level bindings in the dashboard.
export function modelSheetScript() {
  return ["model_sheet_catalog", "model_sheet_gestures", "model_sheet"].map(asset).join("\n");
}
