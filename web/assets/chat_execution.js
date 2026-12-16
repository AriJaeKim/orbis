// Execution details belong to one assistant message, never the account meter.
(function (root) {
  "use strict";
  const count = n => Number.isSafeInteger(n) && n >= 0 ? n : undefined;
  function usageLabel(usage, provider) {
    if (!usage || typeof usage !== "object") return "";
    const u = usage;
    let input = count(u.input_tokens);
    const output = count(u.output_tokens);
    const cached = count(u.cached_input_tokens ?? u.cached_tokens ?? u.cache_read_input_tokens ?? u.cache_read_tokens);
    // Claude reports uncached input separately. Codex input already includes cache reads.
    if (provider === "claude" || "cache_read_input_tokens" in u || "cache_creation_input_tokens" in u) {
      // A partial breakdown cannot establish total input or the cache percentage.
      input = count(input + count(u.cache_read_input_tokens) + count(u.cache_creation_input_tokens));
    }
    const total = count(u.total_tokens) ?? count(input + output);
    const parts = [];
    if (input != null) parts.push(input + " input");
    if (input && cached != null && cached <= input) parts.push(+(100 * cached / input).toFixed(1) + "% cached");
    if (output != null) parts.push(output + " output");
    if (total != null) parts.push(total + " total tokens");
    if (Number.isFinite(u.cost_usd) && u.cost_usd >= 0) parts.push("$" + u.cost_usd);
    if (Number.isFinite(u.attributable_quota_pct) && u.attributable_quota_pct >= 0)
      parts.push(u.attributable_quota_pct + "% prompt quota");
    return parts.join(" · ");
  }
  function label(message) {
    const m = message?.metadata || {};
    return [m.provider || message?.provider, m.model || message?.model,
      m.effort || message?.effort || message?.reasoning_effort, usageLabel(m.usage || message?.usage, m.provider || message?.provider)]
      .filter(Boolean).join(" · ");
  }
  root.fwChatExecution = { label, usageLabel };
})(globalThis);
