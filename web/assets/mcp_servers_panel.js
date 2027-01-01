/* Custom MCP Servers settings panel (GET /v1/mcp, POST /v1/mcp/servers,
   PATCH/DELETE /v1/mcp/servers/{id}). Supports stdio, HTTP, and SSE transports,
   enable/disable toggles, secret preservation via "***" sentinel on edit, and
   redacted inventory display. Strictly createElement/textContent only. */
(function initMcpServersPanel(root) {
  "use strict";
  const domHelpers = typeof require === "function" ? require("./dom_helpers.js") : null;

  const LOOPBACK = ["localhost", "127.0.0.1", "[::1]"];
  const TARGETS = Object.freeze([
    { id: "claude", label: "Claude (~/.claude.json)" },
    { id: "claude-settings", label: "Claude Settings (~/.claude/settings.json)" },
    { id: "codex", label: "Codex (~/.codex/config.toml)" },
    { id: "antigravity", label: "Antigravity (~/.gemini/config/mcp_config.json)" },
  ]);
  const NAME_RE = /^[A-Za-z0-9._-]{1,64}$/;
  const HTTP_UNAUTHORIZED = 401;

  function validServerName(name) {
    return typeof name === "string" && NAME_RE.test(name) && name !== "." && name !== "..";
  }

  function parseKeyValueLines(text, separator) {
    const map = {};
    const lines = String(text == null ? "" : text).split(/\r?\n/);
    for (let i = 0; i < lines.length; i += 1) {
      const line = lines[i].trim();
      if (!line) continue;
      const idx = line.indexOf(separator);
      if (idx <= 0) {
        return { ok: false, map: null, error: "Line " + (i + 1) + " must use KEY" + separator + "value format." };
      }
      const key = line.slice(0, idx).trim();
      const val = line.slice(idx + 1).trim();
      if (!key) {
        return { ok: false, map: null, error: "Line " + (i + 1) + " has an empty key." };
      }
      map[key] = val;
    }
    return { ok: true, map, error: null };
  }

  function formatRedactedMap(map, separator) {
    if (!map || typeof map !== "object") return "";
    return Object.entries(map)
      .map(([k, v]) => k + separator + String(v == null ? "***" : v))
      .join("\n");
  }

  function serverItemPath(routeTemplate, name, targets) {
    if (!validServerName(name)) throw new Error("Invalid MCP server name.");
    const base = String(routeTemplate || "").replace("{id}", encodeURIComponent(name));
    if (Array.isArray(targets) && targets.length > 0) {
      return base + "?targets=" + targets.map(encodeURIComponent).join(",");
    }
    return base;
  }

  function buildUpsertPayload(input) {
    const name = String(input.name || "").trim();
    if (!validServerName(name)) {
      return { ok: false, error: "Name must be 1-64 characters using A-Z, a-z, 0-9, ., _, or -." };
    }
    const transport = ["stdio", "http", "sse"].includes(input.transport) ? input.transport : "stdio";
    const targets = Array.isArray(input.targets) ? [...new Set(input.targets.filter(Boolean))] : [];
    if (!targets.length) {
      return { ok: false, error: "Select at least one CLI target." };
    }
    const envParsed = parseKeyValueLines(input.envText || "", "=");
    if (!envParsed.ok) return { ok: false, error: "Environment: " + envParsed.error };

    const payload = { name, transport, env: envParsed.map, enabled: input.enabled !== false, targets };
    if (transport === "stdio") {
      const command = String(input.command || "").trim();
      if (!command) return { ok: false, error: "Executable command is required for stdio servers." };
      payload.command = command;
      payload.args = String(input.argsText || "")
        .split(/\r?\n/)
        .map((s) => s.trim())
        .filter(Boolean);
    } else {
      const url = String(input.url || "").trim();
      if (!url) return { ok: false, error: "Endpoint URL is required for HTTP/SSE servers." };
      const headersParsed = parseKeyValueLines(input.headersText || "", ":");
      if (!headersParsed.ok) return { ok: false, error: "Headers: " + headersParsed.error };
      payload.url = url;
      if (Object.keys(headersParsed.map).length > 0) payload.headers = headersParsed.map;
    }
    return { ok: true, payload, error: null };
  }

  function el(doc, tag, props, children) {
    const fn = (root && root.fwDocElProps) || (typeof window !== "undefined" && window.fwDocElProps) || domHelpers?.fwDocElProps;
    if (typeof fn === "function") return fn(doc, tag, props, children);
    const node = Object.assign(doc.createElement(tag), props || null);
    for (const child of children || []) if (child != null) node.append(child);
    return node;
  }

  function setup(options) {
    const opts = options || {};
    const doc = opts.document || root.document;
    if (!doc) return null;
    const $ = opts.byId || ((id) => doc.getElementById(id));
    const panel = $("mcpServersPanel");
    if (!panel || panel.dataset.bound === "1") return null;
    panel.dataset.bound = "1";

    const headersFn = opts.headers || (() => ({ "Content-Type": "application/json" }));
    const fetchImpl = opts.fetch || root.fetch.bind(root);
    const confirmFn = opts.confirm || ((msg) => root.confirm(msg));
    const host = opts.host ?? (root.location ? root.location.hostname : "localhost");
    const status = $("mcpStatus");
    const listEl = $("mcpList");
    const form = $("mcpForm");
    const addBtn = $("mcpAdd");
    const loadBtn = $("mcpLoad");
    const connectBtn = $("mcpConnect");
    const bearerInput = $("mcpBearer");
    let cachedRoutes = opts.routes || null;
    let connected = false;

    async function getRoutes() {
      if (cachedRoutes) return cachedRoutes;
      const mod = await import("./generated/v1-routes.js");
      cachedRoutes = mod.V1_ROUTES;
      return cachedRoutes;
    }

    if (!LOOPBACK.includes(host)) {
      if (bearerInput) bearerInput.disabled = true;
      if (connectBtn) connectBtn.disabled = true;
      if (addBtn) addBtn.disabled = true;
      if (loadBtn) loadBtn.disabled = true;
      if (status) status.textContent = "Open Orbis on loopback to manage local MCP servers.";
      return null;
    }

    const fields = form ? form.elements : null;
    const stdioBox = $("mcpStdioFields");
    const remoteBox = $("mcpRemoteFields");
    const editNotice = $("mcpEditNotice");
    const targetChecks = Array.from(form ? form.querySelectorAll('input[name="mcpTarget"]') : []);

    function syncTransportFields() {
      if (!fields || !stdioBox || !remoteBox) return;
      const isStdio = fields.transport.value === "stdio";
      stdioBox.hidden = !isStdio;
      remoteBox.hidden = isStdio;
    }

    function openForm(entry) {
      if (!form || !fields) return;
      const editing = !!entry;
      fields.serverName.readOnly = editing;
      fields.serverName.value = entry?.name || "";
      const tr = entry?.transport === "http" || entry?.transport === "sse" ? entry.transport : "stdio";
      fields.transport.value = tr;
      fields.command.value = typeof entry?.command === "string" ? entry.command : "";
      fields.args.value = Array.isArray(entry?.args) ? entry.args.join("\n") : "";
      fields.url.value = typeof entry?.url === "string" ? entry.url : "";
      fields.headers.value = formatRedactedMap(entry?.headers, ": ");
      fields.env.value = formatRedactedMap(entry?.env, "=");
      fields.enabled.checked = entry ? entry.enabled !== false : true;
      const selected = new Set(entry?.target ? [entry.target] : ["claude", "codex", "antigravity"]);
      for (const box of targetChecks) box.checked = selected.has(box.value);
      if (editNotice) {
        if (editing) {
          editNotice.textContent =
            "Editing " + entry.name + " (" + (entry.target || "selected target") + "): " +
            "re-enter the executable/args or endpoint URL if omitted from the redacted listing; " +
            "keep *** in env or header lines to preserve existing secrets.";
          editNotice.hidden = false;
        } else {
          editNotice.textContent = "";
          editNotice.hidden = true;
        }
      }
      syncTransportFields();
      form.hidden = false;
      (editing ? (tr === "stdio" ? fields.command : fields.url) : fields.serverName).focus();
    }

    function render(data) {
      if (!listEl) return;
      listEl.replaceChildren();
      const servers = Array.isArray(data?.servers) ? data.servers : [];
      const errors = Array.isArray(data?.errors) ? data.errors : [];
      if (errors.length > 0) {
        const msg = errors.map((e) => e.target + ": " + e.code).join(", ");
        listEl.append(el(doc, "div", { className: "setting-desc", textContent: "Config warnings: " + msg }));
      }
      if (!servers.length) {
        listEl.append(el(doc, "div", {
          className: "setting-desc",
          textContent: "No custom MCP servers registered yet. Click + Add MCP Server to register one.",
        }));
        return;
      }
      for (const srv of servers) {
        const enabled = srv.enabled !== false;
        const envKeys = Object.keys(srv.env || {});
        const hdrKeys = Object.keys(srv.headers || {});
        const metaParts = [srv.target, srv.transport || "stdio", enabled ? "Enabled" : "Disabled"];
        if (envKeys.length) metaParts.push("env: " + envKeys.join(", "));
        if (hdrKeys.length) metaParts.push("headers: " + hdrKeys.join(", "));

        const row = el(doc, "div", { className: "setting-row", style: "flex-wrap:wrap;gap:6px" }, [
          el(doc, "span", { className: "mono", textContent: srv.name + " (" + metaParts.join(" · ") + ")" }),
        ]);
        const mkBtn = (label, onClick) => {
          const b = el(doc, "button", { type: "button", className: "mini-btn", textContent: label });
          b.addEventListener("click", onClick);
          return b;
        };
        row.append(
          mkBtn("Edit", () => openForm(srv)),
          mkBtn(enabled ? "Disable" : "Enable", () => toggleServer(srv.name, srv.target, !enabled)),
          mkBtn("Delete", () => {
            if (confirmFn("Delete MCP server " + srv.name + " from " + srv.target + "?")) {
              deleteServer(srv.name, srv.target);
            }
          })
        );
        listEl.append(row);
      }
    }

    async function callApi(method, path, body) {
      panel.inert = true;
      try {
        const res = await fetchImpl(path, {
          method,
          headers: headersFn(),
          cache: "no-store",
          redirect: "error",
          body: body === undefined ? undefined : JSON.stringify(body),
        });
        let data = null;
        try { data = await res.json(); } catch (_) { data = null; }
        if (!res.ok) {
          const code = data?.error?.code || ("HTTP " + res.status);
          throw new Error(res.status === HTTP_UNAUTHORIZED
            ? "Connect with the private daemon bearer to manage MCP servers."
            : "MCP request failed (" + code + ").");
        }
        return data;
      } finally {
        panel.inert = false;
      }
    }

    async function load() {
      try {
        const routes = await getRoutes();
        const data = await callApi("GET", routes.getMcp);
        connected = true;
        if (addBtn) addBtn.disabled = false;
        render(data);
        const count = Array.isArray(data?.servers) ? data.servers.length : 0;
        if (status) status.textContent = "Loaded " + count + " MCP server registration" + (count === 1 ? "" : "s") + ".";
        return data;
      } catch (err) {
        if (status) status.textContent = err.message;
        return null;
      }
    }

    async function toggleServer(name, target, enabled) {
      try {
        const routes = await getRoutes();
        const path = serverItemPath(routes.patchMcpServersId, name);
        await callApi("PATCH", path, { enabled, targets: [target] });
        if (status) status.textContent = (enabled ? "Enabled " : "Disabled ") + name + " on " + target + ".";
        await load();
      } catch (err) {
        if (status) status.textContent = err.message;
      }
    }

    async function deleteServer(name, target) {
      try {
        const routes = await getRoutes();
        const path = serverItemPath(routes.deleteMcpServersId, name, [target]);
        await callApi("DELETE", path);
        if (status) status.textContent = "Removed " + name + " from " + target + ".";
        await load();
      } catch (err) {
        if (status) status.textContent = err.message;
      }
    }

    if (fields?.transport) fields.transport.addEventListener("change", syncTransportFields);
    if (loadBtn) loadBtn.addEventListener("click", load);
    if (addBtn) addBtn.addEventListener("click", () => openForm(null));
    const cancelBtn = $("mcpCancel");
    if (cancelBtn) cancelBtn.addEventListener("click", () => { if (form) form.hidden = true; });
    if (connectBtn && bearerInput) {
      connectBtn.addEventListener("click", () => {
        const token = bearerInput.value.trim();
        if (!token) {
          if (status) status.textContent = "Paste the private daemon bearer first.";
          return;
        }
        if (typeof opts.setBearer === "function") opts.setBearer(token);
        bearerInput.value = "";
        load();
      });
    }
    if (form) {
      form.addEventListener("submit", async (event) => {
        event.preventDefault();
        const selectedTargets = targetChecks.filter((b) => b.checked).map((b) => b.value);
        const built = buildUpsertPayload({
          name: fields.serverName.value,
          transport: fields.transport.value,
          command: fields.command.value,
          argsText: fields.args.value,
          url: fields.url.value,
          headersText: fields.headers.value,
          envText: fields.env.value,
          enabled: fields.enabled.checked,
          targets: selectedTargets,
        });
        if (!built.ok) {
          if (status) status.textContent = built.error;
          return;
        }
        try {
          const routes = await getRoutes();
          await callApi("POST", routes.postMcpServers, built.payload);
          form.hidden = true;
          if (status) status.textContent = "Saved MCP server " + built.payload.name + ".";
          await load();
        } catch (err) {
          if (status) status.textContent = err.message;
        }
      });
    }
    syncTransportFields();
    return { load, refresh: () => (connected ? load() : null) };
  }

  const exported = {
    TARGETS,
    validServerName,
    parseKeyValueLines,
    formatRedactedMap,
    serverItemPath,
    buildUpsertPayload,
    setup,
  };
  if (typeof module !== "undefined" && module.exports) module.exports = exported;
  if (root) root.fwMcpServers = exported;
})(typeof window !== "undefined" ? window : globalThis);
