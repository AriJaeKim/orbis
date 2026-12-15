// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);
const authGateSource = fs.readFileSync("../web/auth_gate.js", "utf8") as string;

const OVERLAY_ID = "fwAuthLoginOverlay";

function loadAuthGateScript(): string {
  return authGateSource;
}

async function flushMicrotasks(): Promise<void> {
  for (let i = 0; i < 8; i += 1) {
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
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("web/index.html auth login gate", () => {
  it("stays hidden when auth.enc is disabled or already authenticated", async () => {
    for (const statusBody of [
      { enabled: false, authenticated: false, lockout_remaining_s: 0 },
      { enabled: true, authenticated: true, lockout_remaining_s: 0 },
    ]) {
      resetWindowGlobals();
      const fetchMock = vi.fn(async () => ({
        ok: true,
        status: 200,
        json: async () => statusBody,
      }));
      vi.stubGlobal("fetch", fetchMock);

      new Function(loadAuthGateScript())();
      await flushMicrotasks();

      expect(document.getElementById(OVERLAY_ID)).toBeNull();
      expect(fetchMock).toHaveBeenCalledWith(
        "/v1/auth/status",
        expect.objectContaining({ credentials: "same-origin", cache: "no-store" }),
      );
    }
  });

  it("handles 401 non-replay, 429 lockout countdown, headers, and 200 login", async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const lockoutThreshold = 6;
    let failures = 0;
    let statusCalls = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      calls.push({ url, init });
      if (url === "/v1/auth/status") {
        statusCalls += 1;
        return {
          ok: true,
          status: 200,
          json: async () => ({
            enabled: true,
            authenticated: false,
            lockout_remaining_s: statusCalls >= 2 ? 42 : 0,
          }),
        };
      }
      if (url === "/v1/auth/login") {
        const parsed = JSON.parse(String(init?.body ?? "{}"));
        if (parsed.password === "wrong") {
          failures += 1;
          if (failures < lockoutThreshold) {
            return { ok: false, status: 401, json: async () => ({ error: "unauthorized" }) };
          }
          return { ok: false, status: 429, json: async () => ({ error: "locked" }) };
        }
        return { ok: true, status: 200, json: async () => ({ authenticated: true }) };
      }
      return { ok: false, status: 404, json: async () => ({}) };
    });
    vi.stubGlobal("fetch", fetchMock);

    const reload = vi.fn();
    new Function("location", loadAuthGateScript())({ reload });
    await flushMicrotasks();

    const overlay = document.getElementById(OVERLAY_ID)!;
    expect(overlay).not.toBeNull();
    expect(overlay.getAttribute("role")).toBe("dialog");
    expect(overlay.getAttribute("aria-modal")).toBe("true");
    expect(overlay.style.overflowY).toBe("auto");

    const inputs = overlay.querySelectorAll("input");
    const form = overlay.querySelector("form")!;

    const stay = form.querySelector<HTMLInputElement>('input[name="stay_logged_in"]')!;
    expect(stay.type).toBe("checkbox");
    expect(stay.checked).toBe(false);
    expect(stay.labels![0].textContent).toContain("Stay logged in");
    expect(stay.labels![0].hidden).toBe(false);

    // 401: invalid credentials, no replay, proper JSON headers & same-origin credentials
    inputs[0].value = "owner";
    inputs[1].value = "wrong";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(overlay.textContent).toContain("Invalid username or password.");
    const loginCalls = calls.filter((c) => c.url === "/v1/auth/login");
    expect(loginCalls).toHaveLength(1);
    expect(JSON.parse(String(loginCalls[0].init?.body))).toEqual({
      username: "owner", password: "wrong", stay_logged_in: false,
    });
    expect(loginCalls[0].init?.credentials).toBe("same-origin");
    expect((loginCalls[0].init?.headers as Record<string, string>)["Content-Type"]).toBe("application/json");

    for (let attempt = 2; attempt < lockoutThreshold; attempt++) {
      inputs[1].value = "wrong";
      form.dispatchEvent(new Event("submit", { cancelable: true }));
      await flushMicrotasks();
      expect(overlay.textContent).toContain("Invalid username or password.");
      expect(statusCalls).toBe(1);
    }
    // The sixth failure fetches the countdown immediately.
    inputs[1].value = "wrong";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(overlay.textContent).toContain("Too many attempts. Try again in 42s.");
    expect(statusCalls).toBe(2);

    // 200: removes overlay
    stay.labels![0].click();
    expect(stay.checked).toBe(true);
    inputs[1].value = "correct-pass";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(document.getElementById(OVERLAY_ID)).toBeNull();
    expect(reload).toHaveBeenCalledTimes(1);
    const logins = calls.filter((c) => c.url === "/v1/auth/login");
    expect(logins).toHaveLength(lockoutThreshold + 1);
    expect(JSON.parse(String(logins[lockoutThreshold].init?.body)).stay_logged_in).toBe(true);
  });

  it("disables mode toggle during pending reset so rotated recovery codes are never lost, and never replays reset 401", async () => {
    let resolveReset: ((v: unknown) => void) | null = null;
    const resetCalls: Array<{ body: string; init?: RequestInit }> = [];
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/v1/auth/status") {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ enabled: true, authenticated: false, lockout_remaining_s: 0 }),
        });
      }
      if (url === "/v1/auth/reset") {
        const body = String(init?.body ?? "{}");
        resetCalls.push({ body, init });
        const parsed = JSON.parse(body);
        if (parsed.recovery_code === "bad-code") {
          return Promise.resolve({ ok: false, status: 401, json: async () => ({ error: "unauthorized" }) });
        }
        return new Promise((resolve) => {
          resolveReset = resolve;
        });
      }
      return Promise.resolve({ ok: false, status: 404, json: async () => ({}) });
    });
    vi.stubGlobal("fetch", fetchMock);

    new Function(loadAuthGateScript())();
    await flushMicrotasks();

    const overlay = document.getElementById(OVERLAY_ID)!;
    const [submitBtn, toggleBtn] = overlay.querySelectorAll("button");
    const stay = overlay.querySelector<HTMLInputElement>('input[name="stay_logged_in"]')!;
    stay.click();
    toggleBtn.click();
    expect(stay.labels![0].hidden).toBe(true);

    const inputs = overlay.querySelectorAll("input");
    const form = overlay.querySelector("form")!;

    // 401 on reset: shows error and does NOT replay
    inputs[0].value = "bad-code";
    inputs[1].value = "new-secret-password";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(overlay.textContent).toContain("Invalid recovery code.");
    expect(resetCalls).toHaveLength(1);
    expect(JSON.parse(resetCalls[0].body)).toEqual({
      recovery_code: "bad-code", new_password: "new-secret-password",
    });
    expect(resetCalls[0].init?.credentials).toBe("same-origin");

    // In-flight valid reset: toggleBtn is disabled and clicking it cannot switch mode
    inputs[0].value = "code-1234";
    inputs[1].value = "new-secret-password";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(submitBtn.disabled).toBe(true);
    expect(toggleBtn.disabled).toBe(true);
    toggleBtn.click(); // must be ignored while disabled

    resolveReset!({
      ok: true,
      status: 200,
      json: async () => ({ recovery_codes: ["rot-aaaa", "rot-bbbb"] }),
    });
    await flushMicrotasks();

    // Overlay stays mounted showing the rotated recovery codes
    expect(document.getElementById(OVERLAY_ID)).not.toBeNull();
    expect(overlay.textContent).toContain("rot-aaaa");
    expect(overlay.textContent).toContain("rot-bbbb");
    expect(toggleBtn.disabled).toBe(false);
    expect(stay.labels![0].hidden).toBe(false);
    expect(stay.disabled).toBe(false);
    expect(stay.checked).toBe(false);
  });
});
