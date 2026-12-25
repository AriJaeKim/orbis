import { vi } from "vitest";

const fs = await vi.importActual<{ readFileSync(path: string, encoding: string): string }>("node:fs");
const { createRequire } = await vi.importActual<{ createRequire(file: string): (id: string) => unknown }>("node:module");
const { dashboardPage } = createRequire(import.meta.url)("../../tests/support/web_page.cjs") as { dashboardPage(): string };
// The page with its bundles inline, so tests can cut functions out of it.
export const html: string = dashboardPage();
export function asset(name: string): string {
  return fs.readFileSync("../web/assets/" + name + ".js", "utf8");
}
// Classic scripts share top-level bindings in the dashboard.
export function modelSheetScript() {
  return ["model_sheet_catalog", "model_sheet_gestures", "model_sheet"].map(asset).join("\n");
}
