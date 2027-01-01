// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CoreGateWaterfall, type CoreGateRun } from "./CoreGateWaterfall";
import { api } from "../api";
import { gateRunsFromQueue, ProPowerPanel } from "./pro-power/ProPowerPanel";

afterEach(() => {
  cleanup();
});

describe("CoreGateWaterfall", () => {
  const sampleRuns: CoreGateRun[] = [
    {
      id: "run-1",
      label: "PR #1413",
      sha: "a6c1237",
      status: "pass",
      durationMs: 60_000,
      testsRan: 142,
      testsFailed: 0,
    },
    {
      id: "run-2",
      label: "PR #1412",
      sha: "4e234c7",
      status: "fail",
      durationMs: 120_000,
      testsRan: 142,
      testsFailed: 2,
      failingShard: "shard-3",
    },
    {
      id: "run-3",
      label: "PR #1414",
      sha: "9b88110",
      status: "running",
      durationMs: 30_000,
      testsRan: 48,
      testsFailed: 0,
    },
  ];

  it("renders proportional duration bars with strict 0-baseline and semantic status pills", () => {
    const { container } = render(<CoreGateWaterfall runs={sampleRuns} />);

    const region = screen.getByRole("region", { name: "CORE Gate Waterfall" });
    expect(region.getAttribute("data-baseline")).toBe("0");

    const bars = Array.from(container.querySelectorAll(".fw-waterfall-bar")) as HTMLElement[];
    expect(bars).toHaveLength(3);
    expect(bars[0].getAttribute("data-baseline")).toBe("0");
    expect(parseFloat(bars[0].style.width)).toBeCloseTo(50, 2);
    expect(parseFloat(bars[1].style.width)).toBeCloseTo(100, 2);
    expect(parseFloat(bars[2].style.width)).toBeCloseTo(25, 2);

    expect(bars[0].classList.contains("is-pass")).toBe(true);
    expect(bars[1].classList.contains("is-fail")).toBe(true);
    expect(bars[2].classList.contains("is-running")).toBe(true);

    expect(container.textContent).toContain("PASS");
    expect(container.textContent).toContain("FAIL");
    expect(container.textContent).toContain("RUNNING");
    expect(container.textContent).toContain("142 ran");
    expect(container.textContent).toContain("2 failed");
    expect(container.textContent).toContain("1m 00s");
    expect(container.textContent).toContain("2m 00s");
    expect(container.textContent).toContain("30.0s");
  });

  it("scales bars against explicit maxDurationMs with 0-baseline", () => {
    const { container } = render(
      <CoreGateWaterfall runs={sampleRuns.slice(0, 2)} maxDurationMs={240_000} />,
    );
    const bars = Array.from(container.querySelectorAll(".fw-waterfall-bar")) as HTMLElement[];
    expect(parseFloat(bars[0].style.width)).toBeCloseTo(25, 2);
    expect(parseFloat(bars[1].style.width)).toBeCloseTo(50, 2);
  });

  it("triggers onSelectRun when a run row is clicked", () => {
    const onSelectRun = vi.fn();
    render(
      <CoreGateWaterfall
        runs={sampleRuns}
        selectedRunId="run-1"
        onSelectRun={onSelectRun}
      />,
    );

    const rows = screen.getAllByRole("listitem");
    expect(rows[0].getAttribute("aria-pressed")).toBe("true");
    expect(rows[1].getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(rows[1]);
    expect(onSelectRun).toHaveBeenCalledTimes(1);
    expect(onSelectRun).toHaveBeenCalledWith(sampleRuns[1]);
  });

  it("renders honest muted dash (never 0 or fake bars) when empty or unknown", () => {
    const { container, rerender } = render(<CoreGateWaterfall runs={[]} />);
    expect(container.querySelector(".fw-waterfall-bar")).toBeNull();
    expect(screen.getByLabelText("CORE Gate Waterfall: unavailable").textContent).toBe("—");
    expect(container.textContent).not.toContain("0");

    rerender(<CoreGateWaterfall runs={null} />);
    expect(container.querySelector(".fw-waterfall-bar")).toBeNull();
    expect(screen.getByLabelText("CORE Gate Waterfall: unavailable").textContent).toBe("—");

    rerender(
      <CoreGateWaterfall
        runs={[
          {
            id: "unknown-run",
            label: "PR #1415",
            status: "unknown",
            durationMs: null,
            testsRan: null,
            testsFailed: null,
          },
        ]}
      />,
    );
    expect(container.querySelector(".fw-waterfall-bar")).toBeNull();
    const dashes = container.querySelectorAll(".fw-waterfall-unknown");
    expect(dashes.length).toBeGreaterThanOrEqual(2);
    expect(container.textContent).not.toContain("0ms");
  });
});

describe("CoreGateWaterfall in Pro Power", () => {
  it("shows the daemon gate queue with completed and running runs", async () => {
    vi.spyOn(api, "orbisSnapshot").mockResolvedValue({ gate_queue: {
      running: [{ id: 2, pr: 12, head_short: "bbbbbbb", elapsed_s: 5 }],
      queued: [],
      recent_completed: [
        { id: 1, pr: 11, head_short: "aaaaaaa", state: "passed", ran: 142, failed: 0, duration_s: 60 },
      ],
    } });
    render(<ProPowerPanel />);
    expect(await screen.findByText("PR #11")).toBeTruthy();
    expect(screen.getByText("PR #12")).toBeTruthy();
    expect(screen.getByText("142 ran")).toBeTruthy();
    vi.restoreAllMocks();
  });

  it("keeps an unavailable or unrecognised queue unknown", () => {
    expect(gateRunsFromQueue(undefined)).toBeNull();
    expect(gateRunsFromQueue({ available: false, running: [] })).toBeNull();
    expect(gateRunsFromQueue({})).toBeNull();
    expect(gateRunsFromQueue({ running: [] })).toEqual([]);
  });
});
