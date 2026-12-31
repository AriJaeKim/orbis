// Pure model and canonical live-feed loader for the Desktop Home operational cockpit.
// Every missing, unverified, or unreachable field stays null and formats as "Unknown" or "Unavailable" (never 0).

import { normalizeColabStatus, type ColabStatusSnapshot } from "../colab-controls/colabControlsApi";
import type { OrbisFlowSnapshot } from "../orbis-flowchart/orbisFlowchartState";
import { browserDaemonFetchJson } from "../../browserDaemonTransport";
import { fetchFleetPeers, type FleetPeersResponse } from "../../daemonApi";
import { countdown, paceOf, pct, PACE_LABEL, UNAVAILABLE, UNKNOWN } from "../../format";
import { V1_ROUTES } from "../../generated/v1-client";
import { apiJson, loadApprovals } from "../../panelWorkbench/panelFeeds";
import type { DashboardSnapshot, MeterRow, ProviderConfig } from "../../types";

export type HomeQuickDestination =
  | "chats"
  | "fleet"
  | "usage"
  | "backlog"
  | "schedules"
  | "approvals"
  | "peers"
  | "settings"
  | "doctor";

export type HomeCardActionTarget = HomeQuickDestination | "subagents" | "flowchart" | "work";

export interface HomeQuickLink {
  id: HomeQuickDestination;
  label: string;
  hint: string;
  icon: string;
}

export const HOME_QUICK_LINKS: readonly HomeQuickLink[] = [
  { id: "chats", label: "Chats", hint: "Orchestrator & prompts", icon: "◈" },
  { id: "fleet", label: "Fleet", hint: "Hosts & appearance", icon: "⬡" },
  { id: "usage", label: "Usage", hint: "Limits, pace & Colab", icon: "◷" },
  { id: "backlog", label: "Backlog", hint: "Queue & bookmarks", icon: "▤" },
  { id: "schedules", label: "Schedules", hint: "Cron & loops", icon: "◴" },
  { id: "approvals", label: "Approvals", hint: "Pending decisions", icon: "✓" },
  { id: "peers", label: "Peers", hint: "Sync & pairing", icon: "⇄" },
  { id: "settings", label: "Settings", hint: "Panel directory", icon: "≡" },
  { id: "doctor", label: "Doctor", hint: "Safety & diagnostics", icon: "✚" },
] as const;

export type PulseTone = "ok" | "warn" | "bad" | "neutral";

export interface HomeMeterPulse {
  source: string;
  name: string;
  weekPct: number | null;
  fiveHourPct: number | null;
  paceLabel: string;
  paceKey: ReturnType<typeof paceOf>;
  resetIn: string;
  live: boolean;
}

export interface DoctorLoadSummary {
  ramPct: number | null;
  memoryLevel: string | null;
  diskFreeGb: number | null;
  diskUsedPct: number | null;
  diskLevel: string | null;
  daemonVersion: string | null;
  daemonSnapshot: string | null;
}

export interface LiveSupplementSummary {
  cpuPct: number | null;
  cpuCores: number | null;
  ramPct: number | null;
  openPrCount: number | null;
  gateRunning: number | null;
  gateQueued: number | null;
  gateFailed: number | null;
  gateAvailable: boolean | null;
}

export interface PrGateSummary {
  openPrCount: number | null;
  gateRunning: number | null;
  gateQueued: number | null;
  gateFailed: number | null;
  gateAvailable: boolean | null;
}

export type LocalLlmState = "ready" | "loading" | "stopped" | "unknown";

export interface LocalLlmSummary {
  state: LocalLlmState;
  modelName: string | null;
  port: number | null;
}

export interface FleetPeersSummary {
  online: number | null;
  total: number | null;
  peerLlmsReady: number | null;
}

export interface HomeCockpitSignals {
  doctor: DoctorLoadSummary | null;
  liveSupplement: LiveSupplementSummary | null;
  peers: FleetPeersSummary | null;
  pendingApprovals: number | null;
  colab: ColabStatusSnapshot | null;
  localLlm: LocalLlmSummary | null;
  fetchedAtMs: number | null;
}

export const EMPTY_HOME_SIGNALS: HomeCockpitSignals = {
  doctor: null,
  liveSupplement: null,
  peers: null,
  pendingApprovals: null,
  colab: null,
  localLlm: null,
  fetchedAtMs: null,
};

