// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";

let page: Document;
let html: string;
beforeAll(async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  html = fs.readFileSync("../web/index.html", "utf8");
  page = new DOMParser().parseFromString(html, "text/html");
});

afterEach(() => document.body.replaceChildren());

function between(start: string, end: string) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  if (from < 0 || to < 0) throw new Error("Missing web script section " + start);
  return html.slice(from, to);
}

function openMenu() {
  const frame = document.body.appendChild(document.createElement("iframe"));
  const doc = frame.contentDocument!;
  for (const selector of [".bottom-nav", "#openSettingsBtn", "#settingsBackdrop"]) {
    doc.body.append(page.querySelector(selector)!.cloneNode(true));
  }
  const byId = (id: string) => doc.getElementById(id)!;
  const switchTab = vi.fn();
  // Run the real navigation and drawer handlers without starting the live dashboard.
  const script = [
    "const state = {}, closeTransientMenus = () => {}, closeSettings = () => {};",
    "const renderCustomizeModal = () => {}, renderCoreConnect = () => {}, renderCompanionWidget = () => {};",
    between("let activeDrawer;", "// Native accordion groups"),
    between("let settingsSwipeCloseTimer", "let orbitSettingsHighlightTimer"),
    between('$("openSettingsBtn").addEventListener', "window.fwOpenSettings"),
    between("// 5-Tab navigation", "// Fleet sub-tabs"),
    between("(function initCollapsibleBottomNav()", "</script>"),
  ].join("\n");
  new Function("document", "window", "$", "switchTab", script)(doc, frame.contentWindow, byId, switchTab);
  const nav = doc.querySelector(".bottom-nav")!;
  const orb = byId("fwNavOrbToggle");
  orb.click();
  expect(nav.classList.contains("is-pill-open")).toBe(true);
  const settings = nav.querySelector<HTMLButtonElement>('button[aria-label="Settings"]')!;
  return { nav, orb, settings, byId, switchTab, doc };
}

it("places Settings directly beneath Orbis without registering another page bubble", () => {
  const { nav, settings, doc } = openMenu();
  const orbis = nav.querySelector('[data-tab="constellation"]')!;
  expect(orbis.nextElementSibling).toBe(settings);

  // jsdom does not evaluate width queries. Apply the mobile rules to this frame.
  const style = doc.head.appendChild(doc.createElement("style"));
  style.textContent = page.getElementById("fwGeminiDesignSystem")!.textContent;
  const mobile = Array.from(style.sheet!.cssRules).filter((rule): rule is CSSMediaRule =>
    rule instanceof doc.defaultView!.CSSMediaRule && rule.conditionText === "(max-width: 1023px)");
  style.textContent = mobile.flatMap(rule => Array.from(rule.cssRules, child => child.cssText)).join("\n");
  expect(doc.defaultView!.getComputedStyle(orbis).gridArea).toBe("1 / 3");
  expect(doc.defaultView!.getComputedStyle(settings).gridArea).toBe("2 / 3");
  expect(doc.defaultView!.getComputedStyle(settings).display).toBe("flex");
  expect(settings.type).toBe("button");
  expect(settings.textContent?.trim()).toBe("Settings");
  expect(settings.querySelector('svg[aria-hidden="true"]')).toBeTruthy();
  expect(settings.matches(".bottom-nav button.bottom-tab, [data-tab]")).toBe(false);
  expect(nav.querySelectorAll("button.bottom-tab")).toHaveLength(5);
  settings.click();
  expect(doc.defaultView!.getComputedStyle(settings).display).toBe("none");
});

it("collapses the menu before opening the existing Settings sheet and preserves the active tab", () => {
  const { nav, orb, settings, byId, switchTab, doc } = openMenu();
  const selected = nav.querySelector(".is-active");
  const onOpen = vi.fn(() => orb.getAttribute("aria-expanded"));
  byId("openSettingsBtn").addEventListener("click", onOpen);
  settings.click();
  expect(onOpen).toHaveReturnedWith("false");
  expect(nav.classList.contains("is-pill-open")).toBe(false);
  expect(doc.body.classList.contains("fw-nav-pill-open")).toBe(false);
  expect(byId("settingsBackdrop").classList.contains("is-open")).toBe(true);
  expect(doc.activeElement).toBe(byId("closeSettingsBtn"));
  expect(switchTab).not.toHaveBeenCalled();
  expect(nav.querySelector(".is-active")).toBe(selected);
});
