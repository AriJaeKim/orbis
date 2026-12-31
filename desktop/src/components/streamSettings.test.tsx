// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { OrchestratorPage } from "./orchestrator-page/OrchestratorPage";
import { ProviderConnectPanel } from "./provider-connect/ProviderConnectPanel";
import { StreamInput, saveDelegation, useDelegateSettings, useProviderLimits } from "./streamSettings";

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
      toggles = { ...toggles, ...patch, ...(patch.auto_delegation ? {
        auto_delegation: { ...Object(toggles.auto_delegation), ...patch.auto_delegation },
      } : {}) };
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

it("retains Full Fleet and the separate agent count with sparse delegation edits", async () => {
  const saved = { enabled: true, mode: "full", agent_count: "7", max_streams: "auto" };
  const patches = daemon({ auto_delegation: saved });
  expect(await saveDelegation({ streams: 64 })).toEqual({ mode: "all", streams: 64 });
  expect(await saveDelegation({ streams: "unlimited" })).toEqual({ mode: "all", streams: "unlimited" });
  expect(patches).toEqual(["64", "unlimited"].map(max_streams => ({ auto_delegation: { max_streams } })));
});

it.each(["confirmed", "refused"])("waits for a %s delegation save before reading the reconnected daemon", async outcome => {
  const reply = (streams: number, always = false) => Response.json({
    schema_version: 1, ok: true,
    toggles: { auto_delegation: { enabled: true, mode: "smart", max_streams: String(streams), always_delegate: always } },
  });
  const refused = outcome === "refused";
  let finish!: () => void;
  const request = vi.spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(reply(3))
    .mockImplementationOnce(() => new Promise<Response>(resolve => {
      finish = () => resolve(refused ? new Response(null, { status: 409 }) : reply(9));
    }))
    .mockResolvedValueOnce(reply(refused ? 5 : 9, true))
    .mockResolvedValueOnce(reply(7));
  const { result, rerender } = renderHook(useDelegateSettings, { initialProps: true });
  await waitFor(() => expect(result.current.streams).toBe(3));
  await act(async () => { result.current.pick({ streams: 9 }); });
  expect(request.mock.calls[1][1]?.method).toBe("PATCH");
  rerender(false);
  await act(async () => { rerender(true); });
  expect(request).toHaveBeenCalledTimes(2);
  await act(async () => { finish(); });
  await waitFor(() => expect(result.current.always).toBe(true));
  expect(request.mock.calls[2][1]?.method).toBe("GET");
  expect(result.current.streams).toBe(refused ? 5 : 9);
  if (refused) {
    expect(result.current.syncError).toContain("Could not save");
    await act(async () => { result.current.pick({ streams: 7 }); });
    expect(result.current.streams).toBe(7);
  }
  expect(result.current.syncError).toBeUndefined();
});

it("keeps focus and the newer draft when an older stream save is acknowledged", () => {
  const commit = vi.fn();
  const view = (value: number) => <StreamInput label="Limit" value={value} onCommit={commit} />;
  const { rerender } = render(view(4));
  const field = screen.getByRole("spinbutton");
  field.focus();
  fireEvent.change(field, { target: { value: "13" } });
  fireEvent.keyDown(field, { key: "Enter" });
  fireEvent.change(field, { target: { value: "29" } });
  rerender(view(13));
  expect(document.activeElement).toBe(field);
  expect(screen.getByDisplayValue("29")).toBe(field);
  fireEvent.keyDown(field, { key: "Enter" });
  expect(commit.mock.calls).toEqual([[13], [29]]);
  rerender(view(29));
  expect(document.activeElement).toBe(field);
  rerender(view(31));
  expect(screen.getByDisplayValue("31")).toBe(field);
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
  await screen.findByPlaceholderText("53");
  expect(screen.getByDisplayValue("53")).toBe(field);
  fireEvent.change(screen.getByRole("spinbutton"), { target: { value: "" } });
  fireEvent.click(screen.getByText("Apply"));
  await screen.findByPlaceholderText("Unlimited");
  expect(patches).toEqual([53, null].map(stream_limit => ({ provider_granularity: { codex: { stream_limit } } })));
});

