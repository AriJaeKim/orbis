// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import AccountWatch, { watchState } from "./AccountWatch";
import { LiveFeed, formatSensorReading, normalizeSensorEnvelope, sensorChartValue } from "./LiveFeed";
import ResourceTelemetry from "./ResourceTelemetry";
import TurnEvents, { settlement } from "./TurnEvents";
import { apiJson } from "./panelFeeds";
import { V1_ROUTES } from "../generated/v1-client";

vi.mock("./panelFeeds", () => ({ apiJson: vi.fn() }));
const request = vi.mocked(apiJson);
afterEach(() => { cleanup(); request.mockReset(); });

it("pages forward and back using the daemon cursor", async () => {
  request.mockImplementation(async (_, route) => {
    const first = route.includes("after_seq=0&");
    const seq = first ? 17 : 22;
    return { events: [{ seq, kind: first ? "started" : "finished" }], next_after_seq: seq, has_more: first };
  });
  render(<TurnEvents />);
  fireEvent.click(await screen.findByText("Next 100"));
  await screen.findByText("#22 finished");
  expect(request).toHaveBeenCalledWith("GET", V1_ROUTES.getTurnsEvents + "?after_seq=17&limit=100");
  fireEvent.click(screen.getByText("Previous"));
  await screen.findByText("#17 started");
});

it("uses the literal MCP thread ID for events and settlement", async () => {
  const id = "mcp:launch:a.b-c_d";
  request.mockImplementation(async (_, route) => route.startsWith(V1_ROUTES.getTurnsSettlement)
    ? { thread_id: id, state: "settled", dependencies: [], waiting_runtime_requests: [], truncated: false }
    : { events: [], next_after_seq: 0, has_more: false });
  render(<TurnEvents />);
  await screen.findByText(/No events/);
  fireEvent.change(screen.getByLabelText("Thread ID"), { target: { value: id } });
  fireEvent.click(screen.getByText("Apply filter"));
  await screen.findByText(/Settled/);
  expect(request).toHaveBeenCalledWith("GET", V1_ROUTES.getTurnsSettlement + "?thread_id=" + id);
  expect(request).toHaveBeenCalledWith("GET", V1_ROUTES.getTurnsEvents + "?after_seq=0&limit=100&thread_id=" + id);
});

it("reports only pending and delivered dependencies and preserves truncation", () => {
  const data = { thread_id: "mcp:a", state: "waiting_for_dependencies", truncated: true,
    dependencies: ["pending", "delivered", "consumed"].map(status => ({ status })), waiting_runtime_requests: ["r"] };
  expect(settlement(data, "mcp:a")).toContain("2+ open dependencies (truncated) · 1 waiting requests");
  expect(() => settlement(data, "other")).toThrow();
});

const watch = { status: "unconfigured", interval_bounds_seconds: [900, 86400], accounts: [] };
it("adds a handle without sending credentials", async () => {
  request.mockResolvedValue(watch);
  render(<AccountWatch />);
  fireEvent.change(await screen.findByLabelText("Add account handle"), { target: { value: "sample" } });
  fireEvent.click(screen.getByText("Add account"));
  await screen.findByText("Saved.");
  expect(request).toHaveBeenCalledWith("PATCH", V1_ROUTES.patchXWatch, { handle: "sample" });
});

it("rejects unknown status, inconsistent activity and X page URLs", () => {
  expect(() => watchState({ ...watch, status: "future" })).toThrow();
  expect(() => watchState({ ...watch, status: "active" })).toThrow();
  expect(() => watchState({ ...watch, status: "active", accounts: [{
    handle: "sample", enabled: true, interval_seconds: 900, x_status: "active",
    sources: { rss_atom_url: "https://x.com/sample", github_atom_url: null, github_starred_url: null },
  }] })).toThrow();
});

