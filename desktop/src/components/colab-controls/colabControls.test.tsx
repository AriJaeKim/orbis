// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KeepAlive } from "../../KeepAlive";
import {
  COLAB_SETTINGS_PATH,
  COLAB_START_PATH,
  COLAB_STATUS_PATH,
  COLAB_STOP_PATH,
  normalizeColabStatus,
  startColabRuntime,
  stopColabRuntime,
  unwrapDaemonError,
  updateColabAlwaysActive,
  type ColabStatusSnapshot,
} from "./colabControlsApi";
import { ColabControlsCard } from "./ColabControlsCard";

const tauriMocks = vi.hoisted(() => ({ live: false, invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauriMocks.invoke, isTauri: () => tauriMocks.live }));
vi.mock("../../api", () => ({ isLiveTauri: () => tauriMocks.live }));

afterEach(() => {
  cleanup();
  tauriMocks.live = false;
  tauriMocks.invoke.mockReset();
});

function jsonResp(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function makeStatus(overrides?: Partial<ColabStatusSnapshot>): ColabStatusSnapshot {
  return {
    status: "stopped",
    gpu_tier: "l4",
    model: "qwen3.5-27b",
    settled_cu: 12.5,
    daily_settled_cu: 40.0,
    cap_cu: 100.0,
    daily_cu_cap: 200.0,
    idle_timeout_s: 900,
    always_active: false,
    ...overrides,
  };
}

describe("colabControlsApi", () => {
  it("sends POST /v1/colab/start with exact { tier } body and credentials: same-origin", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) =>
      jsonResp({ schema_version: 1, ...makeStatus({ status: "starting", gpu_tier: "a100" }) }),
    );

    const res = await startColabRuntime("a100", fetchMock);
    expect(res.status).toBe("starting");
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(COLAB_START_PATH);
    expect(init?.method).toBe("POST");
    expect(init?.credentials).toBe("same-origin");
    expect(JSON.parse(String(init?.body))).toEqual({ tier: "a100" });
  });

  it("sends POST /v1/colab/stop with credentials: same-origin and no unknown fields", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) =>
      jsonResp({ schema_version: 1, ...makeStatus({ status: "stopped" }) }),
    );

    const res = await stopColabRuntime(fetchMock);
    expect(res.status).toBe("stopped");
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(COLAB_STOP_PATH);
    expect(init?.method).toBe("POST");
    expect(init?.credentials).toBe("same-origin");
    expect(init?.body).toBeUndefined();
  });

  it("sends PATCH /v1/colab/settings with exact { always_active } body and credentials: same-origin", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) =>
      jsonResp({ schema_version: 1, ...makeStatus({ always_active: true }) }),
    );

    const res = await updateColabAlwaysActive(true, fetchMock);
    expect(res.always_active).toBe(true);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(COLAB_SETTINGS_PATH);
    expect(init?.method).toBe("PATCH");
    expect(init?.credentials).toBe("same-origin");
    expect(JSON.parse(String(init?.body))).toEqual({ always_active: true });
  });

  it("safely unwraps structured daemon { error: { code, message } } and never returns [object Object]", () => {
    expect(
      unwrapDaemonError({ error: { code: "colab_state_conflict", message: "Runtime busy" } }, 409),
    ).toBe("Runtime busy (colab_state_conflict)");

    expect(
      unwrapDaemonError({ error: { code: "cu_cap_reached", settled_cu: 200, cap_cu: 200 } }, 409),
    ).toContain("200.0 / 200.0 CU");

    expect(
      unwrapDaemonError({
        code: "http_error",
        status: 409,
        daemon_code: "cu_cap_reached",
        message: "The daemon returned HTTP 409.",
      }),
    ).toBe("Colab CU cap reached.");

    expect(unwrapDaemonError({ error: { nested: true } }, 500)).not.toContain("[object Object]");
    expect(unwrapDaemonError("[object Object]", 500)).toBe("Colab request failed (HTTP 500).");
    expect(unwrapDaemonError({ unexpected: {} }, 503)).toBe("Colab request failed (HTTP 503).");
  });
});

