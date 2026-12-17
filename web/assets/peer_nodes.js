// Peer sessions live on the daemon. The page only receives node and worker metadata.
(() => {
  "use strict";
  const panel = document.getElementById("overviewParallelLanesPanel");
  if (!panel || document.getElementById("peerNodes")) return;
  const section = document.createElement("details");
  section.id = "peerNodes";
  section.className = "stack";
  section.innerHTML = `
    <summary class="panel-title">Peer computers</summary>
    <p>Use the other computer’s Orbis login. Link from both computers for two-way access.
    Links last until sign-out, expiry or daemon restart. Only share work with trusted computers.</p>
    <form class="stack" autocomplete="off">
      <label>Peer HTTPS address <input name="url" type="url" placeholder="https://worker.example.net:8444" required></label>
      <label>Orbis username <input name="username" required autocomplete="off"></label>
      <label>Orbis password <input name="password" type="password" autocomplete="new-password" required></label>
      <div><button class="mini-btn is-accent" type="submit">Link computer</button></div>
    </form>
    <p role="status"></p>
    <div class="stack" data-linked></div>
    <details><summary>Allow incoming read-only work</summary>
      <p>Choose the providers this computer offers. Linked work requires explicit read-only placement. View results on the receiving computer.</p>
      <form class="stack" data-share>
        <label><input type="checkbox" value="codex"> Codex</label>
        <label><input type="checkbox" value="claude"> Claude</label>
        <label><input type="checkbox" value="agy"> Gemini</label>
        <button class="mini-btn" type="submit" disabled>Save providers</button>
      </form>
    </details>`;
  panel.append(section);
  const form = section.querySelector("form");
  const share = section.querySelector("[data-share]");
  const status = section.querySelector("[role=status]");
  const list = section.querySelector("[data-linked]");
  const boxes = Array.from(share.querySelectorAll("input"));
  const routes = () => import("./generated/v1-routes.js");
  const intervalMs = 10000;
  let busy = false;
  let generation = 0;

  function element(tag, text, className) {
    const node = document.createElement(tag);
    node.textContent = text;
    node.className = className;
    return node;
  }
  function render(peers) {
    list.replaceChildren();
    if (!peers.length) list.append(element("p", "No computers linked.", "lane-sub"));
    for (const peer of peers) {
      const row = document.createElement("div");
      row.className = "stack";
      const c = peer.capacity;
      const ram = Number.isFinite(c?.ram_pct) ? Math.round(c.ram_pct) + "%" : "unknown";
      const state = peer.status === "login_required" ? "Sign in again" : peer.status;
      row.append(element("strong", peer.node_id + " · " + state, "lane-title"));
      if (c) {
        row.append(element("div", "RAM " + ram + " · Active jobs " + (c.active_heavy_jobs ?? "unknown"), "mono"));
        for (const key of c.capabilities.filter(k => k.startsWith("provider:"))) {
          const provider = key.slice(9);
          const models = peer.models?.[provider]?.join(", ") || "models unknown";
          row.append(element("div", provider + " · " + models, "lane-sub"));
        }
      }
      for (const agent of peer.agents || []) {
        if (["working", "starting"].includes(agent.state)) {
          row.append(element("div", [agent.id, agent.model, agent.state].join(" · "), "lane-sub mono"));
        }
      }
      const login = element("button", "Sign in again", "mini-btn");
      login.type = "button";
      login.onclick = () => {
        form.elements.url.value = "https://" + peer.node_id + ":" + peer.port;
        form.elements.username.focus();
      };
      const remove = element("button", "Unlink", "mini-btn");
      remove.type = "button";
      remove.onclick = () => change({action: "unlink", node_id: peer.node_id});
      row.append(login, remove);
      list.append(row);
    }
  }
  async function request(url, body, method = "POST") {
    const options = {credentials: "same-origin", cache: "no-store", redirect: "error"};
    if (body) Object.assign(options, {method, headers: {"Content-Type": "application/json"}, body: JSON.stringify(body)});
    const response = await fetch(url, options);
    if (!response.ok) throw new Error("HTTP " + response.status);
    return response.json();
  }
  async function change(body) {
    if (busy) return;
    busy = true;
    generation++;
    status.textContent = "Connecting…";
    try {
      const { V1_ROUTES } = await routes();
      const result = await request(V1_ROUTES.postPeers, body);
      render(result.peers);
      status.textContent = result.revoked === false ? "Unlinked locally. Remote sign-out unconfirmed." :
        body.action === "link" ? "Computer linked." : "Unlinked.";
      window.refreshParallelWorkLanes?.();
    } catch {
      status.textContent = "Could not update peer. Check the private HTTPS address, certificate and Orbis login.";
    } finally { busy = false; }
  }
  form.onsubmit = event => {
    event.preventDefault();
    const {url, username, password} = form.elements;
    const body = {action: "link", url: url.value.trim(), username: username.value, password: password.value};
    password.value = "";
    return change(body);
  };
  async function refresh() {
    if (busy || !section.open || document.hidden) return;
    const current = ++generation;
    try {
      const { V1_ROUTES } = await routes();
      const result = await request(V1_ROUTES.getPeers);
      if (current === generation) render(result.peers);
    } catch {
      if (current === generation) list.replaceChildren(element("p", "Peer status unavailable.", "lane-sub"));
    }
  }
  share.onsubmit = async event => {
    event.preventDefault();
    try {
      const { V1_ROUTES } = await routes();
      const {policy} = await request(V1_ROUTES.getDelegationBalance);
      const managed = boxes.map(box => "provider:" + box.value);
      const caps = policy.local_capabilities.filter(key => !managed.includes(key));
      for (const box of boxes) if (box.checked) caps.push("provider:" + box.value);
      await request(V1_ROUTES.putDelegationBalancePolicy, {...policy, local_capabilities: caps}, "PUT");
      status.textContent = "Shared providers saved.";
    } catch { status.textContent = "Could not save shared providers."; }
  };
  section.ontoggle = async () => {
    if (!section.open) { form.elements.password.value = ""; return; }
    refresh();
    const save = share.querySelector("button");
    save.disabled = true;
    try {
      const { V1_ROUTES } = await routes();
      const {policy} = await request(V1_ROUTES.getDelegationBalance);
      for (const box of boxes) box.checked = policy.local_capabilities.includes("provider:" + box.value);
      save.disabled = false;
    } catch { status.textContent = "Shared provider settings unavailable."; }
  };
  window.setInterval(refresh, intervalMs);
})();
