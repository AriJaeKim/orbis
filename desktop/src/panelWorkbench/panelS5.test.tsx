// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { Suspense } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { WorkPanel } from "../routeRegistry";
import { PanelWorkbench } from "./PanelWorkbench";
import { createDecisionController } from "../components/approval-inbox/approvalInboxModel";
import { forceReleaseBacklog } from "./backlogRelease";
import { cancelRuntimeRequest, decideApproval, inviteTeammate, loadHud, loadRagSnapshot, loadTeam, reconcileApproval, updateRole } from "./panelFeeds";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function daemon() {
  const replies = new Map<string, object>();
  const writes: [string, string, Record<string, unknown>][] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (url, options) => {
    const path = new URL(String(url), location.origin).pathname;
    const payload = JSON.parse(String(options?.body ?? "{}"));
    if (options?.method !== "GET") writes.push([options?.method ?? "", path, payload]);
    const data = replies.get(path);
    if (!data) throw new Error("Unexpected request");
    return Response.json({ schema_version: 1, ...data });
  });
  return { replies, writes };
}

describe("S5 daemon panels", () => {
  it("recovers a committed approval after losing its reply using exactly the original attempt", async () => {
    const writes: unknown[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (_, options) => {
      if (options?.method === "GET") return Response.json({ schema_version: 1, ok: true, count: 0, requests: [] });
      const body = JSON.parse(String(options?.body));
      writes.push(body);
      if (writes.length === 1) throw new Error("response lost after commit");
      return Response.json({ schema_version: 1, ok: true, id: "apr-one", status: "confirmed", ...body });
    });
    const controller = createDecisionController({ onDecision: decideApproval, reconcileDecision: reconcileApproval });
    expect(await controller.submit("apr-one", "approve", "r1")).toBe("confirmed");
    expect(writes).toHaveLength(2);
    expect(writes[1]).toEqual(writes[0]);
  });

  it("distinguishes a replacement from an absent or conflicting receipt", async () => {
    const { replies, writes } = daemon();
    const meta = { revision: "r1", attemptId: "a1", decision: "approve" } as const;
    replies.set(V1_ROUTES.getRuntimeRequests, { ok: true, count: 1, requests: [{ id: "apr-one", revision: "r2" }] });
    await expect(reconcileApproval("apr-one", meta)).resolves.toMatchObject({ status: "stale", currentRevision: "r2" });
    expect(writes).toHaveLength(0);
    replies.set(V1_ROUTES.getRuntimeRequests, { ok: true, count: 0, requests: [] });
    await expect(reconcileApproval("apr-one", meta)).resolves.toMatchObject({ status: "unconfirmed" });
    const path = V1_ROUTES.postApprovalsIdDecide.replace("{id}", "apr-one");
    for (const mismatch of [{ decision: "reject" }, { attemptId: "a2" }, { revision: "r2" }, { id: "apr-other" }]) {
      replies.set(path, { ok: true, id: "apr-one", status: "confirmed", ...meta, ...mismatch });
      await expect(reconcileApproval("apr-one", meta)).resolves.toMatchObject({ status: "unconfirmed" });
    }
  });

  it("cancels a waiting request only on a confirmed cancelled receipt", async () => {
    const { replies, writes } = daemon();
    const path = V1_ROUTES.postRuntimeRequestsIdCancel.replace("{id}", "apr-one");
    replies.set(path, { ok: true, request: { id: "apr-one", state: "cancelled" } });
    await expect(cancelRuntimeRequest("apr-one")).resolves.toMatchObject({ ok: true });
    expect(writes[writes.length - 1]).toEqual(["POST", path, { reason: "operator_cancelled" }]);
    replies.set(path, { ok: true, request: { id: "apr-one", state: "waiting_for_input" } });
    await expect(cancelRuntimeRequest("apr-one")).rejects.toThrow("Unconfirmed cancel");
    await expect(cancelRuntimeRequest("../x")).rejects.toThrow("Invalid request");
  });

  it("force releases one leased task and reads the queue again", async () => {
    const { replies, writes } = daemon();
    const row = { id: "BL-0001", title: "Task", repo: "fw", priority: "P1", status: "in_progress" };
    const path = V1_ROUTES.postBacklogIdRelease.replace("{id}", row.id);
    replies.set(V1_ROUTES.getBacklog, { items: [{ ...row, claim_owner_host: "pc-a", claim_worker_id: "w" }] });
    replies.set(V1_ROUTES.getBacklogBookmarks, { ok: true, bookmarks: [] });
    render(<PanelWorkbench sourceKind="live" live initialPanelId="queue-bookmarks" />);
    await screen.findByText("Claimed by pc-a (w)");
    replies.set(path, { ok: true, item: { ...row, status: "todo" } });
    replies.set(V1_ROUTES.getBacklog, { items: [{ ...row, status: "todo", claim_owner_host: null }] });
    fireEvent.click(screen.getByRole("button", { name: "Force Release" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Force Release" }));
    await waitFor(() => expect(screen.queryByText("Claimed by pc-a (w)")).toBeNull());
    await screen.findByText("Task");
    expect(writes).toEqual([["POST", path, { force: true }]]);
    await expect(forceReleaseBacklog("../x")).rejects.toThrow("Invalid backlog item");
    replies.set(path, { ok: true, item: { id: "BL-0002" } });
    await expect(forceReleaseBacklog("BL-0001")).rejects.toThrow("Unconfirmed release");
  });

  it("starts the queue at the backlog item a link named", async () => {
    const { replies } = daemon();
    const row = { repo: "fw", priority: "P1", status: "todo" };
    replies.set(V1_ROUTES.getBacklog, { items: [{ ...row, id: "BL-0001", title: "Other" }, { ...row, id: "BL-0042", title: "Named" }] });
    replies.set(V1_ROUTES.getBacklogBookmarks, { ok: true, bookmarks: [] });
    render(<Suspense fallback={null}><WorkPanel id="queue-bookmarks" itemId="BL-0042" /></Suspense>);
    const item = await screen.findByRole("button", { name: /Named/ });
    expect(item.getAttribute("aria-pressed")).toBe("true");
    expect(screen.queryByText("Other")).toBeNull();
    fireEvent.change(screen.getByDisplayValue("BL-0042"), { target: { value: "" } });
    expect(screen.getByText("Other")).toBeTruthy();
  });

  it("submits only the selected approval revision and attempt", async () => {
    const { replies, writes } = daemon();
    const path = V1_ROUTES.postApprovalsIdDecide.replace("{id}", "apr-one");
    const meta = { revision: "r1", attemptId: "a1" };
    replies.set(path, { ok: true, id: "apr-one", status: "confirmed", decision: "reject", ...meta });
    await expect(decideApproval("apr-one", "reject", meta)).resolves.toMatchObject({ status: "confirmed", ...meta });
    await expect(decideApproval("apr-../x", "approve", meta)).rejects.toThrow();
    expect(writes).toEqual([["POST", path, { actor: "desktop", decision: "reject", ...meta }]]);
  });

  it("preserves existing bookmarks when adding a new entry", async () => {
    const { replies, writes } = daemon();
    const existing = { id: "b", title: "Existing", track: "Docs", verdict: "bookmark",
      url: "https://example.org/", tags: [], summary: "" };
    replies.set(V1_ROUTES.getBacklog, { items: [] });
    replies.set(V1_ROUTES.getBacklogBookmarks, { ok: true, bookmarks: [existing] });
    render(<PanelWorkbench sourceKind="live" live initialPanelId="queue-bookmarks" />);
    const form = await screen.findByRole("form", { name: "Add bookmark" });
    for (const [name, value] of [["Title", "Read"], ["Track", "Docs"], ["URL", "https://example.org/new"]]) {
      fireEvent.change(screen.getByLabelText(name), { target: { value } });
    }
    fireEvent.submit(form);
    await waitFor(() => expect(writes).toHaveLength(1));
    expect(writes[0]).toEqual(["PUT", V1_ROUTES.putBacklogBookmarks, {
      bookmarks: [existing, expect.objectContaining({ title: "Read", url: "https://example.org/new" })],
    }]);
  });

  it("preserves measured zeroes and unknown HUD readings", async () => {
    const { replies } = daemon();
    replies.set(V1_ROUTES.getRagContents, { available: true, files: [], total_files: 3 });
    replies.set(V1_ROUTES.getRagTelemetry, { last_query_ms: 0, hit_rate: 0, recent_queries: [{ tag: "Builds", count: 1 }] });
    expect(await loadRagSnapshot()).toMatchObject({ indexedDocs: 3, lastQueryMs: 0, hitRate: 0,
      recentQueries: [{ tag: "Builds", count: 1 }] });
    replies.set(V1_ROUTES.getGlassesHud, { activeStreams: null, ramVerified: false, providers: [] });
    expect(await loadHud()).toMatchObject({ activeStreams: null, ramVerified: false, ramHeadroomPct: null });
  });

  it("uses the host roster and requires receipts on invite and role change", async () => {
    const { replies, writes } = daemon();
    const receipt = { authenticated: true, actorId: "daemon", confirmedAtIso: "2026-12-15T12:00:00Z" };
    const draft = { name: "Test", handle: "test@example.org", role: "Viewer" as const };
    const teammate = { ...draft, id: "inv-1", presence: "unknown", lastSeenLabel: "Pending", syncStatus: "host_effective" };
    replies.set(V1_ROUTES.getTeamRoster, { receipt, roster: [] });
    expect((await loadTeam()).initialState.roster).toEqual([]);
    replies.set(V1_ROUTES.postTeamInvite, { receipt, ok: true, teammate });
    expect((await inviteTeammate(draft)).teammate).toEqual(teammate);
    replies.set(V1_ROUTES.postTeamRole, { ok: true, role: "Reviewer" });
    await expect(updateRole("inv-1", "Reviewer")).rejects.toThrow();
    expect(writes).toEqual([["POST", V1_ROUTES.postTeamInvite, draft],
      ["POST", V1_ROUTES.postTeamRole, { id: "inv-1", role: "Reviewer" }]]);
  });
});
