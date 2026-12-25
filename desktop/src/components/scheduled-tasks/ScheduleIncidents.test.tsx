// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ScheduleIncidents } from "./ScheduleIncidents";
import { parseIncidents, type IncidentsClient, type ScheduleIncident } from "./incidentsClient";

const wire = {
  id: 7, schedule_id: "sched_1", schedule_name: "<img src=x onerror=alert(1)>", kind: "timeout", status: "open",
  reason: "provider_error", occurrence_id: "occ_1", run_number: 4, failure_count: 2, opened_at_ms: 1_000,
  last_failure_at_ms: 2_000, acknowledged_at_ms: null, resolved_at_ms: null, resolution: null,
};
const [incident] = parseIncidents({ schema_version: 1, unresolved_count: 1, incidents: [wire] }) as [ScheduleIncident];

function client(rows: ScheduleIncident[]): IncidentsClient {
  return {
    list: vi.fn(async () => rows),
    update: vi.fn(async (_id: number, status: "acknowledged" | "resolved") => ({ ...incident, status })),
  };
}

afterEach(cleanup);

describe("ScheduleIncidents", () => {
  it("says so when there are none", async () => {
    render(<ScheduleIncidents client={client([])} />);
    expect(await screen.findByText("No schedule incidents recorded.")).toBeTruthy();
  });

  it("shows daemon text as text, then acknowledges and resolves", async () => {
    const api = client([incident]);
    const { container } = render(<ScheduleIncidents client={api} />);
    expect(await screen.findByText(wire.schedule_name)).toBeTruthy();
    expect(container.querySelector("img")).toBeNull();
    expect(screen.getByText("Schedule incidents (1 unresolved)")).toBeTruthy();
    fireEvent.click(screen.getByText("Acknowledge"));
    expect(await screen.findByText(/acknowledged/)).toBeTruthy();
    expect(api.update).toHaveBeenLastCalledWith(7, "acknowledged");
    expect(screen.queryByText("Acknowledge")).toBeNull();
    fireEvent.click(screen.getByText("Resolve"));
    expect(await screen.findByText(/resolved by hand/)).toBeTruthy();
    expect(screen.queryByText("Resolve")).toBeNull();
  });

  it("keeps the list when an update fails", async () => {
    const api = { ...client([incident]), update: vi.fn(async () => { throw new Error("HTTP 503"); }) };
    render(<ScheduleIncidents client={api} />);
    fireEvent.click(await screen.findByText("Resolve"));
    expect((await screen.findByRole("alert")).textContent).toContain("Could not update");
    expect(screen.getByText(wire.schedule_name)).toBeTruthy();
  });
});

describe("parseIncidents", () => {
  it("refuses a malformed reply", () => {
    for (const bad of [null, {}, { incidents: [{}] }, { incidents: [{ ...wire, status: "later" }] }, { incidents: [{ ...wire, id: "7" }] }]) {
      expect(() => parseIncidents(bad)).toThrow("Invalid incident list");
    }
  });
});
