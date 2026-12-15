import { vi } from "vitest";

const fs = await vi.importActual<{ readFileSync(path: string, encoding: string): string }>("node:fs");
export const html: string = fs.readFileSync("../web/index.html", "utf8");
export function asset(name: string): string {
  return fs.readFileSync("../web/assets/" + name + ".js", "utf8");
}
// Classic scripts share top-level bindings in the dashboard.
export function modelSheetScript() {
  return ["model_sheet_catalog", "model_sheet_gestures", "model_sheet"].map(asset).join("\n");
}