it("normalizes all 4 sensor states, produces NaN chart gaps, and rejects invalid probes", () => {
  const fresh = normalizeSensorEnvelope({ state: "fresh", value: 23.5, observed_at_ms: 10, age_ms: 5, ttl_ms: 15000 });
  expect(fresh.state).toBe("fresh");
  expect(sensorChartValue(fresh)).toBe(23.5);
  expect(formatSensorReading(fresh)).toBe("23.5% FRESH");

  const legitimateZero = normalizeSensorEnvelope({ state: "fresh", value: 0, observed_at_ms: 10, age_ms: 0, ttl_ms: 15000 });
  expect(sensorChartValue(legitimateZero)).toBe(0);
  expect(formatSensorReading(legitimateZero)).toBe("0% FRESH");

  const stale = normalizeSensorEnvelope({ state: "stale", value: 71, observed_at_ms: 10, age_ms: 20000, ttl_ms: 15000 });
  expect(stale.state).toBe("stale");
  expect(sensorChartValue(stale)).toBe(71);
  expect(formatSensorReading(stale)).toBe("71% STALE");

  const staleEmpty = normalizeSensorEnvelope({ state: "stale", value: null, observed_at_ms: 10, age_ms: 20000, ttl_ms: 15000 });
  expect(Number.isNaN(sensorChartValue(staleEmpty))).toBe(true);
  expect(formatSensorReading(staleEmpty)).toBe("STALE");

  const unknown = normalizeSensorEnvelope({ state: "unknown", value: 0, observed_at_ms: null, age_ms: null, ttl_ms: 30000 });
  expect(unknown).toMatchObject({ state: "unknown", value: null });
  expect(Number.isNaN(sensorChartValue(unknown))).toBe(true);
  expect(formatSensorReading(unknown)).toBe("UNKNOWN");

  for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, -1, 100.1, ""]) {
    const uncertain = normalizeSensorEnvelope({ state: "fresh", value: bad, ttl_ms: 15000 });
    expect(uncertain.state).toBe("uncertain");
    expect(uncertain.value).toBeNull();
    expect(Number.isNaN(sensorChartValue(uncertain))).toBe(true);
    expect(formatSensorReading(uncertain)).toBe("UNCERTAIN");
  }

  const hostile = normalizeSensorEnvelope({ state: "<img src=x onerror=alert(1)>", value: 50, ttl_ms: 15000 });
  expect(hostile.state).toBe("uncertain");
  expect(hostile.value).toBeNull();
  expect(Number.isNaN(sensorChartValue(hostile))).toBe(true);
});

it("renders 4-state sensor badges and WAVE INHIBIT cleanly without XSS or 0% fallback", async () => {
  const load = vi.fn().mockResolvedValue({
    wave_inhibit: true,
    sensors: {
      cpu: { state: "fresh", value: 18, observed_at_ms: 1, age_ms: 100, ttl_ms: 15000 },
      ram: { state: "stale", value: 64, observed_at_ms: 1, age_ms: 20000, ttl_ms: 15000 },
      disk: { state: "uncertain", value: Number.NaN, observed_at_ms: 1, age_ms: 100, ttl_ms: 60000 },
      gpu: { state: "unknown", value: null, observed_at_ms: null, age_ms: null, ttl_ms: 30000 },
    },
  });
  const { container } = render(
    <LiveFeed source="Resource telemetry" load={load} render={() => <span>panel</span>} />
  );
  await waitFor(() => expect(screen.getByTestId("live-feed").dataset.feedState).toBe("ready"));
  expect(screen.getByTestId("live-feed").dataset.waveInhibit).toBe("true");
  expect(screen.getByTestId("live-feed").dataset.sensorState).toBe("uncertain");
  expect(screen.getByTestId("wave-inhibit-badge").textContent).toBe("WAVE INHIBIT");
  expect(screen.getByTestId("sensor-badge-cpu").textContent).toBe("CPU 18% FRESH");
  expect(screen.getByTestId("sensor-badge-ram").textContent).toBe("RAM 64% STALE");
  expect(screen.getByTestId("sensor-badge-disk").textContent).toBe("DISK UNCERTAIN");
  expect(screen.getByTestId("sensor-badge-gpu").textContent).toBe("GPU UNKNOWN");
  expect(container.querySelector("img")).toBeNull();
});

