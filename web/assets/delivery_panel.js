/* Message delivery panel, mounted inside the Wake Router card by ops_panels.js.
   Shows delivery states, dead targets, active holds and the loop guard limits.
   DOM createElement/textContent only. A value the daemon could not read is shown
   as unknown, never as 0 or as an empty list. */
(function () {
  "use strict";

  const UNKNOWN = "\u2014";
  const PAGE_SIZE = 20;
  const STATES = Object.freeze([
    ["unconfirmed", "Unconfirmed"], ["dead_letter", "Stopped"], ["retry_wait", "Waiting to retry"],
    ["pending", "Pending"], ["attempting", "Sending"], ["delivered", "Delivered"], ["cancelled", "Cancelled"]
  ]);
  const STATE_LABELS = Object.freeze(Object.fromEntries(STATES));
  const CODES = Object.freeze({
    offline: "T3 is offline",
    waiting_for_answer: "Thread is waiting for an answer",
    not_authorized: "Sending is not allowed for this thread",
    thread_archived: "Thread is archived",
    thread_deleted: "Thread was deleted",
    project_archived: "Project is archived",
    project_deleted: "Project was deleted",
    restricted: "Restricted content cannot be sent",
    not_sendable: "Message cannot be sent",
    request_conflict: "T3 holds a different message for this request",
    unconfirmed: "T3 did not confirm the message",
    send_failed: "Send failed",
    owner_lost: "Orbis stopped during the send",
    auth_hold: "Paused until the provider account works",
    expired: "Too old to send",
    message_gone: "Message was read or removed",
    discarded: "Discarded by the operator",
    superseded: "Replaced by a newer attempt"
  });
  const ERRORS = Object.freeze({
    duplicate_risk: "This message may already have arrived.",
    invalid_delivery_state: "This delivery changed. Refresh and try again.",
    delivery_superseded: "A newer attempt already exists.",
    message_gone: "The message was already read or removed.",
    delivery_not_found: "This delivery no longer exists.",
    delivery_ledger_unavailable: "The delivery ledger cannot be read.",
    invalid_loop_guard: "A limit is outside its allowed range.",
    operator_required: "Only the operator can do this."
  });
  const LIMITS = Object.freeze([
    ["max_chain_hops", "Replies in one chain", 1, 1000],
    ["chain_window_s", "Chain window (seconds)", 10, 86400],
    ["max_identical_payloads", "Identical messages", 1, 100],
    ["repeat_window_s", "Repeat window (seconds)", 10, 86400],
    ["auth_hold_s", "Account hold (seconds)", 10, 86400]
  ]);

  function el(tag, props, children) {
    if (typeof window !== "undefined" && typeof window.fwElProps === "function") return window.fwElProps(tag, props, children);
    const node = Object.assign(document.createElement(tag), props || null);
    for (const child of children || []) if (child != null) node.append(child);
    return node;
  }
  const mono = text => el("span", { className: "mono", textContent: text });
  const note = text => el("div", { className: "live-empty-note", textContent: text });
  const row = (text, actions) => el("div", { className: "list-row" }, [mono(text), ...(actions || [])]);
  function btn(text, onClick, extra) {
    const node = el("button", Object.assign({ type: "button", className: "mini-btn", textContent: text }, extra));
    node.addEventListener("click", onClick);
    return node;
  }
  const known = (map, key) => (Object.prototype.hasOwnProperty.call(map, key) ? map[key] : null);
  const count = value => (Number.isSafeInteger(value) && value >= 0 ? String(value) : UNKNOWN);
  const when = ms => (Number.isFinite(ms) ? new Date(ms).toLocaleString() : UNKNOWN);

  function errorText(err) {
    const text = known(ERRORS, err && err.code);
    if (text) return text;
    if (err && err.status) return "Unavailable (HTTP " + err.status + (err.code ? ": " + err.code : "") + ")";
    return "Unavailable (" + ((err && err.message) || "network_error") + ")";
  }

  async function request(url, method, payload) {
    const headers = {};
    let body;
    if (payload !== undefined) {
      headers["Content-Type"] = "application/json";
      body = JSON.stringify(payload);
    }
    const send = window.fwPrivateFetch || fetch;
    const res = await send(url, {
      method: method || "GET", credentials: "same-origin", redirect: "error", cache: "no-store", headers, body
    });
    let data = null;
    try { data = await res.json(); } catch (_) { data = null; }
    if (!res.ok) {
      const code = data && data.error && data.error.code ? String(data.error.code) : "";
      throw Object.assign(new Error(code || "HTTP " + res.status), { status: res.status, code });
    }
    return data;
  }

  async function generatedRoutes() {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    return V1_ROUTES;
  }

  /** Add the panel to `host`. `loadRoutes` is replaceable for tests. */
  function mount(host, loadRoutes) {
    if (!host) return null;
    const routes = loadRoutes || generatedRoutes;
    let before = null;
    let generation = 0;
    let dirty = false;

    const status = el("div", { className: "stack", id: "fwDeliveryStatus", role: "status" });
    const counts = el("div", { className: "stack", id: "fwDeliveryCounts" }, [note("Loading deliveries\u2026")]);
    const list = el("div", { className: "stack", id: "fwDeliveryList" });
    const pages = el("div", { className: "list-row", id: "fwDeliveryPages" });
    const targets = el("div", { className: "stack", id: "fwDeadTargets" });
    const holds = el("div", { className: "stack", id: "fwDeliveryHolds" });
    const filter = el("select", { id: "fwDeliveryFilter", ariaLabel: "Delivery state" }, [
      el("option", { value: "", textContent: "All deliveries" }),
      ...STATES.map(([value, label]) => el("option", { value, textContent: label }))
    ]);
    filter.addEventListener("change", () => { before = null; return load(); });

    const inputs = {};
    const save = btn("Save limits", saveLimits, { id: "fwLoopGuardSave", disabled: true });
    const guard = el("div", { className: "stack", id: "fwLoopGuard" }, LIMITS.map(([key, label, min, max]) => {
      const input = el("input", { type: "number", min, max, step: 1, disabled: true, ariaLabel: label });
      input.addEventListener("input", () => { dirty = true; });
      inputs[key] = input;
      return el("label", { className: "list-row" }, [mono(label), input]);
    }));
    guard.append(el("div", { className: "list-row" }, [save]));

    const section = el("section", { className: "stack", id: "fwDeliveryPanel", ariaLabel: "Message delivery" }, [
      el("div", { className: "list-row" }, [mono("Message delivery"), filter]),
      status, counts, list, pages, mono("Closed targets"), targets,
      mono("Account holds"), holds, mono("Loop guard"), guard
    ]);
    host.append(section);

    const say = text => status.replaceChildren(...(text ? [note(text)] : []));

    /** Run one action, then refresh. The result message stays visible. */
    async function act(button, work, done) {
      button.disabled = true;
      let text = done;
      try { await work(await routes()); } catch (err) { text = errorText(err); }
      button.disabled = false;
      await load();
      say(text);
    }

    function replay({ id }, accept, button) {
      return act(button, V1_ROUTES => request(
        V1_ROUTES.postMessagesDeliveriesIdReplay.replace("{id}", encodeURIComponent(id)), "POST",
        { accept_possible_duplicate: accept }
      ), "Queued to send again.");
    }

    function deliveryRow(entry) {
      const { id } = entry;
      const state = known(STATE_LABELS, entry.state) || String(entry.state || UNKNOWN);
      const reason = entry.last_code ? known(CODES, entry.last_code) || String(entry.last_code) : null;
      const retry = entry.state === "retry_wait" || entry.state === "pending" ? entry.next_attempt_ms : null;
      const text = [
        String(entry.target || UNKNOWN), state, reason, "attempts " + count(entry.attempts),
        entry.possible_duplicate ? "may be a duplicate" : null,
        Number.isFinite(retry) ? "next " + when(retry) : "updated " + when(entry.updated_ms)
      ].filter(Boolean).join(" \u00b7 ");
      const actions = el("span");
      const buttons = () => {
        const nodes = [];
        if (entry.state === "unconfirmed") nodes.push(btn("Send again\u2026", confirmDuplicate));
        if (entry.state === "dead_letter") {
          nodes.push(btn("Send again", event => replay(entry, false, event.target)));
        }
        if (["pending", "retry_wait", "unconfirmed", "dead_letter"].includes(entry.state)) {
          nodes.push(btn("Discard", event => act(event.target, V1_ROUTES => request(
            V1_ROUTES.postMessagesDeliveriesIdDiscard.replace("{id}", encodeURIComponent(id)), "POST", {}
          ), "Delivery discarded.")));
        }
        actions.replaceChildren(...nodes);
      };
      function confirmDuplicate() {
        actions.replaceChildren(
          mono("This message may already have arrived."),
          btn("Send anyway", event => replay(entry, true, event.target)),
          btn("Keep waiting", buttons)
        );
      }
      buttons();
      return row(text, [actions]);
    }

    function showDeliveries(data) {
      if (!data || !Array.isArray(data.deliveries) || !data.counts) throw new Error("invalid_deliveries_payload");
      counts.replaceChildren(row(STATES.map(([key, label]) => label + " " + count(data.counts[key])).join(" \u00b7 ")));
      if (data.ledger !== "ok") {
        list.replaceChildren(note("The delivery ledger cannot be read. Messages are still sent, but their state is unknown."));
        pages.replaceChildren();
        return;
      }
      list.replaceChildren(...(data.deliveries.length ? data.deliveries.map(deliveryRow) : [note("No deliveries to show.")]));
      pages.replaceChildren(
        ...(before == null ? [] : [btn("Newest", () => { before = null; return load(); })]),
        ...(Number.isSafeInteger(data.next_before)
          ? [btn("Older", () => { before = data.next_before; return load(); })] : [])
      );
    }

    function showTargets(data) {
      if (!data || !Array.isArray(data.targets)) return targets.replaceChildren(note("Closed targets are unknown."));
      if (!data.targets.length) return targets.replaceChildren(note("No closed targets."));
      const clear = (button, body) => act(button, V1_ROUTES => request(V1_ROUTES.postMessagesDeadTargetsClear, "POST", body),
        "Cleared. The next message checks the target again.");
      targets.replaceChildren(...data.targets.map(entry => row(
        String(entry.target) + " \u00b7 " + (known(CODES, entry.code) || String(entry.code)),
        [btn("Clear", event => clear(event.target, { target: entry.target }))]
      )), row("", [btn("Clear all", event => clear(event.target, {}))]));
    }

    function showGuard(data) {
      const settings = data && data.settings;
      for (const [key] of LIMITS) {
        inputs[key].disabled = !settings;
        if (!settings) inputs[key].value = "";
        else if (!dirty) inputs[key].value = String(settings[key]);
      }
      if (!settings) dirty = false;
      save.disabled = !settings;
      if (!data || !Array.isArray(data.holds)) holds.replaceChildren(note("Account holds are unknown."));
      else if (!data.holds.length) holds.replaceChildren(note("No account holds."));
      else {
        holds.replaceChildren(...data.holds.map(hold => row(
          (hold.target === "*" ? "All " + hold.provider + " threads" : hold.target + " \u00b7 " + hold.provider)
          + " \u00b7 " + (hold.reason === "billing" ? "billing problem" : "sign-in problem") + " \u00b7 until " + when(hold.until_ms)
        )));
      }
    }

    function saveLimits() {
      const body = {};
      for (const [key, label, min, max] of LIMITS) {
        const text = String(inputs[key].value).trim();
        const value = text === "" ? NaN : Number(text);
        if (!Number.isInteger(value) || value < min || value > max) {
          say(label + " must be a whole number from " + min + " to " + max + ".");
          return undefined;
        }
        body[key] = value;
      }
      return act(save, async V1_ROUTES => {
        await request(V1_ROUTES.putMessagesLoopGuard, "PUT", body);
        dirty = false;
      }, "Limits saved.");
    }

    /** Refresh every part. One failed part does not hide the others. */
    async function load() {
      const mine = ++generation;
      let V1_ROUTES;
      try { V1_ROUTES = await routes(); } catch (err) { say(errorText(err)); return; }
      const query = "?limit=" + PAGE_SIZE + (filter.value ? "&state=" + encodeURIComponent(filter.value) : "")
        + (before == null ? "" : "&before=" + before);
      const [deliveries, dead, loop] = await Promise.allSettled([
        request(V1_ROUTES.getMessagesDeliveries + query), request(V1_ROUTES.getMessagesDeadTargets), request(V1_ROUTES.getMessagesLoopGuard)
      ]);
      if (mine !== generation) return;
      say("");
      try {
        if (deliveries.status === "rejected") throw deliveries.reason;
        showDeliveries(deliveries.value);
      } catch (err) {
        counts.replaceChildren(note("Deliveries: " + errorText(err)));
        list.replaceChildren();
        pages.replaceChildren();
      }
      showTargets(dead.status === "fulfilled" ? dead.value : null);
      showGuard(loop.status === "fulfilled" ? loop.value : null);
    }

    return Object.freeze({ section, load });
  }

  window.fwDeliveryPanel = Object.freeze({ mount });
})();
