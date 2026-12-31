// This computer's signing key, pinned peer keys and signature enforcement.
// Everything shown comes from the last successful read; a failed read shows nothing.
// Daemon strings only ever reach the page as text.
(() => {
  "use strict";
  const MAX_OVERLAP_SECS = 24 * 60 * 60;
  const MS_PER_SEC = 1000;
  const HEX_PATTERN = "[0-9a-fA-F]{64}";
  const KEY_STATES = ["active", "retiring", "revoked"];

  const isObj = value => !!value && typeof value === "object" && !Array.isArray(value);
  const strings = (value, keys) => keys.every(key => typeof value[key] === "string");
  const PUBLIC_KEY = new RegExp("^" + HEX_PATTERN + "$");
  const isPublicKey = value => typeof value === "string" && PUBLIC_KEY.test(value);
  const isKey = key => isObj(key) && typeof key.key_id === "string" && isPublicKey(key.public_key_hex) &&
    KEY_STATES.includes(key.state) && (key.valid_until_secs == null || typeof key.valid_until_secs === "number");
  // The staged key ID and public key are both present or both absent.
  const isIdentity = id => isObj(id) && strings(id, ["peer_id", "active_key_id"]) && isPublicKey(id.public_key_hex) &&
    ((id.staged_key_id == null && id.staged_public_key_hex == null) ||
      (typeof id.staged_key_id === "string" && isPublicKey(id.staged_public_key_hex)));
  const isPeer = peer => isObj(peer) && typeof peer.peer_id === "string" && typeof peer.revoked === "boolean" &&
    (peer.label == null || typeof peer.label === "string") && Array.isArray(peer.keys) && peer.keys.every(isKey);

  function parse(raw) {
    if (!isObj(raw) || (raw.mode !== "observe" && raw.mode !== "require") ||
      !(raw.identity === null || isIdentity(raw.identity)) ||
      !Array.isArray(raw.trusted_peers) || !raw.trusted_peers.every(isPeer) ||
      !Array.isArray(raw.recent_failures) || !raw.recent_failures.every(f => isObj(f) &&
        typeof f.at_secs === "number" && strings(f, ["code", "reason", "method", "path", "mode"]))) {
      throw new Error("invalid_peer_identity_reply");
    }
    return raw;
  }

  function keyStatus(peer, key, nowSecs) {
    if (peer.revoked || key.state === "revoked") return "revoked";
    // valid_until_secs is exclusive, and a retiring key without one is not known to be accepted.
    if (key.state === "retiring") {
      if (key.valid_until_secs == null) return "retiring (expiry unknown)";
      if (key.valid_until_secs <= nowSecs) return "expired";
    }
    return key.state;
  }

  // The daemon lowercases peer IDs and public keys.
  const findPeer = (view, peerId) => view.trusted_peers.find(peer => peer.peer_id === peerId.toLowerCase());
  const hasActiveKey = (view, peerId, hex) => {
    const peer = findPeer(view, peerId);
    return !!peer && !peer.revoked &&
      peer.keys.some(key => key.state === "active" && key.public_key_hex.toLowerCase() === hex.toLowerCase());
  };

  // One controller per container, kept across close and reopen so a pending change reports to the live panel.
  function create(container, {routes, fetch: send = (...args) => window.fetch(...args),
    confirm: ask = message => window.confirm(message)}) {
    const doc = container.ownerDocument;
    let busy = false;
    let opened = false;
    let reading = 0;

    function element(tag, text, className) {
      const node = doc.createElement(tag);
      if (text) node.textContent = text;
      if (className) node.className = className;
      return node;
    }
    function button(title, handler, label) {
      const node = element("button", title, "mini-btn");
      node.type = "button";
      if (label) node.setAttribute("aria-label", label);
      node.onclick = handler;
      return node;
    }

    const status = element("p", "", "lane-sub");
    status.setAttribute("role", "status");
    const body = element("div", "", "stack");
    body.style.overflowWrap = "anywhere";

    async function request(url, method, payload) {
      const options = {method: method || "GET", credentials: "same-origin", cache: "no-store", redirect: "error"};
      if (method) Object.assign(options, {headers: {"Content-Type": "application/json"}, body: JSON.stringify(payload)});
      const response = await send(url, options);
      const reply = await response.json().catch(() => null);
      if (!response.ok) {
        const code = isObj(reply?.error) ? reply.error.code : reply?.error;
        throw new Error(typeof code === "string" ? code : "HTTP " + response.status);
      }
      return reply;
    }

    // Resolves to what this read returned. Only the newest read of an open panel is drawn.
    async function load() {
      const current = ++reading;
      let view = null;
      try { view = parse(await request(routes.getPeersIdentity)); } catch { view = null; }
      if (current !== reading) return view;
      if (view) render(view);
      else {
        body.replaceChildren(element("p", "Peer identity is unavailable. No key or peer is shown as trusted.", "lane-sub"),
          button("Retry", load));
      }
      return view;
    }

    // Success is reported only when a read made after the change shows it.
    async function change(url, method, payload, done, confirms) {
      if (busy) return false;
      busy = true;
      status.textContent = "Saving…";
      try {
        let sent = false;
        try {
          await request(url, method, payload);
          sent = true;
        } catch (error) {
          status.textContent = "Change not confirmed: " + error.message;
        }
        // A closed panel reads again when it is next opened.
        if (!opened) return false;
        const pending = load();
        const mine = reading;
        const after = await pending;
        // A close, reopen or newer read supersedes this one, so it reports nothing.
        if (mine !== reading) {
          if (status.textContent === "Saving…") status.textContent = "";
          return false;
        }
        if (!sent) return false;
        const confirmed = !!after && confirms(after);
        status.textContent = confirmed ? done : after
          ? "Change not confirmed: the daemon's state does not show it."
          : "Change sent, but reading it back failed. Do not assume it applied.";
        return confirmed;
      } finally { busy = false; }
    }

    const host = (action, confirms, peer_id = null) =>
      change(routes.postPeersIdentityHost, "POST", {action, peer_id}, "Host key " + action + " done.", confirms);

    async function copy(text) {
      try {
        await window.navigator.clipboard.writeText(text);
        status.textContent = "Public key copied.";
      } catch { status.textContent = "Copy failed. Select the key and copy it manually."; }
    }

    function revoke(peer_id, key_id) {
      const target = key_id ? "key " + key_id + " of " + peer_id : "peer " + peer_id + " and all of its keys";
      if (!ask("Revoke " + target + "? This takes effect immediately.")) return;
      return change(routes.postPeersIdentityRevoke, "POST", {peer_id, key_id}, "Revoked " + target + ".", after => {
        const peer = findPeer(after, peer_id);
        return !!peer && (peer.revoked || peer.keys.some(key => key.key_id === key_id && key.state === "revoked"));
      });
    }

    function field(form, name, label, attributes = {}) {
      const input = element(attributes.tag || "input");
      input.name = name;
      for (const [key, value] of Object.entries(attributes)) if (key !== "tag") input.setAttribute(key, value);
      const wrapper = element("label", label + " ");
      wrapper.append(input);
      form.append(wrapper);
      return input;
    }

    function form(label, submitTitle, send) {
      const node = element("form", "", "stack");
      node.setAttribute("aria-label", label);
      node.setAttribute("autocomplete", "off");
      node.append(element("strong", label, "lane-title"));
      const submit = element("button", submitTitle, "mini-btn");
      submit.type = "submit";
      node.onsubmit = async event => {
        event.preventDefault();
        const value = name => node.elements.namedItem(name).value.trim();
        if (await send(value)) node.reset();
      };
      return {node, submit};
    }

    function hostSection(identity) {
      body.append(element("strong", "This computer", "panel-title"));
      if (!identity) {
        const init = form("Initialize host key", "Initialize host key", value => host("init",
          after => after.identity?.peer_id === value("peer_id").toLowerCase(), value("peer_id")));
        field(init.node, "peer_id", "This computer's private DNS name", {required: ""});
        init.node.append(init.submit);
        body.append(element("p", "No host key yet.", "lane-sub"), init.node);
        return;
      }
      body.append(element("div", "Peer ID: " + identity.peer_id, "lane-sub mono"),
        element("div", "Active key ID: " + identity.active_key_id, "lane-sub mono"),
        element("div", "Public key: " + identity.public_key_hex, "lane-sub mono"),
        button("Copy public key", () => copy(identity.public_key_hex)));
      const staged = identity.staged_public_key_hex;
      if (typeof staged !== "string" || typeof identity.staged_key_id !== "string") {
        body.append(button("Stage new host key", () => host("stage", after => !!after.identity?.staged_key_id)));
        return;
      }
      body.append(element("div", "Staged key " + identity.staged_key_id + ": " + staged, "lane-sub mono"),
        button("Copy staged key", () => copy(staged)),
        button("Activate staged key", () => {
          if (ask("Activate the staged host key? Peers that have not pinned it will fail to verify this computer.")) {
            return host("activate", after => after.identity?.active_key_id === identity.staged_key_id);
          }
        }),
        button("Discard staged key", () => {
          if (ask("Discard the staged host key?")) {
            // Activation also clears the staged key, so the active key must be unchanged.
            return host("discard", after => !!after.identity && after.identity.staged_key_id == null && after.identity.staged_public_key_hex == null &&
              after.identity.active_key_id === identity.active_key_id &&
              after.identity.public_key_hex === identity.public_key_hex);
          }
        }));
    }

    function modeSection(mode, failures) {
      body.append(element("strong", "Signature verification", "panel-title"));
      const toggle = element("input");
      toggle.type = "checkbox";
      toggle.setAttribute("role", "switch");
      toggle.checked = mode === "require";
      toggle.onchange = () => {
        const next = toggle.checked ? "require" : "observe";
        // Show the daemon's mode until it confirms the new one.
        toggle.checked = mode === "require";
        if (next === "require" && !ask("Require signatures? Unsigned or unverified peer requests will be rejected.")) return;
        return change(routes.patchToggles, "PATCH", {peer_verify_mode: next}, "Verification mode set to " + next + ".",
          after => after.mode === next);
      };
      const label = element("label");
      label.append(toggle, " Require valid peer signatures");
      body.append(label, element("p", mode === "require"
        ? "Mode: require. Requests that fail verification are rejected."
        : "Mode: observe. Failures are logged and the request is still served.", "lane-sub"),
      element("strong", "Recent failures", "lane-title"));
      if (!failures.length) return body.append(element("p", "None recorded since the daemon started.", "lane-sub"));
      const list = element("ul");
      list.setAttribute("aria-label", "Recent verification failures");
      for (const f of [...failures].reverse()) {
        list.append(element("li", [new Date(f.at_secs * MS_PER_SEC).toLocaleString(), f.code,
          f.method + " " + f.path, f.mode, f.reason].join(" · "), "lane-sub"));
      }
      body.append(list);
    }

    function peerSection(peers) {
      body.append(element("strong", "Trusted peers", "panel-title"));
      if (!peers.length) body.append(element("p", "No peer keys pinned.", "lane-sub"));
      const nowSecs = Date.now() / MS_PER_SEC;
      for (const peer of peers) {
        const row = element("div", "", "stack");
        row.append(element("strong", peer.label ? peer.label + " (" + peer.peer_id + ")" : peer.peer_id, "lane-title"));
        row.append(peer.revoked ? element("span", "revoked", "lane-sub")
          : button("Revoke peer", () => revoke(peer.peer_id, null), "Revoke peer " + peer.peer_id));
        for (const key of peer.keys) {
          const state = keyStatus(peer, key, nowSecs);
          const until = key.valid_until_secs == null ? "" : " · valid until " +
            new Date(key.valid_until_secs * MS_PER_SEC).toLocaleString() + " (valid_until_secs " + key.valid_until_secs + ")";
          row.append(element("div", key.key_id + " · " + state + until + " · " + key.public_key_hex, "lane-sub mono"));
          if (state !== "revoked") row.append(button("Revoke key", () => revoke(peer.peer_id, key.key_id),
            "Revoke key " + key.key_id + " of " + peer.peer_id));
        }
        body.append(row);
      }
    }

    function keyForms(peers) {
      const hex = {required: "", pattern: HEX_PATTERN};
      const pin = form("Pin new peer key", "Pin key", value => change(routes.postPeersIdentityPin, "POST", {
        peer_id: value("peer_id"), label: value("label") || null,
        public_key_hex: value("public_key_hex"), key_id: value("key_id") || null
      }, "Peer key pinned.", after => hasActiveKey(after, value("peer_id"), value("public_key_hex"))));
      field(pin.node, "peer_id", "Peer ID", {required: ""});
      field(pin.node, "label", "Label");
      field(pin.node, "public_key_hex", "Public key (64 hex)", hex);
      field(pin.node, "key_id", "Key ID (optional)");
      pin.node.append(pin.submit);
      body.append(pin.node);
      const live = peers.filter(peer => !peer.revoked);
      if (!live.length) return;
      const rotate = form("Rotate peer key", "Rotate key", value => change(routes.postPeersIdentityRotate, "POST", {
        peer_id: value("peer_id"), new_public_key_hex: value("new_public_key_hex"),
        new_key_id: value("new_key_id") || null,
        overlap_secs: value("overlap_secs") ? Number(value("overlap_secs")) : null
      }, "Peer key rotated.", after => hasActiveKey(after, value("peer_id"), value("new_public_key_hex"))));
      const select = field(rotate.node, "peer_id", "Peer", {tag: "select"});
      for (const peer of live) {
        const option = element("option", peer.peer_id);
        option.value = peer.peer_id;
        select.append(option);
      }
      field(rotate.node, "new_public_key_hex", "New public key (64 hex)", hex);
      field(rotate.node, "new_key_id", "New key ID (optional)");
      field(rotate.node, "overlap_secs", "Overlap seconds (optional)", {type: "number", min: "0", max: String(MAX_OVERLAP_SECS)});
      rotate.node.append(rotate.submit);
      body.append(rotate.node);
    }

    function render(view) {
      body.replaceChildren();
      hostSection(view.identity);
      modeSection(view.mode, view.recent_failures);
      peerSection(view.trusted_peers);
      keyForms(view.trusted_peers);
      body.append(button("Refresh", load));
    }

    function open() {
      opened = true;
      status.textContent = busy ? "Saving…" : "";
      body.replaceChildren(element("p", "Loading peer security…", "lane-sub"));
      container.replaceChildren(status, body);
      return load();
    }

    function close() {
      opened = false;
      reading++;
      body.replaceChildren();
      container.replaceChildren();
    }

    return {open, close};
  }

  const mount = (container, options) => create(container, options).open();

  // Adds the section to the Peer computers panel. Keys load only when opened, and are read again on every open.
  function attach(panel, loadRoutes) {
    const doc = panel.ownerDocument;
    const details = doc.createElement("details");
    const summary = doc.createElement("summary");
    const body = doc.createElement("div");
    summary.className = "panel-title";
    summary.textContent = "Peer security";
    details.append(summary, body);
    panel.append(details);
    let toggles = 0;
    let controller = null;
    details.ontoggle = async () => {
      const current = ++toggles;
      if (!details.open) return controller ? controller.close() : body.replaceChildren();
      try {
        const {V1_ROUTES} = await loadRoutes();
        if (current !== toggles) return;
        controller ||= create(body, {routes: V1_ROUTES});
        await controller.open();
      } catch {
        if (current === toggles) body.textContent = "Peer security unavailable.";
      }
    };
    return details;
  }

  window.fwPeerSecurity = {mount, attach, keyStatus};
})();
