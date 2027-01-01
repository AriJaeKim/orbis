import { readCss } from "../../__tests__/readCss";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

const syncExternalStoreCalls = vi.hoisted(() => ({
  calls: [] as Array<{
    subscribe: (listener: () => void) => () => void;
    getSnapshot: () => unknown;
    getServerSnapshot: (() => unknown) | undefined;
    value: unknown;
  }>,
  recording: false,
}));

vi.mock("react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react")>();
  const useSyncExternalStore: typeof actual.useSyncExternalStore = (
    subscribe,
    getSnapshot,
    getServerSnapshot,
  ) => {
    const value = actual.useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
    if (syncExternalStoreCalls.recording) {
      syncExternalStoreCalls.calls.push({ subscribe, getSnapshot, getServerSnapshot, value });
    }
    return value;
  };
  return {
    ...actual,
    default: { ...actual, useSyncExternalStore },
    useSyncExternalStore,
  };
});
import {
  DAEMON_IPC_FAILURE_COPY,
  DEFAULT_BYO_SUB_ACCOUNTS,
  DEFAULT_BYOK_PROVIDERS,
  DEFAULT_HARNESS_ADAPTERS,
  DEFAULT_HEALTH_PROBE_STATE,
  DEFAULT_ROUTING_RECEIPTS,
  DEFAULT_SUBSYSTEM_CHECKS,
  DEFAULT_SUPPORT_ARTIFACTS,
  DEFAULT_TURN_METER,
  type TurnMeterSnapshot,
} from "./types";
import {
  applyClearByokKey,
  applySaveByokKey,
  applyUpdateByoSub,
  ByokByoSubPanel,
  formatObservedQuotaPct,
} from "./ByokByoSubPanel";
import {
  BYOK_BYOSUB_STORAGE_KEY,
  containsRawSecret,
  evaluateHealthProbeReadiness,
  isValidBaseUrl,
  loadByokByoSubConfig,
  maskApiKey,
  saveByokByoSubConfig,
  type StorageLike,
} from "./storage";
import { CommercialOpsPanel } from "./CommercialOpsPanel";
import {
  filterRoutingReceipts,
  formatCompactTurnLine,
  Layer3MeterReceiptsCard,
} from "./Layer3MeterReceiptsCard";
import { HealthProbeAndSupportCard } from "./HealthProbeAndSupportCard";
import {
  applyUpdateByokField,
  getProviderLockVersion,
  isProviderMutationInFlight,
  requestConnection,
  requestPacingApply,
  runConnectionTest,
  runCredentialMutation,
  subscribeProviderLocks,
} from "./ByokByoSubPanel";
import {
  normalizeHealthProbeTelemetry,
  requestHealthProbe,
  sanitizeIpcFailure,
} from "./HealthProbeAndSupportCard";
import { requestSupportBundle } from "./storage";

function createMemoryStorage(): StorageLike & { dump: () => Record<string, string> } {
  const store = new Map<string, string>();
  return {
    getItem: (k: string) => (store.has(k) ? store.get(k)! : null),
    setItem: (k: string, v: string) => {
      store.set(k, v);
    },
    removeItem: (k: string) => {
      store.delete(k);
    },
    dump: () => Object.fromEntries(store.entries()),
  };
}

describe("Layer3MeterReceiptsCard", () => {
  it("renders compact_line and minimal_hud turn meter modes with all telemetry fields", () => {
    const compactHtml = renderToStaticMarkup(
      <Layer3MeterReceiptsCard demoMode initialDisplayMode="compact_line" />,
    );
    expect(compactHtml).toContain('data-mode="compact_line"');
    expect(compactHtml).toContain(formatCompactTurnLine(DEFAULT_TURN_METER));
    expect(compactHtml).toContain("20,060");
    expect(compactHtml).toContain("78.4%");
    expect(compactHtml).toContain("61.2%");
    expect(compactHtml).toContain("1420 ms");
    expect(compactHtml).toContain("$0.042");

    const hudHtml = renderToStaticMarkup(
      <Layer3MeterReceiptsCard demoMode initialDisplayMode="minimal_hud" />,
    );
    expect(hudHtml).toContain('data-mode="minimal_hud"');
    expect(hudHtml).toContain("Tok 20,060");
    expect(hudHtml).toContain("Cache 78.4%");
    expect(hudHtml).toContain("RAM 61.2%");
  });

  it("renders honest Unknown instead of 0 when turn meter metrics are null", () => {
    const unknownMeter: TurnMeterSnapshot = {
      ...DEFAULT_TURN_METER,
      inputTokens: null,
      outputTokens: null,
      totalTokens: null,
      cacheHitPct: null,
      ramPct: null,
      latencyMs: null,
      costUsd: null,
    };
    const html = renderToStaticMarkup(<Layer3MeterReceiptsCard demoMode turnMeter={unknownMeter} />);
    expect(html).toContain("tok:Unknown");
    expect(html).toContain("cache:Unknown");
    expect(html).toContain("ram:Unknown");
    expect(html).not.toContain("cache:0%");
    expect(html).not.toContain("ram:0%");
  });

  it("renders all 6 harness adapters in the capability matrix", () => {
    const html = renderToStaticMarkup(<Layer3MeterReceiptsCard demoMode adapters={DEFAULT_HARNESS_ADAPTERS} />);
    for (const adapterName of [
      "Claude Code",
      "Codex",
      "Antigravity",
      "Freehand",
      "OpenCode",
      "Local Bonsai",
    ]) {
      expect(html).toContain(adapterName);
    }
  });

  it("renders Host-Filtered Routing Receipts and filters by outcome", () => {
    const html = renderToStaticMarkup(
      <Layer3MeterReceiptsCard demoMode receipts={DEFAULT_ROUTING_RECEIPTS} />,
    );
    expect(html).toContain("SelectorAccepted");
    expect(html).toContain("Fallback");
    expect(html).toContain("NoEligibleRoute");
    expect(html).toContain("within_5h_pace_budget; host_policy_ok");
    expect(html).toContain("daily_spend_cap_reached; key_redacted");

    expect(filterRoutingReceipts(DEFAULT_ROUTING_RECEIPTS, "all")).toHaveLength(3);
    expect(filterRoutingReceipts(DEFAULT_ROUTING_RECEIPTS, "SelectorAccepted")).toHaveLength(1);
    expect(filterRoutingReceipts(DEFAULT_ROUTING_RECEIPTS, "Fallback")).toHaveLength(1);
    expect(filterRoutingReceipts(DEFAULT_ROUTING_RECEIPTS, "NoEligibleRoute")).toHaveLength(1);

    const fallbackOnlyHtml = renderToStaticMarkup(
      <Layer3MeterReceiptsCard demoMode
        receipts={DEFAULT_ROUTING_RECEIPTS}
        initialOutcomeFilter="Fallback"
      />,
    );
    expect(fallbackOnlyHtml).toContain("gpt-5.4-codex (sub)");
    expect(fallbackOnlyHtml).not.toContain("openrouter/custom-tier");
  });
});

