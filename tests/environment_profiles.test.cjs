const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const html = fs.readFileSync(require.resolve("../web/index.html"), "utf8");
const source = html.match(/<script id="environmentProfiles">([\s\S]*?)<\/script>/)[1];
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
  assert.equal(validate({ ...profile, baseUrl: "http://[::1]:8000" }).baseUrl, "http://[::1]:8000");
  for (const baseUrl of ["javascript:alert(1)", "file:///x", "https://a@b", "http://a/b",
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
