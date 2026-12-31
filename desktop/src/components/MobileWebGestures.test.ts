// @vitest-environment jsdom
import { fireEvent } from "@testing-library/react";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { html as dashboardHtml } from "../webDashboardFixture";

let html: string;
let settingsSections: string;
let page: Document;
beforeAll(async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  html = dashboardHtml;
  page = new DOMParser().parseFromString(html, "text/html");
  const script = page.getElementById("fwSettingsSectionsScript")!;
  settingsSections = fs.readFileSync("../web/" + script.getAttribute("src"), "utf8");
});
afterEach(() => {
  document.body.replaceChildren();
  vi.useRealTimers();
});

function section(start: string, end: string, source = html) {
  const from = source.indexOf(start);
  const to = source.indexOf(end, from);
  if (from < 0 || to < 0) throw new Error("Missing web section " + start);
  return source.slice(from, to);
}

// Let real touch events bubble through the sheet to the window, with navigation stubbed.
function setup(...ids: string[]) {
  const frame = document.body.appendChild(document.createElement("iframe"));
  const doc = frame.contentDocument!;
  const win = {
    innerWidth: 390,
    addEventListener: frame.contentWindow!.addEventListener.bind(frame.contentWindow),
    removeEventListener: frame.contentWindow!.removeEventListener.bind(frame.contentWindow),
    location: { href: "https://example.test/", reload: vi.fn() },
    setInterval: vi.fn(),
    setTimeout, clearTimeout,
    requestAnimationFrame: vi.fn(),
  };
  for (const id of ids) doc.body.append(page.getElementById(id)!.cloneNode(true));
  const byId = (id: string) => doc.getElementById(id)!;
  const run = (script: string, fetch = vi.fn()) =>
    new Function("document", "window", "$", "fetch", "fwVisibleInterval", "fwStopInterval", script)(
      doc, win, byId, fetch, win.setInterval, vi.fn(),
    );
  run(section("(function installPullToRefresh()", "  let projects = loadProjects()"));
  return { doc, win, byId, run };
}

function swipe(target: Element, x = 0, y = 180) {
  fireEvent.touchStart(target, { touches: [{ clientX: 0, clientY: 0 }] });
  fireEvent.touchMove(target, { touches: [{ clientX: x, clientY: y }] });
  fireEvent.touchEnd(target);
}

it("dismisses the inspector by swiping down without refreshing the chat", () => {
  vi.useFakeTimers();
  const { byId, win, run } = setup("inboxBackdrop");
  const backdrop = byId("inboxBackdrop");
  backdrop.classList.add("is-open");
  const pane = byId("fwThreadInspectorDialog");
  pane.hidden = false;
  Object.assign(win, { __fwCloseRightDrawer: () => backdrop.classList.remove("is-open") });
  run(section("function inspectorFor(", "const dlg = inspectorFor(") +
    section("function attachSheetFlickDismiss(", "// Dedicated Coach Loop") +
    'const body = $("fwTiBody");' +
    section('attachSheetFlickDismiss(document.getElementById("fwThreadInspectorDialog")',
      'attachSheetFlickDismiss(document.getElementById("fwSafetyBuilderDialog")'));
  swipe(pane.querySelector(".fw-ti-head")!);
  vi.advanceTimersByTime(200);
  expect(backdrop.classList.contains("is-open")).toBe(false);
  expect(win.location.reload).not.toHaveBeenCalled();
});

it("leaves navigation, nested scroll, claimed drags and open drawers alone", () => {
  const { doc, win, byId } = setup("fwChatsSidebar");
  const panel = doc.body.appendChild(doc.createElement("div"));
  const child = panel.appendChild(doc.createElement("span"));
  panel.className = "bottom-nav";
  swipe(child);
  panel.className = "";
  panel.scrollTop = 50;
  swipe(child);
  panel.scrollTop = 0;
  child.addEventListener("touchmove", e => e.preventDefault(), { once: true });
  swipe(child);
  byId("fwChatsSidebar").classList.add("is-open");
  swipe(child);
  expect(win.location.reload).not.toHaveBeenCalled();
  byId("fwChatsSidebar").classList.remove("is-open");
  swipe(child);
  expect(win.location.reload).toHaveBeenCalledOnce();
});