describe("HealthProbeAndSupportCard", () => {
  it("evaluates READY, DEGRADED, and STALE states across --max-snapshot-age thresholds", () => {
    // 45s snapshot is READY at 60s threshold, STALE at 30s threshold
    expect(
      evaluateHealthProbeReadiness({
        snapshotAgeS: 45,
        maxSnapshotAgeS: 60,
        subsystems: DEFAULT_SUBSYSTEM_CHECKS,
      }),
    ).toBe("READY");

    expect(
      evaluateHealthProbeReadiness({
        snapshotAgeS: 45,
        maxSnapshotAgeS: 30,
        subsystems: DEFAULT_SUBSYSTEM_CHECKS,
      }),
    ).toBe("STALE");

    // An absent reading is unknown.
    expect(
      evaluateHealthProbeReadiness({
        snapshotAgeS: null,
        maxSnapshotAgeS: 120,
        subsystems: DEFAULT_SUBSYSTEM_CHECKS,
      }),
    ).toBe("UNKNOWN");

    // Fresh snapshot with degraded subsystem is DEGRADED
    expect(
      evaluateHealthProbeReadiness({
        snapshotAgeS: 10,
        maxSnapshotAgeS: 60,
        subsystems: DEFAULT_SUBSYSTEM_CHECKS.map((s) =>
          s.id === "tailscale" ? { ...s, status: "warn" } : s,
        ),
      }),
    ).toBe("DEGRADED");
  });

  it("renders Health Probe badge, presets, all 5 subsystems, and Run Health Probe button", () => {
    const readyHtml = renderToStaticMarkup(
      <HealthProbeAndSupportCard demoMode initialProbe={DEFAULT_HEALTH_PROBE_STATE} />,
    );
    expect(readyHtml).toContain("READY");
    expect(readyHtml).toContain("--max-snapshot-age=60s");
    expect(readyHtml).toContain("30s");
    expect(readyHtml).toContain("60s");
    expect(readyHtml).toContain("120s");
    expect(readyHtml).toContain("Run Health Probe");
    for (const sub of ["Daemon IPC", "Usage Ledger", "Gate Runner", "Tailscale", "Disk Headroom"]) {
      expect(readyHtml).toContain(sub);
    }

    const staleHtml = renderToStaticMarkup(
      <HealthProbeAndSupportCard
        demoMode
        initialProbe={{ ...DEFAULT_HEALTH_PROBE_STATE, snapshotAgeS: 95, maxSnapshotAgeS: 30 }}
      />,
    );
    expect(staleHtml).toContain("STALE");
    expect(staleHtml).toContain("--max-snapshot-age=30s");
  });

  it("shows unknown live health and requires a real daemon result from the host", async () => {
    const html = renderToStaticMarkup(<HealthProbeAndSupportCard initialProbe={DEFAULT_HEALTH_PROBE_STATE} />);
    expect(html).toContain("UNKNOWN");
    expect(html).toContain("Host backend unavailable for the health probe.");
    expect(html).not.toContain("Named pipe responsive");
    expect(await requestHealthProbe(60, undefined)).toHaveProperty("error");
    expect(await requestHealthProbe(60, () => ({ snapshotAgeS: 2, subsystems: [] }))).toHaveProperty("error");
    expect(await requestHealthProbe(60, () => { throw new Error("offline"); })).toHaveProperty("error");

    const host = vi.fn(() => DEFAULT_HEALTH_PROBE_STATE);
    const outcome = await requestHealthProbe(60, host);
    expect(host).toHaveBeenCalledWith(60);
    if (!("probe" in outcome)) throw new Error(outcome.error);
    expect(evaluateHealthProbeReadiness({ ...outcome.probe, maxSnapshotAgeS: 60 })).toBe("READY");
  });

  it.each([
    {
      kind: "timeout" as const,
      expectedTitle: DAEMON_IPC_FAILURE_COPY.timeout.title,
      diskStatus: "ok" as const,
      diskDetail: "41.5 GB free (18%)",
      diskLatencyMs: 2,
    },
    {
      kind: "auth_refused" as const,
      expectedTitle: DAEMON_IPC_FAILURE_COPY.auth_refused.title,
      diskStatus: "warn" as const,
      diskDetail: "6.1 GB free (4%) — low disk headroom",
      diskLatencyMs: 5,
    },
  ])(
    "groups daemon IPC $kind into 1 actionable blocker, marks only daemon-dependent checks blocked, and preserves independent disk headroom",
    async ({ kind, expectedTitle, diskStatus, diskDetail, diskLatencyMs }) => {
      const leakedSecret = ["sk", "ant", "api03", "SUPERSECRETKEY998877665544332211a9f4"].join("-");
      const outcome = await requestHealthProbe(60, () => ({
        snapshotAgeS: null,
        lastProbedAt: "2026-12-07T06:30:00Z",
        ipcFailure: {
          kind,
          // Untrusted raw stack trace + secret must be scrubbed to fixed operator-safe copy
          summary: `Error: ${leakedSecret}\n    at probeDaemon (C:\\secret\\ipc.ts:42:9)`,
          remediation: `Bearer ${leakedSecret}`,
        },
        subsystems: [
          { id: "daemon-ipc", name: "Daemon IPC", status: "fail", detail: "raw pipe error", latencyMs: null },
          // Cascading false alarms or stale ok from daemon-dependent checks must all become blocked
          { id: "usage-ledger", name: "Usage Ledger", status: "fail", detail: "IPC pipe closed", latencyMs: null, dependsOnDaemon: true },
          { id: "gate-runner", name: "Gate Runner", status: "ok", detail: "stale cached ok", latencyMs: 11, dependsOnDaemon: true },
          { id: "tailscale", name: "Tailscale", status: "fail", detail: "IPC unavailable", latencyMs: null, dependsOnDaemon: true },
          // Independent local check continues executing and reporting real results
          { id: "disk-headroom", name: "Disk Headroom", status: diskStatus, detail: diskDetail, latencyMs: diskLatencyMs, dependsOnDaemon: false },
        ],
      }));

      if (!("probe" in outcome)) throw new Error(outcome.error);
      const { probe } = outcome;

      // 1 typed actionable IPC blocker with zero raw stack traces or secrets
      expect(probe.ipcFailure).toEqual({
        kind,
        summary: DAEMON_IPC_FAILURE_COPY[kind].summary,
        remediation: DAEMON_IPC_FAILURE_COPY[kind].remediation,
      });
      expect(probe.ipcFailure?.summary).not.toContain(leakedSecret);
      expect(probe.ipcFailure?.summary).not.toContain("ipc.ts");
      expect(probe.ipcFailure?.remediation).not.toContain(leakedSecret);
      expect(evaluateHealthProbeReadiness({ ...probe, maxSnapshotAgeS: 60 })).toBe("DEGRADED");

      // 0 daemon-dependent checks marked fail or ok — all labeled blocked
      const dependentChecks = probe.subsystems.filter((sub) => sub.dependsOnDaemon);
      expect(dependentChecks.map((sub) => sub.id)).toEqual(["usage-ledger", "gate-runner", "tailscale"]);
      expect(dependentChecks.filter((sub) => sub.status === "fail" || sub.status === "ok")).toHaveLength(0);
      expect(dependentChecks.every((sub) => sub.status === "blocked" && sub.latencyMs === null)).toBe(true);

      // Independent disk headroom check keeps its actual real result
      const diskCheck = probe.subsystems.find((sub) => sub.id === "disk-headroom");
      expect(diskCheck).toMatchObject({
        status: diskStatus,
        detail: diskDetail,
        latencyMs: diskLatencyMs,
        dependsOnDaemon: false,
      });

      // Rendered card displays exactly 1 IPC blocker banner, 3 blocked dependent rows, and real disk headroom
      const html = renderToStaticMarkup(
        <HealthProbeAndSupportCard
          demoMode
          initialProbe={{ ...probe, maxSnapshotAgeS: 60, probing: false }}
        />,
      );
      expect(html.match(/data-testid="health-ipc-blocker"/g)).toHaveLength(1);
      expect(html).toContain(`data-ipc-failure-kind="${kind}"`);
      expect(html).toContain(expectedTitle);
      expect(html).toContain(DAEMON_IPC_FAILURE_COPY[kind].remediation);
      expect(html).not.toContain(leakedSecret);
      expect(html).toContain('data-subsystem-id="usage-ledger" data-subsystem-status="blocked"');
      expect(html).toContain('data-subsystem-id="gate-runner" data-subsystem-status="blocked"');
      expect(html).toContain('data-subsystem-id="tailscale" data-subsystem-status="blocked"');
      expect(html).toContain(`data-subsystem-id="disk-headroom" data-subsystem-status="${diskStatus}"`);
      expect(html).toContain(diskDetail);
      expect(html).not.toContain('data-subsystem-id="daemon-ipc"');
    },
  );

  it("surfaces an independent gate runner failure normally when daemon IPC is healthy", async () => {
    const outcome = await requestHealthProbe(60, () => ({
      snapshotAgeS: 6,
      lastProbedAt: "2026-12-07T06:31:00Z",
      ipcFailure: null,
      subsystems: DEFAULT_SUBSYSTEM_CHECKS.map((sub) =>
        sub.id === "gate-runner"
          ? { ...sub, status: "fail" as const, detail: "Queue stalled: 2 stuck gates", latencyMs: 420 }
          : sub,
      ),
    }));

    if (!("probe" in outcome)) throw new Error(outcome.error);
    expect(outcome.probe.ipcFailure).toBeNull();
    expect(evaluateHealthProbeReadiness({ ...outcome.probe, maxSnapshotAgeS: 60 })).toBe("DEGRADED");
    expect(outcome.probe.subsystems.find((sub) => sub.id === "gate-runner")).toMatchObject({
      status: "fail",
      detail: "Queue stalled: 2 stuck gates",
      latencyMs: 420,
    });
    expect(outcome.probe.subsystems.filter((sub) => sub.status === "blocked")).toHaveLength(0);

    const html = renderToStaticMarkup(
      <HealthProbeAndSupportCard
        demoMode
        initialProbe={{ ...outcome.probe, maxSnapshotAgeS: 60, probing: false }}
      />,
    );
    expect(html).not.toContain('data-testid="health-ipc-blocker"');
    expect(html).toContain('data-subsystem-id="daemon-ipc" data-subsystem-status="ok"');
    expect(html).toContain('data-subsystem-id="gate-runner" data-subsystem-status="fail"');
    expect(html).toContain("Queue stalled: 2 stuck gates");
    expect(html).not.toContain(">BLOCKED<");
  });

  it("recovers cleanly back to healthy statuses on a subsequent successful probe", async () => {
    const hostProbe = vi
      .fn()
      .mockResolvedValueOnce({
        snapshotAgeS: null,
        lastProbedAt: "2026-12-07T06:32:00Z",
        ipcFailure: { kind: "timeout" as const },
        subsystems: [
          { id: "disk-headroom", name: "Disk Headroom", status: "ok" as const, detail: "80.0 GB free (21%)", latencyMs: 4 },
        ],
      })
      .mockResolvedValueOnce({
        snapshotAgeS: 5,
        lastProbedAt: "2026-12-07T06:32:15Z",
        ipcFailure: null,
        subsystems: DEFAULT_SUBSYSTEM_CHECKS,
      });

    const first = await requestHealthProbe(60, hostProbe);
    if (!("probe" in first)) throw new Error(first.error);
    expect(first.probe.ipcFailure?.kind).toBe("timeout");
    expect(first.probe.subsystems.filter((sub) => sub.status === "blocked")).toHaveLength(3);
    expect(evaluateHealthProbeReadiness({ ...first.probe, maxSnapshotAgeS: 60 })).toBe("DEGRADED");

    const second = await requestHealthProbe(60, hostProbe);
    if (!("probe" in second)) throw new Error(second.error);
    expect(second.probe.ipcFailure).toBeNull();
    expect(second.probe.snapshotAgeS).toBe(5);
    expect(second.probe.subsystems.filter((sub) => sub.status === "blocked")).toHaveLength(0);
    expect(second.probe.subsystems.every((sub) => sub.status === "ok")).toBe(true);
    expect(evaluateHealthProbeReadiness({ ...second.probe, maxSnapshotAgeS: 60 })).toBe("READY");

    const recoveredHtml = renderToStaticMarkup(
      <HealthProbeAndSupportCard
        demoMode
        initialProbe={{ ...second.probe, maxSnapshotAgeS: 60, probing: false }}
      />,
    );
    expect(recoveredHtml).not.toContain('data-testid="health-ipc-blocker"');
    expect(recoveredHtml).not.toContain(">BLOCKED<");
    expect(recoveredHtml).toContain("READY");
    expect(recoveredHtml).toContain('data-subsystem-id="daemon-ipc" data-subsystem-status="ok"');
    expect(recoveredHtml).toContain('data-subsystem-id="usage-ledger" data-subsystem-status="ok"');
    expect(recoveredHtml).toContain('data-subsystem-id="gate-runner" data-subsystem-status="ok"');

    // Direct helper sanitization checks
    expect(sanitizeIpcFailure({ kind: "unreachable", summary: "Daemon stopped." })).toEqual({
      kind: "unreachable",
      summary: "Daemon stopped.",
      remediation: DAEMON_IPC_FAILURE_COPY.unreachable.remediation,
    });
    expect(normalizeHealthProbeTelemetry(second.probe).ipcFailure).toBeNull();
  });

  it("scrubs POSIX paths, stack traces, and secrets from subsystem details and IPC blocker copy while preserving status and latency", async () => {
    const posixSocketPath = ["", "opt", "fleet", "private.sock"].join("/");
    const leakedSecret = ["sk", "ant", "api03", "SUPERSECRETKEY998877665544332211a9f4"].join("-");
    const stackDetail = ["Error: EACCES", "    at checkDisk (diskProbe.ts:19:7)"].join("\n");

    // 1) Independent disk-headroom with POSIX socket path during IPC failure
    const pathOutcome = await requestHealthProbe(60, () => ({
      snapshotAgeS: null,
      lastProbedAt: "2026-12-07T06:40:00Z",
      ipcFailure: {
        kind: "unreachable" as const,
        summary: `connect ENOENT ${posixSocketPath}`,
        remediation: `Check permissions on ${posixSocketPath}`,
      },
      subsystems: [
        {
          id: "disk-headroom",
          name: "Disk Headroom",
          status: "warn" as const,
          detail: `statfs failed near ${posixSocketPath}`,
          latencyMs: 7,
          dependsOnDaemon: false,
        },
      ],
    }));
    if (!("probe" in pathOutcome)) throw new Error(pathOutcome.error);
    expect(pathOutcome.probe.ipcFailure).toEqual({
      kind: "unreachable",
      summary: DAEMON_IPC_FAILURE_COPY.unreachable.summary,
      remediation: DAEMON_IPC_FAILURE_COPY.unreachable.remediation,
    });
    expect(pathOutcome.probe.ipcFailure?.summary).not.toContain(posixSocketPath);
    expect(pathOutcome.probe.ipcFailure?.remediation).not.toContain(posixSocketPath);

    const diskPathCheck = pathOutcome.probe.subsystems.find((sub) => sub.id === "disk-headroom");
    expect(diskPathCheck).toMatchObject({
      status: "warn",
      latencyMs: 7,
      dependsOnDaemon: false,
      detail: "Subsystem diagnostic detail redacted.",
    });
    expect(diskPathCheck?.detail).not.toContain(posixSocketPath);

    // 2) Stack trace and secret in subsystem details during healthy daemon probe
    const traceOutcome = await requestHealthProbe(60, () => ({
      snapshotAgeS: 4,
      lastProbedAt: "2026-12-07T06:41:00Z",
      ipcFailure: null,
      subsystems: DEFAULT_SUBSYSTEM_CHECKS.map((sub) => {
        if (sub.id === "disk-headroom") {
          return { ...sub, status: "fail" as const, detail: stackDetail, latencyMs: 13 };
        }
        if (sub.id === "tailscale") {
          return { ...sub, status: "warn" as const, detail: `auth ${leakedSecret}`, latencyMs: 31 };
        }
        return sub;
      }),
    }));
    if (!("probe" in traceOutcome)) throw new Error(traceOutcome.error);
    const diskTraceCheck = traceOutcome.probe.subsystems.find((sub) => sub.id === "disk-headroom");
    expect(diskTraceCheck).toMatchObject({
      status: "fail",
      latencyMs: 13,
      detail: "Subsystem diagnostic detail redacted.",
    });
    expect(diskTraceCheck?.detail).not.toContain("diskProbe.ts");

    const tailscaleSecretCheck = traceOutcome.probe.subsystems.find((sub) => sub.id === "tailscale");
    expect(tailscaleSecretCheck).toMatchObject({
      status: "warn",
      latencyMs: 31,
      detail: "Subsystem diagnostic detail redacted.",
    });
    expect(tailscaleSecretCheck?.detail).not.toContain(leakedSecret);

    const html = renderToStaticMarkup(
      <HealthProbeAndSupportCard
        demoMode
        initialProbe={{ ...pathOutcome.probe, maxSnapshotAgeS: 60, probing: false }}
      />,
    );
    expect(html).not.toContain(posixSocketPath);
    expect(html).toContain('data-subsystem-id="disk-headroom" data-subsystem-status="warn"');
    expect(html).toContain("7 ms");
  });

  it("scrubs root-level POSIX file paths like /private.sock while preserving normal slash text", async () => {
    const rootSocketCopy = "Socket unavailable at /private.sock";

    // 1) Blocker summary, remediation, and independent disk-headroom detail during IPC failure
    const blockerOutcome = await requestHealthProbe(60, () => ({
      snapshotAgeS: null,
      lastProbedAt: "2026-12-07T06:45:00Z",
      ipcFailure: {
        kind: "unreachable" as const,
        summary: rootSocketCopy,
        remediation: rootSocketCopy,
      },
      subsystems: [
        {
          id: "daemon-ipc",
          name: "Daemon IPC",
          status: "fail" as const,
          detail: rootSocketCopy,
          latencyMs: null,
        },
        {
          id: "disk-headroom",
          name: "Disk Headroom",
          status: "warn" as const,
          detail: rootSocketCopy,
          latencyMs: 6,
          dependsOnDaemon: false,
        },
      ],
    }));
    if (!("probe" in blockerOutcome)) throw new Error(blockerOutcome.error);
    expect(blockerOutcome.probe.ipcFailure).toEqual({
      kind: "unreachable",
      summary: DAEMON_IPC_FAILURE_COPY.unreachable.summary,
      remediation: DAEMON_IPC_FAILURE_COPY.unreachable.remediation,
    });
    expect(blockerOutcome.probe.ipcFailure?.summary).not.toContain("/private.sock");
    expect(blockerOutcome.probe.ipcFailure?.remediation).not.toContain("/private.sock");

    const blockerDaemon = blockerOutcome.probe.subsystems.find((sub) => sub.id === "daemon-ipc");
    expect(blockerDaemon?.detail).toBe(DAEMON_IPC_FAILURE_COPY.unreachable.summary);
    expect(blockerDaemon?.detail).not.toContain("/private.sock");

    const blockerDisk = blockerOutcome.probe.subsystems.find((sub) => sub.id === "disk-headroom");
    expect(blockerDisk).toMatchObject({
      status: "warn",
      latencyMs: 6,
      dependsOnDaemon: false,
      detail: "Subsystem diagnostic detail redacted.",
    });

    // 2) Non-blocker daemon-ipc and disk-headroom details scrub /private.sock while preserving status & latencyMs,
    //    and keep normal slash copy like "24/7" or "OK/WARN" untouched.
    const warnOutcome = await requestHealthProbe(60, () => ({
      snapshotAgeS: 3,
      lastProbedAt: "2026-12-07T06:46:00Z",
      ipcFailure: null,
      subsystems: DEFAULT_SUBSYSTEM_CHECKS.map((sub) => {
        if (sub.id === "daemon-ipc") {
          return { ...sub, status: "warn" as const, detail: rootSocketCopy, latencyMs: 9 };
        }
        if (sub.id === "disk-headroom") {
          return { ...sub, status: "warn" as const, detail: rootSocketCopy, latencyMs: 5 };
        }
        if (sub.id === "tailscale") {
          return { ...sub, status: "ok" as const, detail: "24/7 relay OK/WARN healthy", latencyMs: 14 };
        }
        return sub;
      }),
    }));
    if (!("probe" in warnOutcome)) throw new Error(warnOutcome.error);
    expect(warnOutcome.probe.subsystems.find((sub) => sub.id === "daemon-ipc")).toMatchObject({
      status: "warn",
      latencyMs: 9,
      detail: "Subsystem diagnostic detail redacted.",
    });
    expect(warnOutcome.probe.subsystems.find((sub) => sub.id === "disk-headroom")).toMatchObject({
      status: "warn",
      latencyMs: 5,
      detail: "Subsystem diagnostic detail redacted.",
    });
    expect(warnOutcome.probe.subsystems.find((sub) => sub.id === "tailscale")).toMatchObject({
      status: "ok",
      latencyMs: 14,
      detail: "24/7 relay OK/WARN healthy",
    });

    expect(
      sanitizeIpcFailure({
        kind: "timeout",
        summary: "24/7 probe status OK/WARN",
        remediation: "Retry OK/WARN check.",
      }),
    ).toEqual({
      kind: "timeout",
      summary: "24/7 probe status OK/WARN",
      remediation: "Retry OK/WARN check.",
    });

    // 3) Punctuated and diagnostic-formatted root-level POSIX paths are also scrubbed.
    for (const leakyCopy of [
      "Socket unavailable at /private.sock.",
      "PID file missing [/daemon.pid]",
      "Database path=/fleet.db",
    ]) {
      const sanitizedBlocker = sanitizeIpcFailure({
        kind: "timeout",
        summary: leakyCopy,
        remediation: leakyCopy,
      });
      expect(sanitizedBlocker).toEqual({
        kind: "timeout",
        summary: DAEMON_IPC_FAILURE_COPY.timeout.summary,
        remediation: DAEMON_IPC_FAILURE_COPY.timeout.remediation,
      });

      const punctuatedOutcome = await requestHealthProbe(60, () => ({
        snapshotAgeS: 4,
        lastProbedAt: "2026-12-07T06:47:00Z",
        ipcFailure: null,
        subsystems: DEFAULT_SUBSYSTEM_CHECKS.map((sub) =>
          sub.id === "disk-headroom"
            ? { ...sub, status: "warn" as const, detail: leakyCopy, latencyMs: 7 }
            : sub,
        ),
      }));
      if (!("probe" in punctuatedOutcome)) throw new Error(punctuatedOutcome.error);
      expect(punctuatedOutcome.probe.subsystems.find((sub) => sub.id === "disk-headroom")).toMatchObject({
        status: "warn",
        latencyMs: 7,
        detail: "Subsystem diagnostic detail redacted.",
      });
    }
  });

  it("enforces built-in daemon dependency classification even if a timeout payload sends dependsOnDaemon: false", async () => {
    const outcome = await requestHealthProbe(60, () => ({
      snapshotAgeS: null,
      lastProbedAt: "2026-12-07T06:42:00Z",
      ipcFailure: {
        kind: "timeout" as const,
        summary: DAEMON_IPC_FAILURE_COPY.timeout.summary,
        remediation: DAEMON_IPC_FAILURE_COPY.timeout.remediation,
      },
      subsystems: [
        { id: "daemon-ipc", name: "Daemon IPC", status: "fail" as const, detail: "timed out", latencyMs: null },
        { id: "usage-ledger", name: "Usage Ledger", status: "ok" as const, detail: "cached", latencyMs: 5, dependsOnDaemon: false },
        { id: "gate-runner", name: "Gate Runner", status: "ok" as const, detail: "stale cached ok", latencyMs: 11, dependsOnDaemon: false },
        { id: "tailscale", name: "Tailscale", status: "ok" as const, detail: "cached", latencyMs: 19, dependsOnDaemon: false },
        { id: "disk-headroom", name: "Disk Headroom", status: "ok" as const, detail: "64.0 GB free (19%)", latencyMs: 3, dependsOnDaemon: true },
      ],
    }));

    if (!("probe" in outcome)) throw new Error(outcome.error);
    const gateRunner = outcome.probe.subsystems.find((sub) => sub.id === "gate-runner");
    expect(gateRunner).toMatchObject({
      status: "blocked",
      dependsOnDaemon: true,
      latencyMs: null,
    });
    const diskHeadroom = outcome.probe.subsystems.find((sub) => sub.id === "disk-headroom");
    expect(diskHeadroom).toMatchObject({
      status: "ok",
      dependsOnDaemon: false,
      detail: "64.0 GB free (19%)",
      latencyMs: 3,
    });

    const html = renderToStaticMarkup(
      <HealthProbeAndSupportCard
        demoMode
        initialProbe={{ ...outcome.probe, maxSnapshotAgeS: 60, probing: false }}
      />,
    );
    expect(html).toContain('data-subsystem-id="gate-runner" data-subsystem-status="blocked"');
    expect(html).toContain('data-subsystem-id="usage-ledger" data-subsystem-status="blocked"');
    expect(html).toContain('data-subsystem-id="tailscale" data-subsystem-status="blocked"');
    expect(html).toContain('data-subsystem-id="disk-headroom" data-subsystem-status="ok"');
  });

  it("requires an acknowledged redacted archive and verified full digest; surfaces export failure safely", async () => {
    const html = renderToStaticMarkup(<HealthProbeAndSupportCard />);
    expect(html).toContain("Host backend required for redacted archive export.");
    expect(html).toContain("health-probe.json");
    expect(html).not.toContain("Secrets &amp; PII Redacted");
    expect(await requestSupportBundle(DEFAULT_SUPPORT_ARTIFACTS)).toHaveProperty("error");
    const receipt = {
      bundleName: "support.redacted.zip",
      exportedAt: "2026-12-06T23:00:00Z",
      includedFiles: ["health-probe.json"],
      totalEstimatedKb: 4,
      redacted: true,
      sha256Verified: true,
      sha256: "f8d6ea3093d37c40be59db69ce0af04381a82394731795bfb6a2d170c073e72a",
    };
    const nativeExport = vi.fn(() => receipt);
    expect(await requestSupportBundle(DEFAULT_SUPPORT_ARTIFACTS, nativeExport)).toEqual({ receipt });
    expect(nativeExport).toHaveBeenCalledWith(DEFAULT_SUPPORT_ARTIFACTS);
    for (const invalid of [
      { ...receipt, redacted: false },
      { ...receipt, sha256Verified: false },
      { ...receipt, sha256: "123abcde" },
    ]) {
      expect(await requestSupportBundle(DEFAULT_SUPPORT_ARTIFACTS, () => invalid)).toHaveProperty("error");
    }
    expect(await requestSupportBundle(DEFAULT_SUPPORT_ARTIFACTS, async () => {
      throw new Error("private backend detail");
    })).toEqual({ error: "The host could not export the support bundle." });
  });
});