it("downgrades fresh sensor envelopes to STALE after a failed poll and hides WAVE INHIBIT when false", async () => {
  const load = vi.fn()
    .mockResolvedValueOnce({
      wave_inhibit: false,
      sensors: { cpu: { state: "fresh", value: 33, observed_at_ms: 1, age_ms: 100, ttl_ms: 15000 } },
    })
    .mockRejectedValueOnce(new Error("offline"));
  render(
    <LiveFeed source="Resource telemetry" load={load} pollMs={60000} render={(_d, reload) => <button type="button" onClick={reload}>Poll</button>} />
  );
  await waitFor(() => expect(screen.getByTestId("sensor-badge-cpu").textContent).toBe("CPU 33% FRESH"));
  expect(screen.queryByTestId("wave-inhibit-badge")).toBeNull();
  fireEvent.click(screen.getByText("Poll"));
  await waitFor(() => expect(screen.getByTestId("live-feed").dataset.feedState).toBe("stale"));
  expect(screen.getByTestId("live-feed").dataset.sensorState).toBe("stale");
  expect(screen.getByTestId("sensor-badge-cpu").textContent).toBe("CPU 33% STALE");
});

it("fails closed to unknown on load error with no sensor fabrication", async () => {
  const load = vi.fn().mockRejectedValue(new Error("boom"));
  render(
    <LiveFeed
      telemetryEnvelopes
      source="<script>alert(1)</script>"
      load={load}
      render={(data) => <span>{data ? "ok" : "none"}</span>}
    />
  );
  await waitFor(() => expect(screen.getByTestId("live-feed").dataset.feedState).toBe("error"));
  expect(screen.getByTestId("live-feed").dataset.sensorState).toBe("unknown");
  expect(screen.getByTestId("live-feed").dataset.waveInhibit).toBe("false");
  expect(screen.queryByTestId("live-feed-sensors")).toBeNull();
  expect(screen.getByTestId("live-feed-error").textContent).toContain("<script>alert(1)</script>");
  expect(document.querySelector("script")).toBeNull();
});

it("wires ResourceTelemetry to /v1/telemetry/resources with NaN chart gaps and omits sensor state on unrelated feeds", async () => {
  request.mockResolvedValue({
    schema_version: 1,
    wave_inhibit: true,
    sensors: {
      cpu: { state: "fresh", value: 41.5, observed_at_ms: 100, age_ms: 20, ttl_ms: 15000 },
      ram: { state: "stale", value: 73, observed_at_ms: 100, age_ms: 20000, ttl_ms: 15000 },
      disk: { state: "fresh", value: 58, observed_at_ms: 100, age_ms: 20, ttl_ms: 60000 },
      gpu: { state: "unknown", value: null, observed_at_ms: null, age_ms: null, ttl_ms: 30000 },
    },
    samples: [
      { sampled_at_ms: 1000, pid: 77, cpu_percent: 150.0, resident_bytes: 52_428_800 },
      { sampled_at_ms: 6000, pid: 77, cpu_percent: null, resident_bytes: 52_428_800 },
      { sampled_at_ms: 11000, pid: 77, cpu_percent: 25.0, resident_bytes: 52_428_800 },
    ],
  });
  render(<ResourceTelemetry />);
  await waitFor(() => expect(request).toHaveBeenCalledWith("GET", V1_ROUTES.getTelemetryResources));
  await waitFor(() => expect(screen.getByTestId("live-feed").dataset.feedState).toBe("ready"));
  expect(screen.getByTestId("wave-inhibit-badge").textContent).toBe("WAVE INHIBIT");
  expect(screen.getByTestId("sensor-badge-cpu").textContent).toBe("CPU 41.5% FRESH");
  expect(screen.getByTestId("sensor-badge-disk").textContent).toBe("DISK 58% FRESH");
  expect(screen.getByTestId("resource-telemetry-summary").textContent).toContain("Latest CPU 25.0%");
  const pathD = screen.getByTestId("resource-telemetry-sparkline-path").getAttribute("d") ?? "";
  expect((pathD.match(/M/g) ?? []).length).toBe(2);
  cleanup();

  // Unrelated non-telemetry LiveFeed panels must not fabricate data-sensor-state="fresh".
  const loadOther = vi.fn().mockResolvedValue({ air_gap_mode: true });
  render(<LiveFeed source="Air-gap preference" load={loadOther} render={() => <span>other</span>} />);
  await waitFor(() => expect(screen.getByTestId("live-feed").dataset.feedState).toBe("ready"));
  expect(screen.getByTestId("live-feed").dataset.sensorState).toBeUndefined();
  expect(screen.getByTestId("live-feed").dataset.waveInhibit).toBeUndefined();
});
