// @vitest-environment jsdom
import { beforeEach, expect, test, vi } from "vitest";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);
const html = fs.readFileSync("../web/index.html", "utf8");
const part = (start: string, end: string) => {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i + start.length);
  if (i < 0 || j < 0) throw Error(start);
  return html.slice(i, j);
};
const get = (id: string) => document.getElementById(id) as HTMLInputElement;
const root = document.documentElement;
const run = (body: string) => new Function("$", body)(get);
const script = (id: string) => part('<script id="' + id + '">', "</script>").split(">").slice(1).join(">");
const colors = part("function fwClamp(", "function applyThemePaletteVars(");
const input = (el: HTMLInputElement, value: string) => {
  el.value = value;
  el.dispatchEvent(new Event("input", { bubbles: true }));
};
beforeEach(() => {
  localStorage.clear();
  root.removeAttribute("style");
  document.body.innerHTML = part('<div class="settings-page" id="settingsPageAppearance"', '<div class="settings-page" id="settingsPageProviders"');
});

test("generate, save, edit, restore and delete a palette through the theme engine", () => {
  const mount = () => run(colors + part("function mountThemeStudio()", "function isLocalImage(") +
    part("function applyTheme(nextTheme", "function getActiveResolvedTheme") + `
    const state = {}, prefsHydrating = true, normalizePrefThemeId = id => id;
    const CURATED_THEMES = {alabaster:{id:"alabaster",baseMode:"light"}};
    function saveLivePrefs() {}
    function updateThemeUiControls() {}
    function applyThemePaletteVars(t) { document.documentElement.style.setProperty("--accent", t.accent); }
    mountThemeStudio();`);
  mount();
  const original = get("studioAccent").value;
  get("studioGenerate").click();
  expect(get("studioAccent").value).not.toBe(original);
  get("studioName").value = "Forest";
  get("studioSave").click();
  expect(root.dataset.themeId).toBe("custom");
  const accent = root.style.getPropertyValue("--accent");
  expect(accent).toMatch(/^#/);
  get("studioEdit").click();
  input(get("studioBase"), "light");
  get("studioName").value = "Morning";
  get("studioSave").click();
  mount();
  expect(get("studioLibrary").value).toBe("Morning");
  get("studioApply").click();
  expect(root.dataset.theme).toBe("light");
  get("studioDelete").click();
  expect(root.dataset.themeId).toBe("alabaster");
  expect(get("studioApply").disabled).toBe(true);
  expect(JSON.parse(localStorage.getItem("fw.customThemes.v1")!)).toEqual([]);
});

test("working indicator and per-surface controls survive remount", () => {
  const mount = () => run(part('const appPage = document.getElementById("settingsPageAppearance")', 'sel.addEventListener("change", () => setDefaultOrch'));
  mount();
  get("fwThinkingAnimSeg").querySelector<HTMLElement>('[data-anim="bar"]')!.click();
  get("fwSurfaceStyleSeg").querySelector<HTMLElement>('[data-surf="liquid"]')!.click();
  const ranges = get("fwSurfaceStyleCard").querySelectorAll("input");
  input(ranges[0], "81");
  input(ranges[1], "17");
  get("fwSurfaceStyleCard").remove();
  get("fwThinkingAnimCard").remove();
  root.removeAttribute("style");
  mount();
  expect(root.dataset.fwThinking).toBe("bar");
  expect(root.dataset.fwSurface).toBe("liquid");
  expect(root.style.getPropertyValue("--studio-opacity")).toBe("81%");
  expect(root.style.getPropertyValue("--studio-blur")).toBe("17px");
  expect(get("fwThinkingAnimCard").querySelector(".fw-gem-dot.is-working")).toBeTruthy();
});

test("live wallpaper respects reduced motion, intensity and saved speed and fit", () => {
  document.body.insertAdjacentHTML("beforeend", '<div id="fwLiveBgLayer"></div>');
  vi.stubGlobal("matchMedia", () => ({ matches:true, addEventListener() {} }));
  try {
    run(script("studioWallpaperControls"));
    run(script("fwLiveWallpaper20261210Script"));
    get("fwLiveBgPresetGroup").querySelector<HTMLElement>('[data-live-bg-preset="stars"]')!.click();
    input(get("studioSpeed"), "150");
    input(get("fwLiveBgOpacityInput"), "53");
    get("studioFit").value = "contain";
    get("studioFit").dispatchEvent(new Event("change"));
    root.removeAttribute("style");
    run(script("studioWallpaperControls"));
    expect(root.style.getPropertyValue("--studio-speed")).toBe("1.5");
    expect(root.style.getPropertyValue("--studio-fit")).toBe("contain");
    expect(JSON.parse(localStorage.getItem("fw.liveWallpaper.v1")!)).toMatchObject({preset:"stars", opacity:53});
    expect(get("fwLiveBgLayer").style.getPropertyValue("--fw-live-opacity")).toBe("0.53");
    expect(get("fwLiveBgLayer").classList.contains("is-paused")).toBe(true);
  } finally { vi.unstubAllGlobals(); }
});

test("local file guard rejects oversized images and clears a successful upload", async () => {
  document.body.insertAdjacentHTML("beforeend", '<div id="fwBgLayer"></div>');
  run(colors + part("function isLocalImage(", "function hashStringFnv1a(") +
    `const state = {}, normalizeBgStyle = x => x, showToast = () => {}, saveLivePrefs = () => {};
     ${part("const WALLPAPER_STORAGE_KEY =", "// 2 MiB strict local cap")}` +
    part('if ($("settingsWallpaperInput")) {', "// Custom Color Pickers"));
  const picker = get("settingsWallpaperInput");
  const choose = (size: number) => {
    Object.defineProperty(picker, "files", { configurable:true, value:[new File([new Uint8Array(size)], "wall.png", {type:"image/png"})] });
    picker.dispatchEvent(new Event("change"));
  };
  choose(2 * 1024 * 1024 + 1);
  expect(get("settingsWallpaperStatus").textContent).toContain("Too large");
  choose(12);
  await vi.waitFor(() => expect(get("fwBgLayer").style.backgroundImage).toContain("data:image/png"));
  get("settingsClearWallpaperBtn").click();
  expect(localStorage.getItem("fw_live_wallpaper_v1")).toBeNull();
  expect(get("fwBgLayer").style.backgroundImage).toBe("");
});

test("routing and pacing help supports hover, focus, Escape and tap", () => {
  run(script("providerHelpScript") + `
    const auto = document.createElement("button");
    document.body.append(auto, providerHelp("Auto Mode","routing"), providerHelp("Auto pacing","pace",auto));`);
  const button = document.querySelector<HTMLButtonElement>(".studio-help button")!;
  const tip = get(button.getAttribute("aria-describedby")!);
  expect(tip.getAttribute("role")).toBe("tooltip");
  expect(tip.textContent).toMatch(/tool requirements.*capability calibration.*quota headroom.*never 0%.*chat-only/);
  button.dispatchEvent(new Event("pointerenter"));
  expect(tip.hidden).toBe(false);
  button.dispatchEvent(new Event("pointerleave"));
  expect(tip.hidden).toBe(true);
  button.focus();
  expect(tip.hidden).toBe(false);
  button.dispatchEvent(new KeyboardEvent("keydown", { key:"Escape" }));
  expect(tip.hidden).toBe(true);
  button.click();
  expect(tip.hidden).toBe(false);
  document.querySelector<HTMLButtonElement>("body > button")!.focus();
  expect(get("providerTip-pace").hidden).toBe(false);
  expect(get("providerTip-pace").textContent).toMatch(/Maximize Usage.*routine.*complex/);
});
