/* Unified cross-provider thread mailbox inbox and composer with fail-closed ML isolation. */
(function (host) {
  "use strict";
  const {mount, el, button} = host.FWOperatorPanel;
  const MAX_BODY_BYTES = 4096, PAGE_LIMIT = 50;
  const KINDS = ["note", "handoff", "bookmark_ref", "status", "completion", "pr_update"], URGENCIES = ["queue", "steer"];
  const CLAUDE_WORDS = new Set(["claude", "claudeagent", "claudecode", "anthropic", "opus", "sonnet", "haiku", "fable"]);
  const CODEX_ML_PROVIDERS = new Set(["codex", "openai", "openai codex"]);
  const AGY_ML_PROVIDERS = new Set(["agy", "antigravity", "gemini"]);
  const THREAD_SUMMARY_CAP = 250, T3_THREADS_CAP = 100, DELEGATES_CAP = 200;
  const encoder = typeof TextEncoder === "function" ? new TextEncoder() : null;
  function utf8Bytes(text) {
    const str = String(text || "");
    if (encoder) return encoder.encode(str).length;
    let bytes = 0;
    for (let i = 0; i < str.length; i++) {
      const cp = str.codePointAt(i);
      if (cp > 0xffff) i++;
      bytes += cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
    }
    return bytes;
  }
  function isClaudeText(text) {
    const str = String(text || "");
    let norm = "", prev = " ";
    for (let i = 0; i < str.length; i++) {
      const ch = str[i], next = str[i + 1] || "", n2 = str[i + 2] || "", up = ch >= "A" && ch <= "Z";
      if (up && ((prev >= "a" && prev <= "z") || (prev >= "A" && prev <= "Z" && next >= "a" && next <= "z"
        && (next !== "s" || (n2 >= "A" && n2 <= "Z") || (n2 >= "a" && n2 <= "z"))))) norm += " ";
      norm += up ? ch.toLowerCase() : ch;
      prev = ch;
    }
    return (str.toLowerCase() + " " + norm).split(/[^a-z]+/).some(w => CLAUDE_WORDS.has(w));
  }
  function isClaudeRecipient(entry) {
    if (!entry) return false;
    return entry.claude_bound === true || isClaudeText(entry.address) || isClaudeText(entry.provider)
      || isClaudeText(entry.model) || isClaudeText(entry.label);
  }
  function verifiedBinding(provider, model) {
    if (typeof provider !== "string" || typeof model !== "string") return false;
    if (provider.toLowerCase() === "codex_2") return model === "gpt-6.3-astra";
    const p = provider.replace(/^[ \t\n\r\f\v]+|[ \t\n\r\f\v]+$/g, "").toLowerCase();
    if (CODEX_ML_PROVIDERS.has(p)) return model === "gpt-6.3-astra";
    if (AGY_ML_PROVIDERS.has(p)) return model === "gemini-4-neon" || model === "gemini-helium";
    return false;
  }
  function isCompletePage(res, items, cap) {
    if (!res || typeof res !== "object" || Array.isArray(res) || !Array.isArray(items)) return false;
    if (res.has_more !== undefined && res.has_more !== false) return false;
    if (res.next_cursor !== undefined && res.next_cursor !== null && res.next_cursor !== "") return false;
    if (res.next_offset !== undefined && res.next_offset !== null) return false;
    return !(items.length >= cap && res.has_more !== false);
  }
  function isMlIsolationEnabled(res) {
    if (!res || typeof res !== "object" || Array.isArray(res)) return true;
    const src = res.toggles && typeof res.toggles === "object"
      && !Array.isArray(res.toggles) ? res.toggles : res;
    const g = src.safety_guardrails;
    if (!g || typeof g !== "object" || Array.isArray(g)) return true;
    return typeof g.claude_ml_context_isolation === "boolean"
      ? g.claude_ml_context_isolation : true;
  }
  const badge = text => el("span", "[" + text + "]", "setting-desc");
  const fieldWrap = (labelText, control) => { const l = el("label", labelText); l.append(" ", control); return l; };
  const splitRefs = raw => String(raw || "").split(/\r?\n|,/).map(s => s.trim()).filter(Boolean);
  async function sameOriginJson(path, method = "GET", payload) {
    const headers = {}, body = payload !== undefined ? JSON.stringify(payload) : undefined;
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const response = await host.fetch(path, {
      method, credentials: "same-origin", cache: "no-store", redirect: "error", headers, body,
    });
    return {response, data: await response.json().catch(() => null)};
  }
  async function request(path, method = "GET", payload) {
    const {response, data} = await sameOriginJson(path, method, payload);
    if (!response.ok || !data || typeof data !== "object" || data.error) {
      const msg = data?.error?.message || data?.error?.code || data?.error || "Invalid daemon response";
      throw Object.assign(new Error("HTTP " + response.status + " · " + msg), {status: response.status, data});
    }
    return data;
  }
  async function sendPost(path, payload) {
    const {response, data} = await sameOriginJson(path, "POST", payload);
    if (response.status === 409 && data && data.error?.code === "claude_ml_context_excluded") {
      return {refused: true, status: 409, data};
    }
    if (!response.ok || !data || typeof data !== "object" || data.error) {
      throw new Error("HTTP " + response.status + " · "
        + (data?.error?.message || data?.error?.code || data?.error || "Invalid daemon response"));
    }
    return {refused: false, status: response.status, data};
  }
  mount("threadMailboxPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const { v1Route } = await import("./generated/v1-routes.js");
    let cursor = 0, lastDiscarded = 0, lastLatest = 0, toFilter = "", includeRefused = false, senderMlExcluded = true;
    let mlIsolationEnabled = true;
    let replyMlTainted = false, directoryVerified = false, viewGen = 0, dirSeq = 0, renderedClaudeView = true, recipients = [];
    const recipientMap = new Map(), messageById = new Map();
    const currentActiveThreadId = () => typeof host.__fwActiveChatThreadId === "string" ? host.__fwActiveChatThreadId.trim() : "";
    let lastActiveThreadId = currentActiveThreadId();
    // 1. Inbox filters & list
    const filterForm = el("form"), toFilterInput = el("input", null, "tool-select");
    toFilterInput.name = "to"; toFilterInput.placeholder = "Recipient filter (blank for all)";
    const refusedToggle = el("input"); refusedToggle.type = "checkbox"; refusedToggle.name = "include_refused";
    filterForm.append(
      fieldWrap("Filter to", toFilterInput),
      fieldWrap("Include refused", refusedToggle),
      el("button", "Apply filter", "tool-btn"),
    );

    const inboxSummary = el("p", "No mailbox messages loaded.");
    const discardedNotice = el("p", "", "setting-desc"); discardedNotice.hidden = true;
    const inboxList = el("ol"), nextBtn = button("Load next " + PAGE_LIMIT, () => run(() => verifyAndLoad("next")));
    nextBtn.disabled = true;
    // 2. Composer
    const composerSection = el("section");
    const senderBadge = el("strong", "Sender ML-Isolated (Claude Excluded)"); senderBadge.hidden = true;
    const refusalNotice = el("p", "", "setting-desc"); refusalNotice.hidden = true;
    const composeForm = el("form");
    const recipientSelect = el("select", null, "tool-select"); recipientSelect.name = "recipient_select";
    const customToInput = el("input", null, "tool-select"); customToInput.name = "custom_to";
    customToInput.placeholder = "Custom address (orbis:<id>, t3:<id>, delegate:<id>)";
    const kindSelect = el("select", null, "tool-select"); kindSelect.name = "kind";
    for (const k of KINDS) { const opt = el("option", k); opt.value = k; kindSelect.append(opt); }
    const urgencySelect = el("select", null, "tool-select"); urgencySelect.name = "urgency";
    for (const u of URGENCIES) { const opt = el("option", u); opt.value = u; urgencySelect.append(opt); }
    const subjectInput = el("input", null, "tool-select"); subjectInput.name = "subject"; subjectInput.maxLength = 256; subjectInput.required = true;
    const bodyInput = el("textarea", null, "tool-select"); bodyInput.name = "body"; bodyInput.required = true;
    const byteCounter = el("span", "0 / " + MAX_BODY_BYTES + " B", "setting-desc");
    const replyToInput = el("input", null, "tool-select"); replyToInput.name = "reply_to"; replyToInput.placeholder = "Optional reply_to message ID";
    const refsInput = el("input", null, "tool-select"); refsInput.name = "refs"; refsInput.placeholder = "Optional refs (comma-separated)";
    const mlToggle = el("input"); mlToggle.type = "checkbox"; mlToggle.name = "ml_tainted";
    const sendBtn = el("button", "Send message", "tool-btn");
    composeForm.append(
      fieldWrap("Recipient", recipientSelect), fieldWrap("Custom recipient", customToInput),
      fieldWrap("Kind", kindSelect), fieldWrap("Urgency", urgencySelect),
      fieldWrap("Subject", subjectInput), fieldWrap("Body", bodyInput), byteCounter,
      fieldWrap("Reply to", replyToInput), fieldWrap("Refs", refsInput),
      fieldWrap("ML-tainted context", mlToggle), sendBtn,
    );
    composerSection.append(el("strong", "Compose Message"), " ", senderBadge, refusalNotice, composeForm);
    content.append(filterForm, inboxSummary, discardedNotice, inboxList, nextBtn, composerSection);
    const effectiveMlTainted = () => mlToggle.checked || replyMlTainted || senderMlExcluded;
    const matchesTo = (f, t) => !f || (typeof t === "string" && (t === f
      || (!f.includes(":") && (t === "orbis:" + f || t === "delegate:" + f))
      || (!t.includes(":") && (f === "orbis:" + t || f === "delegate:" + t))));
    function resolveRecipient(addr) {
      if (!addr) return null;
      return recipientMap.get(addr) || (addr.includes(":") ? null : recipientMap.get("delegate:" + addr) || recipientMap.get("orbis:" + addr) || null);
    }
    function isVerifiedNonClaudeEntry(entry) {
      return Boolean(entry && !isClaudeRecipient(entry) && verifiedBinding(entry.provider, entry.model)
        && (!entry.ml_claude_excluded || entry.address.startsWith("delegate:")));
    }
    function isVerifiedNonClaudeAddress(addr, prefixes) {
      if (!directoryVerified || !addr || isClaudeText(addr)) return false;
      const matches = addr.includes(":")
        ? [recipientMap.get(addr)].filter(Boolean)
        : (prefixes || ["", "delegate:", "orbis:"]).map(p => recipientMap.get(p + addr)).filter(Boolean);
      return matches.length > 0 && matches.every(isVerifiedNonClaudeEntry);
    }
    function isClaudeBoundView() {
      if (!mlIsolationEnabled) return false;
      if (!directoryVerified) return true;
      const activeTo = toFilter.trim(), activeId = currentActiveThreadId();
      return (!activeTo && !activeId)
        || (Boolean(activeTo) && !isVerifiedNonClaudeAddress(activeTo))
        || (Boolean(activeId) && !isVerifiedNonClaudeAddress(activeId, ["", "orbis:"]));
    }
    function resetIsolationState() {
      dirSeq++; directoryVerified = false; mlIsolationEnabled = true;
    }
    function invalidateInbox(summary, resetDir) {
      if (resetDir || currentActiveThreadId() !== lastActiveThreadId) { resetIsolationState(); syncRecipientRestrictions(); }
      viewGen++; renderedClaudeView = true; cursor = 0; lastDiscarded = 0; lastLatest = 0; lastActiveThreadId = currentActiveThreadId();
      inboxList.replaceChildren(); messageById.clear();
      nextBtn.disabled = true; discardedNotice.hidden = true;
      if (summary) inboxSummary.textContent = summary;
    }
    function updateByteCounter() {
      const bytes = utf8Bytes(bodyInput.value);
      const over = bytes > MAX_BODY_BYTES;
      byteCounter.textContent = bytes + " / " + MAX_BODY_BYTES + " B" + (over ? " (exceeds cap)" : "");
      sendBtn.disabled = over;
    }
    function syncRecipientRestrictions() {
      const restrict = mlIsolationEnabled && effectiveMlTainted();
      senderBadge.hidden = !senderMlExcluded;
      for (const opt of recipientSelect.children) {
        const entry = recipientMap.get(opt.value), claude = entry ? isClaudeRecipient(entry) : false;
        opt.disabled = Boolean(restrict && claude);
      }
      if (restrict && recipientSelect.value) {
        const selected = recipientMap.get(recipientSelect.value);
        if (selected && isClaudeRecipient(selected)) recipientSelect.value = "";
      }
    }

    function syncReplyTaint() {
      const replyId = replyToInput.value.trim();
      if (!replyId) {
        replyMlTainted = false;
      } else {
        const parent = messageById.get(replyId);
        replyMlTainted = !parent || parent.ml_tainted !== false
          || parent.refusal_reason === "claude_ml_context_excluded";
      }
      if (replyMlTainted) mlToggle.checked = true;
      syncRecipientRestrictions();
    }
    function renderRecipients() {
      recipientMap.clear(); const prev = recipientSelect.value; recipientSelect.replaceChildren();
      const blank = el("option", "-- Select recipient --"); blank.value = ""; recipientSelect.append(blank);
      for (const entry of recipients) {
        const seen = recipientMap.get(entry.address);
        recipientMap.set(entry.address, seen ? {
          ...seen, provider: "", model: "", claude_bound: isClaudeRecipient(seen) || isClaudeRecipient(entry),
        } : entry);
      }
      const deliverable = a => !a.includes("%") && utf8Bytes(a) <= 128;
      for (const entry of recipientMap.values()) {
        if (!deliverable(entry.address)) continue;
        const claude = isClaudeRecipient(entry), opt = el("option", entry.label + (claude ? " [Claude-bound]" : ""));
        opt.value = entry.address; opt.dataset.claudeBound = claude ? "true" : "false"; recipientSelect.append(opt);
      }
      if (prev && deliverable(prev) && recipientMap.has(prev)) recipientSelect.value = prev;
      syncRecipientRestrictions();
    }
    function syncRenderedPayloads(forceWithhold) {
      const withhold = forceWithhold || isClaudeBoundView();
      for (const li of inboxList.children) {
        const msg = messageById.get(li.dataset.msgId), p = li.children[2];
        if (msg && msg.ml_tainted !== false && p) {
          p.textContent = withhold ? "[ML-tainted payload withheld in Claude-bound view]"
            : (msg.subject || "(no subject)") + " — " + (msg.body || "");
        }
      }
    }
    async function loadDirectory() {
      const dirGen = viewGen, seq = ++dirSeq, activeAtStart = currentActiveThreadId(), filterAtStart = toFilter.trim(), list = [];
      directoryVerified = false; mlIsolationEnabled = true;
      syncRecipientRestrictions(); syncRenderedPayloads(true);
      const [threadsRes, t3Res, delRes, profileRes, togglesRes] = await Promise.all([
        request(V1_ROUTES.getThreads + "?view=summary").catch(() => null),
        request(V1_ROUTES.getIntegrationsT3Threads).catch(() => null),
        request(V1_ROUTES.getDelegates + "?limit=" + DELEGATES_CAP).catch(() => null),
        request(v1Route("getThreadsIdProfile", "orbis:main-console")).catch(() => null),
        request(V1_ROUTES.getToggles).catch(() => null),
      ]);
      if (seq !== dirSeq) return false;
      if (dirGen !== viewGen || currentActiveThreadId() !== activeAtStart || toFilter.trim() !== filterAtStart) {
        directoryVerified = false; mlIsolationEnabled = true; syncRecipientRestrictions(); syncRenderedPayloads(true); return false;
      }
      const delItems = delRes?.delegates || delRes?.items;
      const nextMlIsolation = isMlIsolationEnabled(togglesRes);
      directoryVerified = false;
      let verified = isCompletePage(threadsRes, threadsRes?.threads, THREAD_SUMMARY_CAP)
        && isCompletePage(t3Res, t3Res?.threads, T3_THREADS_CAP)
        && isCompletePage(delRes, delItems, DELEGATES_CAP);
      const isProfileExcluded = (prof, expectedKey) => {
        if (!prof || typeof prof !== "object" || Array.isArray(prof) || prof.thread_key !== expectedKey) return true;
        const b = prof.bindings;
        if (!b || typeof b !== "object" || Array.isArray(b)) return true;
        const ex = b.ml_claude_excluded;
        return !(ex === undefined || ex === null || ex === false);
      };
      const nextSenderExcluded = isProfileExcluded(profileRes, "orbis:main-console");
      const addEntry = (item, prefix, provider) => {
        if (!item || typeof item.id !== "string" || !item.id.trim()) { verified = false; return; }
        const addr = prefix === "t3:" ? prefix + item.id : (item.id.startsWith(prefix) ? item.id : prefix + item.id);
        list.push({
          address: addr, label: (item.title || item.id) + " (" + addr + ")",
          provider: provider ?? (item.provider || ""), model: item.model || "",
          claude_bound: item.claude_bound === true, ml_claude_excluded: item.ml_claude_excluded === true,
        });
      };
      for (const t of Array.isArray(threadsRes?.threads) ? threadsRes.threads : []) {
        if (!t || typeof t.id !== "string" || !t.id.trim()) { verified = false; continue; }
        if (t.source !== "t3" && t.source !== "delegate") addEntry(t, "orbis:");
      }
      for (const t of Array.isArray(t3Res?.threads) ? t3Res.threads : []) addEntry(t, "t3:");
      for (const d of Array.isArray(delItems) ? delItems : []) {
        if (!d || typeof d.id !== "string" || !d.id.trim()) { verified = false; continue; }
        if (d.target_node || d.remote_id || (d.id.includes(":") && !d.id.startsWith("delegate:"))) continue;
        addEntry({...d, title: ""}, "delegate:");
      }
      const viewKeys = new Set();
      for (const raw of [activeAtStart, filterAtStart]) {
        if (!raw) continue;
        for (const e of list) {
          if (!e.address.startsWith("delegate:") && (e.address === raw || (!raw.includes(":") && e.address === "orbis:" + raw))) {
            viewKeys.add(e.address);
          }
        }
      }
      if (viewKeys.size) {
        const keys = [...viewKeys];
        const profs = await Promise.all(keys.map(k => k === "orbis:main-console"
          ? Promise.resolve(profileRes)
          : Promise.resolve().then(() => request(v1Route("getThreadsIdProfile", k))).catch(() => null)));
        if (seq !== dirSeq) return false;
        if (dirGen !== viewGen || currentActiveThreadId() !== activeAtStart || toFilter.trim() !== filterAtStart) {
          directoryVerified = false; mlIsolationEnabled = true; syncRecipientRestrictions(); syncRenderedPayloads(true); return false;
        }
        keys.forEach((k, i) => {
          if (isProfileExcluded(profs[i], k)) {
            for (const e of list) if (e.address === k) e.ml_claude_excluded = true;
          }
        });
      }
      senderMlExcluded = nextSenderExcluded;
      mlIsolationEnabled = nextMlIsolation;
      recipients = list; renderRecipients();
      directoryVerified = verified; syncRenderedPayloads(false);
      return true;
    }
    function renderMessageRow(msg) {
      messageById.set(msg.id, msg);
      const li = el("li"); li.dataset.msgId = msg.id;
      const tainted = msg.ml_tainted !== false;
      const claudeView = isClaudeBoundView();
      const withheld = tainted && claudeView;
      const header = el("div"), stateBadge = badge(msg.state);
      header.append(
        el("strong", "#" + msg.seq + " " + msg.id), " ",
        badge(msg.kind), " ", badge(msg.urgency || "queue"), " ", stateBadge,
      );
      if (tainted) header.append(" ", badge("ML-Tainted"));
      const meta = el("p", [
        "From " + msg.from + " -> " + msg.to,
        msg.ts,
        msg.reply_to ? "reply_to " + msg.reply_to : "",
        msg.refusal_reason ? "refusal: " + msg.refusal_reason : "",
      ].filter(Boolean).join(" · "));
      const payload = el("p", withheld
        ? "[ML-tainted payload withheld in Claude-bound view]"
        : (msg.subject || "(no subject)") + " — " + (msg.body || ""));
      const actions = el("div");
      const replyBtn = button("Reply", () => {
        replyToInput.value = msg.id;
        const sender = String(msg.from || "").trim();
        if (sender && !sender.includes("%") && utf8Bytes(sender) <= 128 && recipientMap.has(sender)) {
          recipientSelect.value = sender; customToInput.value = "";
        } else { recipientSelect.value = ""; customToInput.value = sender; }
        syncReplyTaint();
      });
      const ackBtn = button("Acknowledge", () => run(async () => {
        const acked = await request(v1Route("postMessagesIdAck", msg.id), "POST", {});
        const m = acked?.message;
        if (!m || typeof m !== "object" || m.id !== msg.id || m.state !== "acked") throw new Error("Invalid daemon acknowledgement response");
        msg.state = m.state; stateBadge.textContent = "[" + m.state + "]"; ackBtn.disabled = true;
        return "Acknowledged " + msg.id + " (" + m.state + ")";
      }));
      ackBtn.disabled = msg.state === "acked" || msg.state === "refused";
      actions.append(replyBtn, ackBtn);
      li.append(header, meta, payload, actions);
      return li;
    }

    function msgQuery(since, limit) {
      const p = new URLSearchParams({since: String(since), limit: String(limit)});
      if (toFilter) p.set("to", toFilter);
      if (includeRefused) p.set("include_refused", "true");
      return p.toString();
    }
    function staleView(gen, active) {
      if (gen === viewGen && currentActiveThreadId() === active) return false;
      invalidateInbox("Active thread changed; reload mailbox messages.", true);
      return true;
    }
    async function loadPage(reconcileTo = null, claudeView = isClaudeBoundView()) {
      if (currentActiveThreadId() !== lastActiveThreadId) invalidateInbox(null, true);
      const gen = viewGen, active = lastActiveThreadId, reconcile = reconcileTo !== null;
      let nextSince = reconcile ? 0 : cursor, data = null, seenDisc = null, seenLatest = 0, retries = 0, pages = 0;
      const collected = [];
      const hasDrift = (d, l) => (seenDisc !== null && d > seenDisc) || (seenLatest > 0 && l !== seenLatest);
      const validPage = (p, min) => Array.isArray(p?.messages) && typeof p.has_more === "boolean" && Number.isSafeInteger(p.next_since) && p.next_since >= min
        && (!p.has_more || p.next_since > min)
        && !p.messages.some(m => !m || typeof m !== "object" || Array.isArray(m) || typeof m.id !== "string" || !m.id.trim()
          || !Number.isSafeInteger(m.seq) || m.seq <= min || m.seq > p.next_since || !matchesTo(toFilter, m.to));
      try {
        do {
          data = await request(V1_ROUTES.getMessages + "?" + msgQuery(nextSince, PAGE_LIMIT));
          if (staleView(gen, active)) return "Mailbox view changed; discarded stale page";
          if (!validPage(data, nextSince)) throw new Error("Invalid mailbox page");
          const disc = Number(data.discarded_through) || 0, latest = Number(data.latest_sequence) || 0;
          if (!reconcile && cursor > 0 && (disc > lastDiscarded || (lastLatest > 0 && latest !== lastLatest) || replyToInput.value.trim())) {
            return await loadPage(data.next_since, claudeView);
          }
          if (reconcile && pages > 0 && hasDrift(disc, latest)) {
            seenDisc = disc; seenLatest = latest;
            if (retries < 2) { retries++; nextSince = 0; collected.length = 0; pages = 0; continue; }
            throw new Error("Mailbox changed during reconciliation; retry refresh");
          } else if (pages === 0) { seenDisc = disc; seenLatest = latest; }
          pages++;
          for (const msg of data.messages) collected.push(msg);
          if (reconcile && data.has_more === true && data.next_since < reconcileTo && data.next_since > nextSince) {
            nextSince = data.next_since; continue;
          }
          const replyId = replyToInput.value.trim(), rIdx = pages > 1 && replyId ? collected.findIndex(m => m.id === replyId) : -1;
          if (rIdx >= 0 && !data.messages.some(m => m.id === replyId)) {
            const rSince = Math.max(0, collected[rIdx].seq - 1), chk = await request(V1_ROUTES.getMessages + "?" + msgQuery(rSince, 1));
            if (staleView(gen, active)) return "Mailbox view changed; discarded stale page";
            if (!validPage(chk, rSince)) throw new Error("Invalid mailbox page");
            const cDisc = Number(chk.discarded_through) || 0, cLatest = Number(chk.latest_sequence) || 0;
            if (hasDrift(cDisc, cLatest)) {
              seenDisc = cDisc; seenLatest = cLatest;
              if (retries < 2) { retries++; nextSince = 0; collected.length = 0; pages = 0; continue; }
              throw new Error("Mailbox changed during reconciliation; retry refresh");
            }
            if (!chk.messages.some(m => m.id === replyId)) collected.splice(rIdx, 1);
          }
          break;
        } while (true);
      } catch (err) { invalidateInbox("Mailbox load failed; reload mailbox messages.", false); syncReplyTaint(); throw err; }
      if (reconcile) { inboxList.replaceChildren(); messageById.clear(); }
      for (const msg of collected) if (!messageById.has(msg.id)) inboxList.append(renderMessageRow(msg));
      cursor = data.next_since; renderedClaudeView = claudeView;
      lastDiscarded = Number(data.discarded_through) || 0; lastLatest = Number(data.latest_sequence) || 0;
      nextBtn.disabled = data.has_more !== true; syncReplyTaint();
      discardedNotice.hidden = !(lastDiscarded > 0);
      if (lastDiscarded > 0) discardedNotice.textContent = "Older messages discarded through sequence " + lastDiscarded + ".";
      inboxSummary.textContent = cursor === 0 && !collected.length ? "No mailbox messages."
        : "Read through seq " + cursor + (nextBtn.disabled ? " (end of inbox)." : " (more messages available).");
      return collected.length + " messages loaded";
    }
    filterForm.addEventListener("submit", event => {
      event.preventDefault();
      run(() => { toFilter = toFilterInput.value.trim(); includeRefused = refusedToggle.checked; invalidateInbox(); return verifyAndLoad("next"); });
    });
    if (typeof host.addEventListener === "function") host.addEventListener("fw:active-thread-changed", () => {
      if (currentActiveThreadId() !== lastActiveThreadId) invalidateInbox("Active thread changed; reload mailbox messages.", true);
      else {
        resetIsolationState();
        syncRecipientRestrictions();
        syncRenderedPayloads(true);
      }
    });
    bodyInput.addEventListener("input", updateByteCounter);
    mlToggle.addEventListener("change", syncRecipientRestrictions);
    replyToInput.addEventListener("input", syncReplyTaint);
    recipientSelect.addEventListener("change", () => { if (recipientSelect.value) customToInput.value = ""; });
    customToInput.addEventListener("input", () => { if (customToInput.value.trim()) recipientSelect.value = ""; });
    composeForm.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        refusalNotice.hidden = true;
        const target = customToInput.value.trim() || recipientSelect.value.trim();
        if (!target) throw new Error("Recipient is required");
        if (utf8Bytes(subjectInput.value.trim()) > 256) throw new Error("Subject exceeds 256 UTF-8 byte cap");
        if (utf8Bytes(bodyInput.value) > MAX_BODY_BYTES) throw new Error("Body exceeds 4096 UTF-8 byte cap");
        syncReplyTaint();
        const tainted = effectiveMlTainted(), known = resolveRecipient(target);
        const drifted = currentActiveThreadId() !== lastActiveThreadId;
        const restrict = (mlIsolationEnabled || drifted) && tainted;
        if (restrict && ((known && isClaudeRecipient(known)) || isClaudeText(target))) {
          throw new Error("Claude-bound recipient is disabled for ML-tainted messages");
        }
        if (restrict && (!directoryVerified || drifted) && !target.includes(":")) {
          throw new Error("Directory incomplete; use an explicit recipient address for ML-tainted messages");
        }
        const payload = {
          to: target, kind: kindSelect.value || "note", urgency: urgencySelect.value || "queue",
          subject: subjectInput.value.trim(), body: bodyInput.value,
          refs: splitRefs(refsInput.value), ml_tainted: tainted,
        };
        if (replyToInput.value.trim()) payload.reply_to = replyToInput.value.trim();
        const outcome = await sendPost(V1_ROUTES.postMessages, payload);
        if (outcome.refused) {
          const code = outcome.data?.error?.code || "claude_ml_context_excluded", rid = outcome.data?.receipt?.id || "unknown";
          refusalNotice.textContent = "Delivery refused (" + code + ") · scrubbed receipt " + rid;
          refusalNotice.hidden = false; return "Refused: " + code + " (" + rid + ")";
        }
        const sent = outcome.data?.message, sentId = typeof sent?.id === "string" ? sent.id.trim() : "";
        const sentTo = typeof sent?.to === "string" ? sent.to.trim() : "";
        const okTo = target.includes(":") ? sentTo === target : [target, "delegate:" + target, "orbis:" + target].includes(sentTo);
        if (!sentId || !okTo) throw new Error("Invalid daemon send response");
        subjectInput.value = bodyInput.value = replyToInput.value = refsInput.value = customToInput.value = "";
        replyMlTainted = false; updateByteCounter(); syncRecipientRestrictions();
        return "Sent " + sentId;
      });
    });

    async function verifyAndLoad(mode) {
      if (currentActiveThreadId() !== lastActiveThreadId) invalidateInbox(null, true);
      if (!(await loadDirectory()) || currentActiveThreadId() !== lastActiveThreadId) {
        if (currentActiveThreadId() !== lastActiveThreadId) invalidateInbox("Active thread changed; reload mailbox messages.", true);
        return "Mailbox view changed; discarded stale refresh";
      }
      const prevCursor = cursor;
      if (prevCursor > 0 && isClaudeBoundView() !== renderedClaudeView) { invalidateInbox(); return loadPage(0); }
      return loadPage(mode === "refresh" ? prevCursor : null);
    }

    updateByteCounter();
    return () => verifyAndLoad("refresh");
  });
})(window);
