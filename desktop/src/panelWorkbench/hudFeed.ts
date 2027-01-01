import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "../browserDaemonTransport";
import type { XrealHudTelemetry } from "../components/cloud-hud/cloudHudState";
import { V1_ROUTES } from "../generated/v1-client";
import { count, object } from "./panelFeedModels";

type Json = Record<string, unknown>;
const hudProviders = ["Claude", "Codex", "Gemini"] as const;
const hudFields = ["streams", "ram", "disk", "pending", ...hudProviders] as const;
type HudFrame = Record<typeof hudFields[number], number | boolean | null>;

function applyHudDelta(base: HudFrame | undefined, delta: Json): HudFrame {
  const frame = { ...base };
  for (const key of hudFields) {
    const value = key in delta ? delta[key] : base?.[key];
    if (value === null || (key === "pending" && typeof value === "boolean")) {
      frame[key] = value;
    } else if (typeof value === "number" && Number.isFinite(value) && key !== "pending" &&
      (key === "disk" || (key === "streams" ? Number.isSafeInteger(value) && value >= 0 : value >= 0 && value <= 100))) {
      frame[key] = value;
    } else throw new Error("Invalid HUD delta");
  }
  return frame as HudFrame;
}

const pct = (value: unknown): number | null =>
  typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= 100 ? value : null;
const finiteNumber = (value: unknown): number | null =>
  typeof value === "number" && Number.isFinite(value) ? value : null;

// The hosted transport still reads the full daemon contract. Never forward free text to the HUD.
function hostedHud(hud: Json): Json {
  if (!Array.isArray(hud.providers)) throw new Error("HUD unavailable");
  const providers = hud.providers.map(object);
  const alert = hud.nextApprovalAlert;
  const frame: Json = {
    streams: count(hud.activeStreams),
    ram: hud.ramVerified === true ? pct(hud.ramHeadroomPct) : null,
    disk: hud.diskVerified === true ? finiteNumber(hud.diskHeadroomGb) : null,
    pending: hud.approvalsVerified !== true ? null : alert === null ? false :
      typeof alert === "string" && alert.trim() ? true : null,
  };
  for (const name of hudProviders) {
    const matches = providers.filter(p => p.provider === name);
    frame[name] = matches.length === 1 && matches[0].verified === true ? pct(matches[0].usedPct) : null;
  }
  return frame;
}

export function createHudLoader() {
  let previous: HudFrame | undefined;
  return async (): Promise<XrealHudTelemetry> => {
    const route = V1_ROUTES.getGlassesHud;
    const base = previous;
    const hosted = shouldUseBrowserDaemonTransport(isLiveTauri());
    const reply = hosted ? await browserDaemonFetchJson({ method: "GET", path: route, requireSchemaVersion: true })
      : await invoke<Json>("daemon_panel_request", {
      request: { method: "GET", route, previous_hud: base },
    });
    const frame = applyHudDelta(base, hosted || "providers" in reply ? hostedHud(reply) : reply);
    previous = frame;
    return {
      activeStreams: count(frame.streams),
      ramHeadroomPct: typeof frame.ram === "number" ? frame.ram : null, ramVerified: frame.ram !== null,
      diskHeadroomGb: typeof frame.disk === "number" ? frame.disk : null, diskVerified: frame.disk !== null,
      nextApprovalAlert: frame.pending === true ? "Pending" : null, approvalsVerified: frame.pending !== null,
      providers: hudProviders.map(provider => {
        const value = frame[provider];
        return { provider, usedPct: typeof value === "number" ? value : null,
          verified: value !== null, statusLabel: value !== null ? "Verified" : "Unknown" };
      }),
    };
  };
}

export const loadHud = createHudLoader();
