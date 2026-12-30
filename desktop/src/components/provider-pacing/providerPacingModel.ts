import { PACING_MODE_CATALOG, type PacingMode } from "../../generated/pacing-modes";

export const MAX_PARALLEL_STREAMS = 64;
/** Same threshold as RESERVE_5H_WARN_PCT in toggles/providers.rs and the web dashboard. */
export const RESERVE_5H_WARN_PCT = 50;

export const providerNames = {
  claude: "Claude",
  codex: "Codex",
  gemini: "Gemini",
  bonsai: "Bonsai",
  ollama: "Ollama",
} as const;

export type ProviderId = keyof typeof providerNames;
export const providerIds = Object.keys(providerNames) as ProviderId[];

export const paceModes = Object.fromEntries(
  PACING_MODE_CATALOG.map((mode) => [mode.wire, mode.label]),
) as Record<PacingMode, string>;

export interface ProviderPacing {
  mode: PacingMode;
  reserve5hPct: number;
  hardCapPct: number;
  maxParallelStreams: number | null;
}

export type ProviderPacingConfig = Record<ProviderId, ProviderPacing> & Record<string, ProviderPacing>;

export function isBuiltInProviderId(id: string): id is ProviderId {
  return Object.prototype.hasOwnProperty.call(providerNames, id);
}

export function providerDisplayName(id: string): string {
  return isBuiltInProviderId(id) ? providerNames[id] : id;
}

export function createDefaultProviderPacingEntry(): ProviderPacing {
  return {
    mode: "auto",
    reserve5hPct: 80,
    hardCapPct: 95,
    maxParallelStreams: null,
  };
}

export function createDefaultProviderPacing(): ProviderPacingConfig {
  return {
    claude: createDefaultProviderPacingEntry(),
    codex: createDefaultProviderPacingEntry(),
    gemini: createDefaultProviderPacingEntry(),
    bonsai: createDefaultProviderPacingEntry(),
    ollama: createDefaultProviderPacingEntry(),
  };
}

export function pacingProviderIds(...configs: Array<ProviderPacingConfig | undefined>): string[] {
  const seen = new Set<string>(providerIds);
  const out: string[] = [...providerIds];
  for (const config of configs) {
    if (!config) continue;
    for (const id of Object.keys(config)) {
      if (id && !seen.has(id)) {
        seen.add(id);
        out.push(id);
      }
    }
  }
  return out;
}

/** Returns an inline warning when keeping more than 50% of the 5h window free. */
export function reserve5hWarning(reserve5hPct: number): string | null {
  if (!Number.isFinite(reserve5hPct) || reserve5hPct <= RESERVE_5H_WARN_PCT || reserve5hPct > 100) {
    return null;
  }
  const stopAt = Number((100 - reserve5hPct).toFixed(4));
  return `Keeps ${reserve5hPct}% of the 5h window free. Workers stop at ${stopAt}% used.`;
}

export function validateProviderPacing(pacing: ProviderPacing, saved?: ProviderPacing): string[] {
  const { mode, reserve5hPct, hardCapPct, maxParallelStreams } = pacing;
  const errors: string[] = [];
  if (!Object.hasOwnProperty.call(paceModes, mode)) errors.push("Select a pace mode.");
  // The daemon accepts a wider range than the editor. Only validate limits
  // that this patch will write, so a saved alias limit cannot block a hold.
  if (reserve5hPct !== saved?.reserve5hPct && !(reserve5hPct >= 0 && reserve5hPct <= 100)) {
    errors.push("5h reserve must be between 0% and 100%.");
  }
  if (hardCapPct !== saved?.hardCapPct && !(hardCapPct >= 50 && hardCapPct <= 100)) {
    errors.push("Hard cap must be between 50% and 100%.");
  } else if ((hardCapPct !== saved?.hardCapPct || reserve5hPct !== saved?.reserve5hPct) && hardCapPct < reserve5hPct) {
    errors.push("Hard cap must be at least the 5h reserve.");
  }
  const streamsChanged = !saved || !Object.is(maxParallelStreams, saved.maxParallelStreams);
  if (streamsChanged && maxParallelStreams !== null &&
      (!Number.isSafeInteger(maxParallelStreams) || maxParallelStreams < 1 || maxParallelStreams > MAX_PARALLEL_STREAMS)) {
    errors.push(`Max parallel streams must be a whole number from 1 to ${MAX_PARALLEL_STREAMS} or unlimited.`);
  }
  return errors;
}

export function isProviderPacingDirty(saved: ProviderPacingConfig, draft: ProviderPacingConfig): boolean {
  return pacingProviderIds(saved, draft).some((id) => {
    const before = saved[id];
    const after = draft[id];
    if (!before || !after) return before !== after;
    return before.mode !== after.mode ||
      !Object.is(before.reserve5hPct, after.reserve5hPct) ||
      !Object.is(before.hardCapPct, after.hardCapPct) ||
      !Object.is(before.maxParallelStreams, after.maxParallelStreams);
  });
}

export type InstallPlatform = "windows" | "unix";

const commands: Record<ProviderId, Record<InstallPlatform, string>> = {
  claude: { windows: "npm.cmd install -g @anthropic-ai/claude-code", unix: "npm install -g @anthropic-ai/claude-code" },
  codex: { windows: "npm.cmd install -g @openai/codex", unix: "npm install -g @openai/codex" },
  gemini: { windows: "npm.cmd install -g @google/gemini-cli", unix: "npm install -g @google/gemini-cli" },
  bonsai: { windows: "python bonsai_mcp_server.py", unix: "python3 bonsai_mcp_server.py" },
  ollama: { windows: "winget install --id Ollama.Ollama --exact", unix: "brew install ollama" },
};

export function buildProviderInstallScript(providerId: ProviderId, platform: InstallPlatform) {
  const command = commands[providerId][platform];
  const windows = platform === "windows";
  const extension = windows ? ".ps1" : ".sh";
  const filename = `${providerId}-setup${extension}`;
  const description = providerId === "bonsai"
    ? "# Launch the existing Bonsai MCP server from its harness directory."
    : `# Install the ${providerNames[providerId]} CLI.`;
  const lines = windows
    ? [
      description,
      `# After review, run from the download folder: powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\\${filename}`,
      "$ErrorActionPreference = 'Stop'",
      command,
      "exit $LASTEXITCODE",
    ]
    : ["#!/bin/sh", description, `exec ${command}`];
  return { command, extension, filename, lines };
}
