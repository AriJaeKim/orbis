import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
const source = html.slice(html.indexOf("  function setupPolymathPacks()"), html.indexOf("  function setupHarnesses()"));
const music = { id: "music", name: "<Music>", domain: "music", version: "1.0.0", enabled: true, built_in: true };

function mount(hostname = "localhost") {
  const calls = [], downloads = [];
  function element() {
    return {
      children: [], append(child) { this.children.push(child); },
      replaceChildren() { this.children = []; }, focus() {},
      click() { downloads.push(this.download); }
    };
  }
  const ui = Object.fromEntries([...html.matchAll(/id="(pack[A-Z]\w+)"/g)].map(m => [m[1], element()]));
  assert.match(html, /^  setupPolymathPacks\(\);/m);
  vm.runInNewContext(source + "\nsetupPolymathPacks()", {
    $: id => ui[id], location: {hostname}, document: {createElement: element},
    confirm: () => true, harnessHeaders: () => ({Authorization: "Bearer fixture"}),
    URL, Blob, setTimeout,
    fetch: async (path, options) => {
      calls.push([path, options.method, options.body]);
      assert.equal(options.headers.Authorization, "Bearer fixture");
      assert.equal(options.redirect, "error");
      const saved = options.body ? JSON.parse(options.body) : music;
      const value = path.endsWith("/export") ? {...music, built_in:false} : {packs:[saved]};
      if (options.body && JSON.parse(options.body).id === "taken")
        return {ok:false, status:409, json:async () => ({error:{code:"pack_id_taken"}})};
      return {ok:true, json:async () => value};
    }
  });
  return {ui,calls,downloads};
}

test("inspect, edit, export and reset use daemon data and distinct routes", async () => {
  const {ui,calls,downloads} = mount();
  await ui.packLoad.onclick();
  const [label,edit,saveFile,reset] = ui.packList.children[0].children;
  assert.match(label.textContent, /^<Music>/);
  edit.onclick();
  assert.deepEqual(JSON.parse(ui.packJson.value),music);
  ui.packJson.value = JSON.stringify({...music,enabled:false});
  await ui.packSave.onclick();
  assert.equal(JSON.parse(calls[1][2]).enabled,false);
  await saveFile.onclick();
  assert.deepEqual(downloads,["music.json"]);
  await reset.onclick();
  assert.deepEqual(calls.map(c => c.slice(0,2)),[
    ["/v1/packs","GET"],["/v1/packs/music","PUT"],
    ["/v1/packs/music/export","POST"],["/v1/packs/music","DELETE"]
  ]);
});

test("custom import preserves invalid or conflicting drafts until a successful save", async () => {
  const {ui,calls} = mount();
  ui.packNew.onclick();
  const draft = JSON.parse(ui.packJson.value);
  assert.equal(draft.built_in,false);
  ui.packJson.value = "{";
  await ui.packSave.onclick();
  assert.equal(calls.length,0);
  ui.packJson.value = JSON.stringify({...draft,id:"taken"});
  await ui.packSave.onclick();
  assert.equal(ui.packStatus.textContent,"pack_id_taken");
  assert.equal(ui.packEditor.hidden,false);
  ui.packJson.value = JSON.stringify(draft);
  await ui.packSave.onclick();
  assert.deepEqual(calls[1],["/v1/packs","POST",ui.packJson.value]);
  assert.equal(ui.packEditor.hidden,true);
  const remove = ui.packList.children[0].children.at(-1);
  assert.equal(remove.textContent,"Delete");
  await remove.onclick();
  assert.deepEqual(calls[2].slice(0,2),["/v1/packs/my-pack","DELETE"]);
});

test("remote pages cannot connect with a private bearer", () => {
  const {ui,calls} = mount("example.org");
  assert.equal(ui.packLoad.disabled,true);
  assert.equal(ui.packNew.disabled,true);
  assert.equal(calls.length,0);
});
