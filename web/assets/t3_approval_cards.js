import { V1_ROUTES } from "./generated/v1-routes.js";

export const T3_ID_RE = /^t3r-[0-9a-f]{48}$/;
export const OWNER_TIMEOUT_MS = 25000;
export const VISIBLE_POLL_MS = 5000;
export const BACKOFF_POLL_MS = 30000;
export const MAX_FEEDBACK_CHARS = 500;

const VALID_STATUSES = new Set(["ok", "offline", "unsupported", "unavailable", "needs_enrollment"]);
const VALID_STATES = new Set(["pending", "sending", "recorded", "unconfirmed", "unavailable"]);
const VALID_CHOICES = new Set(["accept", "decline", "cancel"]);
const VALID_MODES = new Set(["single", "multiple", "text"]);
const CHOICE_LABELS = { accept: "Accept", decline: "Decline", cancel: "Cancel" };

const isObj = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
const isStr = (v) => typeof v === "string";
const isNonEmpty = (v) => typeof v === "string" && v.length > 0;
export const isValidT3Id = (id) => typeof id === "string" && T3_ID_RE.test(id);
export const cardKey = (card) => JSON.stringify([card.id, card.revision, card.action_sha256]);
const normalizeThreadId = (id) => String(id || "").trim().replace(/^t3:/, "");

export function sanitizeFeedback(raw) {
  if (typeof raw !== "string") return "";
  const cleaned = raw.replace(/[\r\n\t]+/g, " ").replace(/[\u0000-\u001F\u007F-\u009F]/g, "").trim();
  if (!cleaned) return "";
  const chars = Array.from(cleaned);
  return chars.length <= MAX_FEEDBACK_CHARS ? cleaned : chars.slice(0, MAX_FEEDBACK_CHARS).join("").trim();
}

function parseOption(raw) {
  if (!isObj(raw) || !isNonEmpty(raw.id) || !isStr(raw.label) || !isStr(raw.description)) return null;
  return { id: raw.id, label: raw.label, description: raw.description };
}

function parseQuestion(raw) {
  if (!isObj(raw) || !isNonEmpty(raw.id) || !isStr(raw.text) || !VALID_MODES.has(raw.mode)) return null;
  if (!Array.isArray(raw.options) || typeof raw.allow_text !== "boolean" || typeof raw.required !== "boolean") return null;
  const options = raw.options.map(parseOption);
  if (options.some((o) => !o)) return null;
  return { id: raw.id, text: raw.text, mode: raw.mode, options, allow_text: raw.allow_text, required: raw.required };
}

function parseBody(raw) {
  if (!isObj(raw) || !isStr(raw.kind)) return null;
  if (raw.kind === "approval") {
    if (!isStr(raw.title) || !isStr(raw.action) || !isStr(raw.target) || !isStr(raw.scope) || !isStr(raw.effect)) return null;
    if (!Array.isArray(raw.allowed) || !raw.allowed.every((c) => VALID_CHOICES.has(c))) return null;
    return { kind: "approval", title: raw.title, action: raw.action, target: raw.target, scope: raw.scope, effect: raw.effect, allowed: [...raw.allowed] };
  }
  if (raw.kind === "question") {
    if (!Array.isArray(raw.questions) || raw.questions.length === 0) return null;
    const questions = raw.questions.map(parseQuestion);
    return questions.some((q) => !q) ? null : { kind: "question", questions };
  }
  if (raw.kind === "secret") {
    if (!isStr(raw.label) || !isStr(raw.hint) || raw.delivery !== "t3_only") return null;
    return { kind: "secret", label: raw.label, hint: raw.hint, delivery: "t3_only" };
  }
  return null;
}

