import { invoke } from "@tauri-apps/api/core";
import { describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { createHudLoader, loadHud, mapBacklog, mapContextPolicy, mapProviderAuth, mapRagContents } from "./panelFeeds";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

describe("panel feed mappers", () => {
  it("maps the RAG index without inventing query metrics", () => {
    const feed = mapRagContents({
      available: true, total_files: 2, total_chunks: 9, updated_at: "2026-12-01T10:00:00Z", backend: "sqlite",
      files: [{ path: "src/a.ts", source: "repo", language: "ts", chunks: 4 }, { path: "", chunks: 1 }],
      files_truncated: false,
    });
    expect(feed.documents).toEqual([
      { path: "src/a.ts", chunkCount: 4, language: "ts", lastIndexedAt: "2026-12-01T10:00:00Z", status: "ready" },
    ]);
    expect(feed.summary).toMatchObject({ totalDocs: 2, totalChunks: 9, indexStatus: "ready" });
    expect(feed.snapshot).toMatchObject({ status: "online", backend: "sqlite", indexedDocs: 2, lastQueryMs: null, hitRate: null, recentQueries: null });
  });

  it("reports an unavailable index as offline with no documents", () => {
    const feed = mapRagContents({ available: false });
    expect(feed.documents).toBeNull();
    expect(feed.snapshot.status).toBe("offline");
    expect(() => mapRagContents({ files: [] })).toThrow();
  });

  it("maps provider auth states and keeps unknown providers out", () => {
    const at = Date.parse("2026-12-14T12:00:00Z");
    const feed = mapProviderAuth({
      schema_version: 1,
      providers: {
        claude: { status: "connected" }, codex: { status: "auth_required" }, gemini: { status: "not_installed" },
        ollama: { status: "offline" }, bonsai: { status: "mystery" }, other: { status: "connected" },
      },
    }, at);
    expect(feed.observations).toEqual({
      claude: { status: "connected", checkedAt: "2026-12-14T12:00:00.000Z" },
      codex: { status: "needs_sign_in", checkedAt: "2026-12-14T12:00:00.000Z" },
      gemini: { status: "offline", checkedAt: "2026-12-14T12:00:00.000Z" },
      ollama: { status: "offline", checkedAt: "2026-12-14T12:00:00.000Z" },
    });
    expect(feed.checkedAtMs).toBe(at);
    expect(() => mapProviderAuth({ providers: {} }, at)).toThrow();
  });

  it("reads the top-level gemini alias when registered under antigravity", () => {
    const at = Date.parse("2026-12-14T12:00:00Z");
    const feed = mapProviderAuth({
      schema_version: 1,
      gemini: { status: "connected" },
      providers: {
        antigravity: { status: "connected" },
        claude: { status: "auth_required" },
      },
    }, at);
    expect(feed.observations).toEqual({
      claude: { status: "needs_sign_in", checkedAt: "2026-12-14T12:00:00.000Z" },
      gemini: { status: "connected", checkedAt: "2026-12-14T12:00:00.000Z" },
    });

    const explicit = mapProviderAuth({
      schema_version: 1,
      gemini: { status: "connected" },
      providers: {
        gemini: { status: "offline" },
        antigravity: { status: "connected" },
      },
    }, at);
    expect(explicit.observations.gemini).toEqual({ status: "offline", checkedAt: "2026-12-14T12:00:00.000Z" });
  });

  it("maps the context policy and rejects triggers it cannot represent", () => {
    const policy = { auto_compact_enabled: true, auto_compact_threshold_pct: 75, auto_clear_enabled: false, context_window_k_tokens: null };
    expect(mapContextPolicy({ context_policy: { ...policy, auto_clear_trigger: { after_idle_minutes: 30 } } })).toEqual({
      autoCompactEnabled: true, autoCompactThresholdPct: 75, autoClearEnabled: false,
      autoClearPolicy: "after_30m_idle", contextWindowMode: "auto", contextWindowK: 200,
    });
    expect(mapContextPolicy({ context_policy: { ...policy, auto_clear_trigger: "manual_only", context_window_k_tokens: 500 } }))
      .toMatchObject({ autoClearPolicy: "manual_only", contextWindowMode: "custom", contextWindowK: 500 });
    expect(() => mapContextPolicy({ context_policy: { ...policy, auto_clear_trigger: { after_idle_minutes: 45 } } })).toThrow();
  });

  it("maps backlog rows to queue items and drops unknown, missing, or dropped statuses", () => {
    const items = mapBacklog({
      items: [
        { id: 7, repo: "orbis", title: "Wire panels", priority: "P1", status: "in_review", pr_number: 12, updated_at: "2026-12-14T00:00:00Z" },
        { id: "x", repo: "orbis", title: "Orphan", priority: "P0", status: "orphan_no_pr", pr_number: null },
        { id: "y", title: "Done item", priority: "P3", status: "done" },
        { id: "d1", title: "Dropped item", priority: "P2", status: "dropped" },
        { id: "d2", title: "Missing status", priority: "P2" },
        { id: "d3", title: "Unknown status", priority: "P2", status: "mystery_state" },
        { id: "d4", title: "Legacy merged", priority: "P2", status: "merged" },
        { id: "z", title: "Bad priority", priority: "P9", status: "todo" },
      ],
    });
    expect(items).toEqual([
      { id: "7", title: "Wire panels", priority: "p1", track: "orbis", status: "needs_review", prNumber: 12, updatedAtEpochS: 1797206400 },
      { id: "x", title: "Orphan", priority: "p0", track: "orbis", status: "blocked", prNumber: null, updatedAtEpochS: null },
      { id: "y", title: "Done item", priority: "p3", track: "unassigned", status: "done", prNumber: null, updatedAtEpochS: null },
    ]);
    expect(() => mapBacklog({})).toThrow();
  });
});

describe("loadHud", () => {
  it("BL-0095: passes a negative disk headroom through instead of dropping it", async () => {
    vi.mocked(invoke).mockResolvedValue({ providers: [], diskHeadroomGb: -2, diskVerified: true });
    expect((await loadHud()).diskHeadroomGb).toBe(-2);
  });

  it("degrades out-of-range percentages and non-finite disk headroom to unknown without failing other readings", async () => {
    const load = createHudLoader();
    vi.mocked(invoke).mockResolvedValueOnce({
      activeStreams: 2,
      ramVerified: true,
      ramHeadroomPct: 105,
      diskVerified: true,
      diskHeadroomGb: Number.POSITIVE_INFINITY,
      approvalsVerified: true,
      nextApprovalAlert: null,
      providers: [
        { provider: "Claude", verified: true, usedPct: -1 },
        { provider: "Codex", verified: true, usedPct: 42 },
        { provider: "Gemini", verified: true, usedPct: Number.NaN },
      ],
    });
    expect(await load()).toEqual({
      activeStreams: 2,
      ramHeadroomPct: null,
      ramVerified: false,
      diskHeadroomGb: null,
      diskVerified: false,
      nextApprovalAlert: null,
      approvalsVerified: true,
      providers: [
        { provider: "Claude", usedPct: null, verified: false, statusLabel: "Unknown" },
        { provider: "Codex", usedPct: 42, verified: true, statusLabel: "Verified" },
        { provider: "Gemini", usedPct: null, verified: false, statusLabel: "Unknown" },
      ],
    });
  });
});

describe("native glasses feed", () => {
  it("applies sparse updates against the last received frame, including explicit clears", async () => {
    const load = createHudLoader();
    const full = { streams: 0, ram: 10, disk: -2, Claude: 5, Codex: null, Gemini: 0, pending: true };
    vi.mocked(invoke).mockResolvedValueOnce(full).mockRejectedValueOnce(new Error("lost"))
      .mockResolvedValueOnce({ ram: null, Claude: 0, pending: null }).mockResolvedValueOnce({});
    expect(await load()).toMatchObject({ activeStreams: 0, nextApprovalAlert: "Pending" });
    await expect(load()).rejects.toThrow("lost");
    const changed = await load();
    expect(invoke).toHaveBeenLastCalledWith("daemon_panel_request", { request: {
      method: "GET", route: V1_ROUTES.getGlassesHud, previous_hud: full,
    } });
    expect(changed).toMatchObject({ ramHeadroomPct: null, ramVerified: false, diskHeadroomGb: -2,
      nextApprovalAlert: null, approvalsVerified: false });
    expect(changed.providers.map(p => p.usedPct)).toEqual([0, null, 0]);
    expect(await load()).toEqual(changed);
  });

  it("refuses incomplete initial frames and excludes raw approval and status text", async () => {
    const load = createHudLoader();
    vi.mocked(invoke).mockResolvedValueOnce({}).mockResolvedValueOnce({
      providers: [{ provider: "Claude", statusLabel: "secret", usedPct: 1, verified: false }],
      approvalsVerified: true, nextApprovalAlert: "secret", token: "secret",
    });
    await expect(load()).rejects.toThrow("Invalid HUD delta");
    const result = await load();
    expect(JSON.stringify(result)).not.toContain("secret");
    expect(result.providers[0].usedPct).toBeNull();
    expect(result.nextApprovalAlert).toBe("Pending");
  });
});
