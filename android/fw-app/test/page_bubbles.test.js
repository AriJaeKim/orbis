const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const entry = "https://fleet.example/";
const script = fs.readFileSync(path.join(__dirname, "../res/raw/page_bubbles.js"), "utf8");

function fixture(nativeResult, origin = new URL(entry).origin) {
    const calls = [];
    const tabs = [];
    const context = {
        location: { origin }, URL,
        prompt: (...args) => { calls.push(args); return nativeResult; },
        document: {
            querySelectorAll: () => tabs,
            addEventListener(type, fn) { assert.equal(type, "click"); this.click = fn; }
        }
    };
    context.window = context.top = context;
    const attach = vm.runInNewContext(script, context);
    return { context, attach, tabs, calls };
}

for (const reply of ["true", "false", null]) {
    const { context, attach, calls } = fixture(reply);
    attach(entry, "", "");
    assert.equal(context.FleetWatchAndroid.canUseBubbles(), reply === "true");
    const tab = { dataset: { tab: "constellation" }, textContent: "Orbis" };
    const event = { target: { closest: selector => selector === ".bottom-nav button.bottom-tab" && tab },
        isTrusted: true };
    // The mock has no preventDefault/stopPropagation: every reply must allow the ordinary tab switch.
    context.document.click(event);
    assert.deepEqual(calls.pop(), ["FleetWatchAndroid.openPageBubble", "constellation"]);
    context.document.click({ ...event, isTrusted: false });
    assert.equal(calls.length, 1);
}
for (const [id, title, dataTab] of [["project", "Project", "project"], ["providers", "Timeline", undefined]]) {
    const { context, attach, tabs, calls } = fixture("true");
    let selected;
    tabs.push({ dataset: { tab: dataTab }, textContent: title, click: () => { selected = id; } });
    attach(entry, id, title);
    assert.equal(selected, id);
    assert.equal(context.FleetWatchAndroid, undefined);
    assert.deepEqual(calls, []);
}
const foreign = fixture("true", "https://other.example");
foreign.attach(entry, "", "");
assert.equal(foreign.context.FleetWatchAndroid, undefined);
const frame = fixture("true");
frame.context.top = {};
frame.attach(entry, "", "");
assert.equal(frame.context.FleetWatchAndroid, undefined);
