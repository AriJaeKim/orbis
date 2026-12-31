// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { html as dashboardHtml, importedStyles } from "./webDashboardFixture";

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
  styles.set("fwGeminiDesignSystem", importedStyles(page, "fwChatMainDesignSystemCssB",
    "gemini-design-system-a", "gemini-design-system-b"));
  styles.set("fwUnifiedDesignSystem", importedStyles(page, "fwSettingsOverhaulCss",
    "unified-design-system-a", "unified-design-system-b"));
});

afterEach(() => document.body.replaceChildren());

function between(start: string, end: string) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  if (from < 0 || to < 0) throw new Error("Missing web script section " + start);
  return html.slice(from, to);
}

function setupNavigation(width = 390) {
  const frame = document.body.appendChild(document.createElement("iframe"));
  const doc = frame.contentDocument!;
  for (const selector of [".bottom-nav", "#orchCompose", "#openSettingsBtn", "#settingsBackdrop", "#headerModeLabel", "#fwChatsSidebar", "#fwChatsBackdrop"]) {
    doc.body.append(page.querySelector(selector)!.cloneNode(true));
  }
  const byId = (id: string) => doc.getElementById(id)!;
  const nav = doc.querySelector<HTMLElement>(".bottom-nav")!;
  const rect = nav.getBoundingClientRect();
  nav.getBoundingClientRect = () => ({ ...rect, height: 63.5 });
  const main = doc.body.appendChild(doc.createElement("main"));
  main.className = "app-main";
  const overview = main.appendChild(doc.createElement("section"));
  overview.id = "tab-overview";
  overview.classList.add("is-active");
  overview.innerHTML = '<div class="fw-chats-main"></div><span id="chatsActiveTitle">Thread</span><div id="chatsMessageStream">History</div><textarea id="composerTextarea"></textarea>';
  const switchTab = vi.fn();
  Object.assign(frame.contentWindow!, {
    switchTab, innerWidth: width,
    matchMedia: (query: string) => ({ matches: query === "(max-width: 1023px)" && width <= 1023 }),
  });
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
    between("// Primary navigation (desktop + mobile)", "// Fleet sub-tabs"),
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
  return { doc, byId, switchTab, pageBubble, openDrawer, nav, main };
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
  const { doc, byId, openDrawer } = setupNavigation(width);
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
  const { doc, byId } = setupNavigation(1024);
  const computed = applyStyles(doc, 1024, "fwGeminiDesignSystem", "fwUnifiedDesignSystem");
  const header = byId("fwChatsSidebar").querySelector(".fw-chats-sb-head")!;
  expect(computed(header.querySelector('[aria-label="Settings"]')!).display).toBe("none");
  expect(computed(header.querySelector('[title="Important Inbox"]')!).display).toBe("inline-flex");
  expect(computed(byId("fwChatsSbFooter")).display).toBe("flex");
});

it.each([390, 1023])("keeps four bound tabs above reserved mobile space at %ipx", width => {
  const { doc, nav, main, switchTab, pageBubble } = setupNavigation(width);
  const tabs = Array.from(nav.querySelectorAll<HTMLButtonElement>("button.bottom-tab"));
  const labels = ["Now", "Chat", "Work", "System"];
  expect(doc.querySelector("#fwNavOrbToggle, #fwNavPillClose, .bottom-orb-action")).toBeNull();
  expect(nav.children).toHaveLength(4);
  expect(tabs.map(tab => tab.textContent?.trim())).toEqual(labels);
  expect(tabs.map(tab => tab.getAttribute("aria-label"))).toEqual(labels);
  expect(nav.style.gridTemplateColumns).toBe("repeat(4, minmax(0, 1fr))");
  expect(doc.documentElement.style.getPropertyValue("--fw-bottom-nav-height")).toBe("64px");
  expect(main.style.paddingBottom).toBe("var(--fw-bottom-nav-height)");
  const chat = main.querySelector<HTMLElement>(".fw-chats-main")!;
  expect(chat.style.paddingBottom).toContain("--fw-bottom-nav-height");
  expect(chat.style.getPropertyValue("--fw-nav-orb-clearance")).toBe("0px");
  for (const tab of tabs) {
    expect(tab.style.display).toBe("flex");
    tab.click();
  }
  expect(switchTab.mock.calls).toEqual([["home"], ["chats"], ["work"], ["fleet"]]);
  expect(pageBubble).toHaveBeenCalledTimes(4);
});

it("marks exactly one current page on startup and restored routes", () => {
  const { doc, nav } = setupNavigation();
  const win = doc.defaultView!;
  function expectCurrent(label: string) {
    const current = nav.querySelectorAll('[aria-current="page"]');
    expect(current).toHaveLength(1);
    expect(current[0].getAttribute("aria-label")).toBe(label);
    expect(Array.from(nav.querySelectorAll(".is-active"))).toEqual([current[0]]);
  }
  expectCurrent("Now");
  for (const [tab, label] of Object.entries({ overview: "Chat", quotas: "Work", usage: "System", home: "Now" })) {
    win.dispatchEvent(new win.CustomEvent("fw-tab-change", { detail: { tab } }));
    expectCurrent(label);
  }
});

it("minimizes the composer and restores draft focus without navigating", () => {
  const { doc, byId, switchTab } = setupNavigation();
  const compose = byId("orchCompose");
  const pill = byId("orchComposePill");
  const draft = byId("orchDraft");
  draft.focus();
  byId("orchComposeMinBtn").click();
  expect(compose.classList.contains("is-collapsed")).toBe(true);
  expect(pill.hidden).toBe(false);
  expect(pill.getAttribute("aria-expanded")).toBe("false");
  expect(doc.activeElement).toBe(pill);
  pill.click();
  expect(compose.classList.contains("is-collapsed")).toBe(false);
  expect(pill.hidden).toBe(true);
  expect(pill.getAttribute("aria-expanded")).toBe("true");
  expect(doc.activeElement).toBe(draft);
  expect(switchTab).not.toHaveBeenCalled();
});
