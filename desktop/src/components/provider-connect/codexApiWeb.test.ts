// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";

// Exercise the shipping inline Providers and picker code with the rest of the dashboard inert.
let html: string;
beforeAll(async () => {
  const mod = "node:fs";
  const fs = (await import(/* @vite-ignore */ mod)) as { readFileSync(path: string, enc: string): string };
  html = fs.readFileSync("../web/index.html", "utf8");
});

function section(start: string, end: string) {
  const a = html.indexOf(start);
  const b = html.indexOf(end, a);
  if (a < 0 || b < 0) throw new Error("Missing web section " + start);
  return html.slice(a, b);
}

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
  document.body.replaceChildren();
});

function mount() {
  document.body.innerHTML = '<div id="settingsPageProviders"></div>';
  const setup = section('const FWX_DEMO = false;', '2. ENGINE: explicit Apply Changes');
  const provider = section('const rawProv = sel.routed', '})(),');
  return new Function(`
    const MODEL_CATALOG = {Codex: ["Auto", "shared-model"]};
    const BUILTIN_COMPOSER_PROVIDERS = ["Codex", "Codex API Key"];
    const state = { composer: {}, enabledProviders: {} };
    function syncComposerModelCascade() {}
    function renderProvidersModelsSettings() {}
    function fwVisibleInterval() { return 0; }
    window.FW_T3_MODEL_CATALOG = [{provider: "Codex", id: "shared-model"}];
    ${section("const apiProfiles = new Map();", "const COMPOSER_EFFORTS")}
    ${section("function isProviderGroupEnabled(group)", "function fmtEff(raw)")}
    ${setup.slice(0, setup.lastIndexOf("/*"))}
    initProviders();
    return { getActiveComposerProviders, getModelsForProvider, getCatalog,
      dispatch(sel) { ${provider} } };
  `)();
}

const profile = {
  id: "codex_api", display_name: "Codex API Key", enabled: true, installed: true,
  auth_ready: true, status: "connected", auth_mode: "api_key", auth_method: "api_key_file",
  api_key_present: true, has_saved_key: true, api_key_env: "CODEX_API_KEY",
  base_url: "https://api.openai.com/v1", models: ["chosen-model"],
};

it("gates the picker and preserves the API provider even for a shared model", async () => {
  const custom = { ...profile, id: "codex_api_work", display_name: "Codex API Key · work" };
  const providers = { codex_api: profile, codex_api_work: custom };
  vi.stubGlobal("fetch", vi.fn(async () => ({ ok: true, json: async () => ({ providers }) })));
  const ui = mount();
  expect(ui.getActiveComposerProviders()).toEqual(["Auto", "Codex"]);
  await vi.waitFor(() => expect(ui.getActiveComposerProviders()).toContain(profile.display_name));
  expect(ui.getModelsForProvider(profile.display_name)).toContain("chosen-model");
  expect(ui.getCatalog()).toContainEqual(expect.objectContaining({
    id: "shared-model", provider: profile.display_name, provider_group: profile.display_name,
  }));
  expect(ui.dispatch({ provider: "Codex" })).toBe("codex");
  expect(ui.dispatch({ provider: profile.display_name })).toBe("codex_api");
  expect(ui.dispatch({ provider: custom.display_name })).toBe(custom.id);
  providers.codex_api = { ...profile, enabled: false };
  providers.codex_api_work = { ...custom, auth_ready: false };
  document.getElementById("fwxQuickRefresh")!.click();
  await vi.waitFor(() => expect(ui.getActiveComposerProviders()).toEqual(["Auto", "Codex"]));
  expect(ui.getCatalog()).not.toContainEqual(expect.objectContaining({provider: profile.display_name}));
});

it("keeps keys out of browser storage and distinguishes save, retain, clear and toggle", async () => {
  const posts: Record<string, unknown>[] = [];
  vi.stubGlobal("fetch", vi.fn(async (url: string, options: RequestInit) => {
    if (options.method === "POST") {
      expect(url).toBe("/api/providers/codex-api");
      posts.push(JSON.parse(String(options.body)));
    }
    return { ok: true, json: async () => ({ providers: { codex_api: profile } }) };
  }));
  mount();
  const key = "synthetic-browser-value";
  const input = () => document.querySelector<HTMLInputElement>("[data-api-key]")!;
  await vi.waitFor(() => expect(input()?.type).toBe("password"));
  expect(input().placeholder).toContain("leave blank to keep");
  input().value = key;
  for (const action of ["save", "save", "clear", "toggle", "create"]) {
    if (action === "create") document.querySelector<HTMLInputElement>("[data-api-name]")!.value = "team";
    const old = input();
    document.querySelector<HTMLButtonElement>('[data-api-action="' + action + '"]')!.click();
    await vi.waitFor(() => expect(input()).not.toBe(old));
    expect(old.value).toBe("");
    expect(JSON.stringify(localStorage)).not.toContain(key);
    expect(document.body.innerHTML).not.toContain(key);
  }
  expect(posts[0]).toMatchObject({ api_key: key, clear: false });
  expect(posts[1]).toMatchObject({ api_key: "", clear: false });
  expect(posts[2]).toMatchObject({ api_key: "", clear: true });
  expect(posts[3]).toMatchObject({ enabled: false });
  expect(posts[4]).toMatchObject({ create: true, id: "codex_api_team", enabled: false });
});
