/* Settings → Prompt Budget: sizes of the prompt parts the daemon adds to a turn
 * (GET /v1/prompt/budget). Sizes only; the daemon never returns the text. */
(function (host) {
  "use strict";
  const PARTS = [["stable", "Core instructions"], ["context", "Project context"], ["volatile", "Carried preferences"]];

  function amount(bytes, chars) {
    return Number.isFinite(bytes) && Number.isFinite(chars)
      ? bytes.toLocaleString() + " bytes · " + chars.toLocaleString() + " characters" : "unknown";
  }

  function budgetRows(data) {
    const rows = PARTS.map(([key, label]) => {
      const part = data?.sections?.[key];
      if (part?.status === "not_applicable") return [label, "not applicable"];
      return [label, part?.status === "measured" ? amount(part.bytes, part.chars) : "unknown"];
    });
    rows.push(["Total", amount(data?.total_bytes, data?.total_chars)]);
    return rows;
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { budgetRows };
    return;
  }
  const { mount, el, request } = host.FWOperatorPanel;
  mount("promptBudgetPanel", async (content) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const scope = el("p", "", "setting-desc"), rows = el("dl");
    content.append(scope, rows);
    return async () => {
      const id = host.__fwActiveChatThreadId;
      const thread = typeof id === "string" && /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/.test(id) && id !== "subs-console" ? id : null;
      const data = await request(V1_ROUTES.getPromptBudget + (thread ? "?thread_id=" + encodeURIComponent(thread) : ""));
      scope.textContent = (thread ? "Active thread" : "No active thread") +
        ". Excludes your own instructions, history and the prompt.";
      rows.replaceChildren(...budgetRows(data).flatMap(([label, value]) => [el("dt", label), el("dd", value)]));
    };
  });
})(typeof window === "object" ? window : globalThis);
