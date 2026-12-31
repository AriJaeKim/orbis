import { isObj, text } from "./daemonValues";

export type DaemonNextAction = "wait" | "configure" | "verify_outcome" | "check_status";

export type DaemonErrorCode =
  | "unconfigured"
  | "invalid_input"
  | "absent"
  | "http_disabled"
  | "invalid_endpoint"
  | "unreachable"
  | "unauthorized"
  | "http_error"
  | "response_too_large"
  | "malformed_response"
  | "schema_mismatch";

export interface DaemonClientError {
  code: DaemonErrorCode | string;
  daemon_code?: string;
  http_status?: number;
  next_action: DaemonNextAction;
  message: string;
}

export interface DaemonErrorTriage {
  classification: "busy" | "missing_credentials" | "forbidden" | "timeout" | "unavailable" | "unknown";
  code: DaemonErrorCode | null;
  daemonCode: string | null;
  nextAction: DaemonNextAction;
  guidance: string;
}

type PromptErrorCategory = Exclude<DaemonErrorTriage["classification"], "unknown">;

const PROMPT_ERROR_GUIDANCE: Record<PromptErrorCategory, Pick<DaemonErrorTriage, "nextAction" | "guidance">> = {
  busy: { nextAction: "wait", guidance: "The daemon or model provider is busy. Wait a moment, then try again." },
  missing_credentials: { nextAction: "configure", guidance: "A provider token or API key is missing. Add the credential in Settings, then try again." },
  forbidden: { nextAction: "configure", guidance: "This model or request is above the configured permission ceiling. Choose an allowed model or adjust the permission setting." },
  timeout: { nextAction: "verify_outcome", guidance: "The prompt timed out. Check the thread or daemon status before retrying to avoid duplicates." },
  unavailable: { nextAction: "verify_outcome", guidance: "The model provider was unavailable. Check the thread or daemon status before retrying to avoid duplicates." },
};

function errorStatus(value: unknown, depth = 0): number | null {
  if (!isObj(value) || depth > 2) return null;
  for (const key of ["status", "status_code", "http_status"]) {
    const status = value[key];
    if (typeof status === "number" && Number.isInteger(status)) return status;
    if (typeof status === "string" && /^\d{3}$/.test(status)) return Number(status);
  }
  return errorStatus(value.response, depth + 1) ?? errorStatus(value.error, depth + 1);
}

function errorText(value: unknown): string {
  if (typeof value === "string") return value;
  if (isObj(value)) {
    const pieces = [value.message, value.detail, value.body, value.responseText, value.name]
      .filter((item): item is string => typeof item === "string");
    return pieces.join(" ");
  }
  return "";
}

const HTTP_STATUS = {
  unauthorized: 401,
  forbidden: 403,
  requestTimeout: 408,
  conflict: 409,
  tooManyRequests: 429,
  badGateway: 502,
  gatewayTimeout: 504,
} as const;

function legacyPromptErrorCategory(err: unknown): PromptErrorCategory | null {
  switch (errorStatus(err)) {
    case HTTP_STATUS.conflict:
    case HTTP_STATUS.tooManyRequests:
      return "busy";
    case HTTP_STATUS.unauthorized:
      return "missing_credentials";
    case HTTP_STATUS.forbidden:
      return "forbidden";
    case HTTP_STATUS.requestTimeout:
    case HTTP_STATUS.gatewayTimeout:
      return "timeout";
    case HTTP_STATUS.badGateway:
      return "unavailable";
  }
  const textValue = errorText(err).toLowerCase();
  const name = isObj(err) && typeof err.name === "string" ? err.name : "";
  if (/\bbusy\b|rate.?limit|too many requests/.test(textValue)) return "busy";
  if (/missing (?:provider )?(?:token|credential|api key)|no (?:provider )?(?:token|credential|api key)/.test(textValue)) return "missing_credentials";
  if (/forbidden|permission ceiling|not permitted/.test(textValue)) return "forbidden";
  if (name === "AbortError" || /timeout|timed out|aborted/.test(textValue)) return "timeout";
  return null;
}

const DAEMON_ERROR_CODES = new Set<DaemonErrorCode>([
  "unconfigured",
  "invalid_input",
  "absent",
  "http_disabled",
  "invalid_endpoint",
  "unreachable",
  "unauthorized",
  "http_error",
  "response_too_large",
  "malformed_response",
  "schema_mismatch",
]);

const DAEMON_NEXT_ACTIONS = new Set<DaemonNextAction>([
  "wait",
  "configure",
  "verify_outcome",
  "check_status",
]);