export function parseApprovalCard(raw) {
  if (!isObj(raw) || !isValidT3Id(raw.id) || !isNonEmpty(raw.revision) || !isNonEmpty(raw.action_sha256)) return null;
  if (!isNonEmpty(raw.thread_id) || !isStr(raw.run_id) || !isStr(raw.project_id) || !isStr(raw.requested_by) || !isStr(raw.requested_at)) return null;
  if ((raw.expires_at != null && !isStr(raw.expires_at)) || !VALID_STATES.has(raw.state)) return null;
  const body = parseBody(raw.body);
  if (!body) return null;
  return {
    id: raw.id, revision: raw.revision, action_sha256: raw.action_sha256,
    thread_id: raw.thread_id, run_id: raw.run_id, project_id: raw.project_id,
    requested_by: raw.requested_by, requested_at: raw.requested_at,
    expires_at: raw.expires_at ?? null, state: raw.state, body,
  };
}

export function parseApprovalSection(raw) {
  if (raw == null) return null;
  if (!isObj(raw) || !VALID_STATUSES.has(raw.status) || !Array.isArray(raw.items)) {
    return { status: "unavailable", truncated: false, items: [] };
  }
  return { status: raw.status, truncated: Boolean(raw.truncated), items: raw.items.map(parseApprovalCard).filter(Boolean) };
}

const err = (message, kind, opts = {}) => ({
  message, kind, clearDrafts: false, clearAttempt: false, unconfirmed: false, stale: false, busy429: false, ...opts,
});

export function mapT3Error(status, code) {
  if (code === "needs_enrollment" || (status === 403 && code === "owner_enrollment_required"))
    return err("Confirm ownership on this computer to answer T3 requests.", "enrollment", { clearAttempt: true });
  if (status === 401 || code === "owner_session_required" || code === "owner_session_ended")
    return err("Owner sign-in required. Sign in with your browser session.", "auth", { clearDrafts: true, clearAttempt: true });
  if (status === 403 && code === "untrusted_connection")
    return err("Direct loopback or HTTPS connection required for owner actions.", "untrusted", { clearAttempt: true });
  if (status === 403 && code === "t3_refused")
    return err("T3 refused this reply. Review the request in T3.", "refused", { clearAttempt: true });
  if (status === 403)
    return err("Reply forbidden by daemon.", "forbidden", { clearAttempt: true });
  if (status === 404)
    return err("Request no longer open.", "not_found", { stale: true, clearAttempt: true });
  if (status === 409 && (code === "stale_request" || code === "review_in_t3" || code === "t3_thread_transferred"))
    return err("Request changed or moved. Review the updated card before replying.", "stale", { stale: true, clearAttempt: true });
  if (status === 409 && code === "attempt_conflict")
    return err("Another reply attempt is already recorded for this request.", "conflict", { unconfirmed: true });
  if (status === 429 && code === "reply_busy")
    return err("Another reply is in flight. Wait and check status.", "busy", { unconfirmed: true, busy429: true });
  if (status === 503 && code === "replies_stopped")
    return err("Replies paused by Emergency Stop. Clear ESTOP to resume.", "estop", { clearAttempt: true });
  if (status === 503 && code === "t3_rpc_unavailable")
    return err("T3 reply channel unavailable. Complete in T3 or retry when T3 reconnects.", "rpc_unavailable", { clearAttempt: true });
  if (status === 503 && ["t3_unavailable", "t3_writer_elsewhere", "state_unavailable", "auth_unavailable"].includes(code))
    return err("T3 approvals temporarily unavailable. Complete in T3 or retry when T3 reconnects.", "unavailable", { clearAttempt: true });
  if (status === 202 || status === 0 || status >= 500)
    return err("Reply unconfirmed in T3. Check status before retrying.", "unconfirmed", { unconfirmed: true });
  return err(
    code === "payload_too_large" ? "Reply is too large for T3. Shorten your response." : "Reply rejected by daemon.",
    "error",
    { clearAttempt: status === 400 },
  );
}

export function sectionBanner(section) {
  if (!section) return "";
  if (section.status === "needs_enrollment") return "Confirm ownership on this computer to answer T3 requests.";
  if (section.status === "offline") return "T3 is offline. Complete requests in T3 or wait for T3 to reconnect.";
  if (section.status === "unsupported") return "This T3 version is not supported for inline approvals. Review requests in T3.";
  if (section.status === "unavailable") return "T3 approvals temporarily unavailable. Native approvals remain active.";
  return section.truncated ? "More requests in T3" : "";
}

