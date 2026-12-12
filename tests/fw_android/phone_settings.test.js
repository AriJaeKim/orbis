const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname,
    "../../rust/crates/fw-daemon/src/phone_settings.html"), "utf8");
assert.match(html, /<section[^>]*id="fwPhoneSettings">/);
assert.match(html, /<h3[^>]*>Phone Settings<\/h3>/);
assert.match(html, /<label data-phone-bubbles hidden><input type="checkbox"> Page Bubbles<\/label>/);

function eventTarget(properties = {}) {
    const listeners = new Map();
    return {
        ...properties,
        addEventListener(type, listener) { listeners.set(type, listener); },
        dispatch(type) { listeners.get(type)(); },
    };
}

const buttons = Array.from(html.matchAll(/<button[^>]*data-phone-action="([^"]+)"( hidden)?>([^<]+)<\/button>/g),
    ([, phoneAction, hidden, label]) => eventTarget({ dataset: { phoneAction }, hidden: !!hidden, label }));
assert.deepEqual(buttons.map(button => button.label),
    ["Reload Page", "Server URL", "Update APK", "Open Android Settings"]);
const [reload, ...nativeButtons] = buttons;
const bubbles = eventTarget({ checked: false });
const bubblesLabel = { hidden: true, querySelector: selector => selector === "input" ? bubbles : null };
const section = {
    querySelector: selector => ({
        '[data-phone-action="reloadPage"]': reload,
        "[data-phone-bubbles]": bubblesLabel,
    })[selector],
    querySelectorAll: selector => selector === "button[data-phone-action][hidden]" ? nativeButtons : [],
};
const calls = [];
const window = eventTarget({ location: { reload: () => calls.push("browser reload") } });
const document = { getElementById: id => id === "fwPhoneSettings" ? section : null };
vm.runInNewContext(html.match(/<script>([\s\S]*?)<\/script>/)[1], { window, document });
assert.ok(nativeButtons.every(button => button.hidden));
assert.ok(bubblesLabel.hidden);
reload.dispatch("click");
assert.deepEqual(calls, ["browser reload"]);

let enabled = true;
let pipEnabled = true;
window.FleetWatchPhone = {
    reloadPage: () => calls.push("reload"),
    openServerUrl: () => calls.push("server"),
    updateApk: () => calls.push("update"),
    openPhoneSettings: () => calls.push("settings"),
    getPageBubblesEnabled: () => enabled,
    setPageBubblesEnabled: value => {
        assert.equal(typeof value, "boolean");
        enabled = value;
        calls.push(value);
    },
    isPipSupported: () => true,
    getPipEnabled: () => pipEnabled,
    setPipEnabled: value => {
        assert.equal(typeof value, "boolean");
        pipEnabled = value;
        calls.push("pip:" + value);
    },
    enterPip: () => {
        calls.push("enterPip");
        return true;
    },
};
window.dispatch("fleetwatchphoneready");
assert.ok(buttons.every(button => !button.hidden));
assert.equal(bubblesLabel.hidden, false);
assert.equal(bubbles.checked, true);
for (const button of buttons) button.dispatch("click");
for (const value of [false, true]) {
    bubbles.checked = value;
    bubbles.dispatch("change");
    assert.equal(enabled, value);
}
assert.deepEqual(calls, ["browser reload", "reload", "server", "update", "settings", false, true]);

const index = fs.readFileSync(path.join(__dirname, "../../web/index.html"), "utf8");
const card = index.split('id="fwPhoneSettingsGroup"')[1].split('id="fwPhoneBubblesRow"')[0];
assert.match(card, /<button[^>]*id="fwPhoneAndroidSettingsBtn"[^>]*>Open Android Settings<\/button>/);
assert.match(card, /id="fwPhonePipRow"/);
assert.match(card, /<button[^>]*id="fwPhoneEnterPipBtn"[^>]*>Enter PiP<\/button>/);
assert.match(card, /id="fwPhonePipToggle"/);
const android = eventTarget();
const pipEnter = eventTarget({ disabled: true });
const pipAttrs = { "aria-checked": "false" };
const pipToggle = eventTarget({
    disabled: true,
    getAttribute: k => pipAttrs[k],
    setAttribute: (k, v) => { pipAttrs[k] = v; },
});
const pipRow = { hidden: true };
const pipDesc = { textContent: "" };
const notices = [];
const app = eventTarget({ showToast: message => notices.push(message) });
const elements = {
    fwPhoneSettingsGroup: { classList: { toggle() {} } },
    fwPhoneAndroidSettingsBtn: android,
    fwPhonePipRow: pipRow,
    fwPhonePipDesc: pipDesc,
    fwPhoneEnterPipBtn: pipEnter,
    fwPhonePipToggle: pipToggle,
};
vm.runInNewContext(index.match(/<script id="fwPhoneSettings20261210">([\s\S]*?)<\/script>/)[1], {
    window: app,
    document: { getElementById: id => elements[id] },
    setTimeout() {},
});
assert.equal(pipRow.hidden, true);
assert.equal(pipToggle.disabled, true);
android.dispatch("click");
assert.deepEqual(notices, ["Android Settings is available in the Android app only"]);
app.FleetWatchPhone = window.FleetWatchPhone;
app.dispatch("fleetwatchphoneready");
assert.equal(pipRow.hidden, false);
assert.equal(pipToggle.disabled, false);
assert.equal(pipAttrs["aria-checked"], "true");
android.dispatch("click");
assert.equal(calls.at(-1), "settings");
assert.equal(notices.length, 1);
pipToggle.dispatch("click");
assert.equal(pipEnabled, false);
assert.equal(pipAttrs["aria-checked"], "false");
assert.equal(calls.at(-1), "pip:false");
pipEnter.dispatch("click");
assert.equal(calls.at(-1), "enterPip");