describe("ColabControlsCard", () => {
  it.each(["success", "failure"])("keeps controls locked during Start after reshow and a stale GET %s", async (outcome) => {
    let finishRead!: (reply: Response) => void;
    let finishStart!: (reply: Response) => void;
    const firstRead = new Promise<Response>((resolve) => { finishRead = resolve; });
    const start = new Promise<Response>((resolve) => { finishStart = resolve; });
    const fetchMock = vi.fn<typeof fetch>()
      .mockReturnValueOnce(firstRead)
      .mockResolvedValueOnce(jsonResp(makeStatus()))
      .mockReturnValueOnce(start)
      .mockResolvedValue(jsonResp(makeStatus({ gpu_tier: "t4" })));
    const providers = (active: boolean) => (
      <KeepAlive active={active}><ColabControlsCard fetchImpl={fetchMock} /></KeepAlive>
    );
    const view = render(providers(true));
    const reopen = () => {
      view.rerender(providers(false));
      view.rerender(providers(true));
    };

    // The second GET wins, leaving the first one outstanding during Start.
    reopen();
    await screen.findByText("stopped");
    const tier = screen.getByLabelText("Colab GPU Tier") as HTMLSelectElement;
    fireEvent.change(tier, { target: { value: "a100" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    reopen();
    await act(async () => finishRead(outcome === "success"
      ? jsonResp(makeStatus({ status: "stopping", gpu_tier: "t4" }))
      : jsonResp({ message: "Old request failed" }, 500)));

    expect(screen.getByRole("button", { name: "Starting…" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("button", { name: "Stop" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("button", { name: "Refresh" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("checkbox").hasAttribute("disabled")).toBe(true);
    expect(tier.disabled).toBe(true);
    expect(tier.value).toBe("a100");
    expect(screen.getByText("stopped")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(fetchMock.mock.calls.map(([path]) => path)).toEqual([COLAB_STATUS_PATH, COLAB_STATUS_PATH, COLAB_START_PATH]);

    await act(async () => finishStart(jsonResp(makeStatus({ status: "running", gpu_tier: "a100" }))));
    expect(screen.getByText("running")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Stop" }).hasAttribute("disabled")).toBe(false);
  });

  it("starts with selected tier, toggles 24/7 always_active, and renders structured daemon errors cleanly", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === COLAB_START_PATH) {
        return jsonResp({ schema_version: 1, ...makeStatus({ status: "running", gpu_tier: "a100" }) });
      }
      if (url === COLAB_SETTINGS_PATH) {
        const body = JSON.parse(String(init?.body));
        return jsonResp({ schema_version: 1, ...makeStatus({ status: "running", always_active: body.always_active }) });
      }
      if (url === COLAB_STOP_PATH) {
        return jsonResp(
          { schema_version: 1, error: { code: "colab_state_conflict", message: "Stop already in progress" } },
          409,
        );
      }
      return jsonResp({ schema_version: 1, ...makeStatus() });
    });

    render(<ColabControlsCard initialStatus={makeStatus()} fetchImpl={fetchMock} />);

    // Change tier to A100 and click Start
    fireEvent.change(screen.getByLabelText("Colab GPU Tier"), { target: { value: "a100" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    expect(JSON.parse(String(fetchMock.mock.calls[0][1]?.body))).toEqual({ tier: "a100" });

    // Toggle 24/7 Always Active checkbox
    const toggle = screen.getByRole("checkbox", { name: /24\/7 Always Active/i }) as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle.checked).toBe(true));
    expect(JSON.parse(String(fetchMock.mock.calls[1][1]?.body))).toEqual({ always_active: true });

    // Trigger structured daemon error on Stop and ensure clean message (never [object Object])
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    const alert = await screen.findByTestId("colab-error");
    expect(alert.textContent).toBe("Stop already in progress (colab_state_conflict)");
    expect(alert.textContent).not.toContain("[object Object]");
  });

  it("does not auto-fetch /v1/colab/status on mount when browser daemon is inactive (offline/demo)", () => {
    const globalFetchSpy = vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("offline"));
    try {
      render(<ColabControlsCard />);
      expect(globalFetchSpy).not.toHaveBeenCalled();
      expect(screen.queryByTestId("colab-error")).toBeNull();
    } finally {
      globalFetchSpy.mockRestore();
    }
  });

  it("routes mount status, start, stop, and settings through daemon_panel_request in live Tauri mode", async () => {
    tauriMocks.live = true;
    const globalFetchSpy = vi.spyOn(globalThis, "fetch");
    tauriMocks.invoke.mockImplementation(async (_cmd: string, args: { request: { method: string; route: string; body?: Record<string, unknown> } }) => {
      const { route, body } = args.request;
      if (route === COLAB_STATUS_PATH) return { schema_version: 1, ...makeStatus({ status: "stopped", gpu_tier: "l4" }) };
      if (route === COLAB_START_PATH) return { schema_version: 1, ...makeStatus({ status: "running", gpu_tier: "a100" }) };
      if (route === COLAB_SETTINGS_PATH) return { schema_version: 1, ...makeStatus({ status: "running", always_active: Boolean(body?.always_active) }) };
      if (route === COLAB_STOP_PATH) {
        throw { code: "http_error", status: 409, daemon_code: "cu_cap_reached", message: "The daemon returned HTTP 409." };
      }
      throw new Error(`unexpected ${route}`);
    });
    try {
      render(<ColabControlsCard />);
      await waitFor(() => expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_panel_request", {
        request: { method: "GET", route: COLAB_STATUS_PATH },
      }));
      expect(globalFetchSpy).not.toHaveBeenCalled();

      fireEvent.change(screen.getByLabelText("Colab GPU Tier"), { target: { value: "a100" } });
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_panel_request", {
        request: { method: "POST", route: COLAB_START_PATH, body: { tier: "a100" } },
      }));

      fireEvent.click(screen.getByRole("checkbox", { name: /24\/7 Always Active/i }));
      await waitFor(() => expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_panel_request", {
        request: { method: "PATCH", route: COLAB_SETTINGS_PATH, body: { always_active: true } },
      }));

      fireEvent.click(screen.getByRole("button", { name: "Stop" }));
      const alert = await screen.findByTestId("colab-error");
      expect(alert.textContent).toBe("Colab CU cap reached.");
      expect(globalFetchSpy).not.toHaveBeenCalled();
    } finally {
      globalFetchSpy.mockRestore();
    }
  });
});

describe("BL-0089: unknown Colab GPU tier and 24/7 state", () => {
  it("stays Unknown when the daemon omits them", () => {
    const status = normalizeColabStatus({ status: "running" });
    expect(status.gpu_tier).toBeNull();
    expect(status.always_active).toBeNull();

    const { container } = render(<ColabControlsCard initialStatus={status} />);
    expect(container.textContent).toContain("Active GPU tierUnknown");
    const toggle = screen.getByRole("checkbox", { name: /24\/7 Always Active.*Unknown/ }) as HTMLInputElement;
    expect(toggle.indeterminate).toBe(true);

    cleanup();
    const minimized = render(<ColabControlsCard initialStatus={status} minimized />);
    expect(minimized.container.textContent).toContain("GPU Unknown · 24/7 Unknown");
  });

  it("keeps an explicit false as Off", () => {
    const status = normalizeColabStatus({ status: "stopped", gpu_tier: "l4", always_active: false });
    const { container } = render(<ColabControlsCard initialStatus={status} minimized />);
    expect(container.textContent).toContain("24/7 Off");
  });
});