const BYTES_PER_GIB = 1024 ** 3;
const RAM_WARN_PCT = 80;
const RAM_BAD_PCT = 90;
const CPU_WARN_PCT = 80;
const CPU_BAD_PCT = 92;

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function nonNegativeInt(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : null;
}

function nonNegativePct(value: unknown): number | null {
  const n = finiteNumber(value);
  return n !== null && n >= 0 && n <= 100 ? n : null;
}

function cleanString(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : null;
}

export function formatPctOrUnknown(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return UNKNOWN;
  return `${Math.round(value)}%`;
}

export function formatCountOrUnknown(value: number | null): string {
  if (value === null || !Number.isInteger(value) || value < 0) return UNKNOWN;
  return String(value);
}

export function formatGbOrUnknown(value: number | null): string {
  if (value === null || !Number.isFinite(value) || value < 0) return UNKNOWN;
  return `${value.toFixed(value >= 100 ? 0 : 1)} GB`;
}

export function toneForResourcePct(value: number | null, warnPct = RAM_WARN_PCT, badPct = RAM_BAD_PCT): PulseTone {
  if (value === null || !Number.isFinite(value)) return "neutral";
  if (value >= badPct) return "bad";
  if (value >= warnPct) return "warn";
  return "ok";
}

export function toneForCpuPct(value: number | null): PulseTone {
  return toneForResourcePct(value, CPU_WARN_PCT, CPU_BAD_PCT);
}

export function toneForPace(paceKey: ReturnType<typeof paceOf>): PulseTone {
  if (paceKey === "over") return "warn";
  if (paceKey === "even" || paceKey === "under") return "ok";
  return "neutral";
}

export function parseDoctorLoad(raw: unknown): DoctorLoadSummary | null {
  const root = asRecord(raw);
  if (!root) return null;
  const memory = asRecord(root.memory);
  const disk = asRecord(root.disk);
  const daemon = asRecord(root.daemon);
  const diskAvailBytes = finiteNumber(disk?.available_bytes);
  const diskFreeGb = diskAvailBytes !== null && diskAvailBytes >= 0 ? diskAvailBytes / BYTES_PER_GIB : null;
  return {
    ramPct: nonNegativePct(memory?.used_percent),
    memoryLevel: cleanString(memory?.level),
    diskFreeGb,
    diskUsedPct: nonNegativePct(disk?.used_percent),
    diskLevel: cleanString(disk?.level),
    daemonVersion: cleanString(daemon?.version),
    daemonSnapshot: cleanString(daemon?.snapshot),
  };
}

function parseOpenPrCount(openPrsRaw: unknown): number | null {
  const openPrs = asRecord(openPrsRaw);
  if (!openPrs || openPrs.ok === false) return null;
  const count = nonNegativeInt(openPrs.count);
  if (count !== null) return count;
  if (Array.isArray(openPrs.items)) return openPrs.items.length;
  return null;
}

function parseGateQueue(gateRaw: unknown): Omit<PrGateSummary, "openPrCount"> {
  const gate = asRecord(gateRaw);
  if (!gate || gate.available === false) {
    return { gateRunning: null, gateQueued: null, gateFailed: null, gateAvailable: gate ? false : null };
  }
  const counts = asRecord(gate.counts);
  const running = nonNegativeInt(counts?.running) ?? (Array.isArray(gate.running) ? gate.running.length : null);
  const queued = nonNegativeInt(counts?.queued) ?? (Array.isArray(gate.queued) ? gate.queued.length : null);
  const failed = nonNegativeInt(counts?.failed);
  const available = typeof gate.available === "boolean"
    ? gate.available
    : running !== null || queued !== null || failed !== null ? true : null;
  return { gateRunning: running, gateQueued: queued, gateFailed: failed, gateAvailable: available };
}

export function parseOrbisPrGate(snapshot: OrbisFlowSnapshot | null | undefined): PrGateSummary | null {
  if (!snapshot) return null;
  const openPrCount = parseOpenPrCount(snapshot.open_prs);
  const gate = parseGateQueue(snapshot.gate_queue);
  if (openPrCount === null && gate.gateAvailable === null) return null;
  return { openPrCount, ...gate };
}

