// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { StreamInput, saveDelegation, useProviderLimits } from "./streamSettings";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function daemon(initial: Record<string, unknown>) {
  let toggles = initial;
  const patches: unknown[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
    expect(String(url)).toMatch(/\/v1\/toggles$/);
    if (init?.method === "PATCH") {
      const patch = JSON.parse(String(init.body));
      patches.push(patch);
      toggles = { ...toggles, ...patch };
    }
    return Response.json({ schema_version: 1, ok: true, toggles });
  });
  return patches;
}

it("submits a complete custom integer and rejects invalid drafts", () => {
  const commit = vi.fn();
  render(<StreamInput label="Parallel workstreams" value="auto" onCommit={commit} />);
  const field = screen.getByRole("spinbutton");
  for (const value of ["", "0", "65", "2.5"]) {
    fireEvent.change(field, { target: { value } });
    fireEvent.click(screen.getByText("Apply"));
  }
  expect(commit).not.toHaveBeenCalled();
  fireEvent.change(field, { target: { value: "37" } });
  fireEvent.keyDown(field, { key: "Enter" });
  expect(commit).toHaveBeenCalledWith(37);
});

it("retains Full Fleet and the separate agent count when replacing auto_delegation", async () => {
  const saved = { enabled: true, mode: "full", agent_count: "7", max_streams: "auto" };
  const patches = daemon({ auto_delegation: saved });
  expect(await saveDelegation({ streams: 64 })).toEqual({ mode: "all", streams: 64 });
  expect(await saveDelegation({ streams: "unlimited" })).toEqual({ mode: "all", streams: "unlimited" });
  expect(patches).toEqual(["64", "unlimited"].map(max_streams => ({ auto_delegation: { ...saved, max_streams } })));
});

function ProviderLimit() {
  const limits = useProviderLimits(true);
  return <StreamInput label="Provider limit" value={limits.values?.codex ?? "unlimited"} allowUnlimited
    disabled={!limits.values} onCommit={n => limits.save("codex", n)} />;
}

it("loads provider granularity and patches only the stream limit, including explicit Unlimited", async () => {
  const patches = daemon({ provider_granularity: { codex: { stream_limit: 42, effort: "high" } } });
  render(<ProviderLimit />);
  const field = await screen.findByDisplayValue("42");
  fireEvent.change(field, { target: { value: "53" } });
  fireEvent.click(screen.getByText("Apply"));
  await waitFor(() => expect(screen.getByDisplayValue("53")).not.toBe(field));
  fireEvent.change(screen.getByRole("spinbutton"), { target: { value: "" } });
  fireEvent.click(screen.getByText("Apply"));
  await screen.findByPlaceholderText("Unlimited");
  expect(patches).toEqual([53, null].map(stream_limit => ({ provider_granularity: { codex: { stream_limit } } })));
});

it("allows the first provider override when the daemon omits its empty map", async () => {
  const patches = daemon({ auto_clear: false });
  render(<ProviderLimit />);
  const field = await screen.findByPlaceholderText("Unlimited");
  fireEvent.change(field, { target: { value: "33" } });
  fireEvent.click(screen.getByText("Apply"));
  await waitFor(() => expect(patches).toEqual([{ provider_granularity: { codex: { stream_limit: 33 } } }]));
});
