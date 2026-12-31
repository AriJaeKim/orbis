// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { html as dashboardHtml } from "./webDashboardFixture";

let page: Document;
let html: string;
let bottomNav: string;
const styles = new Map<string, string>();
beforeAll(async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  html = dashboardHtml;
  page = new DOMParser().parseFromString(html, "text/html");
  const nav = page.querySelector('script[src="assets/collapsible_bottom_nav.js"]')!;
  bottomNav = fs.readFileSync("../web/" + nav.getAttribute("src"), "utf8");
  for (const id of ["fwGeminiDesignSystem", "fwUnifiedDesignSystem"]) {
    const links = page.querySelectorAll(`link#${id}, link#${id}B`);
    expect(links).toHaveLength(2);
    styles.set(id, Array.from(links, link => fs.readFileSync("../web/" + link.getAttribute("href"), "utf8")).join(""));
  }
});

afterEach(() => document.body.replaceChildren());

function between(start: string, end: string) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  if (from < 0 || to < 0) throw new Error("Missing web script section " + start);
  return html.slice(from, to);
}

function setupNavigation(inChats = true, width = 390) {
  const frame = document.body.appendChild(document.createElement("iframe"));
  const doc = frame.contentDocument!;
  for (const selector of [".bottom-nav", "#openSettingsBtn", "#settingsBackdrop", "#headerModeLabel", "#fwChatsSidebar", "#fwChatsBackdrop"]) {
    doc.body.append(page.querySelector(selector)!.cloneNode(true));
  }
  const byId = (id: string) => doc.getElementById(id)!;
  const overview = doc.body.appendChild(doc.createElement("section"));
  overview.id = "tab-overview";
  overview.classList.toggle("is-active", inChats);
  overview.innerHTML = '<span id="chatsActiveTitle">Thread</span><div id="chatsMessageStream">History</div><textarea id="composerTextarea"></textarea>';
  const switchTab = vi.fn();
  Object.assign(frame.contentWindow!, { switchTab, innerWidth: width });
  const pageBubble = vi.fn();
  // Mirror Android's capture selector, including synthetic clicks in this fixture.
  doc.addEventListener("click", event => {
    if ((event.target as Element).closest(".bottom-nav button.bottom-tab")) pageBubble();
  }, true);
  // Run the real navigation and drawer handlers without starting the live dashboard.
  const script = [
    "const state = {}, closeTransientMenus = () => {}, closeSettings = () => {};",
    "const renderCustomizeModal = () => {}, renderCoreConnect = () => {}, renderCompanionWidget = () => {};",
    between("function fwAfterPaint(", "function fwOnReconnect("),
    between("let activeDrawer;", "// Native accordion groups"),
    between("let settingsSwipeCloseTimer", "let orbitSettingsHighlightTimer"),
    between('$("openSettingsBtn").addEventListener', "window.fwOpenSettings"),
    between("// 5-Tab navigation", "// Fleet sub-tabs"),
    'const newBtn = $("chatsNewThreadBtn"), titleEl = $("chatsActiveTitle"), streamEl = $("chatsMessageStream");',
    "let activeThreadId = 'thread'; const orchTitleEl = null, srcTagEl = null, isDockedOrch = false, allThreads = [];",
    "const renderThreadList = () => {}, setDrawerOpen = () => {};",
    'const mainConsoleBtn = $("chatsMainConsoleBtn"), MAIN_CONSOLE_ID = "main-console";',
    between("function setActiveChatThread(", "mainConsoleBtn.addEventListener("),
    between("function resetToNewChat()", "if (clearBtn) clearBtn.addEventListener"),
    between("(function initMobileChromeAndSwipeThreads()", "// 2. Top-right Settings") + "})();",
    page.getElementById("fwPass4PhonePolishScript")!.textContent,
    bottomNav,
    "return window.__fwOpenLeftDrawer;",
  ].join("\n");
  const openDrawer = new Function("document", "window", "$", "switchTab", script)(doc, frame.contentWindow, byId, switchTab);
  return { doc, byId, switchTab, pageBubble, openDrawer };
}

