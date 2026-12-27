export function redactLogStream(logs?: string | readonly string[]): string {
  if (!logs) return "";
  const raw = typeof logs === "string" ? logs : logs.join("\n");
  if (!raw) return "";
  return raw
    .replace(/-----BEGIN(?:\s+[A-Z0-9]+)*\s+PRIVATE\s+KEY(?:\s+BLOCK)?-----[\s\S]*?(?:-----END(?:\s+[A-Z0-9]+)*\s+PRIVATE\s+KEY(?:\s+BLOCK)?-----|$)/gi, "[REDACTED]")
    .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]+/gi, "$1[REDACTED]")
    .replace(/(Authorization\s*[:=]\s*["']?Basic\s+)[A-Za-z0-9+/=-]+/gi, "$1[REDACTED]")
    .replace(
      /\b(Basic\s+)(?=[A-Za-z0-9+/]*(?:[a-z][A-Z]|[A-Z]{2,}[a-z]|[0-9+/=]))[A-Za-z0-9+/]{4,}={0,2}\b/g,
      "$1[REDACTED]",
    )
    .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)([^\s/@:]+:[^\s/@]+@)/g, "$1[REDACTED]@")
    .replace(
      /(\b[A-Za-z0-9_-]*(?:api[_-]?key|token|secret|password)["']?\s*[:=]\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s&;,)"'}\]]+)/gi,
      "$1[REDACTED]",
    )
    .replace(/\beyJ[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,}\b/g, "[REDACTED]")
    .replace(
      /\b(sk-[\w-]{8,}|gh[pours]_[A-Za-z0-9]{8,}|github_pat_\w{8,}|xox[baprs]-[A-Za-z0-9-]{8,}|AIza[\w-]{16,}|(?:AKIA|ASIA)[0-9A-Z]{12,}|dp\.[a-z0-9_-]+\.[\w.-]{8,})\b/g,
      "[REDACTED]",
    );
}
