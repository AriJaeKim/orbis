const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const [, source] = html.match(/<script id="fwRagVisualScript">([\s\S]*?)<\/script>/);

const generated = require("node:fs").readFileSync(require.resolve("../web/assets/generated/v1-routes.js"), "utf8");
const routes = vm.runInNewContext(generated.replaceAll("export ", "") + "\nV1_ROUTES");
const script = source.replaceAll('import("./assets/generated/v1-routes.js")', "Promise.resolve({ V1_ROUTES: routes })");

function setup(result, status = () => result, sizes = {}, saveConfig = body => ({ body })) {
  const requests = [];
  const saved = [];
  const nodes = [];
  const createElement = () => {
    const node = {
      value: "", dataset: {}, setAttribute() {}, append() {}, replaceChildren() {},
      addEventListener(name, fn) { this[name] = fn; }
    };
    nodes.push(node);
    return node;
  };
  const window = {};
  const document = { readyState: "loading", addEventListener() {}, getElementById: () => true, createElement };
  const fetch = async (url, options) => {
    const method = options.method || "GET";
    requests.push([method, url]);
    if (url === "/v1/rag/sync/config") {
      saved.push(JSON.parse(options.body));
      const reply = await saveConfig(saved.at(-1));
      return { ok: reply.status === undefined, status: reply.status || 200, json: async () => reply.body };
    }
    if (url === "/v1/rag/sync" && method === "GET"
        && !requests.some(([verb, path]) => verb === "POST" && path === url)) {
      const info = await status();
      return { ok: info !== null, status: info === null ? 404 : 200, json: async () => info };
    }
    const job = method === "POST" ? { id: 1, state: "running" } : result;
    const fresh = requests.some(([method]) => method === "POST") && result.state === "complete";
    const contents = {
      ...sizes, available: true, updated_at: fresh ? new Date().toISOString() : "2001-01-01",
      collections: [{ name: "example", model: "org/test-model", dimensions: 384 }]
    };
    return { ok: true, json: async () => url.includes("contents") ? contents : job };
  };
  vm.runInNewContext(script, { routes, window, document, fetch, AbortController, clearTimeout,
    setTimeout(fn, ms) { if (ms === 1000) queueMicrotask(fn); } });
  const card = window.FW_RAG_VISUAL.mountFleet(createElement());
  const byText = text => nodes.find(n => n.textContent === text);
  return { card, requests, byText, nodes, saved };
}

async function metadata(sizes) {
  const { card, nodes } = setup({}, undefined, sizes);
  await card.load();
  return nodes.find(n => n.className === "frc-sub").textContent;
}

test("RAG metadata formats database and WAL sizes", async () => {
  const text = await metadata({ db_bytes: 19293798, wal_bytes: 262144 });
  assert.ok(text.endsWith(" · DB " + (18.4).toLocaleString() + " MB · WAL 256 KB"), text);
});

test("older daemons omit storage sizes without placeholders", async () => {
  const text = await metadata();
  assert.match(text, /^index · updated [^·]+$/);
  assert.doesNotMatch(text, /DB|WAL|0 B|undefined/);
});

test("RAG sizes distinguish measured zero from invalid or missing values", async () => {
  assert.match(await metadata({ wal_bytes: 0 }), /^index · updated [^·]+ · WAL 0 B$/);
  assert.match(await metadata({ db_bytes: 1024, wal_bytes: -1 }), /^index · updated [^·]+ · DB 1 KB$/);
  assert.match(await metadata({ db_bytes: "0", wal_bytes: Infinity }), /^index · updated [^·]+$/);
});

