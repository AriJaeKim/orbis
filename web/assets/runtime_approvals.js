(function () {
"use strict";

// Matches MAX_APPROVAL_DECIDE_BODY_BYTES in the daemon.
const MAX_DECISION_BYTES = 4096;
const T3_ID_PREFIX = "t3r-";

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
const T3_UNAVAILABLE_BANNER = "T3 approvals temporarily unavailable. Native approvals remain active.";

function renderSecretRow(req, onCancel) {
  const row = document.createElement("article");
  row.className = "fw-secret-approval-row";
  row.style.cssText = "padding:12px 0;border-top:1px solid var(--line)";
  const delivery = req.delivery === "token" ? "One-shot token" : "Private 0600 file";
  append(row, "div", "secret · " + delivery, "setting-desc");
  append(row, "strong", String(req.label || "Secret Required"));
  if (req.hint) append(row, "div", String(req.hint));
  const actions = append(row, "div", "");
  actions.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;margin-top:8px";
  const enterBtn = append(actions, "button", "Enter secret", "keycap-btn");
  enterBtn.type = "button";
  enterBtn.addEventListener("click", () => globalThis.__fwOpenSecretModal?.(req.request_id));
  const cancelBtn = append(actions, "button", "Cancel", "keycap-btn");
  cancelBtn.type = "button";
  cancelBtn.addEventListener("click", () => onCancel(req));
  return row;
}

async function fetchT3Section(V1_ROUTES, t3Mod) {
  if (!t3Mod) return { status: "unavailable", truncated: false, items: [] };
  try {
    const resp = await t3Mod.ownerFetch(V1_ROUTES.getApprovals, { method: "GET" });
    const data = await resp.json().catch(() => null);
    if (resp.ok && data && data.ok === true) {
      return data.t3 !== undefined ? t3Mod.parseApprovalSection(data.t3) : null;
    }
    const code = data?.error?.code;
    if (resp.status === 403 && code === "owner_enrollment_required") {
      return { status: "needs_enrollment", truncated: false, items: [] };
    }
    return { status: "unavailable", truncated: false, items: [] };
  } catch (_) {
    return { status: "unavailable", truncated: false, items: [] };
  }
}

function bindInbox(panel, refresh, status, list, count, { t3Import = () => import("./t3_approval_cards.js") } = {}) {
  // Newest references from the event stream, and the ones the last read covered.
  let latest = null, covered = null;
  let shown = new Set();
  let busy = false;
  let current = false;
  let answers = new Map();
  let lastNativeTotal = 0;
  let lastNativeTruncated = false;
  let t3Mod = null;
  let t3LoadPromise = null;
  let t3Controller = null;
  let t3Container = null;
  let secretsContainer = null;
  let t3Section = null;
  let inlineMounted = false;
  // One attempt ID per distinct decision, kept until the daemon confirms it, so
  // retrying an unconfirmed send is recognized as the same attempt.
  const attempts = new Map();

  const getPendingSecrets = () => (typeof globalThis.__fwGetPendingSecrets === "function"
    ? globalThis.__fwGetPendingSecrets() : []);

  function lock(value) {
    busy = value;
    refresh.disabled = value;
    for (const row of list.children) {
      if (row === t3Container || row === secretsContainer) continue;
      for (const button of row.querySelectorAll("button")) button.disabled = value || !current;
      for (const field of row.querySelectorAll("textarea")) field.disabled = value;
    }
  }

  function showCount(nativeTotal, nativeTruncated, t3 = t3Section) {
    lastNativeTotal = nativeTotal;
    lastNativeTruncated = Boolean(nativeTruncated);
    if (!count) return;
    const t3Unknown = Boolean(t3 && t3.status !== "ok");
    const t3Count = t3?.status === "ok" ? t3.items.length : 0;
    const t3Truncated = Boolean(t3?.status === "ok" && t3.truncated);
    const total = nativeTotal + getPendingSecrets().length + t3Count;
    if (t3Unknown) {
      count.textContent = total > 0 ? total + "+?" : "?";
      count.hidden = false;
      return;
    }
    count.textContent = total + (nativeTruncated || t3Truncated ? "+" : "");
    count.hidden = !total;
  }

  function syncT3Dom() {
    if (!t3Controller || !t3Container) return;
    t3Controller.renderInto(t3Container, { surface: "inbox" });
  }

  async function cancelNativeSecret(req) {
    if (typeof globalThis.__fwCancelSecretPrompt !== "function") return;
    const res = await globalThis.__fwCancelSecretPrompt(req.request_id);
    if (!res?.ok && res?.message) status.textContent = res.message;
  }

  function syncSecretsDom() {
    const secrets = getPendingSecrets();
    if (!secrets.length) {
      if (secretsContainer) { secretsContainer.replaceChildren(); }
      showCount(lastNativeTotal, lastNativeTruncated, t3Section);
      return;
    }
    if (!secretsContainer) {
      secretsContainer = document.createElement("div");
      secretsContainer.className = "fw-native-secrets-section";
      if (!list.contains(secretsContainer)) list.appendChild(secretsContainer);
    }
    secretsContainer.replaceChildren(...secrets.map((req) => renderSecretRow(req, cancelNativeSecret)));
    showCount(lastNativeTotal, lastNativeTruncated, t3Section);
  }

  async function pollT3Only() {
    if (busy) return true;
    const mod = await ensureT3();
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const nextT3 = await fetchT3Section(V1_ROUTES, mod);
    if (busy) return true;
    t3Section = nextT3;
    if (t3Controller) t3Controller.setSection(t3Section);
    showCount(lastNativeTotal, lastNativeTruncated, t3Section);
    return nextT3 === null || nextT3.status === "ok";
  }

  async function ensureT3() {
    if (t3Mod) return t3Mod;
    if (!t3LoadPromise) {
      t3LoadPromise = Promise.resolve().then(() => t3Import()).then((mod) => {
        t3Mod = mod;
        t3Controller = mod.createT3ApprovalController({ onRefresh: () => update() });
        t3Controller.subscribe(syncT3Dom);
        if (!inlineMounted && globalThis.document) {
          inlineMounted = true;
          mod.mountInlineApprovalBar(t3Controller);
        }
        t3Controller.startPolling(() => pollT3Only());
        return mod;
      }).catch(() => {
        t3LoadPromise = null;
        t3Mod = null;
        t3Controller = null;
        return null;
      });
    }
    return t3LoadPromise;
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
      const [{ V1_ROUTES }, mod] = await Promise.all([import("./generated/v1-routes.js"), ensureT3()]);
      if (item) {
        if (String(item.id || "").startsWith(T3_ID_PREFIX)) {
          throw new Error("T3 requests must not use native approval routes");
        }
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
      const [data, nextT3] = await Promise.all([
        request(V1_ROUTES.getRuntimeRequests),
        fetchT3Section(V1_ROUTES, mod),
      ]);
      const pending = data.requests.filter(entry => entry.state === "waiting_for_input");
      // Keep only the current pending requests' fields. A refresh can reorder or replace them.
      const next = new Map();
      const rows = pending.map(entry => {
        const key = responseKey(entry);
        const { row, answer } = renderRow(list, entry, update, answers.get(key)?.value);
        if (answer) next.set(key, answer);
        return row;
      });
      const pendingSecrets = getPendingSecrets();
      if (pendingSecrets.length) {
        secretsContainer = document.createElement("div");
        secretsContainer.className = "fw-native-secrets-section";
        secretsContainer.replaceChildren(...pendingSecrets.map((req) => renderSecretRow(req, cancelNativeSecret)));
        rows.push(secretsContainer);
      } else {
        secretsContainer = null;
      }
      t3Section = nextT3;
      if (t3Section !== null) {
        t3Container = document.createElement("div");
        t3Container.className = "fw-t3-approvals-section";
        if (t3Controller) {
          t3Controller.setSection(t3Section);
        } else {
          append(t3Container, "div", T3_UNAVAILABLE_BANNER, "setting-desc");
        }
        rows.push(t3Container);
      } else {
        t3Container = null;
        t3Controller?.setSection(null);
      }
      list.replaceChildren(...rows);
      answers = next;
      shown = new Set(pending.map(refKey));
      showCount(pending.length, false, t3Section);
      current = true;
      const t3Count = t3Section?.status === "ok" ? t3Section.items.length : 0;
      const total = pending.length + pendingSecrets.length + t3Count;
      const t3Unknown = Boolean(t3Section && t3Section.status !== "ok");
      status.textContent = message + (total ? total + " pending"
        : (t3Unknown ? (mod ? mod.sectionBanner(t3Section) : T3_UNAVAILABLE_BANNER) : "No pending requests."));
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
  globalThis.window?.addEventListener?.("fw:pending-secrets-changed", syncSecretsDom);
  if (panel.open) {
    update();
  } else {
    ensureT3().then((mod) => { if (mod && !panel.open && !globalThis.document?.hidden) return pollT3Only(); });
  }
  return {
    // An unreadable inbox says nothing about the requests, so the last list stays.
    sync(approvals) {
      if (approvals.status !== "ok") return;
      latest = approvals;
      showCount(approvals.items.length, approvals.truncated, t3Section);
      return reconcile();
    },
    getT3Controller: () => t3Controller,
    stopPolling: () => t3Controller?.stopPolling?.(),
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
