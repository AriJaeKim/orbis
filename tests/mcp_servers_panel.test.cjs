"use strict";

const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const { describe, it } = require("node:test");

const ROOT = path.resolve(__dirname, "..");
const mcpPanel = require(path.join(ROOT, "web", "assets", "mcp_servers_panel.js"));
const HTML = require("./support/web_page.cjs").dashboardPage();
const ROUTES = {
  getMcp: "/v1/mcp",
  postMcpServers: "/v1/mcp/servers",
  patchMcpServersId: "/v1/mcp/servers/{id}",
  deleteMcpServersId: "/v1/mcp/servers/{id}",
};

function makeFakeElement(tag, id) {
  const listeners = new Map();
  const children = [];
  const el = {
    tagName: tag.toUpperCase(),
    id: id || "",
    className: "",
    style: "",
    textContent: "",
    value: "",
    name: "",
    type: "",
    checked: false,
    disabled: false,
    hidden: false,
    readOnly: false,
    inert: false,
    dataset: {},
    children,
    elements: {},
    append(...nodes) {
      for (const n of nodes) children.push(n);
    },
    replaceChildren(...nodes) {
      children.length = 0;
      for (const n of nodes) children.push(n);
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    dispatch(type, event = {}) {
      for (const fn of listeners.get(type) || []) fn(event);
    },
    focus() {},
    querySelectorAll() {
      return [];
    },
  };
  return el;
}

describe("MCP Servers panel", () => {
  it("validates server names, parses key/value lines, and builds stdio/http/sse payloads", () => {
    assert.equal(mcpPanel.validServerName("my-custom_srv.v1"), true);
    assert.equal(mcpPanel.validServerName(".."), false);
    assert.equal(mcpPanel.validServerName("../escape"), false);
    assert.equal(mcpPanel.validServerName("bad name"), false);

    const stdio = mcpPanel.buildUpsertPayload({
      name: "fs-tools",
      transport: "stdio",
      command: "npx",
      argsText: "-y\n@example/mcp-fs\n",
      envText: "ROOT_DIR=/tmp/work\nAPI_KEY=secret123",
      enabled: true,
      targets: ["claude", "codex"],
    });
    assert.equal(stdio.ok, true);
    assert.deepEqual(stdio.payload, {
      name: "fs-tools",
      transport: "stdio",
      command: "npx",
      args: ["-y", "@example/mcp-fs"],
      env: { ROOT_DIR: "/tmp/work", API_KEY: "secret123" },
      enabled: true,
      targets: ["claude", "codex"],
    });

    const remote = mcpPanel.buildUpsertPayload({
      name: "remote-sse",
      transport: "sse",
      url: "https://mcp.example.com/sse",
      headersText: "Authorization: Bearer tok\nX-Org: acme",
      envText: "",
      enabled: false,
      targets: ["antigravity"],
    });
    assert.equal(remote.ok, true);
    assert.deepEqual(remote.payload, {
      name: "remote-sse",
      transport: "sse",
      url: "https://mcp.example.com/sse",
      headers: { Authorization: "Bearer tok", "X-Org": "acme" },
      env: {},
      enabled: false,
      targets: ["antigravity"],
    });

    assert.equal(
      mcpPanel.buildUpsertPayload({ name: "x", transport: "stdio", command: "", targets: ["claude"] }).ok,
      false
    );
    assert.equal(
      mcpPanel.buildUpsertPayload({ name: "x", transport: "http", url: "", targets: ["claude"] }).ok,
      false
    );
    assert.equal(
      mcpPanel.buildUpsertPayload({ name: "x", transport: "stdio", command: "npx", targets: [] }).ok,
      false
    );
    assert.equal(
      mcpPanel.serverItemPath(ROUTES.patchMcpServersId, "sample.v2"),
      "/v1/mcp/servers/sample.v2"
    );
    assert.equal(
      mcpPanel.serverItemPath(ROUTES.deleteMcpServersId, "sample.v2", ["codex"]),
      "/v1/mcp/servers/sample.v2?targets=codex"
    );
    assert.equal(mcpPanel.formatRedactedMap({ API_KEY: "***" }, "="), "API_KEY=***");
  });

  it("loads, renders, toggles, edits, and deletes servers via canonical /v1/mcp routes", async () => {
    const ids = {};
    const mk = (tag, id) => (ids[id] = makeFakeElement(tag, id));
    mk("section", "mcpServersPanel");
    mk("div", "mcpStatus");
    mk("div", "mcpList");
    const form = mk("form", "mcpForm");
    form.hidden = true;
    const addBtn = mk("button", "mcpAdd");
    addBtn.disabled = true;
    mk("button", "mcpLoad");
    mk("button", "mcpConnect");
    mk("input", "mcpBearer");
    mk("button", "mcpCancel");
    mk("div", "mcpStdioFields");
    mk("div", "mcpRemoteFields");
    const fields = {
      serverName: makeFakeElement("input"),
      transport: makeFakeElement("select"),
      command: makeFakeElement("input"),
      args: makeFakeElement("textarea"),
      url: makeFakeElement("input"),
      headers: makeFakeElement("textarea"),
      env: makeFakeElement("textarea"),
      enabled: makeFakeElement("input"),
    };
    fields.transport.value = "stdio";
    fields.enabled.checked = true;
    form.elements = fields;
    const checkClaude = makeFakeElement("input");
    checkClaude.value = "claude";
    checkClaude.checked = true;
    const checkCodex = makeFakeElement("input");
    checkCodex.value = "codex";
    checkCodex.checked = false;
    form.querySelectorAll = () => [checkClaude, checkCodex];

    const calls = [];
    let servers = [
      {
        target: "claude",
        name: "custom-docs",
        transport: "http",
        enabled: true,
        env: { TOKEN: "***" },
        headers: { Authorization: "***" },
      },
    ];
    const fakeFetch = async (url, init) => {
      calls.push({ url, method: init.method, body: init.body ? JSON.parse(init.body) : null });
      if (init.method === "GET") {
        return { ok: true, status: 200, json: async () => ({ schema_version: 1, servers, errors: [] }) };
      }
      if (init.method === "PATCH") {
        servers[0] = { ...servers[0], enabled: JSON.parse(init.body).enabled };
        return { ok: true, status: 200, json: async () => ({ ok: true, changed: ["claude"] }) };
      }
      if (init.method === "DELETE") {
        servers = [];
        return { ok: true, status: 200, json: async () => ({ ok: true, changed: ["claude"] }) };
      }
      return { ok: true, status: 200, json: async () => ({ ok: true, changed: ["claude"] }) };
    };

    const doc = {
      getElementById: (id) => ids[id] || null,
      createElement: (tag) => makeFakeElement(tag),
    };
    const ctrl = mcpPanel.setup({
      document: doc,
      host: "127.0.0.1",
      routes: ROUTES,
      fetch: fakeFetch,
      headers: () => ({ "Content-Type": "application/json", Authorization: "Bearer test" }),
      confirm: () => true,
    });

    await ctrl.load();
    assert.equal(addBtn.disabled, false);
    assert.equal(ids.mcpList.children.length, 1);
    const row = ids.mcpList.children[0];
    assert.match(row.children[0].textContent, /custom-docs/);
    assert.match(row.children[0].textContent, /http/);
    assert.match(row.children[0].textContent, /Enabled/);

    // Toggle Disable -> PATCH /v1/mcp/servers/custom-docs
    const disableBtn = row.children[2];
    assert.equal(disableBtn.textContent, "Disable");
    disableBtn.dispatch("click");
    await new Promise((r) => setTimeout(r, 10));
    const patchCall = calls.find((c) => c.method === "PATCH");
    assert.equal(patchCall.url, "/v1/mcp/servers/custom-docs");
    assert.deepEqual(patchCall.body, { enabled: false, targets: ["claude"] });

    // Edit populates masked env/header keys and keeps name readOnly
    const editBtn = ids.mcpList.children[0].children[1];
    editBtn.dispatch("click");
    assert.equal(fields.serverName.readOnly, true);
    assert.equal(fields.serverName.value, "custom-docs");
    assert.equal(fields.headers.value, "Authorization: ***");
    assert.equal(fields.env.value, "TOKEN=***");

    // Delete -> DELETE /v1/mcp/servers/custom-docs?targets=claude
    const delBtn = ids.mcpList.children[0].children[3];
    delBtn.dispatch("click");
    await new Promise((r) => setTimeout(r, 10));
    const delCall = calls.find((c) => c.method === "DELETE");
    assert.equal(delCall.url, "/v1/mcp/servers/custom-docs?targets=claude");
  });

  it("embeds MCP Servers fold and script in web/index.html with zero hardcoded personal MCPs", () => {
    assert.match(HTML, /id="settingsMcpServersFold"/);
    assert.match(HTML, /id="mcpServersPanel"/);
    assert.match(HTML, /assets\/mcp_servers_panel\.js/);
    const panelSrc = fs.readFileSync(path.join(ROOT, "web", "assets", "mcp_servers_panel.js"), "utf8");
    for (const forbidden of ["collab_mcp", "colab-mcp"]) {
      assert.equal(panelSrc.toLowerCase().includes(forbidden), false, `unexpected hardcoded MCP: ${forbidden}`);
    }
    assert.doesNotMatch(panelSrc, /(?:[a-z]:[\\/]+users[\\/]|\/(?:users|home)\/)/i);
    // SHA-256 digests of private operator/org identifiers so personal strings never appear verbatim in the repo.
    const forbiddenTokenDigests = new Set([
      "8c704e3a6730d5654e02588991b8d4e98e7281ae405615df9f99398019d3d7b9",
      "2d95ebc6c75311e478f05eaeb0d513d5e958c92cf80aadc78db324785766913c",
      "576c3d82adb5469734c9c976b7b4b5a3005751cc536ad33d8a42091df11a0439",
      "a08a90ec1125d76612840182ea5cdc1bbd2652caa514775a2d09174c7dbb3f36",
    ]);
    const rawWords = panelSrc.toLowerCase().match(/[a-z0-9]+/g) || [];
    const camelWords = panelSrc.replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase().match(/[a-z0-9]+/g) || [];
    const candidates = new Set([...rawWords, ...camelWords]);
    for (let i = 0; i + 1 < camelWords.length; i += 1) {
      candidates.add(camelWords[i] + camelWords[i + 1]);
    }
    for (const token of candidates) {
      const digest = crypto.createHash("sha256").update(token).digest("hex");
      assert.equal(forbiddenTokenDigests.has(digest), false, `unexpected private identifier digest: ${digest}`);
    }
  });
});
