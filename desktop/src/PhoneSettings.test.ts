// @vitest-environment jsdom
import { beforeAll, expect, it } from "vitest";

let html: string;
beforeAll(async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  html = fs.readFileSync("../web/index.html", "utf8");
});

function mount(bridge?: string) {
  const doc = document.implementation.createHTMLDocument();
  const start = html.indexOf('<div class="settings-page is-active" id="settingsPageGeneral"');
  doc.body.innerHTML = html.slice(start, html.indexOf("PAGE 2: APPEARANCE", start));
  const panel = doc.getElementById("settingsPageGeneral")!;
  const group = doc.getElementById("fwPhoneSettingsGroup")!;
  const app = new EventTarget();
  if (bridge) Object.assign(app, { [bridge]: {} });
  const script = html.match(/<script id="fwPhoneSettings20261210">([\s\S]*?)<\/script>/)![1];
  const init = () => {
    new Function("window", "document", "setTimeout", script)(app, doc, () => {});
    doc.dispatchEvent(new Event("DOMContentLoaded"));
  };
  return { panel, group, app, init };
}

it("keeps Phone Settings hidden at the end of General in browsers", () => {
  const { panel, group, app, init } = mount();
  expect(panel.lastElementChild).toBe(group);
  expect(group.hidden).toBe(true);
  init();
  app.dispatchEvent(new Event("fleetwatchandroidready"));
  expect(group.hidden).toBe(true);
});

for (const bridge of ["FleetWatchPhone", "FleetWatchAndroid"]) {
  it("shows Phone Settings when " + bridge + " is already available", () => {
    const { group, init } = mount(bridge);
    init();
    expect(group.hidden).toBe(false);
  });

  it("reveals Phone Settings when " + bridge + " becomes ready", () => {
    const { group, app, init } = mount();
    init();
    expect(group.hidden).toBe(true);
    Object.assign(app, { [bridge]: {} });
    app.dispatchEvent(new Event(bridge.toLowerCase() + "ready"));
    expect(group.hidden).toBe(false);
  });
}
