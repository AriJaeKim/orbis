// @vitest-environment jsdom
import { html, modelSheetScript } from "./webDashboardFixture";
import { afterEach, expect, it, vi } from "vitest";


function between(start: string, end: string) {
  const a = html.indexOf(start);
  const b = html.indexOf(end, a);
  if (a < 0 || b < 0) throw new Error("Missing web section " + start);
  return html.slice(a, b);
}

afterEach(() => {
  document.body.replaceChildren();
  localStorage.clear();
});

// Run the shipping sheet, catalog and composer change listeners in an isolated document.
function mount(storage: Pick<Storage, "getItem" | "setItem"> = localStorage, discovery?: object) {
  const frame = document.body.appendChild(document.createElement("iframe"));
  const doc = frame.contentDocument!;
  doc.body.innerHTML = between('<dialog id="fwModelSheet"', '</dialog>') + '</dialog>' +
    ["composerFamily", "composerModel", "composerEffort", "orbitFamily", "orbitModel", "orbitEffort"]
      .map(id => `<select id="${id}"><option>Auto</option></select>`).join("");
  const script = [
    "const state = { composer: {} }, saveLivePrefs = () => {}, renderProvidersModelsSettings = () => {};",
    between("const BUILTIN_COMPOSER_PROVIDERS =", 'window.__fwReloadModelCatalog ='),
    between("function getCustomProviderByName(", "function findFamilyForModel("),
    between("function populateComposerEfforts(", "const NL_ROUTE_TARGETS ="),
    between("const autoDefaults = window.FW_COMPOSER_DEFAULTS", "function resolveComposerSelection()"),
    between("// Cascaded Computer -> Provider", 'if ($("composerEnv"))'),
    between("// (7) Orbit Prompt Composer", 'if ($("orbitEnv"))'),
    modelSheetScript(),
    'window.fwSetCodexApiProfiles([{ id: "codex_api", display_name: "Codex API Key", enabled: true,',
    ' installed: true, auth_ready: true, models: ["gpt-6.2-astra", "gpt-6.3-astra"] }]);',
    discovery ? "mergeModelCatalog(...window.discovery);" : "",
    discovery ? 'window.fwHarnessTargets.set("harness:demo", "demo-cli");' : "",
    "window.fwOpenModelSheet(); return state.composer;",
  ].join("\n");
  const win = frame.contentWindow! as Window & {
    fwSetCodexApiProfiles(profiles: object[]): void;
  };
  Object.assign(win, { discovery, matchMedia: () => ({ matches: true }) });
  const state = new Function("document", "window", "$", "localStorage", script)(
    doc, win, (id: string) => doc.getElementById(id), storage);
  const find = (sel: string) => {
    const el = doc.querySelector<HTMLElement>(sel);
    if (!el) throw new Error("Missing " + sel);
    return el;
  };
  function change(selector: string, value: string, event: string) {
    const input = find(selector) as HTMLInputElement;
    input.value = value;
    input.dispatchEvent(new Event(event));
  }
  return {
    doc, state, win, find,
    search: (value: string) => change("#fwMsSearch", value, "input"),
    filter: (value: string) => change("#fwMsProviders", value, "change"),
    providers: () => Array.from(doc.querySelectorAll<HTMLElement>(".fw-ms-card"), el => el.dataset.msProvider),
  };
}

const codex = '[data-ms-provider="Codex"][data-ms-model-id="gpt-6.2-astra"]';
const api = '[data-ms-provider="Codex API Key"][data-ms-model-id="gpt-6.2-astra"]';
const star = " + .fw-ms-star";

it("selects Helium and keeps Astra effort defaults scoped to each account", () => {
  const ui = mount();
  ui.find('[data-ms-provider="Antigravity"][data-ms-model-id="gemini-helium"]').click();
  expect(ui.state).toMatchObject({ model: "gemini-helium", effort: "High" });
  ui.find('[data-ms-provider="Codex"][data-ms-model-id="gpt-6.3-astra"]').click();
  expect(ui.state.effort).toBe("Medium");
  ui.find('[data-ms-effort="persistent"]').click();
  expect(ui.state.effort).toBe("Persistent");
  ui.find('[data-ms-provider="Codex API Key"][data-ms-model-id="gpt-6.3-astra"]').click();
  expect(ui.state.effort).toBe("Low");
});

