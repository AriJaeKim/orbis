// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

const INDEX_HTML_PATH = resolve(__dirname, "../../web/index.html");
const OVERLAY_ID = "fwAuthLoginOverlay";

function extractBootstrapScript(): string {
  const html = readFileSync(INDEX_HTML_PATH, "utf8");
  const scripts = [...html.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)];
  const target = scripts.find((m) => m[1].includes("installAuthLoginGate"));
  if (!target) {
    throw new Error("installAuthLoginGate <script> not found in web/index.html");
  }
  return target[1];
}

async function flushMicrotasks(): Promise<void> {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve();
  }
}

function resetWindowGlobals(): void {
  const win = window as unknown as Record<string, unknown>;
  delete win.__fwSessionAutoRefreshInstalled;
  delete win.__fwAuthLoginGateInstalled;
  delete win.__fwCheckAuthGate;
  document.body.innerHTML = "";
}

afterEach(() => {
  resetWindowGlobals();
  vi.restoreAllMocks();
});

describe("web/index.html auth login gate", () => {
  it("stays hidden when auth.enc is disabled", async () => {
    const fetchMock = vi.fn(async () => ({
      ok: true,
      status: 200,
      json: async () => ({ enabled: false, authenticated: false, lockout_remaining_s: 0 }),
    }));
    vi.stubGlobal("fetch", fetchMock);

    new Function(extractBootstrapScript())();
    await flushMicrotasks();

    expect(document.getElementById(OVERLAY_ID)).toBeNull();
    expect(fetchMock).toHaveBeenCalledWith(
      "/v1/auth/status",
      expect.objectContaining({ credentials: "same-origin", cache: "no-store" }),
    );
  });

  it("mounts overlay when enabled and unauthenticated, handles 401 and 200 login", async () => {
    const calls: Array<{ url: string; method: string; body?: string }> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      const method = init?.method ?? "GET";
      calls.push({ url, method, body: typeof init?.body === "string" ? init.body : undefined });
      if (url === "/v1/auth/status") {
        return {
          ok: true,
          status: 200,
          json: async () => ({ enabled: true, authenticated: false, lockout_remaining_s: 0 }),
        };
      }
      if (url === "/v1/auth/login") {
        const parsed = JSON.parse(String(init?.body ?? "{}"));
        if (parsed.password === "wrong") {
          return { ok: false, status: 401, json: async () => ({ error: "unauthorized" }) };
        }
        return { ok: true, status: 200, json: async () => ({ authenticated: true }) };
      }
      return { ok: false, status: 404, json: async () => ({}) };
    });
    vi.stubGlobal("fetch", fetchMock);

    new Function(extractBootstrapScript())();
    await flushMicrotasks();

    const overlay = document.getElementById(OVERLAY_ID);
    expect(overlay).not.toBeNull();

    const inputs = overlay!.querySelectorAll("input");
    const form = overlay!.querySelector("form")!;
    expect(inputs.length).toBe(2);

    // Wrong password -> 401 message, no replay
    inputs[0].value = "ariel";
    inputs[1].value = "wrong";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(overlay!.textContent).toContain("Invalid username or password.");
    expect(calls.filter((c) => c.url === "/v1/auth/login")).toHaveLength(1);

    // Valid password -> 200 removes overlay
    inputs[1].value = "correct-pass";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(document.getElementById(OVERLAY_ID)).toBeNull();
    expect(calls.filter((c) => c.url === "/v1/auth/login")).toHaveLength(2);
  });

  it("supports recovery-code password reset and displays rotated codes", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/v1/auth/status") {
        return {
          ok: true,
          status: 200,
          json: async () => ({ enabled: true, authenticated: false, lockout_remaining_s: 0 }),
        };
      }
      if (url === "/v1/auth/reset") {
        const parsed = JSON.parse(String(init?.body ?? "{}"));
        expect(parsed).toEqual({ recovery_code: "code-1234", new_password: "new-secret-password" });
        return { ok: true, status: 200, json: async () => ({ recovery_codes: ["rot-aaaa", "rot-bbbb"] }) };
      }
      return { ok: false, status: 404, json: async () => ({}) };
    });
    vi.stubGlobal("fetch", fetchMock);

    new Function(extractBootstrapScript())();
    await flushMicrotasks();

    const overlay = document.getElementById(OVERLAY_ID)!;
    const buttons = overlay.querySelectorAll("button");
    const toggleBtn = buttons[1];
    toggleBtn.click();

    const inputs = overlay.querySelectorAll("input");
    inputs[0].value = "code-1234";
    inputs[1].value = "new-secret-password";
    overlay.querySelector("form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(overlay.textContent).toContain("rot-aaaa");
    expect(overlay.textContent).toContain("rot-bbbb");
  });
});
