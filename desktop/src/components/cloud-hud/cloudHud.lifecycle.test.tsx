import type { FormEvent, ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

const hookHarness = vi.hoisted(() => {
  const states: unknown[] = [];
  const refs: Array<{ current: unknown }> = [];
  let stateCursor = 0;
  let refCursor = 0;

  return {
    reset() {
      states.length = 0;
      refs.length = 0;
      stateCursor = 0;
      refCursor = 0;
    },
    beginRender() {
      stateCursor = 0;
      refCursor = 0;
    },
    useState<T>(initial: T | (() => T)): [T, (next: T | ((prev: T) => T)) => void] {
      const idx = stateCursor++;
      if (!(idx in states)) {
        states[idx] = typeof initial === "function" ? (initial as () => T)() : initial;
      }
      const setState = (next: T | ((prev: T) => T)) => {
        const prev = states[idx] as T;
        states[idx] = typeof next === "function" ? (next as (p: T) => T)(prev) : next;
      };
      return [states[idx] as T, setState];
    },
    useEffect(_fn: () => void | (() => void)) {
      // No-op in synchronous hook harness.
    },
    useId(): string {
      return "test-id";
    },
    useRef<T>(initial: T): { current: T } {
      const idx = refCursor++;
      if (!(idx in refs)) {
        refs[idx] = { current: initial };
      }
      return refs[idx] as { current: T };
    },
  };
});

vi.mock("react", async () => {
  const actual = await vi.importActual<typeof import("react")>("react");
  return {
    ...actual,
    useState: hookHarness.useState,
    useEffect: hookHarness.useEffect,
    useId: hookHarness.useId,
    useRef: hookHarness.useRef,
  };
});

import {
  TeamCloudCollaborationPanel,
  TeamCloudCollaborationPanelView,
  type TeamCloudCollaborationPanelProps,
  type TeamCloudCollaborationPanelViewProps,
} from "./TeamCloudCollaborationPanel";
import type { HostAuthReceipt, PooledProviderQuota } from "./cloudHudState";

const VALID_RECEIPT: HostAuthReceipt = {
  authenticated: true,
  actorId: "owner-example",
  confirmedAtIso: "2026-12-06T23:00:00Z",
};

function renderTeamPanel(props: TeamCloudCollaborationPanelProps): TeamCloudCollaborationPanelViewProps {
  hookHarness.beginRender();
  const el = TeamCloudCollaborationPanel(props) as ReactElement<TeamCloudCollaborationPanelViewProps>;
  return el.props;
}

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

const fakeSubmitEvent = {
  preventDefault: () => undefined,
} as unknown as FormEvent<HTMLFormElement>;

describe("Slice 8: TeamCloudCollaborationPanel lifecycle (live pooledQuotas sync & host-gated mutations)", () => {
  beforeEach(() => {
    hookHarness.reset();
  });

  it("syncs live pooledQuotas prop updates across re-renders instead of freezing mount-time values", () => {
    const firstQuotas: PooledProviderQuota[] = [
      { id: "claude", provider: "Claude", usedPct: 35, verified: true, seatCount: 3, resetLabel: "Resets in 4h" },
      { id: "codex", provider: "Codex", usedPct: null, verified: false, seatCount: 3, resetLabel: null },
    ];
    const updatedQuotas: PooledProviderQuota[] = [
      { id: "claude", provider: "Claude", usedPct: 81, verified: true, seatCount: 4, resetLabel: "Resets in 1h" },
      { id: "codex", provider: "Codex", usedPct: 49, verified: true, seatCount: 4, resetLabel: "Resets in 3h" },
    ];

    // Mount with firstQuotas
    let view = renderTeamPanel({ storage: null, pooledQuotas: firstQuotas });
    expect(view.state.pooledQuotas[0]?.usedPct).toBe(35);
    expect(view.state.pooledQuotas[1]?.verified).toBe(false);

    // Re-render with updatedQuotas (same preserved useState slots)
    view = renderTeamPanel({ storage: null, pooledQuotas: updatedQuotas });
    expect(view.state.pooledQuotas[0]?.usedPct).toBe(81);
    expect(view.state.pooledQuotas[0]?.seatCount).toBe(4);
    expect(view.state.pooledQuotas[1]?.usedPct).toBe(49);
    expect(view.state.pooledQuotas[1]?.verified).toBe(true);

    // Re-render when live pooledQuotas becomes absent -> reverts to honest Unknown defaults
    view = renderTeamPanel({ storage: null, pooledQuotas: undefined });
    expect(view.state.pooledQuotas.every((q) => !q.verified && q.usedPct === null)).toBe(true);
  });

  it("labels unwired invites and role edits as Demo / Draft Preview instead of Invited / Applied", () => {
    const props: TeamCloudCollaborationPanelProps = { storage: null };

    let view = renderTeamPanel(props);
    expect(view.hasHostInviteCallback).toBe(false);
    expect(view.hasHostRoleCallback).toBe(false);

    // Role edit without host callback
    view.onRoleChange("tm-ops", "Reviewer");
    view = renderTeamPanel(props);
    expect(view.roleStatus).toContain("Demo / Draft Preview");
    expect(view.roleStatus).toContain("not applied");
    expect(view.state.roster.find((m) => m.id === "tm-ops")?.syncStatus).toBe("demo_draft_preview");

    // Invite submit without host callback
    view.onInviteDraftChange({ name: "Jordan Lee", handle: "jordan@fleet-watch.team", role: "Viewer" });
    view = renderTeamPanel(props);
    view.onInviteSubmit(fakeSubmitEvent);
    view = renderTeamPanel(props);
    expect(view.inviteStatus).toContain("Demo / Draft Preview");
    expect(view.inviteStatus).not.toContain("Invited Jordan");
    expect(view.state.roster.find((m) => m.handle === "jordan@fleet-watch.team")?.syncStatus).toBe(
      "demo_draft_preview",
    );
  });

  it("applies invites and role changes only after an authenticated host callback confirms them", async () => {
    const onHostInviteTeammate = vi
      .fn()
      .mockResolvedValueOnce({ ok: false, error: "Session expired — re-authenticate on host" })
      .mockResolvedValueOnce({ ok: true, receipt: VALID_RECEIPT });
    const onHostUpdateRole = vi
      .fn()
      .mockResolvedValueOnce({ ok: true, receipt: { ...VALID_RECEIPT, authenticated: false } })
      .mockResolvedValueOnce({ ok: true, receipt: VALID_RECEIPT, role: "Owner" });

    const props: TeamCloudCollaborationPanelProps = {
      storage: null,
      onHostInviteTeammate,
      onHostUpdateRole,
    };

    let view = renderTeamPanel(props);
    const initialRosterLen = view.state.roster.length;
    // Callbacks are connected, but host authentication is not confirmed until a valid receipt arrives
    expect(view.hasHostInviteCallback).toBe(true);
    expect(view.hasHostRoleCallback).toBe(true);
    expect(view.hostAuthReceipt).toBeNull();

    // 1. Rejected invite does not mutate roster or mark host authenticated
    view.onInviteDraftChange({ name: "Jordan Lee", handle: "jordan@fleet-watch.team", role: "Reviewer" });
    view = renderTeamPanel(props);
    view.onInviteSubmit(fakeSubmitEvent);
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.inviteError).toBe("Session expired — re-authenticate on host");
    expect(view.state.roster).toHaveLength(initialRosterLen);
    expect(view.hostAuthReceipt).toBeNull();

    // 2. Authenticated invite succeeds, reports Invited, and records valid HostAuthReceipt
    view.onInviteSubmit(fakeSubmitEvent);
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.inviteError).toBeNull();
    expect(view.inviteStatus).toContain("Invited Jordan Lee as Reviewer");
    expect(view.state.roster).toHaveLength(initialRosterLen + 1);
    expect(view.hostAuthReceipt?.authenticated).toBe(true);
    expect(view.hostAuthReceipt?.actorId).toBe("owner-example");

    // 3. Unauthenticated role receipt does NOT change role and clears HostAuthReceipt
    view.onRoleChange("tm-ops", "Owner");
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.roleError).toContain("Authenticated host confirmation failed");
    expect(view.state.roster.find((m) => m.id === "tm-ops")?.role).toBe("Maintainer");
    expect(view.hostAuthReceipt).toBeNull();

    // 4. Authenticated role receipt updates role, reports Applied, and restores HostAuthReceipt
    view.onRoleChange("tm-ops", "Owner");
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.roleError).toBeNull();
    expect(view.roleStatus).toContain("Applied: Demo Maintainer approval role updated to Owner");
    expect(view.state.roster.find((m) => m.id === "tm-ops")?.role).toBe("Owner");
    expect(view.state.roster.find((m) => m.id === "tm-ops")?.syncStatus).toBe("host_effective");
    expect(view.hostAuthReceipt?.authenticated).toBe(true);
  });

  it("reverts a previously Host Authenticated session to Auth Unverified when a subsequent host call fails without a receipt or returns receipt: null", async () => {
    const onHostInviteTeammate = vi
      .fn()
      .mockResolvedValueOnce({ ok: true, receipt: VALID_RECEIPT })
      .mockResolvedValueOnce({ ok: false, error: "Session expired" })
      .mockResolvedValueOnce({ ok: true, receipt: VALID_RECEIPT })
      .mockResolvedValueOnce({ ok: true, receipt: null });

    const onHostUpdateRole = vi
      .fn()
      .mockResolvedValueOnce({ ok: true, receipt: VALID_RECEIPT, role: "Owner" })
      .mockResolvedValueOnce({ ok: false, error: "Session expired" })
      .mockResolvedValueOnce({ ok: true, receipt: VALID_RECEIPT, role: "Maintainer" })
      .mockResolvedValueOnce({ ok: true, receipt: null });

    const props: TeamCloudCollaborationPanelProps = {
      storage: null,
      onHostInviteTeammate,
      onHostUpdateRole,
    };

    // 1. Authenticate session via invite -> Host Authenticated
    let view = renderTeamPanel(props);
    view.onInviteDraftChange({ name: "Jordan Lee", handle: "jordan@fleet-watch.team", role: "Reviewer" });
    view = renderTeamPanel(props);
    view.onInviteSubmit(fakeSubmitEvent);
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.hostAuthReceipt).toEqual(VALID_RECEIPT);
    let html = renderToStaticMarkup(<TeamCloudCollaborationPanelView {...view} />);
    expect(html).toContain("Host Authenticated");
    expect(html).not.toContain("Auth Unverified");

    // 2. Subsequent invite fails with { ok: false, error: "Session expired" } (no receipt field) -> reverts to Auth Unverified
    view.onInviteDraftChange({ name: "Sam Patel", handle: "sam@fleet-watch.team", role: "Viewer" });
    view = renderTeamPanel(props);
    view.onInviteSubmit(fakeSubmitEvent);
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.inviteError).toBe("Session expired");
    expect(view.hostAuthReceipt).toBeNull();
    html = renderToStaticMarkup(<TeamCloudCollaborationPanelView {...view} />);
    expect(html).toContain("Auth Unverified");
    expect(html).not.toContain("Host Authenticated");

    // 3. Re-authenticate via invite, then receive { ok: true, receipt: null } -> reverts to Auth Unverified
    view.onInviteSubmit(fakeSubmitEvent);
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.hostAuthReceipt).toEqual(VALID_RECEIPT);

    view.onInviteDraftChange({ name: "Taylor Kim", handle: "taylor@fleet-watch.team", role: "Viewer" });
    view = renderTeamPanel(props);
    view.onInviteSubmit(fakeSubmitEvent);
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.hostAuthReceipt).toBeNull();
    html = renderToStaticMarkup(<TeamCloudCollaborationPanelView {...view} />);
    expect(html).toContain("Auth Unverified");
    expect(html).not.toContain("Host Authenticated");

    // 4. Authenticate via role change, then fail with { ok: false, error: "Session expired" } (no receipt) -> reverts to Auth Unverified
    view.onRoleChange("tm-ops", "Owner");
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.hostAuthReceipt).toEqual(VALID_RECEIPT);
    html = renderToStaticMarkup(<TeamCloudCollaborationPanelView {...view} />);
    expect(html).toContain("Host Authenticated");

    view.onRoleChange("tm-ops", "Reviewer");
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.roleError).toBe("Session expired");
    expect(view.hostAuthReceipt).toBeNull();
    html = renderToStaticMarkup(<TeamCloudCollaborationPanelView {...view} />);
    expect(html).toContain("Auth Unverified");
    expect(html).not.toContain("Host Authenticated");

    // 5. Re-authenticate via role change, then receive { ok: true, receipt: null } -> reverts to Auth Unverified
    view.onRoleChange("tm-ops", "Maintainer");
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.hostAuthReceipt).toEqual(VALID_RECEIPT);

    view.onRoleChange("tm-ops", "Viewer");
    await flushMicrotasks();
    view = renderTeamPanel(props);
    expect(view.hostAuthReceipt).toBeNull();
    html = renderToStaticMarkup(<TeamCloudCollaborationPanelView {...view} />);
    expect(html).toContain("Auth Unverified");
    expect(html).not.toContain("Host Authenticated");
  });
});