function openMenu(inChats = true) {
  const { doc, byId, switchTab, pageBubble } = setupNavigation(inChats);
  const nav = doc.querySelector(".bottom-nav")!;
  const orb = byId("fwNavOrbToggle");
  orb.click();
  expect(nav.classList.contains("is-pill-open")).toBe(true);
  const settings = nav.querySelector<HTMLButtonElement>('button[aria-label="Settings"]')!;
  const mode = nav.querySelector<HTMLButtonElement>(".bottom-mode")!;
  const newChat = nav.querySelector<HTMLButtonElement>(".bottom-new-chat")!;
  return { nav, orb, mode, settings, newChat, byId, switchTab, pageBubble, doc };
}

function applyStyles(doc: Document, width: number, ...ids: string[]) {
  // jsdom does not evaluate width queries. Flatten matching mobile rules in source order.
  const style = doc.head.appendChild(doc.createElement("style"));
  style.textContent = ids.map(id => styles.get(id)).join("\n");
  function matchingRules(rules: CSSRuleList): string {
    return Array.from(rules, rule => {
      if (!(rule instanceof doc.defaultView!.CSSMediaRule)) return rule.cssText;
      const max = rule.conditionText.match(/^\(max-width: (\d+)px\)$/);
      return max && width <= Number(max[1]) ? matchingRules(rule.cssRules) : "";
    }).join("\n");
  }
  style.textContent = matchingRules(style.sheet!.cssRules);
  return (element: Element) => doc.defaultView!.getComputedStyle(element);
}

it.each([390, 1023])("replaces Inbox and the footer with a Settings shortcut at %ipx", width => {
  const { doc, byId, openDrawer } = setupNavigation(true, width);
  const computed = applyStyles(doc, width, "fwGeminiDesignSystem", "fwUnifiedDesignSystem");
  const sidebar = byId("fwChatsSidebar");
  const backdrop = byId("fwChatsBackdrop");
  openDrawer();
  expect(sidebar.classList.contains("is-open")).toBe(true);
  expect(backdrop.hidden).toBe(false);
  const header = sidebar.querySelector(".fw-chats-sb-head")!;
  const settings = header.querySelector<HTMLButtonElement>('button[aria-label="Settings"]')!;
  expect(settings.nextElementSibling).toBe(byId("chatsCloseSidebarBtn"));
  expect(settings.querySelector('svg[aria-hidden="true"]')).toBeTruthy();
  expect(computed(settings).display).toBe("inline-flex");
  expect(parseFloat(computed(settings).minWidth)).toBeGreaterThanOrEqual(44);
  expect(parseFloat(computed(settings).minHeight)).toBeGreaterThanOrEqual(44);
  expect(computed(header.querySelector('[title="Important Inbox"]')!).display).toBe("none");
  const footer = byId("fwChatsSbFooter");
  expect(computed(footer).display).toBe("none");
  expect(footer.contains(byId("chatsNewThreadBtn"))).toBe(true);
  expect(footer.querySelector('[title="Switch experience mode"]')).toBeTruthy();
  expect(footer.querySelector('[title="Open Settings"]')).toBeTruthy();

  const onOpen = vi.fn(() => !sidebar.classList.contains("is-open") && backdrop.hidden);
  byId("openSettingsBtn").addEventListener("click", onOpen);
  settings.click();
  expect(onOpen).toHaveBeenCalledTimes(1);
  expect(onOpen).toHaveReturnedWith(true);
  expect(byId("settingsBackdrop").classList.contains("is-open")).toBe(true);
  expect(doc.activeElement).toBe(byId("closeSettingsBtn"));
});

it("keeps Inbox and the original footer on desktop", () => {
  const { doc, byId } = setupNavigation(true, 1024);
  const computed = applyStyles(doc, 1024, "fwGeminiDesignSystem", "fwUnifiedDesignSystem");
  const header = byId("fwChatsSidebar").querySelector(".fw-chats-sb-head")!;
  expect(computed(header.querySelector('[aria-label="Settings"]')!).display).toBe("none");
  expect(computed(header.querySelector('[title="Important Inbox"]')!).display).toBe("inline-flex");
  expect(computed(byId("fwChatsSbFooter")).display).toBe("flex");
});

