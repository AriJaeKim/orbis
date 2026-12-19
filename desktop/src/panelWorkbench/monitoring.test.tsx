// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import AccountWatch, { watchState } from "./AccountWatch";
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