export async function ownerFetch(url, { method = "GET", body, fetchImpl = globalThis.fetch, timeoutMs = OWNER_TIMEOUT_MS } = {}) {
  const init = { method, credentials: "same-origin", cache: "no-store", redirect: "error", signal: AbortSignal.timeout(timeoutMs) };
  if (method === "POST") {
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(body ?? {});
  }
  return fetchImpl(url, init);
}

export async function respondToApproval(card, reply, attemptId, fetchImpl = globalThis.fetch) {
  if (!isValidT3Id(card?.id)) throw new Error("Invalid T3 approval id");
  const url = V1_ROUTES.postApprovalsIdRespond.replace("{id}", encodeURIComponent(card.id));
  return ownerFetch(url, { method: "POST", fetchImpl, body: { revision: card.revision, action_sha256: card.action_sha256, attemptId, reply } });
}

export async function checkApprovalStatus(card, attemptId, fetchImpl = globalThis.fetch) {
  if (!isValidT3Id(card?.id)) throw new Error("Invalid T3 approval id");
  const url = V1_ROUTES.postApprovalsIdCheck.replace("{id}", encodeURIComponent(card.id));
  return ownerFetch(url, { method: "POST", fetchImpl, body: { revision: card.revision, action_sha256: card.action_sha256, attemptId } });
}

function el(doc, tag, text = "", className = "") {
  const fn = (typeof window !== "undefined" && window?.fwElTextClass) || globalThis.fwElTextClass;
  return typeof fn === "function"
    ? fn(tag, text, className, doc)
    : Object.assign(doc.createElement(tag), text ? { textContent: String(text) } : null, className ? { className } : null);
}