describe("ByokByoSubPanel & secret-safe localStorage persistence", () => {
  it("masks API keys and NEVER writes raw API keys to localStorage", () => {
    const storage = createMemoryStorage();
    const rawAnthropicKey = ["sk", "ant", "api03", "SUPERSECRETKEY998877665544332211a9f4"].join("-");
    const rawOpenAiKey = ["sk", "proj", "TOPSECRETOPENAIKEY112233445566778899bcde"].join("-");

    expect(maskApiKey(rawAnthropicKey)).toBe("sk-...a9f4");
    expect(maskApiKey(rawOpenAiKey)).toBe("sk-...bcde");
    expect(containsRawSecret(rawAnthropicKey)).toBe(true);
    expect(containsRawSecret("sk-...a9f4")).toBe(false);

    let nextByok = applySaveByokKey(DEFAULT_BYOK_PROVIDERS, "anthropic", rawAnthropicKey);
    nextByok = applySaveByokKey(nextByok, "openai", rawOpenAiKey);

    saveByokByoSubConfig(nextByok, DEFAULT_BYO_SUB_ACCOUNTS, storage);

    const persistedRaw = storage.getItem(BYOK_BYOSUB_STORAGE_KEY);
    expect(persistedRaw).not.toBeNull();
    // Critical security assertion: raw API keys must NEVER appear in localStorage!
    expect(persistedRaw!).not.toContain(rawAnthropicKey);
    expect(persistedRaw!).not.toContain(rawOpenAiKey);
    expect(persistedRaw!).not.toContain("SUPERSECRETKEY");
    expect(persistedRaw!).not.toContain("TOPSECRETOPENAIKEY");
    expect(containsRawSecret(persistedRaw!)).toBe(false);

    // Masked hint and non-secret metadata persist cleanly
    expect(persistedRaw!).toContain("sk-...a9f4");
    expect(persistedRaw!).toContain("sk-...bcde");

    const reloaded = loadByokByoSubConfig(storage);
    const anthropic = reloaded.byok.find((p) => p.id === "anthropic")!;
    expect(anthropic.keyConfigured).toBe(false);
    expect(anthropic.maskedKeyHint).toBeNull();

    // Rendered HTML also never exposes the raw key and displays OS Keychain badge for a verified host snapshot
    const html = renderToStaticMarkup(
      <ByokByoSubPanel initialByok={nextByok} hostVerifiedSnapshot storage={storage} />,
    );
    expect(html).toContain("sk-...a9f4");
    expect(html).toContain("OS Keychain");
    expect(html).not.toContain(rawAnthropicKey);
    expect(html).not.toContain(rawOpenAiKey);

    // Clearing key resets state and persists cleanly
    const cleared = applyClearByokKey(nextByok, "anthropic");
    expect(cleared.find((p) => p.id === "anthropic")?.keyConfigured).toBe(false);
    expect(cleared.find((p) => p.id === "anthropic")?.maskedKeyHint).toBeNull();
  });

  it("validates base URLs safely (https or localhost only)", () => {
    expect(isValidBaseUrl("https://api.anthropic.com")).toBe(true);
    expect(isValidBaseUrl("http://127.0.0.1:8080/v1")).toBe(true);
    expect(isValidBaseUrl("http://localhost:11434/v1")).toBe(true);
    expect(isValidBaseUrl("http://remote-insecure.example.com/v1")).toBe(false);
    expect(isValidBaseUrl("not-a-url")).toBe(false);
  });

  it.each([
    "https://account:opaque-value@provider.example.test/v1",
    "https://provider.example.test/?api_key=opaque-value",
    "https://provider.example.test/?key=opaque-value",
    "https://provider.example.test/?Token=opaque-value",
    "https://provider.example.test/?secret=opaque-value",
    "https://provider.example.test/?auth=opaque-value",
    "https://provider.example.test/?%61ccess%5Ftoken=opaque-value",
    "https://provider.example.test/?code=abc",
    "https://provider.example.test/v1#frag",
    "https://provider.example.test/v1#token=opaque-value",
    "https://provider.example.test/v1?",
    "https://provider.example.test/v1#",
  ])("rejects credential-bearing, query-bearing, and fragment-bearing base URLs before editing, saving, loading, or testing", async (baseUrl) => {
    const storage = createMemoryStorage();
    const byok = DEFAULT_BYOK_PROVIDERS.map((provider) => provider.id === "openai" ? { ...provider, baseUrl } : provider);
    expect(isValidBaseUrl(baseUrl)).toBe(false);

    // Reject before entering React state / persisting via field update
    const fieldUpdate = applyUpdateByokField(DEFAULT_BYOK_PROVIDERS, "openai", { baseUrl });
    expect(fieldUpdate.baseUrlError).toContain("query strings, or fragments");
    expect(fieldUpdate.providers).toBe(DEFAULT_BYOK_PROVIDERS);

    const saved = saveByokByoSubConfig(byok, DEFAULT_BYO_SUB_ACCOUNTS, storage);
    expect(saved.byok.find(({ id }) => id === "openai")?.baseUrl).toBe("");
    const persisted = storage.getItem(BYOK_BYOSUB_STORAGE_KEY) ?? "";
    expect(persisted).not.toContain("opaque-value");
    expect(persisted).not.toContain("?code=abc");
    expect(persisted).not.toContain("#frag");

    storage.setItem(BYOK_BYOSUB_STORAGE_KEY, JSON.stringify({ schemaVersion: 1, byok }));
    expect(loadByokByoSubConfig(storage).byok.find(({ id }) => id === "openai")?.baseUrl).toBe(
      DEFAULT_BYOK_PROVIDERS.find(({ id }) => id === "openai")?.baseUrl,
    );
    const html = renderToStaticMarkup(<ByokByoSubPanel storage={storage} />);
    expect(html).not.toContain("opaque-value");
    expect(html).not.toContain("?code=abc");
    expect(html).not.toContain("#frag");

    // Reject before passing to connection callback
    const hostTest = vi.fn(() => ({ ok: true, message: "connected" }));
    const connResult = await requestConnection(
      { ...DEFAULT_BYOK_PROVIDERS.find(({ id }) => id === "openai")!, baseUrl },
      hostTest,
    );
    expect(connResult.status).toBe("error");
    expect(hostTest).not.toHaveBeenCalled();
  });

  it("initializes key and connection statuses as unknown when backend callbacks and hostVerifiedSnapshot are absent", () => {
    const storage = createMemoryStorage();
    const unverifiedByok = DEFAULT_BYOK_PROVIDERS.map((provider) =>
      provider.id === "anthropic"
        ? {
            ...provider,
            keyConfigured: true,
            maskedKeyHint: "sk-...a9f4",
            connectionStatus: "ok" as const,
            connectionMessage: "Host verified the connection.",
          }
        : provider,
    );

    const unverifiedHtml = renderToStaticMarkup(
      <ByokByoSubPanel initialByok={unverifiedByok} storage={storage} />,
    );
    expect(unverifiedHtml).toContain("0 of 5 keys confirmed");
    expect(unverifiedHtml).toContain("Key status unknown");
    expect(unverifiedHtml).toContain(">unknown<");
    expect(unverifiedHtml).toContain("Connection status unknown.");
    expect(unverifiedHtml).not.toContain("co-keychain-badge");
    expect(unverifiedHtml).not.toContain("sk-...a9f4");
    expect(unverifiedHtml).not.toContain(">ok<");
    expect(unverifiedHtml).not.toContain("Host verified the connection.");

    // Explicitly flagged verified host snapshot preserves confirmed status
    const verifiedHtml = renderToStaticMarkup(
      <ByokByoSubPanel initialByok={unverifiedByok} hostVerifiedSnapshot storage={storage} />,
    );
    expect(verifiedHtml).toContain("1 of 5 keys confirmed");
    expect(verifiedHtml).toContain("co-keychain-badge");
    expect(verifiedHtml).toContain("sk-...a9f4");
    expect(verifiedHtml).toContain(">ok<");
  });

  it("fails closed for missing keychain and connection backends, and reports rejected mutations", async () => {
    const update = vi.fn();
    const error = vi.fn();
    const provider = DEFAULT_BYOK_PROVIDERS.find(({ id }) => id === "local_custom")!;
    const key = { operation: "save" as const, key: "sample-api-key" };
    await runCredentialMutation("openai", key, {}, update, error);
    expect(error).toHaveBeenLastCalledWith("Host backend unavailable.");
    expect(await requestConnection(provider, undefined)).toEqual({ status: "error", message: "Host backend unavailable." });
    await runCredentialMutation("openai", key, {
      onStoreKeyInKeychain: async () => { throw new Error("rejected"); },
    }, update, error);
    expect(error).toHaveBeenLastCalledWith("The host could not save the API key.");
    await runCredentialMutation("openai", { operation: "clear" }, {
      onClearKeyFromKeychain: () => { throw new Error("rejected"); },
    }, update, error);
    expect(error).toHaveBeenLastCalledWith("The host could not clear the API key.");
    expect(update).not.toHaveBeenCalled();

    const hostTest = vi.fn(() => ({ ok: true, message: "connected" }));
    expect(await requestConnection(provider, hostTest)).toHaveProperty("status", "ok");
    expect(hostTest).toHaveBeenCalledWith(provider);
    expect(await requestConnection({ ...provider, baseUrl: "https://host.test/?token=opaque" }, hostTest))
      .toHaveProperty("status", "error");
    expect(hostTest).toHaveBeenCalledTimes(1);
  });

  it("serializes mutations per provider across remounts/panels via module-scoped lock Map and cleans up in finally", async () => {
    let providers = DEFAULT_BYOK_PROVIDERS;
    let acknowledge!: () => void;
    const callbacks = {
      onStoreKeyInKeychain: vi.fn(() => new Promise<void>((resolve) => { acknowledge = resolve; })),
      onClearKeyFromKeychain: vi.fn(),
    };
    const update = (transform: (current: typeof providers) => typeof providers) => { providers = transform(providers); };
    const error = vi.fn();
    const pending = runCredentialMutation("openai", { operation: "save", key: "sample-openai-key" }, callbacks, update, error);

    // Module-scoped lock is visible to a freshly mounted / second panel instance
    expect(isProviderMutationInFlight("openai")).toBe(true);
    expect(isProviderMutationInFlight("anthropic")).toBe(false);
    const secondPanelHtml = renderToStaticMarkup(<ByokByoSubPanel storage={createMemoryStorage()} />);
    expect(secondPanelHtml).toMatch(/id="co-byok-key-openai"[^>]*disabled/);
    expect(secondPanelHtml).not.toMatch(/id="co-byok-key-anthropic"[^>]*disabled/);

    // Conflicting clear or connection test on the same provider from another panel is blocked
    expect(await runCredentialMutation("openai", { operation: "clear" }, callbacks, update, error)).toBe(false);
    expect(callbacks.onClearKeyFromKeychain).not.toHaveBeenCalled();
    const onTest = vi.fn(() => ({ ok: true, message: "ok" }));
    expect(
      await runConnectionTest(
        providers.find(({ id }) => id === "openai")!,
        onTest,
        vi.fn(),
        vi.fn(),
      ),
    ).toBe(false);
    expect(onTest).not.toHaveBeenCalled();

    // Independent provider is unaffected
    expect(await runCredentialMutation("anthropic", { operation: "clear" }, callbacks, update, error)).toBe(true);
    expect(callbacks.onClearKeyFromKeychain).toHaveBeenCalledWith("anthropic");
    expect(providers.find(({ id }) => id === "openai")?.keyConfigured).toBe(false);

    providers = providers.map((provider) => provider.id === "openai"
      ? { ...provider, monthlySpendCapUsd: 29, baseUrl: "https://alternate.example.test" } : provider);
    acknowledge();
    expect(await pending).toBe(true);
    expect(isProviderMutationInFlight("openai")).toBe(false);
    expect(providers.find(({ id }) => id === "openai")).toMatchObject({
      keyConfigured: true, monthlySpendCapUsd: 29, baseUrl: "https://alternate.example.test",
    });

    // After cleanup in finally, subsequent mutations proceed and errors also release the lock
    expect(await runCredentialMutation("openai", { operation: "clear" }, callbacks, update, error)).toBe(true);
    expect(providers.find(({ id }) => id === "openai")?.keyConfigured).toBe(false);
    expect(
      await runCredentialMutation(
        "openai",
        { operation: "save", key: "sample-openai-key" },
        { onStoreKeyInKeychain: async () => { throw new Error("boom"); } },
        update,
        error,
      ),
    ).toBe(true);
    expect(isProviderMutationInFlight("openai")).toBe(false);
  });

  it("releases the module-scoped provider lock when onError or onStart throws synchronously", async () => {
    const provider = DEFAULT_BYOK_PROVIDERS.find(({ id }) => id === "openai")!;
    const onStoreKeyInKeychain = vi.fn();
    const throwingOnError = vi.fn(() => {
      throw new Error("onError sync throw");
    });

    await expect(
      runCredentialMutation(
        "openai",
        { operation: "save", key: "sample-openai-key" },
        { onStoreKeyInKeychain },
        vi.fn(),
        throwingOnError,
      ),
    ).rejects.toThrow("onError sync throw");
    expect(throwingOnError).toHaveBeenCalledTimes(1);
    expect(throwingOnError).toHaveBeenCalledWith(null);
    expect(onStoreKeyInKeychain).not.toHaveBeenCalled();
    expect(isProviderMutationInFlight("openai")).toBe(false);

    // Subsequent credential mutation on the same provider proceeds normally.
    expect(
      await runCredentialMutation(
        "openai",
        { operation: "save", key: "sample-openai-key" },
        { onStoreKeyInKeychain },
        vi.fn(),
        vi.fn(),
      ),
    ).toBe(true);
    expect(onStoreKeyInKeychain).toHaveBeenCalledTimes(1);
    expect(isProviderMutationInFlight("openai")).toBe(false);

    // Connection test: synchronous throw from onStart also releases the lock.
    const onTest = vi.fn(() => ({ ok: true, message: "ok" }));
    const onComplete = vi.fn();
    const throwingOnStart = vi.fn(() => {
      throw new Error("onStart sync throw");
    });

    await expect(
      runConnectionTest(provider, onTest, throwingOnStart, onComplete),
    ).rejects.toThrow("onStart sync throw");
    expect(throwingOnStart).toHaveBeenCalledTimes(1);
    expect(onTest).not.toHaveBeenCalled();
    expect(onComplete).not.toHaveBeenCalled();
    expect(isProviderMutationInFlight("openai")).toBe(false);

    // Subsequent connection test on the same provider proceeds normally.
    const nextOnStart = vi.fn();
    expect(await runConnectionTest(provider, onTest, nextOnStart, onComplete)).toBe(true);
    expect(nextOnStart).toHaveBeenCalledTimes(1);
    expect(onTest).toHaveBeenCalledTimes(1);
    expect(onComplete).toHaveBeenCalledWith({ status: "ok", message: "Host verified the connection." });
    expect(isProviderMutationInFlight("openai")).toBe(false);
  });

  it("subscribes via useSyncExternalStore with a monotonic version so lock release between render and mount re-enables controls", async () => {
    let resolveFirst!: () => void;
    let firstSettled = false;
    const pending = runCredentialMutation(
      "openai",
      { operation: "save", key: "sample-openai-key" },
      { onStoreKeyInKeychain: () => new Promise<void>((resolve) => { resolveFirst = resolve; }) },
      vi.fn(),
      vi.fn(),
    );

    syncExternalStoreCalls.calls = [];
    syncExternalStoreCalls.recording = true;
    let renderedHtml = "";
    let subscribe!: (listener: () => void) => () => void;
    let getSnapshot!: () => number;
    let renderedVersion = 0;

    try {
      expect(isProviderMutationInFlight("openai")).toBe(true);
      renderedHtml = renderToStaticMarkup(<ByokByoSubPanel storage={createMemoryStorage()} />);

      expect(syncExternalStoreCalls.calls).toHaveLength(1);
      const [call] = syncExternalStoreCalls.calls;
      expect(call.subscribe).toBe(subscribeProviderLocks);
      expect(call.getSnapshot).toBe(getProviderLockVersion);
      expect(call.getServerSnapshot).toBe(getProviderLockVersion);
      subscribe = call.subscribe;
      getSnapshot = call.getSnapshot as () => number;
      renderedVersion = call.value as number;
    } finally {
      syncExternalStoreCalls.recording = false;
      if (!firstSettled) {
        resolveFirst();
        firstSettled = true;
      }
    }

    // Initial render while locked had controls disabled.
    expect(renderedHtml).toMatch(/id="co-byok-key-openai"[^>]*disabled/);

    // Lock released BEFORE subscribe() ran (render-to-mount race window).
    expect(await pending).toBe(true);
    expect(isProviderMutationInFlight("openai")).toBe(false);

    // React 18's useSyncExternalStore mount check compares post-render snapshot to rendered snapshot;
    // the version mismatch forces a re-render so controls do not stay stuck disabled.
    const onStoreChange = vi.fn();
    const unsubscribe = subscribe(onStoreChange);
    try {
      const mountVersion = getSnapshot();
      expect(Object.is(renderedVersion, mountVersion)).toBe(false);
      expect(mountVersion).toBeGreaterThan(renderedVersion);

      const rerenderedHtml = renderToStaticMarkup(<ByokByoSubPanel storage={createMemoryStorage()} />);
      expect(rerenderedHtml).not.toMatch(/id="co-byok-key-openai"[^>]*disabled/);

      // Subsequent lock transitions notify subscribed panels and advance version monotonically.
      let resolveNext!: () => void;
      const nextPending = runCredentialMutation(
        "openai",
        { operation: "clear" },
        { onClearKeyFromKeychain: () => new Promise<void>((resolve) => { resolveNext = resolve; }) },
        vi.fn(),
        vi.fn(),
      );
      try {
        expect(onStoreChange).toHaveBeenCalledTimes(1);
        const lockedVersion = getSnapshot();
        expect(lockedVersion).toBeGreaterThan(mountVersion);
        expect(renderToStaticMarkup(<ByokByoSubPanel storage={createMemoryStorage()} />)).toMatch(
          /id="co-byok-key-openai"[^>]*disabled/,
        );
      } finally {
        resolveNext();
      }
      expect(await nextPending).toBe(true);
      expect(onStoreChange).toHaveBeenCalledTimes(2);
      expect(getSnapshot()).toBeGreaterThan(mountVersion + 1);
      expect(renderToStaticMarkup(<ByokByoSubPanel storage={createMemoryStorage()} />)).not.toMatch(
        /id="co-byok-key-openai"[^>]*disabled/,
      );
    } finally {
      unsubscribe();
    }

    // Unsubscribing stops further notifications cleanly.
    const callsBeforeUnsubscribedMutation = onStoreChange.mock.calls.length;
    await runCredentialMutation(
      "openai",
      { operation: "clear" },
      { onClearKeyFromKeychain: vi.fn() },
      vi.fn(),
      vi.fn(),
    );
    expect(onStoreChange).toHaveBeenCalledTimes(callsBeforeUnsubscribedMutation);
  });

  it("labels non-acknowledged BYO-Sub settings as drafts and submits only pacing settings", async () => {
    const account = DEFAULT_BYO_SUB_ACCOUNTS[0];
    const html = renderToStaticMarkup(<ByokByoSubPanel storage={createMemoryStorage()} />);
    expect(html).toContain("Draft / Pending Apply");
    expect(html).not.toContain("Host applied");
    expect(await requestPacingApply(account, undefined)).toBe("Host backend unavailable.");
    expect(await requestPacingApply(account, () => ({ ok: false }))).toBe("The host did not apply the pacing settings.");
    const host = vi.fn(() => ({ ok: true }));
    expect(await requestPacingApply(account, host)).toBeNull();
    expect(host).toHaveBeenCalledWith(account.id, {
      pacingEnabled: account.pacingEnabled, burnPolicy: account.burnPolicy,
      fiveHourCapPct: account.fiveHourCapPct, sevenDayCapPct: account.sevenDayCapPct,
    });
  });

  it("renders all 5 BYOK providers and all 3 BYO-Sub accounts with honest Unknown quota display", () => {
    const html = renderToStaticMarkup(<ByokByoSubPanel storage={createMemoryStorage()} />);

    for (const providerLabel of [
      "Anthropic",
      "OpenAI",
      "Google Gemini",
      "OpenRouter / OpenAI-Compatible",
      "Local / Custom Base URL",
    ]) {
      expect(html).toContain(providerLabel);
    }

    for (const accountLabel of [
      "Claude Pro/Max",
      "Codex / ChatGPT",
      "Gemini / Antigravity",
    ]) {
      expect(html).toContain(accountLabel);
    }

    // Burn policies present
    expect(html).toContain("task_aligned");
    expect(html).toContain("higher_effort");
    expect(html).toContain("highest");

    // Honest Unknown display when observed usage is null — never 0%
    expect(formatObservedQuotaPct(null)).toBe("Unknown");
    expect(formatObservedQuotaPct(64.4)).toBe("64%");
    expect(html).toContain("5h: Unknown");
    expect(html).toContain("7d: Unknown");
    expect(html).not.toContain("5h: 0%");
    expect(html).not.toContain("7d: 0%");
  });

  it("persists BYO-Sub burn policy, pacing toggle, and 5h/7d caps into localStorage", () => {
    const storage = createMemoryStorage();
    const updatedSub = applyUpdateByoSub(DEFAULT_BYO_SUB_ACCOUNTS, "claude_sub", {
      pacingEnabled: false,
      burnPolicy: "highest",
      fiveHourCapPct: 92,
      sevenDayCapPct: 95,
    });
    saveByokByoSubConfig(DEFAULT_BYOK_PROVIDERS, updatedSub, storage);

    const reloaded = loadByokByoSubConfig(storage);
    const claude = reloaded.byoSub.find((a) => a.id === "claude_sub")!;
    expect(claude.pacingEnabled).toBe(false);
    expect(claude.burnPolicy).toBe("highest");
    expect(claude.fiveHourCapPct).toBe(92);
    expect(claude.sevenDayCapPct).toBe(95);
    // Observed values remain null (Unknown) after reload until live telemetry supplies them
    expect(claude.observedFiveHourPct).toBeNull();
    expect(claude.observedSevenDayPct).toBeNull();
  });
});

describe("CommercialOpsPanel composition & CSS guarantees", () => {
  it("composes all 3 commercial ops sections cleanly", () => {
    const html = renderToStaticMarkup(
      <CommercialOpsPanel byokByoSubProps={{ storage: createMemoryStorage() }} />,
    );
    expect(html).toContain('data-testid="commercial-ops-panel"');
    expect(html).toContain("Live turn telemetry unavailable.");
    expect(html).toContain("Live routing receipts unavailable.");
    expect(html).not.toContain("Demo telemetry");
    expect(html).toContain('data-testid="layer3-meter-receipts-card"');
    expect(html).toContain('data-testid="health-probe-support-card"');
    expect(html).toContain('data-testid="byok-byosub-panel"');
  });

  it("includes mobile-first stacked layout, min-width: 0, and forced-colors safety in commercial-ops.css", async () => {
    const css = await readCss("components/commercial-ops/commercial-ops.css");
    expect(css).toContain("flex-direction: column");
    expect(css).toContain("min-width: 0");
    expect(css).toContain("@media (forced-colors: active)");
    expect(css).toContain("border: 2px solid Highlight");
    expect(css).toContain("outline: 2px solid CanvasText");
  });
});
