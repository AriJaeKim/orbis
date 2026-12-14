const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const html = fs.readFileSync(require.resolve("../web/index.html"), "utf8");
const origins = html.match(/<script id="fwServerOrigins">([\s\S]*?)<\/script>/)[1];
const source = origins + html.match(/<script id="environmentProfiles">([\s\S]*?)<\/script>/)[1];
const context = { module: {}, URL };
vm.runInNewContext(source, context);
const { validate, badgeLabel, loadProfiles, saveProfiles, NEW } = context.module.exports;
const profile = { profileName: "Stage", tag: "staging", baseUrl: "https://stage.example/", notes: "Test" };

test("badge reflects daemon labels and never assumes production", () => {
  for (const [value, label] of [["production", "PROD"], ["staging", "STAGING"], ["dev", "DEV"],
    ["development", "DEV"], ["qa-2", "QA-2"], [null, "UNKNOWN"], ["<b>", "UNKNOWN"]]) {
    assert.equal(badgeLabel(value), label);
  }
});

test("accepts local and HTTPS origins, rejects credentials, paths and unsafe schemes", () => {
  assert.equal(validate(profile).baseUrl, "https://stage.example");
  assert.equal(validate({ ...profile, baseUrl: "http://127.0.0.1:8000" }).baseUrl, "http://127.0.0.1:8000");
  for (const baseUrl of ["javascript:alert(1)", "file:///x", "https://a@b", "https://a/b", "http://remote.example",
    "http://localhost.example", "http://[::1]:8000", "https://user:pass@host",
    "https://a?token=x", "https://a#x", "//host", "https://a\\b", "http://a:99999"]) {
    assert.throws(() => validate({ ...profile, baseUrl }));
  }
});

test("enforces field types and limits", () => {
  for (const invalid of [{ profileName: " " }, { tag: "x y" }, { notes: 1 }, { notes: "x".repeat(1001) }]) {
    assert.throws(() => validate({ ...profile, ...invalid }));
  }
});

test("creates, reloads, edits all fields and deletes the last profile", () => {
  const storage = new Map();
  storage.getItem = storage.get;
  storage.setItem = storage.set;
  saveProfiles(storage, loadProfiles(storage), NEW, profile);
  const saved = loadProfiles(storage);
  assert.equal(saved[0].notes, "Test");
  assert.throws(() => saveProfiles(storage, saved, NEW, { ...profile, profileName: "stage" }));
  const changed = { profileName: "Local", tag: "dev", baseUrl: "http://localhost:8080", notes: "Updated" };
  saveProfiles(storage, saved, 0, changed);
  assert.deepEqual({ ...loadProfiles(storage)[0] }, changed);
  saveProfiles(storage, loadProfiles(storage), 0, null);
  assert.equal(loadProfiles(storage).length, 0);
});

test("rejects corrupt storage and leaves rows intact on failed writes", () => {
  for (const data of ["{", "{}", JSON.stringify([{ ...profile, baseUrl: "data:,bad" }])]) {
    assert.throws(() => loadProfiles({ getItem: () => data }));
  }
  const rows = [profile];
  assert.throws(() => saveProfiles({ setItem() { throw Error("quota"); } }, rows, 0, null), /quota/);
  assert.equal(rows.length, 1);
});

