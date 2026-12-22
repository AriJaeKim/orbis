"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
require("../web/assets/schedule-state.js");
const { editor, retryLabel } = globalThis.ScheduleState;

class Node {
  constructor(tag) { Object.assign(this, { tag, value: "", textContent: "", children: [], error: "" }); }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(event, listener) { this[event] = listener; }
  setCustomValidity(text) { this.error = text; }
  reportValidity() { return !this.error; }
  all() { return [this, ...this.children.flatMap(child => child.all())]; }
}

function notepad(notes) {
  return { notepad: { total_bytes: 0, max_total_bytes: 65536, max_value_bytes: 16384,
    entries: Object.entries(notes).map(([key, value]) => ({ key, value })) } };
}

function fixture(notes = {}) {
  const calls = [];
  const ui = editor({ createElement: tag => new Node(tag) }, async (method, path, body) => {
    calls.push([method, path, body]);
    if (body?.value === "too big") throw new Error("notepad_value_too_large");
    if (method === "PUT") notes[body.key] = body.value;
    if (path.endsWith("?all=true")) for (const key of Object.keys(notes)) delete notes[key];
    else if (method === "DELETE") delete notes[decodeURIComponent(path.split("?key=")[1])];
    return notepad(notes);
  });
  const inputs = () => ui.element.all().filter(node => ["input", "textarea"].includes(node.tag));
  const press = (title, index = 0) =>
    ui.element.all().filter(node => node.tag === "button" && node.textContent === title)[index].click();
  const [command, args, directory, timeout] = inputs();
  return { ui, calls, notes, inputs, press, command, args, directory, timeout };
}

test("a monitor is sent when it is added, changed or removed, and only then", async () => {
  const { ui, command, args, directory, timeout } = fixture();
  assert.equal(timeout.min, "0.1");
  await ui.load(null);
  const body = {};
  ui.apply(body);
  assert.deepEqual(body, {});
  Object.assign(command, { value: " git " });
  args.value = "status\n--short\n";
  directory.value = "C:/repo";
  timeout.value = "2.5";
  ui.apply(body);
  const monitor = { command: "git", args: ["status", "--short"], working_dir: "C:/repo", timeout_ms: 2500 };
  assert.deepEqual(body.monitor, monitor);

  await ui.load({ id: "s1", monitor });
  const patch = {};
  ui.apply(patch);
  assert.deepEqual(patch, {});
  timeout.value = "0.5";
  assert.equal(ui.valid(), true);
  ui.apply(patch);
  assert.deepEqual(patch.monitor, { ...monitor, timeout_ms: 500 });
  await ui.load({ id: "s1", monitor: { ...monitor, timeout_ms: 500 } });
  assert.equal(timeout.value, "0.5");
  command.value = "";
  const cleared = {};
  ui.apply(cleared);
  assert.equal(cleared.monitor, null);
});

test("the hints name the runs whose prompt gets no change or notes", () => {
  const hints = fixture().ui.element.all().filter(node => node.className === "fws-hint" &&
    node.textContent.includes("except for backlog schedules and fixed-prompt local jobs"));
  assert.equal(hints.length, 2);
});

test("arguments with line breaks survive an edit unchanged", async () => {
  const { ui, args, timeout } = fixture();
  const monitor = { command: "node", args: ["-e", "a\nb", ""] };
  await ui.load({ id: "s1", monitor });
  timeout.value = "5";
  const patch = {};
  ui.apply(patch);
  assert.deepEqual(patch.monitor, { ...monitor, timeout_ms: 5000 });
  assert.equal(ui.valid(), true);
  for (const bad of ["[1]", "{}", "[\"a\""]) {
    args.value = bad;
    assert.equal(ui.valid(), false, bad);
  }
});

test("notes are read, saved, added, deleted and cleared by key", async () => {
  const { ui, calls, notes, inputs, press } = fixture({ "last seen": "v1", b: "2" });
  await ui.load({ id: "sched/1" });
  assert.deepEqual(calls.shift(), ["GET", "/sched%2F1/notepad", undefined]);
  const [first, second, newKey, newValue] = inputs().slice(4);
  assert.equal(first.value, "v1");
  first.value = "v2";
  second.value = "unsaved";
  await press("Save note");
  assert.equal(notes["last seen"], "v2");
  assert.equal(inputs()[5].value, "unsaved", "saving one note keeps another draft");
  await press("Delete note");
  assert.deepEqual(calls.pop(), ["DELETE", "/sched%2F1/notepad?key=last%20seen", undefined]);
  newKey.value = "c";
  newValue.value = "too big";
  await press("Add note");
  assert.equal(newValue.value, "too big", "a refused note stays in the form");
  assert.ok(ui.element.all().some(node => node.textContent === "Not saved: notepad_value_too_large"));
  newValue.value = "3";
  await press("Add note");
  assert.deepEqual([notes.c, newKey.value, newValue.value], ["3", "", ""]);

  globalThis.confirm = () => false;
  await press("Clear all notes");
  assert.deepEqual(Object.keys(notes), ["b", "c"]);
  globalThis.confirm = () => true;
  await press("Clear all notes");
  delete globalThis.confirm;
  assert.deepEqual(notes, {});
});

test("a slow notepad answer never lands in another schedule's editor", async () => {
  const waiting = [];
  const ui = editor({ createElement: tag => new Node(tag) }, () => new Promise(resolve => waiting.push(resolve)));
  const first = ui.load({ id: "a" });
  const second = ui.load({ id: "b" });
  waiting[1](notepad({ mine: "b" }));
  waiting[0](notepad({ other: "a" }));
  await Promise.all([first, second]);
  const text = ui.element.all().map(node => node.textContent);
  assert.ok(text.includes("mine"));
  assert.ok(!text.includes("other"));
});

test("only a booked retry is shown", () => {
  assert.equal(retryLabel({}), "");
  assert.equal(retryLabel({ retry: { attempt: 1 } }), "");
  assert.equal(retryLabel({ status: "paused", retry: { attempt: 1, retry_at_ms: 4e12 } }), "");
  assert.equal(retryLabel({ status: "completed", retry: { attempt: 1, retry_at_ms: 4e12 } }), "");
  assert.match(retryLabel({ status: "active", retry: { attempt: 2, retry_at_ms: 4e12 } }), /^Retry 2 at .+ before using a tool$/);
  assert.match(retryLabel({ retry: { attempt: 2, retry_at_ms: 4e12 } }), /^Retry 2 at .+ before using a tool$/);
});