export function createT3ApprovalController({ fetchImpl, onRefresh, document: doc = globalThis.document, window: win = globalThis.window } = {}) {
  let section = null, pollTimer = null, pollFnRef = null, pollDelay = VISIBLE_POLL_MS, visHandler = null, draftEpoch = 0;
  const states = new Map(), inFlight = new Set(), listeners = new Set(), containers = new Set(), containerSigs = new WeakMap(), seenConnected = new WeakSet();
  const getFetch = () => fetchImpl || globalThis.fetch;
  const notify = () => { for (const fn of listeners) fn(section); };
  const getState = (key) => {
    if (!states.has(key)) states.set(key, { status: "idle", message: "", attemptId: null, stale: false, busy429: false, feedback: "", answers: {} });
    return states.get(key);
  };
  const clearAllDrafts = () => { draftEpoch++; for (const st of states.values()) { st.feedback = ""; st.answers = {}; } };
  const pruneContainers = () => {
    for (const box of containers) {
      if (box.isConnected === true) seenConnected.add(box);
      else if (box.isConnected === false && seenConnected.has(box)) containers.delete(box);
    }
  };

  function syncDraftControls(syncKey, source, applyFn) {
    pruneContainers();
    for (const box of containers) {
      for (const node of [...(box.querySelectorAll?.("input") || []), ...(box.querySelectorAll?.("textarea") || [])]) {
        if (node !== source && node.dataset?.t3SyncKey === syncKey) applyFn(node);
      }
    }
  }

  function setSection(rawSection) {
    section = parseApprovalSection(rawSection);
    if (section?.status === "ok") {
      const activeKeys = new Set(section.items.map(cardKey));
      for (const [key, st] of states.entries()) {
        if (activeKeys.has(key) || inFlight.has(key)) continue;
        if (section.truncated && (st.status === "unconfirmed" || st.attemptId)) continue;
        states.delete(key);
      }
    }
    if (section?.status === "needs_enrollment") clearAllDrafts();
    notify();
    return section;
  }

  async function submitReply(card, reply) {
    const key = cardKey(card);
    if (inFlight.has(key) || (card.state && card.state !== "pending")) return { ok: false, locked: true };
    const st = getState(key);
    if (st.status === "unconfirmed" || st.status === "recorded" || st.stale) return { ok: false, locked: true };
    inFlight.add(key);
    st.status = "sending"; st.busy429 = false; st.message = "Sending reply to T3…"; st.attemptId ||= crypto.randomUUID();
    notify();
    let payload = reply;
    if (reply?.kind === "approval" && typeof reply.feedback === "string") {
      const cleaned = sanitizeFeedback(reply.feedback);
      payload = cleaned ? { ...reply, feedback: cleaned } : { kind: "approval", decision: reply.decision };
    }
    try {
      const resp = await respondToApproval(card, payload, st.attemptId, getFetch());
      const data = await resp.json().catch(() => null);
      if (resp.status === 200 && data?.ok === true && data?.status === "recorded") {
        st.status = "recorded"; st.message = "Reply recorded in T3."; st.attemptId = null; st.busy429 = false;
        notify(); await onRefresh?.();
        return { ok: true, status: "recorded", receipt: data };
      }
      if (resp.status === 202 || data?.status === "unconfirmed" || data?.status === "sending") {
        st.status = "unconfirmed"; st.message = mapT3Error(202, null).message; notify();
        return { ok: false, status: "unconfirmed", receipt: data };
      }
      const mapped = mapT3Error(resp.status, data?.error?.code);
      if (mapped.clearDrafts) clearAllDrafts();
      st.stale = mapped.stale; st.busy429 = Boolean(mapped.busy429); st.message = mapped.message;
      st.status = mapped.unconfirmed ? "unconfirmed" : (mapped.stale ? "stale" : "error");
      if (mapped.clearAttempt) st.attemptId = null;
      notify();
      return { ok: false, status: st.status, code: data?.error?.code, message: mapped.message };
    } catch (_) {
      st.status = "unconfirmed"; st.busy429 = false; st.message = mapT3Error(0, null).message; notify();
      return { ok: false, status: "unconfirmed", message: st.message };
    } finally { inFlight.delete(key); notify(); }
  }

  async function checkStatus(card) {
    const key = cardKey(card);
    if (inFlight.has(key)) return { ok: false, locked: true };
    const st = getState(key);
    if (!st.attemptId) return { ok: false, status: "no_attempt" };
    inFlight.add(key); st.message = "Checking T3 status…"; notify();
    try {
      const resp = await checkApprovalStatus(card, st.attemptId, getFetch());
      const data = await resp.json().catch(() => null);
      if (resp.status === 200 && data?.ok === true) {
        if (data.status === "recorded" || data.status === "resolved_elsewhere") {
          st.status = "recorded"; st.attemptId = null; st.busy429 = false;
          st.message = data.status === "recorded" ? "Reply recorded in T3." : "Request already resolved in T3.";
          notify(); await onRefresh?.();
          return { ok: true, status: data.status, receipt: data };
        }
        if (data.status === "unknown" && st.busy429) {
          st.status = "idle"; st.attemptId = null; st.busy429 = false;
          st.message = "Previous busy state cleared. Review and retry or refresh.";
          notify(); await onRefresh?.();
          return { ok: false, status: "unknown", recovered: true, receipt: data };
        }
        st.status = "unconfirmed"; st.message = "Reply still unconfirmed in T3. Check status again or review in T3."; notify();
        return { ok: false, status: data.status || "unconfirmed", receipt: data };
      }
      const mapped = mapT3Error(resp.status, data?.error?.code);
      if (mapped.clearDrafts) clearAllDrafts();
      st.stale = mapped.stale;
      if (mapped.stale) { st.attemptId = null; st.busy429 = false; }
      st.status = mapped.stale ? "stale" : "unconfirmed";
      st.message = mapped.message;
      notify();
      return { ok: false, status: st.status, code: data?.error?.code, message: mapped.message };
    } catch (_) {
      st.status = "unconfirmed"; st.message = "Could not reach daemon to check status. Retry Check status."; notify();
      return { ok: false, status: "unconfirmed", message: st.message };
    } finally {
      inFlight.delete(key); notify();
    }
  }

  function renderQuestionForm(card, st, locked, targetDoc, surface) {
    const key = cardKey(card);
    const form = el(targetDoc, "div");
    for (const q of card.body.questions) {
      const box = el(targetDoc, "div");
      box.appendChild(el(targetDoc, "div", q.text + (q.required ? " *" : "")));
      if (q.mode === "single" || q.mode === "multiple") {
        for (const opt of q.options) {
          const lbl = el(targetDoc, "label"), inp = el(targetDoc, "input");
          inp.type = q.mode === "single" ? "radio" : "checkbox";
          inp.name = "t3q-" + surface + "-" + card.id + "-" + q.id; inp.value = opt.id; inp.disabled = locked;
          const syncKey = key + ":q:" + q.id;
          if (inp.dataset) inp.dataset.t3SyncKey = syncKey;
          const cur = st.answers[q.id];
          inp.checked = q.mode === "single" ? cur === opt.id : Array.isArray(cur) && cur.includes(opt.id);
          inp.addEventListener("change", () => {
            if (q.mode === "single") {
              st.answers[q.id] = opt.id;
              syncDraftControls(syncKey, inp, (n) => { n.checked = n.value === opt.id; });
            } else {
              const set = new Set(Array.isArray(st.answers[q.id]) ? st.answers[q.id] : []);
              if (inp.checked) set.add(opt.id); else set.delete(opt.id);
              st.answers[q.id] = [...set];
              syncDraftControls(syncKey, inp, (n) => { n.checked = set.has(n.value); });
            }
          });
          lbl.appendChild(inp);
          lbl.appendChild(el(targetDoc, "span", " " + opt.label + (opt.description ? " — " + opt.description : "")));
          box.appendChild(lbl);
        }
      }
      if (q.mode === "text" || q.allow_text) {
        const txt = el(targetDoc, "textarea", "", "settings-input");
        const syncKey = key + ":qt:" + q.id;
        if (txt.dataset) txt.dataset.t3SyncKey = syncKey;
        txt.maxLength = 2000; txt.disabled = locked;
        txt.value = typeof st.answers[q.id + ":text"] === "string" ? st.answers[q.id + ":text"] : "";
        txt.addEventListener("input", () => {
          st.answers[q.id + ":text"] = txt.value;
          syncDraftControls(syncKey, txt, (n) => { n.value = txt.value; });
        });
        box.appendChild(txt);
      }
      form.appendChild(box);
    }
    const submitBtn = el(targetDoc, "button", "Submit answers", "keycap-btn");
    submitBtn.type = "button"; submitBtn.disabled = locked;
    submitBtn.addEventListener("click", () => {
      const answers = [];
      for (const q of card.body.questions) {
        const txtVal = String(st.answers[q.id + ":text"] || "").trim();
        if (q.mode === "text" || (q.allow_text && txtVal)) {
          if (txtVal) answers.push({ kind: "text", question_id: q.id, text: txtVal });
          else if (q.required) { st.message = "Please answer all required questions."; notify(); return; }
        } else if (q.mode === "single") {
          if (st.answers[q.id]) answers.push({ kind: "single", question_id: q.id, option_id: st.answers[q.id] });
          else if (q.required) { st.message = "Please answer all required questions."; notify(); return; }
        } else if (q.mode === "multiple") {
          const ids = Array.isArray(st.answers[q.id]) ? st.answers[q.id] : [];
          if (ids.length) answers.push({ kind: "multiple", question_id: q.id, option_ids: ids });
          else if (q.required) { st.message = "Please answer all required questions."; notify(); return; }
        }
      }
      submitReply(card, { kind: "question", answers });
    });
    form.appendChild(submitBtn);
    return form;
  }

  function renderCard(card, targetDoc = doc, surface = "inbox") {
    const key = cardKey(card), st = getState(key), locked = inFlight.has(key);
    const serverState = card.state || "pending";
    const effectiveStatus = st.status !== "idle" ? st.status : serverState;
    const article = el(targetDoc, "article", "", "fw-t3-approval-card");
    if (article.dataset) article.dataset.t3ApprovalId = card.id;
    article.style.cssText = "padding:12px 0;border-top:1px solid var(--line)";
    article.appendChild(el(targetDoc, "div", "T3 · " + [card.body.kind, card.requested_by, card.thread_id].filter(Boolean).join(" · "), "setting-desc"));
    if (card.run_id) article.appendChild(el(targetDoc, "div", "run_id = " + card.run_id, "mono"));
    if (card.expires_at) article.appendChild(el(targetDoc, "div", "expires_at = " + card.expires_at, "mono"));

    if (card.body.kind === "secret") {
      article.appendChild(el(targetDoc, "strong", card.body.label || "Secret Required"));
      if (card.body.hint) article.appendChild(el(targetDoc, "div", card.body.hint));
      article.appendChild(el(targetDoc, "div", "Waiting in T3 · Complete in T3", "tag mono"));
      return article;
    }
    const editable = serverState === "pending" && !st.stale
      && st.status !== "unconfirmed" && st.status !== "recorded" && st.status !== "sending";
    if (card.body.kind === "approval") {
      article.appendChild(el(targetDoc, "strong", card.body.title || card.body.action));
      for (const [k, v] of [["Action", card.body.action], ["Target", card.body.target], ["Scope", card.body.scope], ["Effect", card.body.effect]]) {
        if (v) article.appendChild(el(targetDoc, "div", k + ": " + v));
      }
      if (editable) {
        const fbLabel = el(targetDoc, "label", "Feedback (optional)"), fb = el(targetDoc, "textarea", "", "settings-input");
        const syncKey = key + ":fb";
        if (fb.dataset) fb.dataset.t3SyncKey = syncKey;
        fb.maxLength = MAX_FEEDBACK_CHARS; fb.value = st.feedback; fb.disabled = locked;
        fb.addEventListener("input", () => {
          st.feedback = fb.value;
          syncDraftControls(syncKey, fb, (n) => { n.value = fb.value; });
        });
        fbLabel.appendChild(fb); article.appendChild(fbLabel);
        const actions = el(targetDoc, "div");
        actions.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;margin-top:8px";
        for (const choice of card.body.allowed) {
          const btn = el(targetDoc, "button", CHOICE_LABELS[choice] || choice, "keycap-btn");
          btn.type = "button"; btn.disabled = locked;
          btn.addEventListener("click", () => {
            const feedback = sanitizeFeedback(st.feedback);
            submitReply(card, feedback ? { kind: "approval", decision: choice, feedback } : { kind: "approval", decision: choice });
          });
          actions.appendChild(btn);
        }
        article.appendChild(actions);
      }
    } else if (card.body.kind === "question") {
      article.appendChild(el(targetDoc, "strong", "T3 Question"));
      if (editable) article.appendChild(renderQuestionForm(card, st, locked, targetDoc, surface));
    }
    if (effectiveStatus === "unconfirmed") {
      const checkBtn = el(targetDoc, "button", "Check status", "keycap-btn");
      checkBtn.type = "button"; checkBtn.disabled = locked || !st.attemptId;
      checkBtn.addEventListener("click", () => checkStatus(card));
      article.appendChild(checkBtn);
    }
    const statusText = st.message || (
      serverState === "sending" ? "Reply sending in T3…"
      : serverState === "recorded" ? "Reply recorded in T3."
      : serverState === "unconfirmed" ? "Reply unconfirmed in T3. Check status before retrying."
      : serverState === "unavailable" ? "T3 approval temporarily unavailable. Review in T3."
      : ""
    );
    if (statusText) {
      const msg = el(targetDoc, "div", statusText, "fw-wave-status");
      msg.setAttribute?.("role", "status"); article.appendChild(msg);
    }
    return article;
  }

  function renderInto(container, { threadId = null, targetDoc = doc, surface = threadId ? "inline" : "inbox" } = {}) {
    if (!container) return;
    pruneContainers();
    if (container.isConnected === true) seenConnected.add(container);
    if (container.isConnected !== false || !seenConnected.has(container)) containers.add(container);
    const want = threadId ? normalizeThreadId(threadId) : "";
    const banner = section && !threadId ? sectionBanner(section) : "";
    const cards = section?.status === "ok" ? section.items.filter((c) => !want || normalizeThreadId(c.thread_id) === want) : [];
    const sig = !section ? "null" : JSON.stringify([draftEpoch, surface, want, banner, cards.map((card) => {
      const key = cardKey(card), st = getState(key);
      return [card, st.status, st.message, st.stale, Boolean(st.attemptId), inFlight.has(key)];
    })]);
    const expectedCount = (banner ? 1 : 0) + cards.length;
    if (containerSigs.get(container) === sig && (!container.children || container.children.length === expectedCount)) return;
    containerSigs.set(container, sig);
    if (!section) { container.replaceChildren(); return; }
    const nodes = [];
    if (banner) { const b = el(targetDoc, "div", banner, "setting-desc"); b.setAttribute?.("role", "status"); nodes.push(b); }
    for (const card of cards) nodes.push(renderCard(card, targetDoc, surface));
    container.replaceChildren(...nodes);
  }

  function stopPolling() {
    if (pollTimer) { clearTimeout(pollTimer); pollTimer = null; }
    if (visHandler && doc?.removeEventListener) { doc.removeEventListener("visibilitychange", visHandler); visHandler = null; }
  }
  function schedulePoll() {
    if (pollTimer || !pollFnRef || doc?.hidden) return;
    pollTimer = setTimeout(async () => {
      pollTimer = null;
      if (doc?.hidden) return;
      try { pollDelay = (await pollFnRef()) === false ? BACKOFF_POLL_MS : VISIBLE_POLL_MS; } catch (_) { pollDelay = BACKOFF_POLL_MS; }
      schedulePoll();
    }, pollDelay);
    pollTimer?.unref?.();
  }
  function startPolling(pollFn) {
    stopPolling(); pollFnRef = pollFn; pollDelay = VISIBLE_POLL_MS;
    visHandler = () => { if (doc?.hidden) { if (pollTimer) { clearTimeout(pollTimer); pollTimer = null; } } else schedulePoll(); };
    doc?.addEventListener?.("visibilitychange", visHandler); schedulePoll();
  }

  return {
    getSection: () => section, getState: (card) => getState(cardKey(card)),
    setSection, submitReply, checkStatus, renderCard, renderInto,
    subscribe: (fn) => { listeners.add(fn); return () => listeners.delete(fn); },
    startPolling, stopPolling,
  };
}

