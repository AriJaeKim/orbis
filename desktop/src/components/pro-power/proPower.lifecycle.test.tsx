import type { ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

const hookHarness = vi.hoisted(() => {
  const states: unknown[] = [];
  const refs: Array<{ current: unknown }> = [];
  const effects: Array<{
    deps: readonly unknown[] | undefined;
    cleanup: (() => void) | void;
  }> = [];
  const pendingEffects: Array<{
    idx: number;
    fn: () => void | (() => void);
    deps: readonly unknown[] | undefined;
  }> = [];
  let stateCursor = 0;
  let refCursor = 0;
  let effectCursor = 0;
  let strictFrozenStates: unknown[] | null = null;
  let strictQueuedUpdates: Array<{ idx: number; next: unknown }> = [];

  function depsChanged(
    prev: readonly unknown[] | undefined,
    next: readonly unknown[] | undefined,
  ): boolean {
    if (!prev || !next) return true;
    if (prev.length !== next.length) return true;
    for (let i = 0; i < prev.length; i += 1) {
      if (!Object.is(prev[i], next[i])) return true;
    }
    return false;
  }

  return {
    reset() {
      for (const eff of effects) {
        if (eff && typeof eff.cleanup === "function") {
          eff.cleanup();
        }
      }
      states.length = 0;
      refs.length = 0;
      effects.length = 0;
      pendingEffects.length = 0;
      stateCursor = 0;
      refCursor = 0;
      effectCursor = 0;
      strictFrozenStates = null;
      strictQueuedUpdates = [];
    },
    beginRender(options?: { strictFreeze?: boolean }) {
      stateCursor = 0;
      refCursor = 0;
      effectCursor = 0;
      pendingEffects.length = 0;
      if (options?.strictFreeze) {
        if (!strictFrozenStates) {
          strictFrozenStates = [...states];
        }
        strictQueuedUpdates = [];
      } else {
        strictFrozenStates = null;
        strictQueuedUpdates = [];
      }
    },
    commitStrictRender() {
      if (strictFrozenStates) {
        for (const update of strictQueuedUpdates) {
          const prev = states[update.idx];
          states[update.idx] =
            typeof update.next === "function"
              ? (update.next as (p: unknown) => unknown)(prev)
              : update.next;
        }
        strictFrozenStates = null;
        strictQueuedUpdates = [];
      }
      this.flushEffects();
    },
    flushEffects() {
      for (const eff of pendingEffects.splice(0)) {
        const prev = effects[eff.idx];
        if (!prev || depsChanged(prev.deps, eff.deps)) {
          if (prev && typeof prev.cleanup === "function") {
            prev.cleanup();
          }
          const cleanup = eff.fn();
          effects[eff.idx] = { deps: eff.deps, cleanup };
        }
      }
    },
    useState<T>(initial: T | (() => T)): [T, (next: T | ((prev: T) => T)) => void] {
      const idx = stateCursor++;
      if (!(idx in states)) {
        states[idx] = typeof initial === "function" ? (initial as () => T)() : initial;
      }
      const currentValue = (strictFrozenStates ? strictFrozenStates[idx] : states[idx]) as T;
      const setState = (next: T | ((prev: T) => T)) => {
        if (strictFrozenStates) {
          strictQueuedUpdates.push({ idx, next });
          return;
        }
        const prev = states[idx] as T;
        states[idx] = typeof next === "function" ? (next as (p: T) => T)(prev) : next;
      };
      return [currentValue, setState];
    },
    useCallback<T>(fn: T): T {
      return fn;
    },
    useEffect(fn: () => void | (() => void), deps?: readonly unknown[]) {
      const idx = effectCursor++;
      pendingEffects.push({ idx, fn, deps });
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
    useCallback: hookHarness.useCallback,
    useEffect: hookHarness.useEffect,
    useRef: hookHarness.useRef,
  };
});

import {
  ProPowerPanel,
  ProPowerPanelView,
  type HostSweeperPruneRequest,
  type ProPowerPanelProps,
  type ProPowerPanelViewProps,
} from "./ProPowerPanel";
import { buildSweeperDryRun, DEMO_ROLLBACK_SNAPSHOT, DEMO_SWEEPER_TELEMETRY } from "./proPowerState";
import type {
  AirGapDispatcherReceipt,
  RollbackHostVerificationReceipt,
  RollbackSnapshot,
  SweeperDryRunPreview,
  SweeperPruneOutcome,
} from "./types";

const FIXED_NOW_ISO = "2026-12-06T23:00:00Z";
const FIXED_NOW_MS = Date.parse(FIXED_NOW_ISO);
const VALID_MANIFEST_SHA256 = "f0e1d2c3b4a5968778695a4b3c2d1e0f102132435465768798a9bacbdcedfe01";

function renderPanel(props: ProPowerPanelProps): ProPowerPanelViewProps {
  hookHarness.beginRender();
  const el = ProPowerPanel(props) as ReactElement<ProPowerPanelViewProps>;
  hookHarness.flushEffects();
  return el.props;
}

function renderPanelStrictDoubleInvoke(props: ProPowerPanelProps): {
  pass1: ProPowerPanelViewProps;
  pass2: ProPowerPanelViewProps;
} {
  hookHarness.beginRender({ strictFreeze: true });
  const el1 = ProPowerPanel(props) as ReactElement<ProPowerPanelViewProps>;
  hookHarness.beginRender({ strictFreeze: true });
  const el2 = ProPowerPanel(props) as ReactElement<ProPowerPanelViewProps>;
  hookHarness.commitStrictRender();
  return { pass1: el1.props, pass2: el2.props };
}

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

function hostPruneResult(request: HostSweeperPruneRequest, patch: Partial<SweeperPruneOutcome> = {}) {
  return {
    nextTelemetry: {
      ...DEMO_SWEEPER_TELEMETRY,
      candidates: DEMO_SWEEPER_TELEMETRY.candidates.filter((c) => !request.safeItemIds.includes(c.id)),
    },
    outcome: {
      executionMode: "host" as const,
      previewId: request.previewId,
      previewHash: request.previewHash,
      prunedAtIso: FIXED_NOW_ISO,
      prunedIds: request.safeItemIds,
      prunedCount: request.safeItemIds.length,
      reclaimedGb: 10,
      protectedPreservedCount: 3,
      junctionGuardPassed: true,
      ...patch,
    },
  };
}

describe("Slice 7: ProPowerPanel stateful lifecycle (preview-gated prune, rollback verification, air-gap confirmation)", () => {
  beforeEach(() => {
    hookHarness.reset();
  });

  it("blocks prune before scan and without matching preview hash, then runs Simulated Preview prune once confirmed", () => {
    const props: ProPowerPanelProps = { nowMs: FIXED_NOW_MS, storage: null };

    // Before scan: prune does nothing
    let view = renderPanel(props);
    expect(view.dryRunPreview).toBeNull();
    view.onSafePrune();
    view = renderPanel(props);
    expect(view.lastPruneOutcome).toBeNull();
    expect(view.sweeperTelemetry.candidates).toHaveLength(DEMO_SWEEPER_TELEMETRY.candidates.length);

    // Run scan -> preview generated, still unconfirmed
    view.onDryRunScan();
    view = renderPanel(props);
    expect(view.dryRunPreview).not.toBeNull();
    expect(view.dryRunPreview?.executionMode).toBe("simulated_preview");
    expect(view.confirmedPreviewHash).toBeNull();

    // Wrong hash confirmation -> prune still blocked
    view.onConfirmPreview?.("wrong-hash");
    view = renderPanel(props);
    view.onSafePrune();
    view = renderPanel(props);
    expect(view.lastPruneOutcome).toBeNull();

    // Matching preview hash confirmation -> simulated prune succeeds and resets preview/confirmation
    const previewHash = view.dryRunPreview!.previewHash;
    view.onConfirmPreview?.(previewHash);
    view = renderPanel(props);
    view.onSafePrune();
    view = renderPanel(props);
    expect(view.lastPruneOutcome?.executionMode).toBe("simulated_preview");
    expect(view.lastPruneOutcome?.previewHash).toBe(previewHash);
    expect(view.lastPruneOutcome?.prunedCount).toBe(3);
    expect(view.confirmedPreviewHash).toBeNull();
    expect(view.dryRunPreview).toBeNull();
  });

  it("keeps Air-Gap in draft_pending until host dispatcher callback confirms enforcement", async () => {
    const receipt: AirGapDispatcherReceipt = {
      confirmedAtIso: FIXED_NOW_ISO,
      enforced: true,
      dispatcherId: "fw-dispatcher-main",
    };
    let resolveDispatcher!: (value: AirGapDispatcherReceipt | null) => void;
    const onHostAirGapChange = vi.fn(
      () => new Promise<AirGapDispatcherReceipt | null>((resolve) => {
        resolveDispatcher = resolve;
      }),
    );

    const props: ProPowerPanelProps = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      onHostAirGapChange,
    };

    let view = renderPanel(props);
    expect(view.airGapStatus).toBe("disabled");

    // Toggle on -> immediately draft_pending while awaiting host dispatcher confirmation
    view.onToggleAirGap(true);
    view = renderPanel(props);
    expect(view.preferences.airGapMode).toBe(true);
    expect(view.airGapStatus).toBe("draft_pending");
    expect(onHostAirGapChange).toHaveBeenCalledWith(true);

    // Dispatcher confirms enforcement -> transitions to enforced
    resolveDispatcher(receipt);
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("enforced");
    expect(view.airGapReceipt?.dispatcherId).toBe("fw-dispatcher-main");
  });

  it("runs Simulation / Preview Only rollback without host verifier, and verifies only when host returns a valid receipt", async () => {
    // 1. Without host verifier: simulation only, never verified
    const simProps: ProPowerPanelProps = { nowMs: FIXED_NOW_MS, storage: null };
    let view = renderPanel(simProps);
    view.onCreateSnapshot();
    view = renderPanel(simProps);
    expect(view.snapshot?.verified).toBe(false);
    expect(view.snapshot?.archiveSha256).toBeNull();
    expect(view.snapshotStatusMessage).toContain("Simulation / Preview Only");

    view.onDryRunRollback();
    view = renderPanel(simProps);
    expect(view.rollbackDryRun?.verificationStatus).toBe("simulation_preview");
    expect(view.rollbackDryRun?.integrityVerified).toBe(false);

    // 2. With host verifier returning valid receipt: verified
    hookHarness.reset();
    const hostSnap: RollbackSnapshot = {
      ...DEMO_ROLLBACK_SNAPSHOT,
      id: "snap-host-1",
      source: "host",
      verified: false,
      hostReceipt: null,
    };
    const validReceipt: RollbackHostVerificationReceipt = {
      receiptId: "rcpt-42",
      verifiedAtIso: FIXED_NOW_ISO,
      targetSnapshotId: hostSnap.id,
      targetBuildSha: hostSnap.buildSha,
      verifiedArchiveSha256: hostSnap.archiveSha256!,
      trustedManifestSha256: VALID_MANIFEST_SHA256,
      archiveBytesMatchedManifest: true,
      stagedBuildConfirmed: true,
      issuer: "fw-daemon-local",
    };
    const onHostVerifyRollback = vi.fn(async () => validReceipt);
    const hostProps: ProPowerPanelProps = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      initialSnapshot: hostSnap,
      onHostVerifyRollback,
    };
    view = renderPanel(hostProps);
    view.onDryRunRollback();
    await flushMicrotasks();
    view = renderPanel(hostProps);
    expect(onHostVerifyRollback).toHaveBeenCalledTimes(1);
    expect(view.rollbackDryRun?.verificationStatus).toBe("host_verified");
    expect(view.rollbackDryRun?.integrityVerified).toBe(true);
    expect(view.snapshot?.verified).toBe(true);
  });

  it("invalidates previous sweeper preview on new scan, ignores superseded scan responses, and blocks host prune on simulated or stale previews", async () => {
    const preview1 = buildSweeperDryRun(DEMO_SWEEPER_TELEMETRY.candidates, "2026-12-06T23:00:00Z", "host");
    const preview2 = buildSweeperDryRun(
      DEMO_SWEEPER_TELEMETRY.candidates.slice(0, 2),
      "2026-12-06T23:05:00Z",
      "host",
    );

    const scanResolvers: Array<{
      resolve: (p: SweeperDryRunPreview) => void;
      reject: (err: Error) => void;
    }> = [];
    const onHostSweeperScan = vi.fn(
      () =>
        new Promise<SweeperDryRunPreview>((resolve, reject) => {
          scanResolvers.push({ resolve, reject });
        }),
    );
    const onHostSweeperPrune = vi.fn((request: HostSweeperPruneRequest) => hostPruneResult(request));

    const props: ProPowerPanelProps = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      onHostSweeperScan,
      onHostSweeperPrune,
    };

    // Start scan #1 and resolve it, then confirm preview #1
    let view = renderPanel(props);
    view.onDryRunScan();
    scanResolvers[0].resolve(preview1);
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.dryRunPreview?.previewHash).toBe(preview1.previewHash);

    view.onConfirmPreview?.(preview1.previewHash);
    view = renderPanel(props);
    const stalePruneAction = view.onSafePrune;
    expect(view.confirmedPreviewHash).toBe(preview1.previewHash);

    // Start scan #2 -> immediately invalidates preview #1 and blocks stale prune
    view.onDryRunScan();
    view = renderPanel(props);
    expect(view.dryRunPreview).toBeNull();
    expect(view.confirmedPreviewHash).toBeNull();

    // Even invoking a stale prune closure from before scan #2 must not call host prune
    stalePruneAction();
    await flushMicrotasks();
    expect(onHostSweeperPrune).not.toHaveBeenCalled();

    // Start scan #3 before scan #2 resolves, then resolve #3 first and #2 late -> #2 is ignored
    view.onDryRunScan();
    scanResolvers[2].resolve(preview2);
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.dryRunPreview?.previewHash).toBe(preview2.previewHash);

    // Late resolution of superseded scan #2 must not overwrite scan #3's preview
    scanResolvers[1].resolve(preview1);
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.dryRunPreview?.previewHash).toBe(preview2.previewHash);

    // A retained handler must still be inert once the newer preview has resolved.
    stalePruneAction();
    expect(onHostSweeperPrune).not.toHaveBeenCalled();

    // Confirm current host preview #3 and execute host prune -> allowed
    view.onConfirmPreview?.(preview2.previewHash);
    view = renderPanel(props);
    view.onSafePrune();
    await flushMicrotasks();
    expect(onHostSweeperPrune).toHaveBeenCalledTimes(1);
    expect(onHostSweeperPrune).toHaveBeenCalledWith(
      expect.objectContaining({
        previewId: preview2.previewId,
        previewHash: preview2.previewHash,
      }),
    );

    // Never pass a simulated preview into a host prune callback (host prune wired without host scan)
    hookHarness.reset();
    const orphanHostPrune = vi.fn();
    const mismatchedProps: ProPowerPanelProps = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      onHostSweeperPrune: orphanHostPrune,
    };
    view = renderPanel(mismatchedProps);
    view.onDryRunScan();
    view = renderPanel(mismatchedProps);
    expect(view.dryRunPreview?.executionMode).toBe("simulated_preview");
    view.onConfirmPreview?.(view.dryRunPreview!.previewHash);
    view = renderPanel(mismatchedProps);
    view.onSafePrune();
    await flushMicrotasks();
    expect(orphanHostPrune).not.toHaveBeenCalled();
  });

  it("consumes confirmation before a second click can submit while a host prune is pending", async () => {
    const preview = buildSweeperDryRun(DEMO_SWEEPER_TELEMETRY.candidates, FIXED_NOW_ISO, "host");
    let finishPrune!: () => void;
    const onHostSweeperPrune = vi.fn((request: HostSweeperPruneRequest) =>
      new Promise<ReturnType<typeof hostPruneResult>>((resolve) => {
        finishPrune = () => resolve(hostPruneResult(request));
      }),
    );
    const onHostSweeperScan = vi.fn(() => preview);
    const props = { nowMs: FIXED_NOW_MS, storage: null, onHostSweeperScan, onHostSweeperPrune };
    await renderPanel(props).onDryRunScan();
    renderPanel(props).onConfirmPreview?.(preview.previewHash);
    const confirmed = renderPanel(props);
    confirmed.onSafePrune();
    confirmed.onSafePrune();
    confirmed.onDryRunScan();
    expect(onHostSweeperPrune).toHaveBeenCalledTimes(1);
    expect(onHostSweeperScan).toHaveBeenCalledTimes(1);
    expect(renderPanel(props).confirmedPreviewHash).toBeNull();
    finishPrune();
    await flushMicrotasks();
    expect(renderPanel(props).lastPruneOutcome?.previewId).toBe(preview.previewId);
  });

  it.each(["simulated", "duplicate", "overlapping", "protected", "retargeted", "missing junction count", "fractional worktree count"] as const)(
    "rejects the %s host scan before offering confirmation",
    async (reason) => {
      const preview = buildSweeperDryRun(DEMO_SWEEPER_TELEMETRY.candidates, FIXED_NOW_ISO, "host");
      const [first] = preview.safeToPruneItems;
      const proposals = {
        "missing junction count": { ...preview, junctionsSkipped: undefined as unknown as number },
        "fractional worktree count": { ...preview, activeWorktreesProtected: 0.1 },
        simulated: { ...preview, executionMode: "simulated_preview" as const },
        duplicate: { ...preview, safeToPruneItems: [...preview.safeToPruneItems, first] },
        overlapping: { ...preview, protectedItems: [...preview.protectedItems, first] },
        protected: { ...preview, safeToPruneItems: [{ ...first, isActiveWorktree: true }] },
        retargeted: { ...preview, safeToPruneItems: [{ ...first, path: `${first.path}-other` }] },
      };
      const props = {
        nowMs: FIXED_NOW_MS,
        storage: null,
        onHostSweeperScan: () => proposals[reason],
        onHostSweeperPrune: vi.fn(),
      };
      await renderPanel(props).onDryRunScan();
      const view = renderPanel(props);
      expect(view.dryRunPreview).toBeNull();
      expect(view.sweeperError).toContain("inconsistent preview");
      expect(renderToStaticMarkup(<ProPowerPanelView {...view} />)).not.toContain("sweeper-confirm-checkbox");
    },
  );

  it("checks current candidate protection again after confirmation", async () => {
    const candidates = DEMO_SWEEPER_TELEMETRY.candidates.map((candidate) => ({ ...candidate }));
    const preview = buildSweeperDryRun(candidates, FIXED_NOW_ISO, "host");
    const props = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      initialSweeperTelemetry: { ...DEMO_SWEEPER_TELEMETRY, candidates },
      onHostSweeperScan: () => preview,
      onHostSweeperPrune: vi.fn(),
    };
    await renderPanel(props).onDryRunScan();
    renderPanel(props).onConfirmPreview?.(preview.previewHash);
    const confirmed = renderPanel(props);
    candidates.find(({ id }) => id === preview.safeToPruneItems[0].id)!.isJunction = true;
    await confirmed.onSafePrune();
    expect(props.onHostSweeperPrune).not.toHaveBeenCalled();
    expect(renderPanel(props).sweeperError).toContain("Candidate protection or identity changed");
  });

  it("labels host snapshot creation independently of verification and ignores superseded responses", async () => {
    const resolvers: Array<(snapshot: RollbackSnapshot) => void> = [];
    const onHostCreateSnapshot = () => new Promise<RollbackSnapshot>((resolve) => resolvers.push(resolve));
    const props = { nowMs: FIXED_NOW_MS, storage: null, onHostCreateSnapshot };
    let view = renderPanel(props);
    const html = renderToStaticMarkup(<ProPowerPanelView {...view} />);
    expect(html).toContain(">Create Snapshot</button>");
    view.onCreateSnapshot();
    view.onCreateSnapshot();
    resolvers[1]({ ...DEMO_ROLLBACK_SNAPSHOT, id: "current-host-snapshot" });
    await flushMicrotasks();
    resolvers[0]({ ...DEMO_ROLLBACK_SNAPSHOT, id: "stale-host-snapshot" });
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.snapshot?.id).toBe("current-host-snapshot");
    expect(view.snapshotStatusMessage).toContain("current-host-snapshot");

    view.onCreateSnapshot();
    const refreshed = { ...props, initialSnapshot: { ...DEMO_ROLLBACK_SNAPSHOT, id: "refreshed-snapshot" } };
    renderPanel(refreshed);
    resolvers[2]({ ...DEMO_ROLLBACK_SNAPSHOT, id: "superseded-by-refresh" });
    await flushMicrotasks();
    expect(renderPanel(refreshed).snapshot?.id).toBe("refreshed-snapshot");
  });

  it("reports a synchronous Air-Gap disable failure and retains last confirmed enforcement", async () => {
    const receipt = { confirmedAtIso: FIXED_NOW_ISO, enforced: true, dispatcherId: "local-dispatcher" };
    const props = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      initialAirGapReceipt: receipt,
      onHostAirGapChange: () => { throw new Error("Host dispatcher unavailable"); },
    };
    await renderPanel(props).onToggleAirGap(false);
    const view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_failed");
    expect(view.airGapReceipt).toEqual(receipt);
  });

  it.each<Partial<SweeperPruneOutcome>>([
    { junctionGuardPassed: false },
    { protectedPreservedCount: undefined },
    { protectedPreservedCount: -1 },
    { protectedPreservedCount: 0.1 },
    { protectedPreservedCount: Infinity },
    { previewId: "unapproved-preview" },
    { previewHash: "unapproved-hash" },
    { prunedIds: ["unapproved-item", "cache-rust-target-idle", "temp-wt-scratch"] },
    { prunedIds: ["cache-rust-target-idle", "cache-rust-target-idle", "temp-wt-scratch"] },
    { executionMode: "simulated_preview" },
  ])("surfaces an unverified prune receipt (%j)", async (patch) => {
    const preview = buildSweeperDryRun(DEMO_SWEEPER_TELEMETRY.candidates, FIXED_NOW_ISO, "host");
    const props = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      onHostSweeperScan: () => preview,
      onHostSweeperPrune: (request: HostSweeperPruneRequest) => hostPruneResult(request, patch),
    };
    await renderPanel(props).onDryRunScan();
    renderPanel(props).onConfirmPreview?.(preview.previewHash);
    await renderPanel(props).onSafePrune();
    const view = renderPanel(props);
    expect(view.lastPruneOutcome).toBeNull();
    expect(view.sweeperTelemetry).toEqual(DEMO_SWEEPER_TELEMETRY);
    const html = renderToStaticMarkup(<ProPowerPanelView {...view} />);
    expect(html).toContain("Host prune unverified");
    expect(html).not.toContain("Safe Prune complete");
  });

  it.each([[undefined], [{}], [[null]], [[{ label: {} }]]])(
    "retains current telemetry when host prune returns malformed candidates (%j)",
    async (candidates) => {
      const preview = buildSweeperDryRun(DEMO_SWEEPER_TELEMETRY.candidates, FIXED_NOW_ISO, "host");
      const props = {
        nowMs: FIXED_NOW_MS,
        storage: null,
        onHostSweeperScan: () => preview,
        onHostSweeperPrune: (request: HostSweeperPruneRequest) => {
          const result = hostPruneResult(request);
          return {
            ...result,
            nextTelemetry: {
              ...result.nextTelemetry,
              candidates: candidates as typeof result.nextTelemetry.candidates,
            },
          };
        },
      };
      await renderPanel(props).onDryRunScan();
      renderPanel(props).onConfirmPreview?.(preview.previewHash);
      await renderPanel(props).onSafePrune();
      const view = renderPanel(props);
      expect(view.lastPruneOutcome).toBeNull();
      expect(view.sweeperTelemetry).toEqual(DEMO_SWEEPER_TELEMETRY);
      expect(renderToStaticMarkup(<ProPowerPanelView {...view} />))
        .toContain("Host prune unverified: no valid receipt was returned.");
    },
  );

  it("discards late rollback verification receipts if snapshotId, buildSha, or archiveDigest no longer matches the active snapshot", async () => {
    const digestA = "a".repeat(64);
    const digestB = "b".repeat(64);

    const runMismatchScenario = async (nextSnapshot: RollbackSnapshot) => {
      hookHarness.reset();
      const snapA: RollbackSnapshot = {
        id: "snap-a",
        buildSha: "sha-aaa",
        archiveTimestampIso: FIXED_NOW_ISO,
        archiveSha256: digestA,
        verified: false,
        source: "host",
        hostReceipt: null,
        label: "Snapshot A",
      };
      let resolveVerify!: (r: RollbackHostVerificationReceipt | null) => void;
      const onHostVerifyRollback = vi.fn(
        () =>
          new Promise<RollbackHostVerificationReceipt | null>((resolve) => {
            resolveVerify = resolve;
          }),
      );
      const propsA: ProPowerPanelProps = {
        nowMs: FIXED_NOW_MS,
        storage: null,
        initialSnapshot: snapA,
        onHostVerifyRollback,
      };

      let view = renderPanel(propsA);
      view.onDryRunRollback();

      // Active snapshot switches before verification resolves
      const propsB: ProPowerPanelProps = { ...propsA, initialSnapshot: nextSnapshot };
      view = renderPanel(propsB);
      expect(view.snapshot).toEqual(nextSnapshot);
      expect(view.rollbackDryRun).toBeNull();

      // Late valid receipt for Snapshot A resolves -> must be discarded
      resolveVerify({
        receiptId: "rcpt-late-a",
        verifiedAtIso: FIXED_NOW_ISO,
        targetSnapshotId: snapA.id,
        targetBuildSha: snapA.buildSha,
        verifiedArchiveSha256: digestA,
        trustedManifestSha256: VALID_MANIFEST_SHA256,
        archiveBytesMatchedManifest: true,
        stagedBuildConfirmed: true,
        issuer: "fw-daemon-local",
      });
      await flushMicrotasks();

      view = renderPanel(propsB);
      expect(view.rollbackDryRun).toBeNull();
      expect(view.snapshot?.verified).toBe(false);
      expect(view.snapshot?.hostReceipt).toBeNull();
    };

    // 1. Different snapshotId
    await runMismatchScenario({
      id: "snap-b",
      buildSha: "sha-aaa",
      archiveTimestampIso: FIXED_NOW_ISO,
      archiveSha256: digestA,
      verified: false,
      source: "host",
      hostReceipt: null,
      label: "Snapshot B (new id)",
    });

    // 2. Same snapshotId and archiveDigest, different buildSha
    await runMismatchScenario({
      id: "snap-a",
      buildSha: "sha-bbb",
      archiveTimestampIso: FIXED_NOW_ISO,
      archiveSha256: digestA,
      verified: false,
      source: "host",
      hostReceipt: null,
      label: "Snapshot A (new buildSha)",
    });

    // 3. Same snapshotId and buildSha, different archiveDigest
    await runMismatchScenario({
      id: "snap-a",
      buildSha: "sha-aaa",
      archiveTimestampIso: FIXED_NOW_ISO,
      archiveSha256: digestB,
      verified: false,
      source: "host",
      hostReceipt: null,
      label: "Snapshot A (new archiveDigest)",
    });
  });

  it("retains last confirmed Air-Gap enforcement state while disable is pending or failed until host dispatcher confirms disable", async () => {
    const enforcedReceipt: AirGapDispatcherReceipt = {
      confirmedAtIso: FIXED_NOW_ISO,
      enforced: true,
      dispatcherId: "fw-dispatcher-main",
    };
    const disabledReceipt: AirGapDispatcherReceipt = {
      confirmedAtIso: "2026-12-06T23:10:00Z",
      enforced: false,
      dispatcherId: "fw-dispatcher-main",
    };

    const pendingCalls: Array<{
      enabled: boolean;
      resolve: (r: AirGapDispatcherReceipt | null) => void;
      reject: (err: Error) => void;
    }> = [];
    const onHostAirGapChange = vi.fn(
      (enabled: boolean) =>
        new Promise<AirGapDispatcherReceipt | null>((resolve, reject) => {
          pendingCalls.push({ enabled, resolve, reject });
        }),
    );

    const props: ProPowerPanelProps = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      onHostAirGapChange,
    };

    // 1. Enable and confirm enforcement
    let view = renderPanel(props);
    view.onToggleAirGap(true);
    pendingCalls[0].resolve(enforcedReceipt);
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("enforced");
    expect(view.preferences.airGapMode).toBe(true);
    expect(view.airGapReceipt?.enforced).toBe(true);

    // 2. Request disable -> retains last confirmed enforcement state and shows disable_pending
    view.onToggleAirGap(false);
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_pending");
    expect(view.preferences.airGapMode).toBe(true);
    expect(view.airGapReceipt?.enforced).toBe(true);
    expect(view.airGapReceipt?.dispatcherId).toBe("fw-dispatcher-main");

    // 3. Host disable call rejects -> retains enforced state and shows disable_failed
    pendingCalls[1].reject(new Error("dispatcher unreachable"));
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_failed");
    expect(view.preferences.airGapMode).toBe(true);
    expect(view.airGapReceipt?.enforced).toBe(true);

    // 4. Retry disable -> host still returns enforced:true -> remains disable_failed
    view.onToggleAirGap(false);
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_pending");
    pendingCalls[2].resolve({ ...enforcedReceipt, detail: "local lock busy" });
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_failed");
    expect(view.preferences.airGapMode).toBe(true);
    expect(view.airGapReceipt?.detail).toBe("local lock busy");

    // 5. Retry disable -> host confirms enforced:false -> transitions cleanly to disabled
    view.onToggleAirGap(false);
    pendingCalls[3].resolve(disabledReceipt);
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disabled");
    expect(view.preferences.airGapMode).toBe(false);
    expect(view.airGapReceipt?.enforced).toBe(false);
  });

  it("never claims Air-Gap is enforced or applies pp-airgap-active when disabling from draft_pending or rejected", async () => {
    const pendingCalls: Array<{
      enabled: boolean;
      resolve: (r: AirGapDispatcherReceipt | null) => void;
      reject: (err: Error) => void;
    }> = [];
    const onHostAirGapChange = vi.fn(
      (enabled: boolean) =>
        new Promise<AirGapDispatcherReceipt | null>((resolve, reject) => {
          pendingCalls.push({ enabled, resolve, reject });
        }),
    );

    const props: ProPowerPanelProps = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      onHostAirGapChange,
    };

    // Scenario A: Disable from draft_pending (no receipt confirmed yet)
    let view = renderPanel(props);
    view.onToggleAirGap(true);
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("draft_pending");

    view.onToggleAirGap(false);
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_pending");
    let html = renderToStaticMarkup(<ProPowerPanelView {...view} />);
    expect(html).toContain("Air-Gap: Disable Pending Dispatcher Confirmation");
    expect(html).toContain("Air-Gap Disable Pending Dispatcher Confirmation");
    expect(html).not.toContain("AIR-GAPPED");
    expect(html).not.toContain("Air-Gap Enforced");
    expect(html).not.toContain("pp-airgap-active");

    // Disable fails while never enforced -> still must not claim enforcement
    pendingCalls[1].reject(new Error("dispatcher timeout"));
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_failed");
    html = renderToStaticMarkup(<ProPowerPanelView {...view} />);
    expect(html).toContain("Air-Gap: Disable Failed");
    expect(html).toContain("Air-Gap Disable Failed");
    expect(html).not.toContain("AIR-GAPPED");
    expect(html).not.toContain("Air-Gap Enforced");
    expect(html).not.toContain("Still Enforced");
    expect(html).not.toContain("pp-airgap-active");

    // Scenario B: Disable from rejected (receipt.enforced === false)
    hookHarness.reset();
    pendingCalls.length = 0;
    view = renderPanel(props);
    view.onToggleAirGap(true);
    pendingCalls[0].resolve({
      confirmedAtIso: FIXED_NOW_ISO,
      enforced: false,
      dispatcherId: "fw-dispatcher-main",
      detail: "cloud job active",
    });
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("rejected");
    const rejectedHtml = renderToStaticMarkup(<ProPowerPanelView {...view} />);
    expect(rejectedHtml).toContain("Dispatcher rejected Air-Gap enforcement.");
    expect(rejectedHtml).not.toContain("cloud job active");

    view.onToggleAirGap(false);
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_pending");
    html = renderToStaticMarkup(<ProPowerPanelView {...view} />);
    expect(html).not.toContain("AIR-GAPPED");
    expect(html).not.toContain("Air-Gap Enforced");
    expect(html).not.toContain("pp-airgap-active");

    pendingCalls[1].resolve(null);
    await flushMicrotasks();
    view = renderPanel(props);
    expect(view.airGapStatus).toBe("disable_failed");
    html = renderToStaticMarkup(<ProPowerPanelView {...view} />);
    expect(html).not.toContain("AIR-GAPPED");
    expect(html).not.toContain("Air-Gap Enforced");
    expect(html).not.toContain("pp-airgap-active");
  });

  it("surfaces host_rejected (replacing a prior host_verified dry-run) when the host returns a mismatched receipt for the unchanged active snapshot", async () => {
    const digestA = "a".repeat(64);
    const digestWrong = "f".repeat(64);
    const activeSnap: RollbackSnapshot = {
      id: "snap-active-1",
      buildSha: "sha-111",
      archiveTimestampIso: FIXED_NOW_ISO,
      archiveSha256: digestA,
      verified: false,
      source: "host",
      hostReceipt: null,
      label: "Active Snapshot",
    };
    const validReceipt: RollbackHostVerificationReceipt = {
      receiptId: "rcpt-valid-1",
      verifiedAtIso: FIXED_NOW_ISO,
      targetSnapshotId: activeSnap.id,
      targetBuildSha: activeSnap.buildSha,
      verifiedArchiveSha256: digestA,
      trustedManifestSha256: VALID_MANIFEST_SHA256,
      archiveBytesMatchedManifest: true,
      stagedBuildConfirmed: true,
      issuer: "fw-daemon-local",
    };

    const mismatchCases: Array<{ label: string; receipt: RollbackHostVerificationReceipt }> = [
      {
        label: "mismatched targetSnapshotId",
        receipt: { ...validReceipt, receiptId: "rcpt-bad-id", targetSnapshotId: "snap-other" },
      },
      {
        label: "mismatched targetBuildSha",
        receipt: { ...validReceipt, receiptId: "rcpt-bad-sha", targetBuildSha: "sha-999" },
      },
      {
        label: "mismatched verifiedArchiveSha256",
        receipt: { ...validReceipt, receiptId: "rcpt-bad-digest", verifiedArchiveSha256: digestWrong },
      },
    ];

    for (const testCase of mismatchCases) {
      hookHarness.reset();
      const onHostVerifyRollback = vi
        .fn()
        .mockResolvedValueOnce(validReceipt)
        .mockResolvedValueOnce(testCase.receipt);

      const props: ProPowerPanelProps = {
        nowMs: FIXED_NOW_MS,
        storage: null,
        initialSnapshot: activeSnap,
        onHostVerifyRollback,
      };

      // 1. First dry-run succeeds -> host_verified
      let view = renderPanel(props);
      view.onDryRunRollback();
      await flushMicrotasks();
      view = renderPanel(props);
      expect(view.rollbackDryRun?.verificationStatus, testCase.label).toBe("host_verified");
      expect(view.rollbackDryRun?.integrityVerified, testCase.label).toBe(true);

      // 2. Second dry-run on unchanged snapshot returns mismatched receipt -> must surface host_rejected
      view.onDryRunRollback();
      await flushMicrotasks();
      view = renderPanel(props);
      expect(view.rollbackDryRun?.verificationStatus, testCase.label).toBe("host_rejected");
      expect(view.rollbackDryRun?.integrityVerified, testCase.label).toBe(false);
      expect(view.snapshot?.verified, testCase.label).toBe(false);
      expect(view.snapshot?.hostReceipt, testCase.label).toBeNull();
      const html = renderToStaticMarkup(<ProPowerPanelView {...view} />);
      expect(html, testCase.label).toContain("Blocked — Host Verification Failed");
      expect(html, testCase.label).not.toContain("Host-Verified");
    }
  });

  it("handles initialSnapshot prop updates cleanly across StrictMode double-invocations without dropping snapshot sync or stale-receipt guards", async () => {
    const digestA = "a".repeat(64);
    const digestB = "b".repeat(64);
    const snapA: RollbackSnapshot = {
      id: "snap-strict-a",
      buildSha: "sha-strict-a",
      archiveTimestampIso: FIXED_NOW_ISO,
      archiveSha256: digestA,
      verified: false,
      source: "host",
      hostReceipt: null,
      label: "Strict A",
    };
    const snapB: RollbackSnapshot = {
      id: "snap-strict-b",
      buildSha: "sha-strict-b",
      archiveTimestampIso: FIXED_NOW_ISO,
      archiveSha256: digestB,
      verified: false,
      source: "host",
      hostReceipt: null,
      label: "Strict B",
    };

    let resolveLateVerify!: (r: RollbackHostVerificationReceipt | null) => void;
    const onHostVerifyRollback = vi
      .fn()
      .mockResolvedValueOnce({
        receiptId: "rcpt-strict-a-1",
        verifiedAtIso: FIXED_NOW_ISO,
        targetSnapshotId: snapA.id,
        targetBuildSha: snapA.buildSha,
        verifiedArchiveSha256: digestA,
        trustedManifestSha256: VALID_MANIFEST_SHA256,
        archiveBytesMatchedManifest: true,
        stagedBuildConfirmed: true,
        issuer: "fw-daemon-local",
      })
      .mockImplementationOnce(
        () =>
          new Promise<RollbackHostVerificationReceipt | null>((resolve) => {
            resolveLateVerify = resolve;
          }),
      );

    const propsA: ProPowerPanelProps = {
      nowMs: FIXED_NOW_MS,
      storage: null,
      initialSnapshot: snapA,
      onHostVerifyRollback,
    };

    // Establish a verified dry-run on snapA, then start a second in-flight verify on snapA
    let view = renderPanel(propsA);
    view.onDryRunRollback();
    await flushMicrotasks();
    view = renderPanel(propsA);
    expect(view.rollbackDryRun?.verificationStatus).toBe("host_verified");
    view.onDryRunRollback();

    // Switch initialSnapshot to snapB under StrictMode double-render (both passes see same pre-commit state)
    const propsB: ProPowerPanelProps = { ...propsA, initialSnapshot: snapB };
    const { pass1, pass2 } = renderPanelStrictDoubleInvoke(propsB);
    expect(pass1.snapshot).toEqual(snapB);
    expect(pass1.rollbackDryRun).toBeNull();
    expect(pass2.snapshot).toEqual(snapB);
    expect(pass2.rollbackDryRun).toBeNull();

    // Post-commit render retains snapB and null rollbackDryRun
    view = renderPanel(propsB);
    expect(view.snapshot).toEqual(snapB);
    expect(view.rollbackDryRun).toBeNull();

    // Late receipt for snapA resolves after commit -> discarded by post-commit effect guard
    resolveLateVerify({
      receiptId: "rcpt-strict-a-late",
      verifiedAtIso: FIXED_NOW_ISO,
      targetSnapshotId: snapA.id,
      targetBuildSha: snapA.buildSha,
      verifiedArchiveSha256: digestA,
      trustedManifestSha256: VALID_MANIFEST_SHA256,
      archiveBytesMatchedManifest: true,
      stagedBuildConfirmed: true,
      issuer: "fw-daemon-local",
    });
    await flushMicrotasks();
    view = renderPanel(propsB);
    expect(view.rollbackDryRun).toBeNull();
    expect(view.snapshot?.id).toBe(snapB.id);
    expect(view.snapshot?.verified).toBe(false);
  });
});
