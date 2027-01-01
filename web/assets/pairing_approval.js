/* Daemon-side pairing UI: the approval prompt opened by a page that asked to
 * connect (?pair=<grant id>) and the Settings list of connected browsers and phones. */
(function () {
  "use strict";
  const domHelpers = typeof module !== "undefined" && module.exports ? require("./dom_helpers.js") : null;

  const APPROVED_MESSAGE = "orbis-pairing-approved";
  const DENIED_MESSAGE = "orbis-pairing-denied";
  const GRANT_ID_RE = /^[A-Za-z0-9_-]{8,128}$/;
  const PROMPT_ID = "fwPairingPrompt";
  const CARD_ID = "fwPairedBrowsersCard";
  const MS_PER_S = 1000;
  const S_PER_DAY = 86400;

  function grantIdFromSearch(search) {
    const id = new URLSearchParams(String(search || "")).get("pair") || "";
    return GRANT_ID_RE.test(id) ? id : "";
  }

  function describeSession(session, now) {
    const kind = session.remembered ? "Remembered" : "This session only";
    if (session.remembered || !session.expires_at) return kind;
    const left = Math.max(0, Math.round((session.expires_at * MS_PER_S - now) / 3600000));
    return kind + " · ends in about " + left + " h";
  }

  function describeDevice(device, now) {
    const days = seconds => Math.max(0, Math.round(seconds / S_PER_DAY));
    const nowS = now / MS_PER_S;
    const idle = days(nowS - device.last_used_at);
    return "Phone app · used " + (idle ? idle + " d ago" : "today")
      + " · ends in " + days(device.expires_at - nowS) + " d" + (device.fixed_expiry ? "" : " unless used");
  }

  // The generated route stays the first argument so tools/feature_reality can follow each call.
  function request(route, base, init, fetchImpl) {
    const url = base ? base + route : route;
    if (fetchImpl) return fetchImpl(url, init);
    return fetch(url, init);
  }

  function api(V1_ROUTES, fetchImpl) {
    return {
      sessions: (base, init) => request(V1_ROUTES.getPairingSessions, base, init, fetchImpl),
      approve: (base, init) => request(V1_ROUTES.postPairingApprove, base, init, fetchImpl),
      disconnect: (base, init) => request(V1_ROUTES.postPairingDisconnect, base, init, fetchImpl),
    };
  }

  function createController(env) {
    const win = env.window;
    const doc = env.document;
    const calls = env.api || api(env.routes, env.fetch);
    const authHeaders = () => (win.fwPairing?.authHeaders ? win.fwPairing.authHeaders() : {});

    const fwTextClass = (win && win.fwElTextClass) || domHelpers?.fwElTextClass;
    const el = (tag, text, className) => typeof fwTextClass === "function"
      ? fwTextClass(tag, text, className, doc)
      : Object.assign(doc.createElement(tag), text != null ? { textContent: String(text) } : null, className ? { className } : null);

    function button(id, label, onClick, className) {
      const btn = el("button", label, className || "mini-btn");
      btn.id = id;
      btn.type = "button";
      btn.onclick = onClick;
      return btn;
    }

    async function call(send, body) {
      const resp = await send("", {
        method: body ? "POST" : "GET", credentials: "same-origin", cache: "no-store",
        headers: body ? { ...authHeaders(), "Content-Type": "application/json" } : authHeaders(),
        body: body ? JSON.stringify(body) : undefined,
      });
      const data = await resp.json().catch(() => ({}));
      return { ok: resp.ok, status: resp.status, data, code: data?.error?.code || "" };
    }

    function reply(grant, message) {
      // The token goes only to the exact origin that asked; any other opener gets nothing.
      try { win.opener?.postMessage({ ...message, grant_id: grant.grant_id }, grant.origin); } catch (_) {}
    }

    async function showPrompt() {
      const grantId = grantIdFromSearch(win.location?.search);
      if (!grantId || doc.getElementById(PROMPT_ID)) return null;
      const box = el("section", null, "setting-group");
      box.id = PROMPT_ID;
      box.setAttribute("role", "dialog");
      box.setAttribute("aria-label", "Approve connection");
      box.style.cssText = "position:fixed;inset:0;z-index:9500;margin:auto;max-width:420px;height:fit-content;"
        + "padding:18px;display:flex;flex-direction:column;gap:12px;";
      doc.body.appendChild(box);
      const status = el("div", "Checking the request…", "setting-desc");
      status.id = "fwPairingPromptStatus";
      status.setAttribute("role", "status");
      box.append(el("div", "Connect a page to Orbis", "setting-group-label"), status);

      const listed = await call(calls.sessions).catch(() => null);
      if (!listed) {
        status.textContent = "Orbis did not answer. Close this window and press Connect again.";
        return box;
      }
      if (listed.status === 401 || listed.status === 403) {
        status.textContent = "Sign in to Orbis in this window first, then press Connect again on the other page.";
        return box;
      }
      const grant = (listed.data.pending || []).find(g => g.grant_id === grantId);
      if (!grant) {
        status.textContent = "This request expired or was already answered. Press Connect again on the other page.";
        return box;
      }

      const origin = el("div", grant.origin, "tag mono");
      origin.id = "fwPairingPromptOrigin";
      const rememberLabel = el("label", null, "setting-desc");
      const remember = el("input");
      remember.id = "fwPairingPromptRemember";
      remember.type = "checkbox";
      remember.checked = !!grant.remember;
      rememberLabel.append(remember, el("span", " Remember this connection"));
      const actions = el("div");
      actions.style.cssText = "display:flex;gap:8px;";
      const finish = text => {
        status.textContent = text;
        actions.hidden = true;
      };
      const approve = button("fwPairingApproveBtn", "Approve", async () => {
        approve.disabled = true;
        const out = await call(calls.approve, { grant_id: grantId, remember: !!remember.checked })
          .catch(() => null);
        if (!out || !out.ok) {
          approve.disabled = false;
          status.textContent = "Could not approve (" + (out?.code || "no answer from Orbis") + ").";
          return;
        }
        reply(grant, {
          type: APPROVED_MESSAGE, token: out.data.token, session_id: out.data.session_id,
          remembered: out.data.remembered, expires_at: out.data.expires_at ?? null,
        });
        finish("Connected. You can close this window.");
        if (win.opener) win.close?.();
      }, "keycap-btn is-accent");
      const deny = button("fwPairingDenyBtn", "Don't connect", () => {
        reply(grant, { type: DENIED_MESSAGE });
        finish("Not connected. The request expires on its own in two minutes.");
        if (win.opener) win.close?.();
      }, "keycap-btn");
      actions.append(approve, deny);
      status.textContent = "This page is asking to use Orbis on this computer. Approve only if the address "
        + "is the page you just pressed Connect on.";
      box.append(origin, rememberLabel, actions);
      return box;
    }

    async function refreshCard() {
      const list = doc.getElementById("fwPairedBrowsersList");
      const badge = doc.getElementById("fwPairedBrowsersBadge");
      if (!list || !badge) return;
      const out = await call(calls.sessions).catch(() => null);
      if (!out || !out.ok) {
        badge.textContent = "unknown";
        const why = out && (out.status === 401 || out.status === 403)
          ? "Sign in to see connected browsers and phones." : "Orbis did not answer.";
        list.replaceChildren(el("div", why, "setting-desc"));
        return;
      }
      const listed = key => (Array.isArray(out.data[key]) ? out.data[key] : []);
      const now = Date.now();
      const rows = [
        ...listed("sessions").map(s => ({ id: s.session_id, name: s.origin, detail: describeSession(s, now) })),
        ...listed("devices").map(d => ({ id: d.device_id, name: d.name, detail: describeDevice(d, now) })),
      ];
      badge.textContent = String(rows.length);
      if (!rows.length) {
        list.replaceChildren(el("div", "No pages or phones are connected.", "setting-desc"));
        return;
      }
      list.replaceChildren(...rows.map(({ id, name, detail }) => {
        const row = el("div", null, "setting-row");
        row.dataset.sessionId = id;
        const text = el("div");
        text.append(el("div", name, "mono"), el("div", detail, "setting-desc"));
        const btn = button("", "Disconnect", async () => {
          btn.disabled = true;
          await call(calls.disconnect, { session_id: id }).catch(() => null);
          await refreshCard();
        });
        btn.setAttribute("aria-label", "Disconnect " + name);
        row.append(text, btn);
        return row;
      }));
    }

    function mountCard() {
      const page = doc.getElementById("settingsPageEngine");
      if (!page || doc.getElementById(CARD_ID)) return null;
      const card = el("div", null, "setting-group");
      card.id = CARD_ID;
      const head = el("div", null, "setting-row");
      const label = el("div", "Connected browsers and phones", "setting-group-label");
      label.style.margin = "0";
      const badge = el("span", "Checking…", "tag mono");
      badge.id = "fwPairedBrowsersBadge";
      head.append(label, badge, button("fwPairedBrowsersRefreshBtn", "Refresh", refreshCard));
      const desc = el("div", "Pages you approved and phones you paired. Phones stay paired after an update. "
        + "Disconnect takes effect immediately. Orbis keeps no copy of their access keys.", "setting-desc");
      const list = el("div");
      list.id = "fwPairedBrowsersList";
      card.append(head, desc, list);
      page.appendChild(card);
      (win.fwWhenShown || ((_, run) => run()))(card, refreshCard);
      return card;
    }

    return { showPrompt, mountCard, refreshCard };
  }

  const exported = {
    APPROVED_MESSAGE, DENIED_MESSAGE, grantIdFromSearch, describeSession, describeDevice, createController,
  };
  if (typeof module !== "undefined" && module.exports) module.exports = exported;

  if (typeof window !== "undefined" && typeof document !== "undefined") {
    import("./generated/v1-routes.js").then(({ V1_ROUTES }) => {
      const controller = createController({ window, document, api: api(V1_ROUTES) });
      window.fwPairingApproval = controller;
      const begin = () => {
        controller.mountCard();
        controller.showPrompt();
        window.addEventListener("fw:pairing-connected", () => controller.refreshCard());
      };
      if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", begin, { once: true });
      else begin();
    });
  }
})();
