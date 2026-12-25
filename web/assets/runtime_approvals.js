(function () {
"use strict";

// Matches MAX_APPROVAL_DECIDE_BODY_BYTES in the daemon.
const MAX_DECISION_BYTES = 4096;

async function request(url, body) {
  const init = { cache: "no-store", signal: AbortSignal.timeout(20000) };
  if (body) {
    init.method = "POST";
    init.headers = { "Content-Type": "application/json" };
    init.body = body;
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

function responseKey(item) {
  return JSON.stringify([item.id, item.revision, item.kind, item.action_sha256,
    item.thread_id, item.prompt_id, item.run_id]);
}

function renderRow(list, item, submit, draft) {
  const row = document.createElement("article");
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
    answer.value = draft ?? "";
  }
  const actions = append(row, "div", "");
  actions.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;margin-top:8px";
  for (const name of ["Approve", "Reject", "Cancel"]) {
    const button = append(actions, "button", name, "keycap-btn");
    button.type = "button";
    button.addEventListener("click", () => {
      if (!button.disabled && list.contains(row)) return submit(item, name, answer?.value.trim());
    });
  }
  return { row, answer };
}

const refKey = item => JSON.stringify([item.id, item.revision]);

function bindInbox(panel, refresh, status, list, count) {
  // Newest references from the event stream, and the ones the last read covered.
  let latest = null, covered = null;
  let shown = new Set();
  let busy = false;
  let current = false;
  let answers = new Map();
  // One attempt ID per distinct decision, kept until the daemon confirms it, so
  // retrying an unconfirmed send is recognized as the same attempt.
  const attempts = new Map();
  function lock(value) {
    busy = value;
    refresh.disabled = value;
    for (const button of list.querySelectorAll("button")) button.disabled = value || !current;
    for (const field of list.querySelectorAll("textarea")) field.disabled = value;
  }

  function showCount(total, truncated) {
    if (!count) return;
    count.textContent = total + (truncated ? "+" : "");
    count.hidden = !total;
  }

  // Reload the open panel when the stream reports other requests than it shows.
  // Never take the list away from someone who is typing or about to press a button.
  function reconcile() {
    if (busy || !panel.open || !latest || latest === covered) return;
    const same = current && latest.items.every(entry => shown.has(refKey(entry)))
      && (latest.truncated
        ? shown.size > latest.items.length
          && Boolean(covered?.truncated)
          && covered.items.length === latest.items.length
          && covered.items.every((entry, i) => refKey(entry) === refKey(latest.items[i]))
        : latest.items.length === shown.size);
    if (same) covered = latest;
    else if (list.contains(document.activeElement)) status.textContent = "Requests changed. Refresh to view.";
    else return update();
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
              JSON.stringify({ reason: "Cancelled by operator in web inbox" }));
          } else {
            const attempt = JSON.stringify([item.id, item.revision, item.action_sha256, action, answer]);
            if (!attempts.has(attempt)) attempts.set(attempt, crypto.randomUUID());
            const body = JSON.stringify({
              decision: action.toLowerCase(), revision: item.revision,
              actor: "web-operator", attemptId: attempts.get(attempt),
              action_sha256: item.action_sha256, response: answer || undefined
            });
            const bytes = new TextEncoder().encode(body).byteLength;
            if (bytes > MAX_DECISION_BYTES) {
              status.textContent = "Decision is " + bytes + " bytes. Shorten the response to fit the "
                + MAX_DECISION_BYTES + "-byte limit. Nothing was sent.";
              return;
            }
            await request(V1_ROUTES.postApprovalsIdDecide.replace("{id}", id), body);
            attempts.delete(attempt);
          }
          message = "Request updated. ";
        } catch {
          message = "Action unconfirmed. Check the current request before retrying. ";
        }
      }
      covered = latest;
      const data = await request(V1_ROUTES.getRuntimeRequests);
      const pending = data.requests.filter(entry => entry.state === "waiting_for_input");
      // Keep only the current pending requests' fields. A refresh can reorder or replace them.
      const next = new Map();
      const rows = pending.map(entry => {
        const key = responseKey(entry);
        const { row, answer } = renderRow(list, entry, update, answers.get(key)?.value);
        if (answer) next.set(key, answer);
        return row;
      });
      list.replaceChildren(...rows);
      answers = next;
      shown = new Set(pending.map(refKey));
      showCount(pending.length, false);
      current = true;
      status.textContent = message + (pending.length ? pending.length + " pending" : "No pending requests.");
    } catch {
      // Keep drafts editable, but require a fresh list before any further action.
      current = false;
      status.textContent = message + "Inbox unavailable. Refresh to retry.";
    } finally {
      lock(false);
    }
    return reconcile();
  }
  refresh.addEventListener("click", () => update());
  panel.addEventListener("toggle", () => { if (panel.open) update(); });
  if (panel.open) update();
  return {
    // An unreadable inbox says nothing about the requests, so the last list stays.
    sync(approvals) {
      if (approvals.status !== "ok") return;
      latest = approvals;
      showCount(approvals.items.length, approvals.truncated);
      return reconcile();
    }
  };
}

// Applies one open_requests event. It carries references only, so each surface
// reads the details from its own /v1 route.
function createOpenRequests(inbox, pollSecrets) {
  let hadSecrets = false;
  return {
    apply({ approvals, secrets }) {
      inbox?.sync(approvals);
      if (secrets.status !== "ok") return;
      const open = secrets.items.length > 0;
      if (open || hadSecrets) pollSecrets({ force: true });
      hadSecrets = open;
    }
  };
}

const panel = globalThis.document?.getElementById("fwApprovalInbox");
const boundInbox = panel ? bindInbox(panel, document.getElementById("fwApprovalRefresh"),
  document.getElementById("fwApprovalStatus"), document.getElementById("fwApprovalRequests"),
  document.getElementById("fwApprovalCount")) : null;
if (globalThis.document) {
  globalThis.fwOpenRequests = createOpenRequests(boundInbox,
    options => globalThis.__fwPollPendingSecrets?.(options));
  // The stream can deliver its first event before this deferred script runs.
  if (globalThis.__fwOpenRequestsPayload) globalThis.fwOpenRequests.apply(globalThis.__fwOpenRequestsPayload);
}
if (typeof module !== "undefined") module.exports = { bindInbox, createOpenRequests };
})();
