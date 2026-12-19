// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DaemonUpdaterCard, type DaemonUpdaterStatus } from "./DaemonUpdaterCard";

afterEach(cleanup);

const enabled: DaemonUpdaterStatus = { enabled: true, removed: false, rollbackSha: "abc123", binarySha: "digest", cleared: null };
const removed: DaemonUpdaterStatus = { ...enabled, enabled: false, removed: true };

function facts() {
  return within(screen.getByTestId("daemon-updater-facts")).getAllByRole("definition").map(node => node.textContent);
}

describe("DaemonUpdaterCard", () => {
  it("shows the daemon's updater state and offers no restore while it is enabled", async () => {
    const load = vi.fn(async () => enabled);
    render(<DaemonUpdaterCard load={load} />);
    expect(await screen.findByText("Enabled")).toBeTruthy();
    expect(facts()).toEqual(["Enabled", "abc123", "digest"]);
    expect(screen.queryByRole("button", { name: "Restore auto-updater" })).toBeNull();
    expect(load).toHaveBeenCalledWith(undefined);
  });

  it("restores a removed auto-updater only through a confirmed daemon reply", async () => {
    const load = vi.fn(async (action?: "restore") => action === "restore" ? enabled : removed);
    render(<DaemonUpdaterCard load={load} />);
    fireEvent.click(await screen.findByRole("button", { name: "Restore auto-updater" }));
    expect((await screen.findByTestId("daemon-updater-notice")).textContent).toContain("restored");
    expect(load).toHaveBeenLastCalledWith("restore");
    expect(facts()[0]).toBe("Enabled");
    expect(screen.queryByRole("button", { name: "Restore auto-updater" })).toBeNull();
  });

  it("shows that managed policy still disables checks after restore", async () => {
    const load = vi.fn(async (action?: "restore") => action ? { ...enabled, enabled: false } : removed);
    render(<DaemonUpdaterCard load={load} />);
    fireEvent.click(await screen.findByRole("button", { name: "Restore auto-updater" }));
    expect(await screen.findByText("Disabled by policy")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Restore auto-updater" })).toBeNull();
  });

  it("fails closed when the restore is not confirmed", async () => {
    const load = vi.fn(async (action?: "restore") => {
      if (action) throw new Error("Unconfirmed updater status");
      return removed;
    });
    render(<DaemonUpdaterCard load={load} />);
    fireEvent.click(await screen.findByRole("button", { name: "Restore auto-updater" }));
    expect((await screen.findByTestId("daemon-updater-failure")).textContent).toContain("did not confirm the restore");
    expect(facts()).toEqual(["Unknown", "Unknown", "Unknown"]);
    expect(screen.queryByRole("button", { name: "Restore auto-updater" })).toBeNull();
  });

  it("shows unknown rollback state and disables restore when the daemon is unreachable", async () => {
    const load = vi.fn(() => Promise.reject(new Error("offline")));
    render(<DaemonUpdaterCard load={load} />);
    expect((await screen.findByTestId("daemon-updater-failure")).textContent).toContain("restore is off");
    expect(facts()).toEqual(["Unknown", "Unknown", "Unknown"]);
    expect(screen.queryByRole("button", { name: "Restore auto-updater" })).toBeNull();
    expect((screen.getByRole("button", { name: "Refresh updater" }) as HTMLButtonElement).disabled).toBe(false);
  });
});