it("displays legacy limits but only saves values within the editor range", async () => {
  const patches = daemon({ provider_granularity: { codex: { stream_limit: 65 } } });
  render(<ProviderLimit />);
  const field = await screen.findByDisplayValue("65");
  fireEvent.click(screen.getByText("Apply"));
  fireEvent.change(field, { target: { value: "64" } });
  fireEvent.click(screen.getByText("Apply"));
  await screen.findByPlaceholderText("64");
  expect(patches).toEqual([{ provider_granularity: { codex: { stream_limit: 64 } } }]);
});

it("allows the first provider override when the daemon omits its empty map", async () => {
  const patches = daemon({ auto_clear: false });
  render(<ProviderLimit />);
  const field = await screen.findByPlaceholderText("Unlimited");
  fireEvent.change(field, { target: { value: "33" } });
  fireEvent.click(screen.getByText("Apply"));
  await waitFor(() => expect(patches).toEqual([{ provider_granularity: { codex: { stream_limit: 33 } } }]));
});

it("persists always-delegate independently of stream and agent limits", async () => {
  const patches = daemon({ auto_delegation: { enabled: true, mode: "smart", max_streams: "4", agent_count: "2" } });
  expect((await saveDelegation({ always: true })).always).toBe(true);
  expect((await saveDelegation({ always: false })).always).toBeFalsy();
  expect(patches).toEqual([true, false].map(always_delegate => ({ auto_delegation: { always_delegate } })));
});

it("loads and confirms only model and effort through the live provider panel", async () => {
  const patches = daemon({ provider_granularity: { codex: { model: "gpt-6-luna", effort: "low", stream_limit: 7 } } });
  render(<ProviderConnectPanel syncStreams initialTab="advanced" storage={null} />);
  const field = await screen.findByDisplayValue("gpt-6-luna");
  const group = field.closest("fieldset")!;
  expect(group.querySelector("select")!.value).toBe("low");
  fireEvent.change(field, { target: { value: "gpt-6.2-sol" } });
  fireEvent.change(group.querySelector("select")!, { target: { value: "high" } });
  fireEvent.click(group.querySelector("button")!);
  await screen.findByText("Defaults saved.");
  expect(patches).toEqual([{ provider_granularity: { codex: { model: "gpt-6.2-sol", effort: "high" } } }]);
});

it("keeps live composer overrides scoped to their thread", async () => {
  const send = vi.fn().mockResolvedValue({ accepted: true });
  const page = (id: string) => <OrchestratorPage state={{ status: "running", model: "auto" }} entries={[]}
    routeThread={{ id, provider: "auto", model: "auto" }} onSendPrompt={send} />;
  const view = render(page("one"));
  fireEvent.change(screen.getByLabelText("Thread model"), { target: { value: "gpt-6-luna" } });
  fireEvent.change(screen.getByLabelText("Thread effort"), { target: { value: "high" } });
  view.rerender(page("two"));
  expect((screen.getByLabelText("Thread model") as HTMLInputElement).value).toBe("");
  view.rerender(page("one"));
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "review" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  await waitFor(() => expect(send).toHaveBeenCalledWith(expect.objectContaining({ model: "gpt-6-luna", effort: "high" })));
});

it("reverts Auto-Delegate mode to last confirmed daemon state when save fails", async () => {
  let failSave = false;
  const saved = { enabled: true, mode: "smart", max_streams: "4", always_delegate: false };
  vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
    expect(String(url)).toMatch(/\/v1\/toggles$/);
    if (init?.method === "PATCH") {
      if (failSave) return Response.json({ schema_version: 1, ok: false, error: "unavailable" }, { status: 503 });
      Object.assign(saved, JSON.parse(String(init.body)).auto_delegation);
    }
    return Response.json({ schema_version: 1, ok: true, toggles: { auto_delegation: saved } });
  });
  function Probe() {
    const del = useDelegateSettings(true);
    return <div>
      <span data-testid="mode">{del.mode}</span>
      <span data-testid="err">{del.syncError ?? ""}</span>
      <button type="button" onClick={() => del.pick({ mode: "off" })}>Turn off</button>
    </div>;
  }
  render(<Probe />);
  await waitFor(() => expect(screen.getByTestId("mode").textContent).toBe("smart"));
  failSave = true;
  fireEvent.click(screen.getByRole("button", { name: "Turn off" }));
  await waitFor(() => expect(screen.getByTestId("err").textContent).toContain("Could not save"));
  expect(screen.getByTestId("mode").textContent).toBe("smart");
});