it("selects Claude 5.6 models with medium default effort and ultrathink support", () => {
  const ui = mount();
  for (const id of ["claude-opus-5-6", "claude-sonnet-5-6"]) {
    ui.find(`[data-ms-provider="Claude"][data-ms-model-id="${id}"]`).click();
    expect(ui.state).toMatchObject({ model: id, effort: "Medium" });
    ui.find('[data-ms-effort="ultrathink"]').click();
    expect(ui.state.effort).toBe("Ultrathink");
  }
});

it("searches labels, IDs, and provider aliases as the user types", () => {
  const ui = mount();
  ui.search("  GPT-6.2 aStRa ");
  expect(ui.providers()).toEqual(["Codex", "Codex API Key"]);
  ui.search("claude-opus-5-5");
  expect(ui.providers()).toEqual(["Antigravity", "Claude"]);
  ui.search("antigravity");
  expect(new Set(ui.providers())).toEqual(new Set(["Antigravity"]));
  ui.search("unknown");
  expect(ui.find("#fwMsList").textContent).toContain("No models");
  ui.search("");
  expect(ui.providers()[0]).toBe("Auto");
});

it("combines provider filtering with search and keeps defaults independent of results", () => {
  const ui = mount();
  expect(ui.find(api).textContent).toContain("Default");
  ui.filter("Codex");
  ui.search("astra");
  expect(ui.providers()).toEqual(["Codex", "Codex"]);
  expect(ui.find('[data-ms-model-id="gpt-6.3-astra"]').textContent).toContain("Astra");
  expect(ui.find(codex).textContent).not.toContain("Default");
  ui.search("");
  ui.filter("Auto");
  expect(ui.providers()).toEqual(["Auto"]);
  ui.filter("Claude");
  expect(ui.find(".fw-ms-default").closest("button")!.textContent).toContain("Sonnet");
  ui.find("details:last-child summary").click();
  expect(ui.find("details:last-child").hasAttribute("open")).toBe(false);
});

it("persists provider-specific stars and unpins from Favorites without selecting", () => {
  const ui = mount();
  const pin = ui.find(api + star);
  expect(pin.getAttribute("aria-label")).toBe("Favorite GPT-6.2 Astra");
  pin.focus();
  pin.click();
  expect(ui.doc.activeElement).toBe(pin);
  expect(pin.getAttribute("aria-pressed")).toBe("true");
  expect(ui.find(codex + star).getAttribute("aria-pressed")).toBe("false");
  expect(ui.find("#fwMsFavorites " + api)).toBeTruthy();
  expect(localStorage.getItem("fw.favoriteModels.v1")).toContain("codex_api");
  const reopened = mount();
  reopened.filter("Codex");
  expect(reopened.doc.querySelector("#fwMsFavorites button")).toBeNull();
  reopened.filter("");
  reopened.find("#fwMsFavorites " + api + star).click();
  expect(reopened.find(api + star).getAttribute("aria-pressed")).toBe("false");
  expect(reopened.state.provider).toBe("Auto");
  expect(mount().doc.querySelector("#fwMsFavorites button")).toBeNull();
});

it("syncs favorite and regular picks, reasoning, and Auto through the composer", () => {
  const ui = mount();
  ui.find(api + star).click();
  ui.find("#fwMsFavorites " + api).click();
  expect(ui.state).toMatchObject({ provider: "Codex API Key", model: "gpt-6.2-astra", effort: "Low" });
  expect(ui.win).toHaveProperty("__fwExplicitComposerTarget", true);
  expect(ui.doc.querySelectorAll(api + '[aria-pressed="true"]')).toHaveLength(2);
  ui.find('[data-ms-effort="high"]').click();
  expect(ui.state.effort).toBe("High");
  ui.find(codex).click();
  expect(ui.state).toMatchObject({ provider: "Codex", model: "gpt-6.2-astra" });
  ui.find('[data-ms-provider="Auto"]').click();
  expect(ui.state).toMatchObject({ provider: "Auto", model: "Auto", effort: "Auto" });
  expect(ui.win).toHaveProperty("__fwExplicitComposerTarget", false);
  ui.doc.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
  expect(ui.find("#fwModelSheet").classList.contains("is-open")).toBe(false);
});