export function parseLiveSupplement(raw: unknown): LiveSupplementSummary | null {
  const root = asRecord(raw);
  if (!root) return null;
  const hardware = asRecord(root.hardware);
  const cpu = asRecord(hardware?.cpu);
  const ram = asRecord(hardware?.ram);
  const gate = parseGateQueue(root.gate_queue);
  return {
    cpuPct: nonNegativePct(cpu?.used_pct ?? hardware?.cpu_pct),
    cpuCores: nonNegativeInt(cpu?.cores ?? hardware?.cpu_cores),
    ramPct: nonNegativePct(ram?.used_pct),
    openPrCount: parseOpenPrCount(root.open_prs),
    ...gate,
  };
}

export function parseLocalLlmStatus(raw: unknown): LocalLlmSummary | null {
  const root = asRecord(raw);
  if (!root) return null;
  const rawStatus = cleanString(root.status)?.toLowerCase() ?? "unknown";
  let state: LocalLlmState = "unknown";
  if (rawStatus === "running" || rawStatus === "healthy" || rawStatus === "ready" || rawStatus === "ok") {
    state = "ready";
  } else if (rawStatus === "loading" || rawStatus === "starting") {
    state = "loading";
  } else if (rawStatus === "stopped" || rawStatus === "offline" || rawStatus === "idle" || rawStatus === "closed") {
    state = "stopped";
  }
  return {
    state,
    modelName: cleanString(root.model_name),
    port: nonNegativeInt(root.port),
  };
}

export function parseFleetPeersSummary(res: FleetPeersResponse | null | undefined): FleetPeersSummary | null {
  if (!res || !res.ok) return null;
  const total = res.peers.length;
  const online = res.peers.filter((peer) => peer.online).length;
  const peerLlmsReady = res.peers.reduce(
    (sum, peer) => sum + peer.local_llms.filter((llm) => llm.reachable).length,
    0,
  );
  return { online, total, peerLlmsReady };
}

export function deriveMeterPulses(
  snapshot: DashboardSnapshot | null,
  _providers: ProviderConfig | null,
  nowMs: number,
): HomeMeterPulse[] {
  if (!snapshot) return [];
  return snapshot.meters.map((row: MeterRow) => {
    const paceKey = paceOf(row.week, snapshot.weekly_elapsed_pct);
    return {
      source: row.source,
      name: row.name,
      weekPct: row.week,
      fiveHourPct: row.five_hour,
      paceLabel: PACE_LABEL[paceKey],
      paceKey,
      resetIn: countdown(row.resets_at, nowMs),
      live: row.live,
    };
  });
}

export function mergePrGateSummary(
  orbisSnapshot: OrbisFlowSnapshot | null | undefined,
  liveSupplement: LiveSupplementSummary | null,
): PrGateSummary | null {
  const fromOrbis = parseOrbisPrGate(orbisSnapshot);
  if (!fromOrbis && !liveSupplement) return null;
  const openPrCount = fromOrbis?.openPrCount ?? liveSupplement?.openPrCount ?? null;
  const gateRunning = fromOrbis?.gateRunning ?? liveSupplement?.gateRunning ?? null;
  const gateQueued = fromOrbis?.gateQueued ?? liveSupplement?.gateQueued ?? null;
  const gateFailed = fromOrbis?.gateFailed ?? liveSupplement?.gateFailed ?? null;
  const gateAvailable = fromOrbis?.gateAvailable ?? liveSupplement?.gateAvailable ?? null;
  if (openPrCount === null && gateAvailable === null && gateRunning === null && gateQueued === null && gateFailed === null) return null;
  return { openPrCount, gateRunning, gateQueued, gateFailed, gateAvailable };
}

