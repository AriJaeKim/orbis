// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ForceReleaseButton, LeaseBadge, leaseRemaining } from "../BacklogLease";
import { QueueBookmarksPanel } from "../QueueBookmarksPanel";
import { mapBacklog } from "../panelWorkbench/panelFeedModels";

afterEach(cleanup);

const ROW = { id: "BL-0001", title: "Task", repo: "fw", priority: "P1", status: "in_progress", updated_at: "2026-12-01T00:00:00Z" };

describe("backlog leases", () => {
  it("describes the remaining time", () => {
    expect([0, 59, 60, 3_720].map((s) => leaseRemaining(1_000 + s, 1_000_000)))
      .toEqual(["lease expired", "less than 1 min left", "1 min left", "1 h 2 min left"]);
  });

  it("maps a claim only when a host holds the task", () => {
    const claim = { claim_owner_host: "pc-a", claim_worker_id: "w", claim_expires_at: "2026-12-01T00:15:00Z" };
    expect(mapBacklog({ items: [{ ...ROW, ...claim }] })[0].claim)
      .toEqual({ host: "pc-a", worker: "w", expiresAtEpochS: Date.parse(claim.claim_expires_at) / 1000 });
    expect(mapBacklog({ items: [{ ...ROW, claim_owner_host: null }] })[0]).not.toHaveProperty("claim");
    expect(mapBacklog({ items: [{ ...ROW, claim_owner_host: "pc-a", claim_expires_at: "bad" }] })[0].claim)
      .toEqual({ host: "pc-a", worker: null, expiresAtEpochS: null });
  });

  it("shows the holder as text and offers release only for claimed tasks", () => {
    const host = "<img src=x onerror=alert(1)>";
    const items = mapBacklog({ items: [{ ...ROW, claim_owner_host: host }, { ...ROW, id: "BL-0002" }] });
    const view = render(<QueueBookmarksPanel queueItems={items} bookmarks={[]} onForceRelease={async () => undefined} />);
    expect(screen.getByText(`Claimed by ${host}`)).toBeTruthy();
    expect(view.container.querySelector("img")).toBeNull();
    expect(screen.getAllByRole("button", { name: "Force Release" })).toHaveLength(1);
    view.rerender(<QueueBookmarksPanel queueItems={items} bookmarks={[]} />);
    expect(screen.queryByRole("button", { name: "Force Release" })).toBeNull();
  });

  it("releases after a confirmation and reports a refusal", async () => {
    const release = vi.fn().mockRejectedValueOnce(new Error("403")).mockResolvedValue({});
    render(<><LeaseBadge claim={{ host: "pc-a", worker: null, expiresAtEpochS: null }} /><ForceReleaseButton id="BL-0001" onRelease={release} /></>);
    fireEvent.click(screen.getByRole("button", { name: "Force Release" }));
    expect(release).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Confirm Force Release" }));
    expect((await screen.findByRole("alert")).textContent).toContain("Not released");
    fireEvent.click(screen.getByRole("button", { name: "Force Release" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Force Release" }));
    await screen.findByRole("button", { name: "Force Release" });
    expect(release.mock.calls).toEqual([["BL-0001"], ["BL-0001"]]);
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