test("Refresh only reads status, rebuild polls then loads the committed timestamp", async () => {
  const { card, requests, byText } = setup({ id: 1, state: "complete", symbols: 42 });
  await card.load();
  const badge = byText("Stale");
  assert.ok(byText("org/test-model") && byText("384-d"));
  await byText("Refresh").click();
  assert.deepEqual(requests, [
    ["GET", "/v1/rag/sync"], ["GET", "/v1/rag/contents"],
    ["GET", "/v1/rag/contents?refresh=1"]
  ]);
  const button = byText("Rebuild Index");
  const pending = button.click();
  assert.equal(button.disabled, true);
  await pending;
  assert.deepEqual(requests.slice(3), [
    ["POST", "/v1/rag/rebuild"], ["GET", "/v1/rag/rebuild"], ["GET", "/v1/rag/contents?refresh=1"]
  ]);
  assert.equal(badge.textContent, "Healthy");
  assert.ok(byText("Search index rebuilt - 42 stored symbols"));
  assert.equal(button.disabled, false);
});

test("document fallback reports chunks separately", async () => {
  const { card, byText } = setup({ id: 1, state: "complete", symbols: 0, docs: 2 });
  await card.load();
  await byText("Rebuild Index").click();
  assert.ok(byText("Search index rebuilt - 0 stored symbols, 2 document chunks"));
});

test("rebuild failure reports the reason and preserves stale status", async () => {
  const { card, byText } = setup({ id: 1, state: "failed", error: "index_busy_or_unwritable" });
  await card.load();
  await byText("Rebuild Index").click();
  assert.ok(byText("Rebuild failed - index_busy_or_unwritable"));
  assert.ok(byText("Stale"));
});

test("Sync Files polls once per job and refreshes after commit", async () => {
  const { requests, byText } = setup({ id: 1, state: "complete", files_updated: 2,
    files_skipped_unchanged: 4, symbols_indexed: 10 });
  const sync = byText("Sync Files");
  const rebuild = byText("Rebuild Index");
  const done = sync.click();
  assert.ok(sync.disabled && rebuild.disabled);
  await done;
  assert.deepEqual(requests, [["POST", "/v1/rag/sync"], ["GET", "/v1/rag/sync"],
    ["GET", "/v1/rag/contents?refresh=1"]]);
  assert.ok(byText("Synced 2 files, 4 unchanged, 10 symbols indexed"));
  assert.ok(!sync.disabled && !rebuild.disabled);
});

test("failed sync leaves the last committed contents visible", async () => {
  const { card, requests, byText } = setup({ id: 1, state: "failed", error: "sync_timeout" });
  await card.load();
  await byText("Sync Files").click();
  assert.ok(byText("Sync failed - sync_timeout"));
  assert.ok(byText("Stale"));
  assert.equal(requests.length, 4);
});

test("auto-sync shows the reported cadence and last skip, then clears it when off", async () => {
  const info = { auto_sync_enabled: true, auto_sync_interval_secs: 300 };
  const { card, byText } = setup({}, () => info);
  await card.load();
  const pill = byText("Auto-sync: every 5m");
  assert.equal(pill.hidden, false);
  for (const [reason, note] of [
    ["ram_ceiling", "RAM > 85%"], ["sync_running", "sync already running"],
    ["worker_unavailable", "worker unavailable"]
  ]) {
    info.last_auto_sync_skipped_reason = reason;
    await card.load(true);
    assert.equal(pill.textContent, "Auto-sync: every 5m · Last run skipped — " + note);
  }
  info.auto_sync_enabled = false;
  await card.load(true);
  assert.equal(pill.textContent, "Auto-sync: off (manual Sync Files)");
});

test("slow or missing status cannot block refresh or manual sync", async () => {
  let finish;
  const slow = new Promise(resolve => { finish = resolve; });
  const replies = [slow, { auto_sync_enabled: true }, {}, { auto_sync_enabled: false }, null];
  const { card, byText } = setup({ id: 1, state: "complete", files_updated: 2,
    files_skipped_unchanged: 4, symbols_indexed: 10 }, () => replies.shift());
  await card.load();
  await card.load(true);
  const pill = byText("Auto-sync: on");
  finish({ auto_sync_enabled: false });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pill.textContent, "Auto-sync: on");
  await card.load(true);
  assert.equal(pill.hidden, true);
  await card.load(true);
  assert.equal(pill.hidden, false);
  await card.load(true);
  assert.equal(pill.hidden, true);
  await byText("Refresh").click();
  assert.equal(byText("Refresh").disabled, false);
  await byText("Sync Files").click();
  assert.ok(byText("Synced 2 files, 4 unchanged, 10 symbols indexed"));
});