it("keeps stars usable in memory if storage denies reads and writes", () => {
  const denied = vi.fn(() => { throw new Error("Storage denied"); });
  const ui = mount({ getItem: denied, setItem: denied });
  ui.find(codex + star).click();
  ui.search("Astra");
  expect(ui.find("#fwMsFavorites " + codex + star).getAttribute("aria-pressed")).toBe("true");
  ui.find("#fwMsFavorites " + codex + star).click();
  expect(ui.doc.querySelector("#fwMsFavorites button")).toBeNull();
  expect(denied).toHaveBeenCalledTimes(3);
});

it("drops disconnected API rows and keeps pins bound to the profile ID", () => {
  const ui = mount();
  ui.filter("Codex API Key");
  ui.find(api + star).click();
  ui.find(api).click();
  ui.win.fwSetCodexApiProfiles([]);
  expect(ui.doc.querySelector(api)).toBeNull();
  expect(ui.state.provider).toBe("Auto");
  expect(ui.find(codex + star).getAttribute("aria-pressed")).toBe("false");
  const profile = {
    display_name: "Codex API Key", enabled: true, installed: true, auth_ready: true, models: [],
  };
  ui.win.fwSetCodexApiProfiles([{ ...profile, id: "codex_api_work" }]);
  expect(ui.find(api + star).getAttribute("aria-pressed")).toBe("false");
  ui.win.fwSetCodexApiProfiles([{ ...profile, id: "codex_api" }]);
  expect(ui.find("#fwMsFavorites " + api + star).getAttribute("aria-pressed")).toBe("true");
});

it("selects a new instance independently of another provider with the same slug", () => {
  const ui = mount(localStorage, [
    { providers: [
      { provider: "extra_alpha", available: true, models: [{ id: "shared", label: "New label" }] },
      { provider: "extra_beta", available: true, models: [{ id: "shared" }] },
      { provider: "offline", available: false, models: [{ id: "shared" }] },
    ] },
    { providers: { local: { enabled: true, models: ["sample:7b"] } } },
    { profiles: [{ provider: "extra_alpha", model: "cap-model" }] },
    { providers: [{ id: "custom", display_name: "Custom", ingested_models: [{id: "imported"}] }] },
  ]);
  ui.find('[data-ms-model-id="demo-cli"]').click();
  expect(ui.state).toMatchObject({provider: "harness:demo", model: "demo-cli"});
  ui.find('[data-ms-model-id="sample:7b"]').click();
  expect(ui.state.model).toBe("sample:7b");
  ui.find('[data-ms-model-id="imported"]').click();
  expect(ui.state).toMatchObject({provider: "Custom", model: "imported"});
  ui.search("shared");
  expect(new Set(ui.providers())).toEqual(new Set(["extra_alpha", "extra_beta"]));
  ui.filter("extra_alpha");
  ui.find('[data-ms-model-id="shared"]').click();
  expect(ui.state).toMatchObject({provider: "extra_alpha", model: "shared"});
  ui.search("cap-model");
  expect(ui.providers()).toEqual(["extra_alpha"]);
});

it("projects runtime tags through the composer and Orbit selects", () => {
  const ui = mount(localStorage, [{ providers: [
    {provider: "ollama", available: true, models: [{id: "sample:7b"}]},
  ] }]);
  ui.find('[data-ms-model-id="sample:7b"]').click();
  expect(ui.state).toMatchObject({provider: "Ollama", model: "sample:7b"});
  expect((ui.find("#orbitModel") as HTMLSelectElement).value).toBe("sample:7b");
});
