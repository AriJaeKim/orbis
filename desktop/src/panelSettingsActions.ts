import {
  loadConnectorsConfig, looksLikeRawSecret, MAX_CONNECTORS, saveConnectorsConfig, type ConnectorConfig,
} from "./components/connectors/connectorsModel";
import {
  BUILTIN_HOOK_IDS, clampTimeout, cloneRules, createDefaultRules, isDirty, MAX_ITEMS_PER_LIST, MAX_PATTERN_CHARS,
  PRETOOL_ACTIONS, type BuiltinHookId, type PreToolAction, type PreToolRule,
} from "./components/pretool-settings/preToolSettingsModel";
import { asObject, s4Json, type Json } from "./panelS4Feeds";

/// Host load and save for the Connectors and Pre-tool rules panels. A save reports success only when the daemon
/// echoes exactly what was sent; a missing route, a refused body or a different echo leaves the change unsaved.

type Read = typeof s4Json;
export interface SaveResult { ok: boolean; message: string }

/// Daemon settings routes. A missing route or a refused body fails closed.
export const SETTINGS_ROUTES = {
  connectors: "/v1/connectors",
  pretoolRules: "/v1/hooks/pretool-rules",
} as const;

/// JSON with object keys sorted, so an echo compares equal whatever key order the daemon writes.
function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (typeof value === "object" && value !== null) {
    const entries = Object.entries(value).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return `{${entries.map(([k, v]) => `${JSON.stringify(k)}:${canonical(v)}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

// ---- Connectors: secret-free connector metadata ----

/// `GET /v1/connectors` -> `{schema_version, connectors: PersistedConnectorEntry[]}`. Every entry goes through the
/// same sanitizer as local storage, so a daemon reply can never enable a connector without an env var name.
/// The reply is refused, never trimmed, when it holds more than `MAX_CONNECTORS` entries, a duplicate id, or an
/// entry the sanitizer drops: a later Apply would otherwise delete those connectors from the daemon.
export async function loadDaemonConnectors(read: Read = s4Json): Promise<ConnectorConfig[]> {
  const entries = asObject(await read("GET", SETTINGS_ROUTES.connectors), "connectors").connectors;
  if (!Array.isArray(entries) || entries.length > MAX_CONNECTORS) throw new Error("Invalid connectors");
  const ids = entries.map((entry) => asObject(entry, "connector").id);
  if (ids.some((id) => typeof id !== "string") || new Set(ids).size !== ids.length) throw new Error("Invalid connectors");
  const raw = JSON.stringify({ schemaVersion: 1, connectors: entries });
  const loaded = loadConnectorsConfig({ getItem: () => raw, setItem: () => undefined });
  const loadedIds = new Set(loaded.map((connector) => connector.id));
  if (loaded.length > MAX_CONNECTORS || ids.some((id) => !loadedIds.has(id as string))) throw new Error("Invalid connectors");
  return loaded;
}

/// `PUT /v1/connectors` with `{connectors}`, the sanitized secret-free entries. The reply must echo them.
/// More than `MAX_CONNECTORS` entries, or an entry the sanitizer would drop, is refused before anything is sent.
export async function saveDaemonConnectors(connectors: readonly ConnectorConfig[], read: Read = s4Json): Promise<SaveResult> {
  if (connectors.length > MAX_CONNECTORS) {
    return {
      ok: false,
      message: `The daemon keeps at most ${MAX_CONNECTORS} connectors. Remove ${connectors.length - MAX_CONNECTORS} before applying. Nothing was sent.`,
    };
  }
  const sent = saveConnectorsConfig(connectors, null).connectors;
  if (sent.length !== connectors.length) return { ok: false, message: "A connector has an unknown provider. Nothing was sent." };
  if (looksLikeRawSecret(JSON.stringify(sent))) return { ok: false, message: "A connector field looks like a secret. Nothing was sent." };
  try {
    const reply = asObject(await read("PUT", SETTINGS_ROUTES.connectors, { connectors: sent } as unknown as Json), "connectors save");
    return reply.ok === true && canonical(reply.connectors) === canonical(sent)
      ? { ok: true, message: "Saved to the daemon." }
      : { ok: false, message: "The daemon did not confirm the connector changes. They are not saved." };
  } catch {
    return { ok: false, message: "The daemon could not save connectors. Changes are not saved." };
  }
}

// ---- Pre-tool rules ----

const RULE_KEYS = [
  "id", "builtin", "label", "description", "enabled", "action", "failClosed", "timeoutMs", "matchTools", "patterns",
  "protectedPaths",
] as const;
const RULE_ID = /^[a-z0-9][a-z0-9-]{0,63}$/;
export const MAX_PRETOOL_RULES = 64;
const BUILTIN_IDS: ReadonlySet<string> = new Set<BuiltinHookId>(BUILTIN_HOOK_IDS);

// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/;
const text = (value: unknown, max: number): value is string =>
  typeof value === "string" && [...value].length <= max && !CONTROL.test(value);
const stringList = (value: unknown) => Array.isArray(value) && value.length <= MAX_ITEMS_PER_LIST &&
  value.every((item) => text(item, MAX_PATTERN_CHARS) && item.trim() !== "");

function preToolRule(value: unknown): PreToolRule {
  const r = asObject(value, "pre-tool rule");
  const valid = Object.keys(r).length === RULE_KEYS.length && RULE_KEYS.every((key) => key in r) &&
    typeof r.id === "string" && RULE_ID.test(r.id) && typeof r.builtin === "boolean" &&
    (!r.builtin || BUILTIN_IDS.has(r.id)) && text(r.label, 120) && r.label.trim() !== "" &&
    text(r.description, 400) && typeof r.enabled === "boolean" &&
    PRETOOL_ACTIONS.includes(r.action as PreToolAction) && typeof r.failClosed === "boolean" &&
    typeof r.timeoutMs === "number" && clampTimeout(r.timeoutMs) === r.timeoutMs &&
    stringList(r.matchTools) && stringList(r.patterns) && stringList(r.protectedPaths);
  if (!valid) throw new Error("Invalid pre-tool rule");
  return cloneRules([r as unknown as PreToolRule])[0];
}

function preToolRules(value: unknown): PreToolRule[] {
  if (!Array.isArray(value) || value.length > MAX_PRETOOL_RULES) throw new Error("Invalid pre-tool rules");
  const rules = value.map(preToolRule);
  if (new Set(rules.map((r) => r.id)).size !== rules.length) throw new Error("Invalid pre-tool rules");
  return rules;
}

/// `GET /v1/hooks/pretool-rules` -> `{schema_version, rules: PreToolRule[]}`. An empty list means the daemon has
/// no saved rules yet, so the panel starts from the built-in defaults.
export async function loadPreToolRules(read: Read = s4Json): Promise<PreToolRule[]> {
  const rules = preToolRules(asObject(await read("GET", SETTINGS_ROUTES.pretoolRules), "pre-tool rules").rules);
  return rules.length ? rules : createDefaultRules();
}

/// Apply handler for a settings panel whose daemon load failed or has not finished. It never sends anything, so
/// local defaults shown in place of the daemon's settings can never overwrite them.
export function refuseUnloadedSave(source: string): () => Promise<SaveResult> {
  return () => Promise.resolve({
    ok: false,
    message: `${source} did not load from the daemon. Nothing was sent. Reload them before applying changes.`,
  });
}

/// `PUT /v1/hooks/pretool-rules` with `{rules}`. The reply must echo the same rules.
export async function savePreToolRules(rules: readonly PreToolRule[], read: Read = s4Json): Promise<SaveResult> {
  let sent: PreToolRule[];
  try {
    sent = preToolRules(cloneRules(rules));
  } catch {
    return { ok: false, message: "A rule is outside the saved limits (name up to 120 characters, 50 items per list). Nothing was sent." };
  }
  try {
    const reply = asObject(await read("PUT", SETTINGS_ROUTES.pretoolRules, { rules: sent } as unknown as Json), "pre-tool rules save");
    return reply.ok === true && !isDirty(preToolRules(reply.rules), sent)
      ? { ok: true, message: "Saved to the daemon." }
      : { ok: false, message: "The daemon did not confirm the rule changes. They are not saved." };
  } catch {
    return { ok: false, message: "The daemon could not save the rules. Changes are not saved." };
  }
}
