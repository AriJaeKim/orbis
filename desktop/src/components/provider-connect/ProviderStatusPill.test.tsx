// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ProviderConnectPanel } from "./ProviderConnectPanel";
import * as panelModel from "./providerConnectPanelModel";
import { ProviderStatusPill } from "./ProviderStatusPill";

const checkedAt = "2026-12-07T00:00:00Z";
const nowMs = Date.parse(checkedAt);

function setHidden(hidden: boolean) {
  Object.defineProperty(document, "hidden", {
    configurable: true,
    get: () => hidden,
  });
}

afterEach(() => {
  cleanup();
  setHidden(false);
  vi.useRealTimers();
});

describe("ProviderStatusPill leaf clock", () => {
  it("keeps ProviderConnectPanel root at <= 1 render across 10 fake-timer seconds and expires the leaf pill", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(nowMs);
    setHidden(false);

    // ProviderConnectPanel calls buildProviderConnectPanelModel once per root render; ProviderStatusPill does not.
    const buildModelSpy = vi.spyOn(panelModel, "buildProviderConnectPanelModel");
    const { container, unmount } = render(
      <ProviderConnectPanel
        staleAfterMs={5_000}
        observations={{ claude: { status: "connected", checkedAt } }}
      />,
    );

    expect(buildModelSpy).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[data-provider="claude"] [data-status="connected"]')).not.toBeNull();
    expect(vi.getTimerCount()).toBe(1);

    await act(async () => {
      vi.advanceTimersByTime(10_000);
    });

    // The 1s clock ticks live inside ProviderStatusPill, never re-rendering the root panel.
    expect(buildModelSpy).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[data-provider="claude"] [data-status="connected"]')).toBeNull();
    expect(container.querySelectorAll('[data-status="unknown"]')).toHaveLength(7);
    expect(vi.getTimerCount()).toBe(0);

    unmount();
    expect(vi.getTimerCount()).toBe(0);
    buildModelSpy.mockRestore();
  });

  it("halts ticks while document.hidden and transitions immediately on visibilitychange past deadline", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(nowMs);
    setHidden(false);

    const { container, unmount } = render(
      <ProviderStatusPill
        staleAfterMs={2_000}
        observation={{ status: "connected", checkedAt }}
      />,
    );

    expect(container.querySelector('[data-status="connected"]')).not.toBeNull();
    expect(vi.getTimerCount()).toBe(1);

    // Hide the document: interval must stop immediately.
    await act(async () => {
      setHidden(true);
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(vi.getTimerCount()).toBe(0);

    // Advance past deadline while hidden: no timer ticks run.
    await act(async () => {
      vi.advanceTimersByTime(10_000);
    });
    expect(container.querySelector('[data-status="connected"]')).not.toBeNull();
    expect(vi.getTimerCount()).toBe(0);

    // Unhide past deadline: expiry recomputes immediately on visibilitychange.
    await act(async () => {
      setHidden(false);
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(container.querySelector('[data-status="unknown"]')).not.toBeNull();
    expect(vi.getTimerCount()).toBe(0);

    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("shares a single timer across multiple live observations and skips timers when nowMs is controlled", () => {
    vi.useFakeTimers();
    vi.setSystemTime(nowMs);
    setHidden(false);

    const controlled = render(
      <ProviderStatusPill
        nowMs={nowMs}
        staleAfterMs={5_000}
        observation={{ status: "connected", checkedAt }}
      />,
    );
    expect(vi.getTimerCount()).toBe(0);
    controlled.unmount();

    const live = render(
      <ProviderConnectPanel
        staleAfterMs={5_000}
        observations={{
          claude: { status: "connected", checkedAt },
          codex: { status: "connected", checkedAt },
          bonsai: { status: "offline", checkedAt },
        }}
      />,
    );
    expect(vi.getTimerCount()).toBe(1);
    live.unmount();
    expect(vi.getTimerCount()).toBe(0);
  });
});
