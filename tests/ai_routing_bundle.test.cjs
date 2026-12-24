const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { JSDOM, ResourceLoader } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");

const web = join(__dirname, "../web");
const html = require("./support/web_page.cjs").dashboardPage();
const tags = html.match(/<script\b[^>]*\bid=["']fwAiRoutingScript["'][^>]*>[\s\S]*?<\/script>/g);
assert.equal(tags?.length, 1, "expected one dashboard routing script");
const tag = JSDOM.fragment(tags[0]).querySelector("script");
const origin = "https://routing.invalid";
const authUrl = "/v1/providers/auth";
const promptUrl = "/v1/prompt";

// Let jsdom set document.currentScript for the real tag. Never delegate to the network.
class RoutingAssets extends ResourceLoader {
  fetch(url) {
    assert.equal(url, origin + "/assets/ai_routing.js");
    return Promise.resolve(readFileSync(join(web, "assets/ai_routing.js")));
  }
}

async function load(t, markup, auth, prompt) {
  const calls = [];
  const dom = new JSDOM('<html data-mode="engineer"><body>' + markup, {
    url: origin,
    runScripts: "dangerously",
    resources: new RoutingAssets(),
    beforeParse(win) {
      win.FW_MODEL_CATALOG = { Codex: ["Auto", "test-model"] };
      win.fwModelEfforts = () => ["Medium", "High"];
      win.fetch = async (url, options) => {
        const request = { url, ...structuredClone(options) };
        calls.push(request);
        if (request.body !== undefined) request.body = JSON.parse(request.body);
        if (url === auth) return { ok: true, json: async () => ({ codex: { status: "connected" } }) };
        assert.equal(url, prompt);
        return { ok: true, json: async () => ({ ok: true, reply: "synthetic reply" }) };
      };
    },
  });
  const win = dom.window;
  t.after(() => win.close());
  await new Promise(resolve => win.addEventListener("load", resolve, { once: true }));
  const routing = win.FW_AI_ROUTING;
  assert.ok(routing, "routing script failed to initialize");
  assert.deepEqual(calls, [{ url: auth, cache: "no-store" }]);
  await routing.refresh();
  assert.deepEqual([...routing.connectedProviders()], ["codex"]);
  return { win, routing, calls };
}

function post(url, body) {
  return {
    url, method: "POST", credentials: "same-origin",
    headers: { "Content-Type": "application/json" }, body,
  };
}

test("dashboard routing loads provider auth, saves settings locally and sends auto and custom prompts", async t => {
  if (tag.hasAttribute("src")) {
    assert.equal(tag.getAttribute("src"), "/assets/ai_routing.js");
    assert.equal(tag.dataset.authUrl, authUrl);
    assert.equal(tag.dataset.promptUrl, promptUrl);
  }
  const { win, routing, calls } = await load(t, tags[0], authUrl, promptUrl);
  assert.deepEqual(structuredClone(routing.getRouting()), { mode: "auto", routes: {} });
  const auto = await routing.run("chat", "first");
  assert.equal(auto.reply, "synthetic reply");
  assert.equal(auto.route.provider, "codex");

  const chat = { provider: "codex", model: "test-model", effort: "High" };
  const saved = { mode: "custom", routes: { chat } };
  routing.setRouting(saved);
  assert.deepEqual(JSON.parse(win.localStorage.getItem("fw.aiRouting.v1")), saved);
  assert.deepEqual(structuredClone(routing.getRouting()), saved);
  const custom = await routing.run("chat", "second");
  assert.equal(custom.route.source, "custom");
  assert.deepEqual(calls, [
    { url: authUrl, cache: "no-store" },
    post(promptUrl, { prompt: "first", provider: "auto" }),
    post(promptUrl, { prompt: "second", provider: "Codex", model: "test-model", effort: "High" }),
  ]);
});

if (tag.hasAttribute("src")) {
  test("the extracted script takes both fetch URLs from its own tag", async t => {
    const probe = tag.cloneNode();
    probe.dataset.authUrl = "/fixture/auth";
    probe.dataset.promptUrl = "/fixture/prompt";
    const { routing, calls } = await load(t, probe.outerHTML, probe.dataset.authUrl, probe.dataset.promptUrl);
    await routing.run("create", "probe");
    assert.deepEqual(calls.map(call => call.url), ["/fixture/auth", "/fixture/prompt"]);
  });
}
