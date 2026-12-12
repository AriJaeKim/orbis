// @vitest-environment jsdom
import { afterEach, expect, test, vi } from "vitest";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);
const html: string = fs.readFileSync("../web/index.html", "utf8");
const get = (name: string) => document.getElementById("visibility" + name) as HTMLInputElement;
const idle = () => vi.waitFor(() => expect(get("Reload").disabled).toBe(false));
const empty = { mode: "specific", allowed_roots: [], blocked_paths: [], blocked_globs: [] };
const malicious = "<img src=x onerror=alert(1)>";

async function setup(corrupt = false) {
  const parsed = new DOMParser().parseFromString(html, "text/html");
  document.body.replaceChildren(parsed.getElementById("fileVisibility")!);
  let saved = { ...empty, project_exclusions: [{ root: "/repo", pattern: "*.key" }] };
  const api = vi.fn(async (url: string, options: RequestInit) => {
    if (url.endsWith("/check")) {
      return { ok: true, data: { mode: saved.mode, allowed: false, reason: "blocked_pattern", matched_rule: malicious } };
    }
    if (options.body) {
      saved = JSON.parse(String(options.body));
      corrupt = false;
    }
    if (corrupt) return { ok: false, status: 503, data: { error: { code: "file_policy_unavailable" } } };
    return { ok: true, data: saved };
  });
  const start = html.indexOf("function bindFileVisibility()");
  const end = html.indexOf("  bindFileVisibility();", start);
  new Function("apiJsonLive", "apiJson", html.slice(start, end) + "bindFileVisibility();")(
    async () => ({ ok: true, data: { bearer: "test" } }), api,
  );
  await idle();
  return { api, saved: () => saved };
}

function select(mode: string) {
  get("Mode").value = mode;
  get("Mode").dispatchEvent(new Event("change"));
}

afterEach(() => { vi.restoreAllMocks(); });

test("Full Access needs confirmation and the badge tracks saved access through edits", async () => {
  const { api, saved } = await setup();
  const confirm = vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValue(true);
  select("full_access");
  get("Save").click();
  expect(confirm).toHaveBeenCalledOnce();
  expect(api).toHaveBeenCalledTimes(1);
  expect(get("Active").textContent).toContain("Specific");
  get("Save").click();
  await idle();
  expect(saved().mode).toBe("full_access");
  select("exclusions");
  expect(get("Active").textContent).toContain("Full Access active");
  get("Save").click();
  await idle();
  expect(saved().mode).toBe("exclusions");
  expect(saved().project_exclusions).toEqual([{ root: "/repo", pattern: "*.key" }]);
  expect(get("Active").textContent).toContain("+ Exclusions");
});

test("tester displays the saved mode, reason and literal matched rule", async () => {
  const { api } = await setup();
  select("exclusions");
  get("Path").value = "/repo/file";
  get("Check").click();
  await idle();
  expect(api.mock.calls[1][0]).toBe("/v1/file-policy/check");
  expect(get("Result").textContent).toBe("Blocked / specific / blocked_pattern / " + malicious);
  expect(get("Result").querySelector("img")).toBeNull();
});

test("corrupt policy recovery replaces rules only after confirmation and stays closed", async () => {
  const { api, saved } = await setup(true);
  expect(get("Reset").hidden).toBe(false);
  expect(get("Save").matches(":disabled")).toBe(true);
  vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValue(true);
  get("Reset").click();
  expect(api).toHaveBeenCalledTimes(1);
  get("Reset").click();
  await idle();
  expect(saved()).toEqual(empty);
  expect(get("Reset").hidden).toBe(true);
  expect(get("Save").matches(":disabled")).toBe(false);
});
