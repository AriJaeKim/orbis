// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TraceInspectorCard } from "./TraceInspectorCard";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const names = ["cli", "hooks", "mcp", "http", "peer", "delegate"];
const sample = {
  retention: { capacity: 1024, retained_count: 6, oldest: "09:10", newest: "09:12" },
  records: ["Cli", "Hook", "Mcp", "Daemon", "Peer", "Delegate"].map((hop, duration_ms) =>
    ({ trace_id: "000abc", hop, duration_ms })),
};
function neutral() {
  expect(document.querySelector(".ok,.green,.healthy,.success,[class*='-ok'],[data-status='ok']")).toBeNull();
}

it("groups ring records in hop order and shows the retention window", async () => {
  render(<TraceInspectorCard load={async () => sample} />);
  await screen.findByText("000abc");
  expect(screen.getAllByRole("term").map(n => n.textContent)).toEqual(names);
  expect(screen.getAllByRole("definition").map(n => n.textContent)).toEqual(names.map((_, i) => i + " ms"));
  expect(document.body.textContent).toContain("6 retained / 1024 capacity");
  expect(document.body.textContent).toContain("Oldest: 09:10 · Newest: 09:12");
});

it("bounds history to the newest 50 distinct IDs", async () => {
  const traces = Array.from({ length: 52 }, (_, i) => ({ trace_id: String(i), spans: [] }));
  render(<TraceInspectorCard load={async () => ({ traces })} />);
  await screen.findByText("51");
  expect(screen.getAllByRole("article")).toHaveLength(50);
  expect(document.querySelector("code")?.textContent).toBe("51");
  expect(screen.queryByText("1")).toBeNull();
});

it("keeps loading, malformed and empty responses neutral", async () => {
  const load = vi.fn().mockResolvedValueOnce({ records: [{ trace_id: 123 }] }).mockResolvedValue({ records: [] });
  render(<TraceInspectorCard load={load} />);
  screen.getByText(/Loading traces/);
  neutral();
  await screen.findByText("Trace history unknown.");
  screen.getByText(/unknown retained/);
  neutral();
  fireEvent.click(screen.getByText("Refresh"));
  await screen.findByText("No traces retained.");
  neutral();
});

it("offers manual retry without leaking transport errors", async () => {
  const load = vi.fn().mockRejectedValueOnce(Error("private")).mockResolvedValue(sample);
  render(<TraceInspectorCard load={load} />);
  expect((await screen.findByRole("alert")).textContent).toBe("Could not load trace history.");
  neutral();
  fireEvent.click(screen.getByText("Retry"));
  await screen.findByText("000abc");
  expect(load).toHaveBeenCalledTimes(2);
});

it("copies the exact ID only on request and gives accessible fallback", async () => {
  const writeText = vi.fn().mockResolvedValueOnce(undefined).mockRejectedValueOnce(Error());
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  render(<TraceInspectorCard load={async () => sample} />);
  const copy = await screen.findByRole("button", { name: "Copy trace ID" });
  expect(writeText).not.toHaveBeenCalled();
  fireEvent.click(copy);
  expect((await screen.findByText("Trace ID copied.")).getAttribute("role")).toBe("status");
  expect(writeText).toHaveBeenCalledWith("000abc");
  fireEvent.click(copy);
  await screen.findByText(/copy the trace ID manually/);
  screen.getByText("000abc");
});

it("renders IDs, labels and span errors as text with unknown durations", async () => {
  const id = "<img src=x onerror=alert(1)>";
  const spans = [{ hop: "http", duration_ms: -1, label: "<svg>", error: "<script>bad()</script>" }];
  render(<TraceInspectorCard load={async () => ({ traces: [{ trace_id: id, spans }] })} />);
  await screen.findByText(id);
  screen.getByText("<svg> · unknown · <script>bad()</script>");
  expect(document.querySelector("article img,article svg,article script")).toBeNull();
  neutral();
});

it("aborts replaced and unmounted requests even if transport ignores abort", async () => {
  const pending: Array<(data: unknown) => void> = [];
  const load = vi.fn((_signal: AbortSignal) => new Promise(resolve => pending.push(resolve)));
  const view = render(<TraceInspectorCard load={load} />);
  fireEvent.click(screen.getByText("Refresh"));
  expect(load.mock.calls[0][0].aborted).toBe(true);
  await act(async () => pending[1](sample));
  await act(async () => pending[0]({ records: [] }));
  screen.getByText("000abc");
  fireEvent.click(screen.getByText("Refresh"));
  view.unmount();
  expect(load.mock.calls[2][0].aborted).toBe(true);
  await act(async () => pending[2](sample));
  expect(view.container.childNodes).toHaveLength(0);
});