export function mountInlineApprovalBar(controller, { document: doc = globalThis.document, window: win = globalThis.window, composerEl } = {}) {
  if (!doc) return null;
  const composer = composerEl || doc.getElementById?.("promptComposer") || doc.querySelector?.(".fw-chats-composer-dock");
  if (!composer || !composer.parentNode) return null;
  let bar = doc.getElementById?.("fwInlineApprovalBar");
  if (!bar) {
    bar = doc.createElement("section");
    bar.id = "fwInlineApprovalBar"; bar.className = "fw-inline-approval-bar";
    bar.setAttribute?.("aria-label", "Pending T3 approvals"); bar.hidden = true;
    composer.parentNode.insertBefore(bar, composer);
  }
  let activeThread = normalizeThreadId(win?.__fwActiveChatThreadId);
  const update = () => {
    const sec = controller.getSection();
    const matches = activeThread && sec?.status === "ok"
      ? sec.items.filter((c) => normalizeThreadId(c.thread_id) === activeThread) : [];
    if (!matches.length) { bar.hidden = true; bar.replaceChildren(); return; }
    bar.hidden = false;
    controller.renderInto(bar, { threadId: activeThread, targetDoc: doc });
  };
  const onThreadChange = (ev) => { activeThread = normalizeThreadId(ev?.detail?.threadKey ?? win?.__fwActiveChatThreadId); update(); };
  win?.addEventListener?.("fw:active-thread-changed", onThreadChange);
  const unsub = controller.subscribe(update);
  update();
  return { bar, update, destroy: () => { unsub(); win?.removeEventListener?.("fw:active-thread-changed", onThreadChange); } };
}

let sharedController = null;
export const getSharedT3Controller = (options = {}) => (sharedController ||= createT3ApprovalController(options));