it.each([390, 600])("puts the three actions below the five page tabs at %ipx", width => {
  const { nav, mode, settings, newChat, doc, orb } = openMenu();
  const tabs = Array.from(nav.querySelectorAll(".bottom-tab[data-tab]"));
  expect(orb.title).toContain("Mode, Settings, New Chat");
  const computed = applyStyles(doc, width, "fwGeminiDesignSystem");
  expect(computed(nav).gridTemplateColumns).toBe("repeat(5, minmax(0, 1fr))");
  expect(tabs.map(tab => tab.getAttribute("data-tab"))).toEqual(["home", "chats", "work", "fleet", "usage"]);
  expect(computed(nav.querySelector("#fwNavPillClose")!).position).toBe("absolute");
  expect(computed(nav.querySelector("#fwNavPillClose")!).bottom).toBe("calc(100% + 8px)");
  const actions = [mode, settings, newChat];
  expect(actions.map(button => button.textContent?.trim())).toEqual(["Mode", "Settings", "New Chat"]);
  actions.forEach((button, i) => {
    expect(computed(button).gridArea).toBe("2 / " + (i + 2));
    expect(computed(button).display).toBe("flex");
    expect(button.type).toBe("button");
    expect(button.querySelector('svg[aria-hidden="true"]')).toBeTruthy();
    expect(button.matches(".bottom-nav button.bottom-tab, [data-tab]")).toBe(false);
  });
  expect(nav.querySelectorAll("button.bottom-tab")).toHaveLength(5);
  settings.click();
  for (const action of actions) expect(computed(action).display).toBe("none");
});

it("closes the orb before opening the current Mode picker without selecting a page", () => {
  const { mode, orb, byId, switchTab, pageBubble, nav, doc } = openMenu();
  expect(mode.getAttribute("aria-label")).toContain("Default");
  byId("fwNavPillClose").click();
  byId("headerModeLabel").textContent = "Engineer";
  doc.documentElement.dataset.mode = "engineer";
  orb.click();
  expect(mode.getAttribute("aria-label")).toContain("Engineer");
  const onFocus = vi.fn(() => orb.getAttribute("aria-expanded"));
  doc.addEventListener("focusin", onFocus);
  mode.click();
  expect(onFocus).toHaveReturnedWith("false");
  expect(nav.classList.contains("is-pill-open")).toBe(false);
  expect(byId("fwModePickerBackdrop").hidden).toBe(false);
  expect((doc.activeElement as HTMLElement).dataset.pickMode).toBe("engineer");
  expect(switchTab).not.toHaveBeenCalled();
  expect(pageBubble).not.toHaveBeenCalled();
});

it.each([true, false])("closes the orb and resets the chat without a page bubble (in Chats: %s)", inChats => {
  const { newChat, orb, byId, switchTab, pageBubble, doc } = openMenu(inChats);
  const computed = applyStyles(doc, 390, "fwGeminiDesignSystem", "fwUnifiedDesignSystem");
  expect(computed(byId("fwChatsSbFooter")).display).toBe("none");
  const onNew = vi.fn(() => orb.getAttribute("aria-expanded"));
  byId("chatsNewThreadBtn").addEventListener("click", onNew);
  newChat.click();
  expect(onNew).toHaveBeenCalledTimes(1);
  expect(onNew).toHaveReturnedWith("false");
  expect(doc.body.classList.contains("fw-nav-pill-open")).toBe(false);
  expect(switchTab.mock.calls).toEqual(inChats ? [] : [["chats"]]);
  if (!inChats) expect(switchTab).toHaveBeenCalledBefore(onNew);
  expect(byId("chatsActiveTitle").textContent).toBe("New Chat");
  expect(byId("chatsEmptyState")).toBeTruthy();
  expect(doc.activeElement).toBe(byId("composerTextarea"));
  expect(pageBubble).not.toHaveBeenCalled();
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
