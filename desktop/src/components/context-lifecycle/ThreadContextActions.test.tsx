// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "../../browserDaemonTransport";
import { V1_ROUTES } from "../../generated/v1-client";
import { ThreadContextActions } from "./ThreadContextActions";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../../api", () => ({ isLiveTauri: () => true }));
vi.mock("../../browserDaemonTransport", () => ({
  browserDaemonFetchJson: vi.fn(),
  shouldUseBrowserDaemonTransport: vi.fn(() => false),
}));
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});
const button = (name: string) => screen.getByRole("button", { name }) as HTMLButtonElement;

it("confirms a clean context on the selected T3 thread and never sends on cancel", async () => {
  vi.mocked(invoke).mockResolvedValueOnce({ schema_version: 1, thread_key: "t3:mcp:1", run_id: "r", action: "clear_context" });
  render(<ThreadContextActions threadId="t3:mcp:1" />);
  fireEvent.click(button("Clear Context"));
  fireEvent.click(button("Cancel"));
  expect(invoke).not.toHaveBeenCalled();
  fireEvent.click(button("Clear Context"));
  expect(invoke).not.toHaveBeenCalled();
  fireEvent.click(button("Confirm clear"));
  expect(invoke).toHaveBeenCalledExactlyOnceWith("daemon_change_thread_context", {
    threadKey: "t3:mcp:1", action: "clear_context",
  });
  expect(await screen.findByText("Fresh turn started.")).toBeTruthy();
  expect(button("Clear Context").disabled).toBe(false);
});

it("locks both buttons during restore, reports failure and can retry", async () => {
  let fail!: (e: Error) => void;
  vi.mocked(invoke).mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }))
    .mockResolvedValueOnce({ schema_version: 1, thread_key: "orbis:a", action: "clear_and_restore", bookmark_sha256: "a".repeat(64) });
  render(<ThreadContextActions threadId="a" />);
  fireEvent.click(button("Clear & Restore"));
  expect(button("Clear Context").disabled).toBe(true);
  expect(button("Clear & Restore").disabled).toBe(true);
  fireEvent.click(button("Clear & Restore"));
  expect(invoke).toHaveBeenCalledExactlyOnceWith("daemon_change_thread_context", {
    threadKey: "orbis:a", action: "clear_and_restore",
  });
  fail(new Error("Thread is busy"));
  expect(await screen.findByText("Thread is busy")).toBeTruthy();
  expect(button("Clear Context").disabled).toBe(false);
  fireEvent.click(button("Clear & Restore"));
  expect(await screen.findByText(/handoff restored/)).toBeTruthy();
});

it("uses the canonical browser route and rejects an unrelated success response", async () => {
  vi.mocked(shouldUseBrowserDaemonTransport).mockReturnValueOnce(true);
  vi.mocked(browserDaemonFetchJson).mockResolvedValueOnce({ schema_version: 1, thread_key: "other", action: "clear_context" });
  render(<ThreadContextActions threadId="t3:mcp:launch:1" />);
  fireEvent.click(button("Clear Context"));
  fireEvent.click(button("Confirm clear"));
  expect(browserDaemonFetchJson).toHaveBeenCalledWith({
    method: "POST", path: V1_ROUTES.postThreadsIdContext.replace("{id}", "t3%3Amcp%3Alaunch%3A1"), body: { action: "clear_context" }, requireSchemaVersion: true,
  });
  expect(await screen.findByText(/unconfirmed/)).toBeTruthy();
  expect(button("Clear & Restore").disabled).toBe(false);
});