const cadencePicker = nodes => nodes.find(n => n.className === "frc-select frc-autosync");

test("auto-sync cadence picker saves the chosen cadence and shows what the daemon applied", async () => {
  const info = { auto_sync_enabled: false, auto_sync_interval_secs: null };
  const { card, requests, byText, nodes, saved } = setup({}, () => info, {}, body => ({
    body: { auto_sync_enabled: body.enabled, auto_sync_interval_secs: body.enabled ? body.interval_secs : null }
  }));
  await card.load();
  const pick = cadencePicker(nodes);
  assert.equal(pick.hidden, false);
  assert.equal(pick.value, "0");
  pick.value = "900";
  await pick.change();
  assert.deepEqual(saved, [{ enabled: true, interval_secs: 900 }]);
  assert.equal(requests.at(-1)[0] + " " + requests.at(-1)[1], "POST /v1/rag/sync/config");
  assert.equal(pick.value, "900");
  assert.equal(pick.disabled, false);
  assert.ok(byText("Auto-sync: every 15m"));
  assert.ok(byText("Auto-sync set to every 15m"));
  pick.value = "0";
  await pick.change();
  assert.deepEqual(saved.at(-1), { enabled: false });
  assert.equal(pick.value, "0");
  assert.ok(byText("Auto-sync: off (manual Sync Files)"));
  assert.ok(byText("Auto-sync turned off"));
  // Saving reads nothing else: no extra status or contents requests.
  assert.equal(requests.filter(([method, url]) => method === "POST" || url !== "/v1/rag/sync" && url !== "/v1/rag/contents").length, 2);
});

test("auto-sync cadence picker rolls back and explains a failed save", async () => {
  const info = { auto_sync_enabled: true, auto_sync_interval_secs: 300 };
  const failures = [{ status: 400, body: { error: { code: "invalid_interval" } } }, { status: 409, body: { error: { code: "auto_sync_env_override" } } }];
  const { card, byText, nodes } = setup({}, () => info, {}, () => failures.shift());
  await card.load();
  const pick = cadencePicker(nodes);
  assert.equal(pick.value, "300");
  pick.value = "60";
  await pick.change();
  assert.equal(pick.value, "300");
  assert.equal(pick.disabled, false);
  assert.ok(byText("Auto-sync not changed - invalid_interval"));
  assert.ok(byText("Auto-sync: every 5m"));
  pick.value = "3600";
  await pick.change();
  assert.equal(pick.value, "300");
  assert.ok(byText("Auto-sync not changed - auto_sync_env_override"));
});

test("auto-sync cadence picker hides on older daemons, keeps odd cadences and locks on env override", async () => {
  const replies = [{}, null, { auto_sync_enabled: true, auto_sync_interval_secs: 120 },
    { auto_sync_enabled: true, auto_sync_interval_secs: 300, auto_sync_env_override: true }];
  const { card, nodes } = setup({}, () => replies.shift());
  const pick = cadencePicker(nodes);
  await card.load();
  assert.equal(pick.hidden, true);
  await card.load(true);
  assert.equal(pick.hidden, true);
  await card.load(true);
  assert.deepEqual([pick.hidden, pick.value, pick.disabled], [false, "120", false]);
  await card.load(true);
  assert.deepEqual([pick.hidden, pick.value, pick.disabled], [false, "300", true]);
  assert.match(pick.title, /environment/);
});
