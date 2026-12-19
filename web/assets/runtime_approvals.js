(function () {
"use strict";

async function request(url, body) {
  const init = { cache: "no-store", signal: AbortSignal.timeout(20000) };
  if (body) {
    init.method = "POST";
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(body);
  }
  const response = await fetch(url, init);
  if (!response.ok) throw new Error("Request failed");
  const data = await response.json();
  if (data.ok !== true) throw new Error("Unexpected response");
  return data;
}

function append(parent, tag, text, className = "") {
  const node = document.createElement(tag);
  node.textContent = text;
  node.className = className;
  parent.appendChild(node);
  return node;
}

function renderRow(list, item, submit) {
  const row = append(list, "article", "");
  row.style.cssText = "padding:12px 0;border-top:1px solid var(--line)";
  append(row, "div", [item.kind, item.risk, item.category, item.requested_by].join(" · "), "setting-desc");
  append(row, "strong", item.title);
  append(row, "div", item.summary).style.whiteSpace = "pre-wrap";
  for (const key of ["thread_id", "prompt_id", "run_id", "action_sha256", "expires_at"]) {
    if (item[key]) append(row, "div", key + " = " + item[key], "mono");
  }
  let answer;
  if (item.kind === "clarification" || item.kind === "plan_decision") {
    const label = append(row, "label", "Response");
    answer = append(label, "textarea", "", "settings-input");
    answer.maxLength = 2000;
  }
  const actions = append(row, "div", "");
  actions.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;margin-top:8px";
  for (const name of ["Approve", "Reject", "Cancel"]) {
    const button = append(actions, "button", name, "keycap-btn");
    button.type = "button";
    button.addEventListener("click", () => submit(item, name, answer?.value.trim()));
  }
}

function bindInbox(panel, refresh, status, list) {
  let busy = false;
  function lock(value) {
    busy = value;
    refresh.disabled = value;
    for (const control of list.querySelectorAll("button, textarea")) control.disabled = value;
  }

  async function update(item, action, answer) {
    if (busy) return;
    lock(true);
    status.textContent = item ? "Submitting…" : "Loading…";
    let message = "";
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      if (item) {
        const id = encodeURIComponent(item.id);
        try {
          if (action === "Cancel") {
            await request(V1_ROUTES.postRuntimeRequestsIdCancel.replace("{id}", id),
              { reason: "Cancelled by operator in web inbox" });
          } else {
            await request(V1_ROUTES.postApprovalsIdDecide.replace("{id}", id), {
              decision: action.toLowerCase(), revision: item.revision,
              actor: "web-operator", attemptId: crypto.randomUUID(),
              action_sha256: item.action_sha256, response: answer || undefined
            });
          }
          message = "Request updated. ";
        } catch {
          message = "Action unconfirmed. Check the current request before retrying. ";
        }
      }
      const data = await request(V1_ROUTES.getRuntimeRequests);
      const pending = data.requests.filter(entry => entry.state === "waiting_for_input");
      list.replaceChildren();
      for (const entry of pending) renderRow(list, entry, update);
      status.textContent = message + (pending.length ? pending.length + " pending" : "No pending requests.");
    } catch {
      list.replaceChildren();
      status.textContent = message + "Inbox unavailable. Refresh to retry.";
    } finally {
      lock(false);
    }
  }
  refresh.addEventListener("click", () => update());
  panel.addEventListener("toggle", () => { if (panel.open) update(); });
  if (panel.open) update();
}

const panel = globalThis.document?.getElementById("fwApprovalInbox");
if (panel) bindInbox(panel, document.getElementById("fwApprovalRefresh"),
  document.getElementById("fwApprovalStatus"), document.getElementById("fwApprovalRequests"));
if (typeof module !== "undefined") module.exports = { bindInbox };
})();
