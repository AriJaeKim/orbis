// Typed access to this computer's onboarding routes. The daemon is the only place that stores a setup,
// so nothing here reads or writes browser storage.
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../../api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "../../browserDaemonTransport";
import { listDaemonThreadSummaries } from "../../daemonThreads";
import { V1_CLIENT } from "../../generated/v1-client";
import type {
  OnboardingApply, OnboardingDesired, OnboardingDiscovery, OnboardingPlan, OnboardingReceipt,
  OnboardingVerifyRequest, OnboardingVerifyResponse, PeerReadinessView,
} from "../../generated/v1-contract";
import { isObj } from "../../daemonValues";
import { fetchPeerConfigSync } from "../../peerConfigSyncApi";

/** Discovery inspects folders and apply re-checks them, so both need longer than a status read. */
const TIMEOUT_MS = 30_000;

/** Sent when no answer arrived. An apply may still have finished, so its outcome is unknown. */
export const UNREACHABLE = "unreachable";
/** The native window only forwards an allowlist of routes, and these are not on it yet. */
export const NATIVE_WINDOW = "native_window";

export interface OnboardingErrorDetail {
  status?: number;
  stage?: string;
  blockers?: string[];
}

export class OnboardingError extends Error {
  readonly status?: number;
  readonly stage?: string;
  readonly blockers: string[];
  constructor(readonly code: string, detail: OnboardingErrorDetail = {}) {
    super(code);
    this.name = "OnboardingError";
    this.status = detail.status;
    this.stage = detail.stage;
    this.blockers = detail.blockers ?? [];
  }
}

const text = (value: unknown) => (typeof value === "string" && value ? value : undefined);

/** Blockers arrive as plain codes or as `{ code, subject }` notices. */
function blockerCodes(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((item) => {
    if (typeof item === "string") return [item];
    if (!isObj(item) || !text(item.code)) return [];
    return [text(item.subject) ? `${item.code}: ${item.subject}` : String(item.code)];
  });
}

/** Keeps the stage and blockers of a refusal, which the shared transport drops. */
export function refusal(status: number, body: unknown): OnboardingError {
  const reply = isObj(body) ? body : {};
  const error = isObj(reply.error) ? reply.error : {};
  return new OnboardingError(text(error.code) ?? text(reply.error) ?? `http_${status}`, {
    status,
    stage: text(reply.stage) ?? text(error.stage),
    blockers: blockerCodes(reply.blockers ?? error.blockers),
  });
}

export function toOnboardingError(error: unknown, native = false): OnboardingError {
  if (error instanceof OnboardingError) return error;
  const code = isObj(error) ? text(error.daemon_code) ?? text(error.code) : undefined;
  if (native && code === "invalid_input") return new OnboardingError(NATIVE_WINDOW);
  const status = isObj(error) && typeof error.http_status === "number" ? error.http_status : undefined;
  return new OnboardingError(code ?? UNREACHABLE, { status });
}

/** One request function per call, because the generated client closes over the body. */
function send<T>(body?: unknown, stamped = true) {
  return async (method: "GET" | "POST", path: string): Promise<T> => {
    const native = !shouldUseBrowserDaemonTransport(isLiveTauri());
    try {
      if (native) {
        const request = body === undefined ? { method, route: path } : { method, route: path, body };
        return await invoke<T>("daemon_panel_request", { request });
      }
      const reply = await browserDaemonFetchJson({
        method, path, body, timeoutMs: TIMEOUT_MS, requireSchemaVersion: stamped,
        onResponse: (response, parsed) => {
          if (response.ok) return undefined;
          throw refusal(response.status, parsed);
        },
      });
      return reply as T;
    } catch (error) {
      throw toOnboardingError(error, native);
    }
  };
}

export interface ParentThread {
  id: string;
  title: string;
}

async function parentThreads(): Promise<ParentThread[]> {
  const page = await listDaemonThreadSummaries();
  return page.threads.flatMap((row) =>
    "source" in row || row.archived ? [] : [{ id: row.id, title: row.title || row.id }]);
}

export interface PeerOnboardingClient {
  discover(): Promise<OnboardingDiscovery>;
  plan(desired: OnboardingDesired): Promise<OnboardingPlan>;
  apply(request: OnboardingApply): Promise<OnboardingReceipt>;
  verify(request: OnboardingVerifyRequest): Promise<OnboardingVerifyResponse>;
  readiness(): Promise<PeerReadinessView>;
  /** Asks the daemon to check one listed model again. It reads the provider catalog and runs no prompt. */
  probe(provider: string, model?: string): Promise<unknown>;
  /** Settings sync is a separate feature. Its status is shown so it is not mistaken for permission. */
  syncStatus(): Promise<string>;
  threads(): Promise<ParentThread[]>;
}

export const peerOnboardingClient: PeerOnboardingClient = {
  discover: () => V1_CLIENT.getOnboardingDiscover(send<OnboardingDiscovery>()),
  plan: (desired) => V1_CLIENT.postOnboardingPlan(send<OnboardingPlan>(desired)),
  apply: (request) => V1_CLIENT.postOnboardingApply(send<OnboardingReceipt>(request)),
  verify: (request) => V1_CLIENT.postOnboardingVerify(send<OnboardingVerifyResponse>(request)),
  readiness: () => V1_CLIENT.getPeers(send<PeerReadinessView>(), { view: "readiness" }),
  probe: (provider_id, model_id) => V1_CLIENT.postModelsProbe(send<unknown>(model_id ? { provider_id, model_id } : { provider_id }, false)),
  syncStatus: async () => (await fetchPeerConfigSync()).config.status,
  threads: parentThreads,
};