function editor(profiles = [], phone, fetch) {
  const events = [];
  const location = { origin: "https://current.example", assign: url => events.push(["open", url]) };
  const localStorage = new Map([["orbis.environmentProfiles.v1", JSON.stringify(profiles)]]);
  localStorage.getItem = localStorage.get;
  localStorage.setItem = localStorage.set;
  localStorage.removeItem = localStorage.delete;
  const nodes = {};
  function node(id) {
    return nodes[id] ??= {
      dataset: {}, showModal() {}, replaceChildren() {},
      querySelector: selector => node(selector.replace(/^#/, "")),
      addEventListener(type, handler) { this["on" + type] = handler; },
    };
  }
  node("form").elements = Object.fromEntries(Object.keys(profile).map(key => [key, node(key)]));
  node("settingsBuildName").textContent = html.match(/id="settingsBuildName">([^<]*)</)[1];
  const page = {
    fetch, AbortSignal,
    URL, location, localStorage, window: { location, FleetWatchPhone: phone },
    document: { getElementById: node }, Option: class {}, fwVisibleInterval() {},
    FormData: class { constructor(form) {
      return Object.entries(form.elements).map(([key, input]) => [key, input.value]);
    } },
  };
  const card = html.match(/<script id="fwWaveDEControlsScript">([\s\S]*?)\/\/ Wave C upgrade/)[1];
  vm.runInNewContext(source + card + "syncAppConnectionCard(); })();", page);
  node("environmentBadge").onclick();
  return { nodes, events, localStorage };
}

test("About shows the running daemon version only after health confirms it", async () => {
  const release = fs.readFileSync(require.resolve("../VERSION"), "utf8").trim();
  for (const [version, expected] of [[release, "Orbis v" + release], ["v1.2.3", "Orbis v1.2.3"], ["invalid", "Orbis"]]) {
    const { nodes } = editor([], undefined, async url => ({
      ok: url === "/v1/health", json: async () => ({ version }),
    }));
    assert.equal(nodes.settingsBuildName.textContent, "Orbis");
    await new Promise(setImmediate);
    assert.equal(nodes.settingsBuildName.textContent, expected);
  }
});

test("saving a profile enables same-tab switching and persists on the phone first", () => {
  const { nodes, events } = editor([], { setServerUrl(url) { events.push(["save", url]); return true; } });
  assert.equal(nodes.envSwitch.disabled, true);
  for (const [key, value] of Object.entries(profile)) nodes[key].value = value;
  nodes.form.onsubmit({ preventDefault() {} });
  assert.equal(nodes.envSwitch.disabled, false);
  assert.deepEqual(events, []);
  nodes.envSwitch.onclick();
  assert.deepEqual(events, [["save", "https://stage.example"], ["open", "https://stage.example"]]);
});

test("selected stored origin is revalidated and an old HTTP row does not block other profiles", () => {
  const { nodes, events } = editor([{ ...profile, baseUrl: "http://remote.example" }, profile]);
  nodes.envList.value = "0";
  nodes.envList.onchange();
  nodes.envSwitch.onclick();
  assert.match(nodes.output.textContent, /HTTPS/);
  assert.deepEqual(events, []);
  nodes.envList.value = "1";
  nodes.envList.onchange();
  nodes.envSwitch.onclick();
  assert.deepEqual(events, [["open", "https://stage.example"]]);
});

test("override offers Open only for a saved different origin and rejects changed storage", () => {
  const { nodes, events, localStorage } = editor();
  const { fwServerUrlInput: input, fwServerUrlSaveBtn: save, fwServerUrlOpenBtn: open } = nodes;
  save.onclick();
  assert.equal(open.hidden, true);
  input.value = "http://localhost:8080/";
  save.onclick();
  assert.equal(open.hidden, false);
  open.onclick();
  localStorage.setItem("fw_server_url_override_v1", "https://other.example");
  open.onclick();
  assert.match(nodes.fwAppConnStatus.textContent, /changed/);
  input.value = "https://u:p@host";
  input.oninput();
  save.onclick();
  assert.equal(open.hidden, true);
  assert.match(nodes.fwAppConnStatus.textContent, /credentials/);
  assert.deepEqual(events, [["open", "http://localhost:8080"]]);
});

test("a rejected or unavailable native setter prevents a misleading switch", () => {
  for (const phone of [{ setServerUrl: () => false }, { openServerUrl() {} }]) {
    const { nodes, events } = editor([], phone);
    nodes.fwServerUrlInput.value = profile.baseUrl;
    nodes.fwServerUrlSaveBtn.onclick();
    nodes.fwServerUrlOpenBtn.onclick();
    assert.deepEqual(events, []);
    assert.match(nodes.fwAppConnStatus.textContent, /app/);
  }
});