it("keeps horizontal switch gestures out of the Chats drawer", () => {
  const { doc, byId, run } = setup("fwChatsSidebar", "settingsAutoDelegateToggle");
  const drawerIsOpen = run([
    'const sidebar = $("fwChatsSidebar"), backdrop = null, inboxBd = null, rightDrawerEl = null;',
    'const mountForOverlay = () => {}, _bdOrig = {}, _sbOrig = {}, openDrawer = () => sidebar.classList.add("is-open");',
    section("const SWIPE_PREFS_KEY =", "// Inject Komikku-style Drawer"),
    section("let sx = null;", "})();"),
    "return () => sidebar.classList.contains('is-open');",
  ].join("\n"));
  swipe(byId("settingsAutoDelegateToggle"), 160, 0);
  expect(drawerIsOpen()).toBe(false);
  swipe(doc.body, 0, -160);
  expect(drawerIsOpen()).toBe(false);
  swipe(doc.body, 160, 0);
  expect(drawerIsOpen()).toBe(true);
});

it.each(["settingsBackdrop", "inboxBackdrop", "fwRightDrawer", "fwThreadInspectorDialog"])("defers a changed UI version during %s and recent touches", async id => {
  vi.useFakeTimers();
  const { doc, win, byId, run } = setup(id);
  let version = "original";
  run(page.getElementById("fwAutoReloadWatcher")!.textContent!,
    vi.fn(async () => ({ ok: true, headers: { get: () => version } })));
  await vi.advanceTimersByTimeAsync(0);
  const poll = win.setInterval.mock.calls[0][0];
  version = "updated";
  const overlay = byId(id);
  if (overlay.matches("dialog")) overlay.setAttribute("open", "");
  else overlay.classList.add("is-open");
  await poll();
  expect(win.location.reload).not.toHaveBeenCalled();
  overlay.remove();
  fireEvent.touchStart(doc.body, { touches: [{ clientY: 0 }] });
  vi.advanceTimersByTime(15000);
  await poll();
  expect(win.location.reload).not.toHaveBeenCalled();
  fireEvent.touchEnd(doc.body);
  await poll();
  expect(win.location.reload).not.toHaveBeenCalled();
  vi.advanceTimersByTime(15000);
  await poll();
  expect(win.location.reload).toHaveBeenCalledOnce();
});

it("opens Configure on Engine and highlights Auto-Delegate after layout", () => {
  vi.useFakeTimers();
  const { win, byId, run } = setup("settingsBackdrop", "fleetOpenDelegateSettings");
  const group = byId("settingsDelegationGroup");
  group.scrollIntoView = vi.fn();
  run([
    "const state = { settingsPage: 'general' }, closeTransientMenus = () => {}, closeSettings = () => {};",
    "const resetSettingsSheetTransform = () => {}, renderCustomizeModal = () => {}, renderCoreConnect = () => {}, renderCompanionWidget = () => {};",
    section("let activeDrawer;", "// Native accordion groups"),
    section("function fwAfterPaint(", "function fwOnReconnect("),
    section("const SETTINGS_PAGES =", "function closeSettings()"),
    section('$("fleetOpenDelegateSettings").addEventListener', "// Maximize Token Mode controls"),
  ].join("\n"));
  run([
    'document.defaultView.localStorage.setItem("fw.settingsCollapsed.v1", JSON.stringify(["settingsDelegationGroup"]));',
    "window.document = document;",
    settingsSections,
  ].join("\n"));
  const toggle = group.querySelector(".fw-sg-chevron-btn")!;
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  byId("fleetOpenDelegateSettings").click();
  expect(byId("settingsBackdrop").classList.contains("is-open")).toBe(true);
  expect(group.closest(".settings-page.is-active")?.id).toBe("settingsPageEngine");
  expect(group.scrollIntoView).not.toHaveBeenCalled();
  for (const [frame] of win.requestAnimationFrame.mock.calls) frame();
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  expect(group.classList.contains("is-collapsed")).toBe(false);
  expect(group.scrollIntoView).toHaveBeenCalledOnce();
  expect(group.classList.contains("is-orbit-highlight")).toBe(true);
  vi.advanceTimersByTime(2000);
  expect(group.classList.contains("is-orbit-highlight")).toBe(false);
});