const DAEMON_CODE_TRIAGE: Record<string, Pick<DaemonErrorTriage, "nextAction" | "guidance"> & {
  classification?: PromptErrorCategory;
}> = {
  harness_busy: {
    classification: "busy",
    nextAction: "wait",
    guidance: "The daemon harness is busy right now. Wait a moment before trying again.",
  },
  rate_limited: {
    classification: "busy",
    nextAction: "wait",
    guidance: "The daemon harness is rate-limited right now. Wait a moment before trying again.",
  },
  too_many_requests: {
    classification: "busy",
    nextAction: "wait",
    guidance: "Too many requests were sent to the daemon. Wait a moment before trying again.",
  },
  missing_credential: {
    classification: "missing_credentials",
    nextAction: "configure",
    guidance: "The selected model's provider credential is missing. Configure it in Settings before trying again.",
  },
  harness_secret_missing: {
    classification: "missing_credentials",
    nextAction: "configure",
    guidance: "The selected model's provider credential is missing. Configure it in Settings before trying again.",
  },
  forbidden_model: {
    classification: "forbidden",
    nextAction: "configure",
    guidance: "The selected model is not allowed by your Fleet Watch policy. Choose another model in Settings.",
  },
  harness_disabled: {
    nextAction: "configure",
    guidance: "The daemon harness is disabled. Enable it in Settings before sending prompts.",
  },
  unsupported_transport: {
    nextAction: "configure",
    guidance: "The selected provider transport is not supported. Check your provider configuration.",
  },
  unauthorized: {
    nextAction: "configure",
    guidance: "The Fleet Watch daemon refused this window's credential.",
  },
  invalid_request: {
    nextAction: "configure",
    guidance: "The prompt request was rejected as invalid. Check your target and model settings.",
  },
  upstream_timeout: {
    classification: "timeout",
    nextAction: "verify_outcome",
    guidance: "The prompt timed out waiting for the model. Check the thread or daemon status before sending again to avoid duplicates.",
  },
  upstream_unavailable: {
    classification: "unavailable",
    nextAction: "verify_outcome",
    guidance: "The model provider was unavailable after dispatch. Check the thread or daemon status before sending again to avoid duplicates.",
  },
  upstream_invalid_response: {
    nextAction: "verify_outcome",
    guidance: "The model provider returned an unreadable reply. Check the thread or daemon status before sending again to avoid duplicates.",
  },
  upstream_response_too_large: {
    nextAction: "verify_outcome",
    guidance: "The model provider reply exceeded the size limit. Check the thread or daemon status before sending again to avoid duplicates.",
  },
  upstream_http_error: {
    nextAction: "verify_outcome",
    guidance: "The model provider returned an error after dispatch. Check the thread or daemon status before sending again to avoid duplicates.",
  },
};

const ERROR_CODE_TRIAGE: Record<DaemonErrorCode, { nextAction: DaemonNextAction; guidance: string }> = {
  unconfigured: {
    nextAction: "configure",
    guidance: "Fleet Watch is not installed where this window looks.",
  },
  invalid_input: {
    nextAction: "configure",
    guidance: "The request was not valid and was not sent.",
  },
  absent: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon is not running.",
  },
  http_disabled: {
    nextAction: "configure",
    guidance: "The Fleet Watch daemon's HTTP API is switched off.",
  },
  invalid_endpoint: {
    nextAction: "configure",
    guidance: "The Fleet Watch daemon's endpoint record is not usable.",
  },
  unreachable: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon did not answer in time.",
  },
  unauthorized: {
    nextAction: "configure",
    guidance: "The Fleet Watch daemon refused this window's credential.",
  },
  http_error: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon reported an error. Check daemon status before trying again.",
  },
  response_too_large: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon returned more data than expected.",
  },
  malformed_response: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon returned unreadable data.",
  },
  schema_mismatch: {
    nextAction: "configure",
    guidance: "This window does not match the running Fleet Watch daemon.",
  },
};

const NEXT_ACTION_GUIDANCE: Record<DaemonNextAction, string> = {
  wait: "The daemon harness is busy right now. Wait a moment before trying again.",
  configure: "Check your provider, model, or daemon settings before trying again.",
  verify_outcome: "The prompt was sent, but the outcome is uncertain. Check the thread or daemon status before sending again to avoid duplicates.",
  check_status: "Check the Fleet Watch daemon status before trying again.",
};

export function triageDaemonError(err: unknown, fallback: string): DaemonErrorTriage {
  const input = isObj(err) ? err : {};
  const classification = "unknown";

  const rawCode = text(input.code);
  const code = rawCode !== null && DAEMON_ERROR_CODES.has(rawCode as DaemonErrorCode)
    ? (rawCode as DaemonErrorCode)
    : null;

  const rawDaemonCode = text(input.daemon_code);
  const daemonTriage = rawDaemonCode !== null && Object.prototype.hasOwnProperty.call(DAEMON_CODE_TRIAGE, rawDaemonCode)
    ? DAEMON_CODE_TRIAGE[rawDaemonCode]
    : null;
  if (daemonTriage !== null) {
    return { ...daemonTriage, classification: daemonTriage.classification ?? "unknown", code, daemonCode: rawDaemonCode };
  }

  const rawNextAction = text(input.next_action);
  const explicitNextAction = rawNextAction !== null && DAEMON_NEXT_ACTIONS.has(rawNextAction as DaemonNextAction)
    ? (rawNextAction as DaemonNextAction)
    : null;

  if (explicitNextAction !== null) {
    const guidance = explicitNextAction === "verify_outcome"
      ? NEXT_ACTION_GUIDANCE.verify_outcome
      : code !== null && ERROR_CODE_TRIAGE[code].nextAction === explicitNextAction
        ? ERROR_CODE_TRIAGE[code].guidance
        : NEXT_ACTION_GUIDANCE[explicitNextAction];
    return { classification, code, daemonCode: null, nextAction: explicitNextAction, guidance };
  }

  if (code !== null) {
    const fallbackTriage = ERROR_CODE_TRIAGE[code];
    return { classification, code, daemonCode: null, ...fallbackTriage };
  }

  const legacyCategory = legacyPromptErrorCategory(err);
  if (legacyCategory !== null) {
    return { classification: legacyCategory, code: null, daemonCode: null, ...PROMPT_ERROR_GUIDANCE[legacyCategory] };
  }
  return { classification, code: null, daemonCode: null, nextAction: "check_status", guidance: fallback };
}
