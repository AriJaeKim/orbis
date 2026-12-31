// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { apiJson } from "../panelWorkbench/panelFeeds";
import { V1_ROUTES } from "../generated/v1-client";
import { PeerThreads } from "./PeerThreads";

vi.mock("../panelWorkbench/panelFeeds", () => ({ apiJson: vi.fn() }));
const api = vi.mocked(apiJson);
afterEach(() => { cleanup(); api.mockReset(); });
const chat = { thread_id: "same", source: "t3", title: "Build", status: "running",
  model: null, provider: null, current_activity: null };
const host = { host_id: "pc.example", host_name: "workstation-a", status: "online", is_local: false,
  threads: [chat], recent: [{ ...chat, source: "daemon", title: "Draft", status: "recent" }] };
const hosts = [{ ...host, host_name: "Local", is_local: true }, host,
  { host_id: "desk", host_name: "node-b", status: "unreachable", is_local: false, threads: null }];
const target = { peer_id: "pc.example", thread_id: "same", source: "t3" };
const page = { thread_id: "same", source: "t3", messages: [{ role: "assistant", content: "Remote text" }] };
const route = V1_ROUTES.postPeers + "?scope=thread_proxy";

it("groups both recent and active chats by peer and opens a read-only native transcript", async () => {
  api.mockResolvedValueOnce({ hosts }).mockResolvedValueOnce({ ...page, source: "daemon" });
  render(<PeerThreads filter="all" search="" />);
  expect(await screen.findByText("workstation-a")).toBeTruthy();
  expect(screen.getByText("node-b").parentElement?.textContent).toMatch(/unreachable/);
  expect(screen.queryByText("Local")).toBeNull();
  expect(screen.getByText("Build")).toBeTruthy();
  fireEvent.click(screen.getByText("Draft"));
  expect(await screen.findByText("Remote text", { exact: false })).toBeTruthy();
  expect(api).toHaveBeenLastCalledWith("POST", route, { ...target, source: "daemon" });
  expect(screen.getByText(/Read-only/)).toBeTruthy();
  expect(screen.queryByRole("textbox")).toBeNull();
});

it("sends only on explicit action, retains unconfirmed drafts and reuses the T3 request ID", async () => {
  api.mockResolvedValueOnce({ hosts }).mockResolvedValueOnce(page).mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce({ ...target, accepted: true }).mockResolvedValueOnce(page);
  render(<PeerThreads filter="active" search="" />);
  fireEvent.click(await screen.findByText("Build"));
  const input = await screen.findByRole("textbox") as HTMLTextAreaElement;
  expect(screen.queryByText(/Read-only/)).toBeNull();
  expect(api).toHaveBeenCalledTimes(2);
  expect(api).toHaveBeenLastCalledWith("POST", route, target);
  fireEvent.change(input, { target: { value: "continue" } });
  fireEvent.click(screen.getByText("Send to workstation-a"));
  expect(await screen.findByText(/unconfirmed/)).toBeTruthy();
  expect(input.value).toBe("continue");
  const key = api.mock.calls[2][2]?.client_request_id;
  expect(key).toBeTruthy();
  fireEvent.click(screen.getByText("Send to workstation-a"));
  expect(await screen.findByText("Accepted on workstation-a")).toBeTruthy();
  expect(api).toHaveBeenNthCalledWith(4, "POST", route, { ...target, message: "continue", client_request_id: key });
});

it("denied history never enables sending and leaves local controls available", async () => {
  api.mockResolvedValueOnce({ hosts }).mockRejectedValueOnce(new Error("denied"));
  const local = vi.fn();
  render(<><button onClick={local}>Local</button><PeerThreads filter="all" search="Build" /></>);
  fireEvent.click(await screen.findByText("Build"));
  expect(await screen.findByText(/History unavailable/)).toBeTruthy();
  expect(screen.queryByRole("textbox")).toBeNull();
  fireEvent.click(screen.getByText("Local"));
  expect(local).toHaveBeenCalledOnce();
});
