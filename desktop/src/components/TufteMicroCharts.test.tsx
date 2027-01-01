// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { EnvelopeBulletGraph, InlineSparkline } from "./TufteMicroCharts";
import { ProviderPacingAndInstallPanel } from "./provider-pacing/ProviderPacingAndInstallPanel";

afterEach(() => {
  cleanup();
});

describe("InlineSparkline", () => {
  it("renders an SVG polyline with a strict 0-baseline and optional even-pace line", () => {
    const { container } = render(
      <InlineSparkline
        values={[20, 35, 50, 65]}
        evenPaceValue={55}
        max={100}
        width={80}
        height={20}
        label="Claude 7-day burn"
      />,
    );

    const svg = screen.getByRole("img", { name: "Claude 7-day burn" });
    expect(svg.getAttribute("data-baseline")).toBe("0");

    const baseline = container.querySelector('line[data-baseline="0"]');
    expect(baseline).not.toBeNull();
    // Bottom of plot area: height (20) - padY (2) = 18
    expect(baseline?.getAttribute("y1")).toBe("18");
    expect(baseline?.getAttribute("y2")).toBe("18");

    const paceLine = container.querySelector('line[data-even-pace="true"]');
    expect(paceLine).not.toBeNull();

    const polyline = container.querySelector("polyline");
    expect(polyline).not.toBeNull();
    const points = polyline?.getAttribute("points") ?? "";
    expect(points.split(" ").length).toBe(4);
  });

  it("renders honest muted dash (never 0) when data is empty or unknown", () => {
    const { container, rerender } = render(<InlineSparkline values={[]} label="Empty series" />);
    expect(container.querySelector("svg")).toBeNull();
    expect(screen.getByLabelText("Empty series: unavailable").textContent).toBe("—");
    expect(container.textContent).not.toContain("0");

    rerender(<InlineSparkline values={null} label="Null series" />);
    expect(container.querySelector("svg")).toBeNull();
    expect(screen.getByLabelText("Null series: unavailable").textContent).toBe("—");

    rerender(<InlineSparkline values={[null, undefined, Number.NaN]} label="Invalid series" />);
    expect(container.querySelector("svg")).toBeNull();
    expect(screen.getByLabelText("Invalid series: unavailable").textContent).toBe("—");
  });
});

describe("EnvelopeBulletGraph", () => {
  it("renders target marker tick, bands, value bar, and tabular-nums readout", () => {
    const { container } = render(
      <EnvelopeBulletGraph
        label="fw-daemon RAM"
        value={13.99}
        target={15}
        max={20}
        unit="MB"
      />,
    );

    const meter = screen.getByRole("meter", { name: "fw-daemon RAM" });
    expect(meter.getAttribute("aria-valuemin")).toBe("0");
    expect(meter.getAttribute("aria-valuemax")).toBe("20");
    expect(meter.getAttribute("aria-valuenow")).toBe("13.99");

    expect(container.textContent).toContain("13.99 / 15 MB");

    const targetTick = container.querySelector('.fw-bullet-target[data-target="15"]') as HTMLElement | null;
    expect(targetTick).not.toBeNull();
    expect(targetTick?.style.left).toBe("75%");

    const valueBar = container.querySelector(".fw-bullet-value") as HTMLElement | null;
    expect(valueBar).not.toBeNull();
    expect(valueBar?.classList.contains("is-warn")).toBe(true);
    expect(parseFloat(valueBar?.style.width ?? "0")).toBeCloseTo(69.95, 2);

    expect(container.querySelector(".fw-bullet-band-ok")).not.toBeNull();
    expect(container.querySelector(".fw-bullet-band-warn")).not.toBeNull();
    expect(container.querySelector(".fw-bullet-band-bad")).not.toBeNull();
  });

  it("renders honest muted dash (never 0) when value is null or undefined", () => {
    const { container } = render(
      <EnvelopeBulletGraph
        label="VRAM"
        value={null}
        target={8}
        max={12}
        unit="GB"
      />,
    );

    expect(screen.getByLabelText("VRAM: unavailable").textContent).toBe("—");
    expect(container.querySelector(".fw-bullet-value")).toBeNull();
    expect(container.textContent).not.toContain("0 /");
  });
});

describe("InlineSparkline in provider pacing", () => {
  it("plots supplied usage history and stays unknown for providers without it", () => {
    render(<ProviderPacingAndInstallPanel usageHistory={{ claude: [10, 40, 70] }} />);
    const claude = screen.getByLabelText(/^Claude.*usage history/);
    expect(claude.querySelector("polyline")).toBeTruthy();
    const codex = screen.getByLabelText(/^Codex.*usage history/);
    expect(codex.querySelector("polyline")).toBeNull();
    expect(codex.textContent).toBe("—");
  });
});