export function formatColabReadiness(colab: ColabStatusSnapshot | null): { label: string; detail: string; tone: PulseTone } {
  if (!colab || colab.status === "unknown") {
    return { label: UNAVAILABLE, detail: "Colab status not reported", tone: "neutral" };
  }
  const tier = colab.gpu_tier ? colab.gpu_tier.toUpperCase() : null;
  const cu = colab.settled_cu !== null && colab.cap_cu !== null
    ? `${colab.settled_cu.toFixed(1)}/${colab.cap_cu.toFixed(1)} CU`
    : colab.daily_settled_cu !== null && colab.daily_cu_cap !== null
      ? `${colab.daily_settled_cu.toFixed(1)}/${colab.daily_cu_cap.toFixed(1)} CU`
      : null;
  const detailParts = [tier, colab.model, cu].filter((part): part is string => Boolean(part));
  if (colab.status === "running") {
    return { label: "Ready", detail: detailParts.join(" · ") || "Active runtime", tone: "ok" };
  }
  if (colab.status === "starting" || colab.status === "stopping") {
    return {
      label: colab.status === "starting" ? "Starting" : "Stopping",
      detail: detailParts.join(" · ") || "Transitioning",
      tone: "warn",
    };
  }
  return { label: "Off", detail: detailParts.join(" · ") || "Idle runtime", tone: "neutral" };
}

export function formatLocalLlmReadiness(
  localLlm: LocalLlmSummary | null,
  peers: FleetPeersSummary | null,
): { label: string; detail: string; tone: PulseTone } {
  if (localLlm) {
    const model = localLlm.modelName ?? (localLlm.port ? `:${localLlm.port}` : null);
    if (localLlm.state === "ready") {
      return { label: "Ready", detail: model ?? "Managed local LLM", tone: "ok" };
    }
    if (localLlm.state === "loading") {
      return { label: "Loading", detail: model ?? "Loading model", tone: "warn" };
    }
    if (localLlm.state === "stopped") {
      const peerNote = peers?.peerLlmsReady ? ` · ${peers.peerLlmsReady} peer` : "";
      return { label: "Off", detail: `${model ?? "Stopped"}${peerNote}`, tone: "neutral" };
    }
  }
  if (peers && peers.peerLlmsReady !== null && peers.peerLlmsReady > 0) {
    return { label: "Peer ready", detail: `${peers.peerLlmsReady} reachable via mesh`, tone: "ok" };
  }
  return { label: UNAVAILABLE, detail: "Local LLM status not reported", tone: "neutral" };
}

export interface LoadHomeSignalsEnv {
  live: boolean;
  isTauri: boolean;
  isBrowserDaemon: boolean;
}

export async function loadHomeCockpitSignals(env: LoadHomeSignalsEnv): Promise<HomeCockpitSignals> {
  if (!env.live) return { ...EMPTY_HOME_SIGNALS };
  const useBrowserDirect = env.isBrowserDaemon && !env.isTauri;
  const [doctorRes, peersRes, approvalsRes, liveRes, colabRes, localLlmRes] = await Promise.allSettled([
    apiJson("GET", V1_ROUTES.getDoctor),
    fetchFleetPeers(),
    loadApprovals(),
    useBrowserDirect
      ? browserDaemonFetchJson({ method: "GET", path: V1_ROUTES.getLive, requireSchemaVersion: false })
      : Promise.resolve(null),
    useBrowserDirect
      ? browserDaemonFetchJson({ method: "GET", path: V1_ROUTES.getColabStatus, requireSchemaVersion: false })
      : Promise.resolve(null),
    useBrowserDirect
      ? browserDaemonFetchJson({ method: "GET", path: V1_ROUTES.getLocalLlmStatus, requireSchemaVersion: false })
      : Promise.resolve(null),
  ]);

  const doctor = doctorRes.status === "fulfilled" ? parseDoctorLoad(doctorRes.value) : null;
  const peers = peersRes.status === "fulfilled" ? parseFleetPeersSummary(peersRes.value) : null;
  const pendingApprovals = approvalsRes.status === "fulfilled"
    ? approvalsRes.value.filter((row) => row?.state === "waiting_for_input").length
    : null;
  const liveSupplement = liveRes.status === "fulfilled" && liveRes.value
    ? parseLiveSupplement(liveRes.value)
    : null;
  const colab = colabRes.status === "fulfilled" && colabRes.value
    ? normalizeColabStatus(colabRes.value)
    : null;
  const localLlm = localLlmRes.status === "fulfilled" && localLlmRes.value
    ? parseLocalLlmStatus(localLlmRes.value)
    : null;

  return {
    doctor,
    liveSupplement,
    peers,
    pendingApprovals,
    colab,
    localLlm,
    fetchedAtMs: Date.now(),
  };
}

export function formatMeterPctPair(pulse: HomeMeterPulse): string {
  return `5h ${pct(pulse.fiveHourPct)} · wk ${pct(pulse.weekPct)}`;
}
