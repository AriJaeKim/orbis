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
        location: { origin }, URL, Event,
        dispatchEvent(event) { assert.equal(event.type, "fleetwatchandroidready"); },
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

{
    const { context, attach, calls } = fixture("true");
    let enabled = false;
    context.FleetWatchPhone = {
        getMessageBubblesEnabled: () => enabled,
        setMessageBubblesEnabled: value => { enabled = value; },
        testMessageBubble: () => enabled,
        floatAsBubble: () => enabled
    };
    attach(entry, "", "");
    const bridge = context.FleetWatchAndroid;
    assert.equal(bridge.getMessageBubblesEnabled(), false);
    bridge.setMessageBubblesEnabled(true);
    assert.equal(bridge.testMessageBubble(), true);
    assert.equal(bridge.floatAsBubble(), true);
    assert.equal(bridge.canUseMessageBubbles(), true);
    assert.equal(bridge.notifyMessageBubble({}), false);
    assert.equal(bridge.notifyMessageBubble('{"text":"Hi"}'), true);
    assert.deepEqual(calls, [["FleetWatchPhone.canUseMessageBubbles", ""],
        ["FleetWatchPhone.notifyMessageBubble", '{"text":"Hi"}']]);
}

for (const origin of [new URL(entry).origin, "https://other.example"]) {
    const { context, attach, calls } = fixture("true", origin);
    const previews = [["Agent", '"); throw Error("injected") //']];
    let retry;
    context.MutationObserver = class {
        constructor(callback) { retry = callback; }
        observe() {}
        disconnect() { retry = null; }
    };
    context.setTimeout = () => {};
    attach(entry, "chats", "Chats", "thread:1", previews);
    context.switchTab = tab => calls.push(tab);
    context.__fwIsValidThreadLinkId = id => id === "thread:1";
    context.__fwLoadChatThread = (...args) => calls.push(args);
    retry?.();
    assert.deepEqual(calls, origin === new URL(entry).origin ? ["chats", ["thread:1", previews]] : []);
    assert.equal(context.FleetWatchAndroid, undefined);
    attach(entry, "chats", "Chats", '");alert(1)', []);
    assert.ok(!calls.some(call => Array.isArray(call) && call[0] !== "thread:1"));
}

// Exercise the actual inline script without a browser or Android runtime.
const html = fs.readFileSync(path.join(__dirname, "../../../web/index.html"), "utf8");
const source = html.match(/<script id="fwMessageBubbles">([\s\S]*?)<\/script>/)[1];
function target() {
    const handlers = new Map();
    return {
        addEventListener(type, fn) { handlers.set(type, fn); },
        emit(type, detail) { handlers.get(type)({ detail }); },
        setAttribute(key, value) { this[key] = value; }
    };
}
const elements = {};
const document = Object.assign(target(), {
    hidden: false,
    querySelector: () => null, querySelectorAll: () => [],
    getElementById(id) { return elements[id] ||= target(); }
});
const app = target();
let titleChanged;
vm.runInNewContext(source, {
    window: app, document, MutationObserver: class {
        constructor(fn) { titleChanged = fn; }
        observe() {}
    }
});
const { fwMessageBubblesRow: row, fwMessageBubblesToggle: toggle, fwFloatMessageBubble: floatBtn,
    fwTestMessageBubble: test, orchMessageBubble: pop, orchPageTitle: title } = elements;
assert.ok(row.hidden && pop.hidden && test.disabled && floatBtn.disabled);
let on = false;
let allowed = true;
let tests = 0;
let floats = 0;
const sent = [];
app.FleetWatchAndroid = {
    getMessageBubblesEnabled: () => on,
    setMessageBubblesEnabled: value => { on = value; },
    canUseMessageBubbles: () => on && allowed,
    testMessageBubble: () => { tests++; },
    floatAsBubble: () => { floats++; return true; },
    notifyMessageBubble: payload => { sent.push(JSON.parse(payload)); return true; }
};
app.emit("fleetwatchandroidready");
assert.equal(row.hidden, false);
assert.equal(toggle["aria-checked"], "false");
const reply = { ok: true, threadId: "chat1", messageId: "one", reply: "Hello", model: "Agent" };
const finish = detail => app.emit("fw:orch-prompt-finished", detail);
finish(reply);
assert.equal(sent.length, 0);
toggle.emit("click");
assert.equal(toggle["aria-checked"], "true");
assert.equal(test.disabled, false);
assert.equal(floatBtn.disabled, false);
test.emit("click");
assert.equal(tests, 1);
floatBtn.emit("click");
assert.equal(floats, 1);
app.__fwActiveChatThreadId = "chat2";
title.textContent = "Second";
titleChanged();
assert.equal(pop.hidden, false);
app.__fwAllThreads = [{ id: "chat1", title: "First" }];
for (const bad of [{ ok: false }, { partial: true }, { handled: true }, { reply: "" }, { messageId: null }]) {
    finish({ ...reply, ...bad });
}
finish(reply);
finish(reply);
assert.deepEqual(sent, [{ threadId: "main-console", title: "Main Console", sender: "First · Agent", text: "Hello", autoExpand: false }]);
pop.emit("click");
assert.equal(sent.at(-1).threadId, "chat2");
assert.equal(sent.at(-1).manual, true);
assert.equal(sent.at(-1).autoExpand, true);
document.hidden = true;
finish({ ...reply, threadId: "chat2" });
assert.equal(sent.length, 3);
assert.equal(sent.at(-1).autoExpand, true);
const poll = app.__fwMessageBubblePoll;
const old = { role: "assistant", id: "old", content: "History" };
const fresh = { role: "assistant", id: "new", content: "New reply" };
const thread = messages => [{ id: "chat1", title: "First", messages }];
poll(thread([old]));
poll(thread([old, { ...fresh, partial: true }, { ...fresh, role: "user" }]));
poll(thread([old, { ...fresh, streaming: true }]));
assert.equal(sent.length, 3);
poll(thread([old, fresh]));
poll(thread([old, fresh]));
poll(thread([old]));
poll(thread([old, fresh]));
finish({ ...reply, messageId: "new" });
assert.equal(sent.length, 4);
assert.equal(sent.at(-1).text, fresh.content);
poll([{ id: "adhoc_a", status: "running" }], true);
const done = [{ id: "adhoc_a", status: "completed", reply: "Detached reply" }];
poll(done, true);
poll(done, true);
assert.equal(sent.length, 5);
poll([...done, { id: "adhoc_b", status: "completed", reply: "Quick", finished_at_ms: Date.now() }], true);
assert.equal(sent.length, 6);
document.querySelector = () => ({ dataset: { inspectedThread: "inspected" } });
pop.emit("click");
assert.equal(sent.at(-1).threadId, "inspected");
allowed = false;
app.emit("focus");
assert.ok(pop.hidden);
finish({ ...reply, messageId: "blocked" });
assert.equal(sent.length, 7);
toggle.emit("click");
assert.ok(!on && test.disabled && !poll.active);
