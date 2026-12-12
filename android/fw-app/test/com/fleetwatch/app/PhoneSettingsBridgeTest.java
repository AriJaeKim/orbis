package com.fleetwatch.app;

import java.util.ArrayList;
import java.util.List;

public final class PhoneSettingsBridgeTest {
    private static final String SERVER = "https://fleet.example:8443";
    private static final String PAGE = SERVER + "/#/orchestrator";

    public static void main(String[] args) {
        testScriptContract();
        List<String> actions = new ArrayList<>();
        List<String> voiceLangs = new ArrayList<>();
        boolean[] enabled = {false};
        boolean[] messages = {false};
        boolean[] voiceAvailable = {true};
        boolean[] pipSupported = {true};
        boolean[] pipEnabled = {true};
        PhoneSettingsBridge bridge = new PhoneSettingsBridge("0.1.7",
                () -> actions.add("settings"), () -> actions.add("server"), actions::add,
                () -> actions.add("reload"), () -> actions.add("update"),
                () -> enabled[0], value -> enabled[0] = value,
                () -> voiceAvailable[0], lang -> {
                    voiceLangs.add(lang == null ? "<default>" : lang);
                    return voiceAvailable[0];
                }, () -> actions.add("tick"), new PhoneSettingsBridge.MessageSettings() {
                    public boolean enabled() { return messages[0]; }
                    public void setEnabled(boolean enabled) { messages[0] = enabled; }
                    public boolean available() { return true; }
                    public boolean post(String json) { return actions.add(json); }
                    public boolean test() { return actions.add("test"); }
                    public boolean floatBubble() { return actions.add("float"); }
                }, new PhoneSettingsBridge.PipSettings() {
                    public boolean supported() { return pipSupported[0]; }
                    public boolean enabled() { return pipEnabled[0]; }
                    public void setEnabled(boolean enabled) { pipEnabled[0] = enabled; }
                    public boolean enter() { return actions.add("enterPip"); }
                });
        expect("0.1.7", call(bridge, "getAppVersion", ""));
        expect("", call(bridge, "openPhoneSettings", ""));
        expect("", call(bridge, "openServerUrl", ""));
        for (String bad : List.of("https://a@b", "https://host/path", "http://stage.example", "javascript:bad")) {
            expect("false", call(bridge, "setServerUrl", bad));
        }
        expect("true", call(bridge, "setServerUrl", "https://stage.example"));
        expect("", call(bridge, "reloadPage", ""));
        expect("", call(bridge, "updateApk", ""));
        expect("", call(bridge, "hapticTick", ""));
        expect(List.of("settings", "server", "https://stage.example", "reload", "update", "tick"), actions);
        expect("false", call(bridge, "getPageBubblesEnabled", ""));
        expect("", call(bridge, "setPageBubblesEnabled", "true"));
        expect("true", call(bridge, "getPageBubblesEnabled", ""));
        expect(null, call(bridge, "setPageBubblesEnabled", "1"));
        expect("true", call(bridge, "getPageBubblesEnabled", ""));
        expect("", call(bridge, "setPageBubblesEnabled", "false"));
        expect("false", call(bridge, "getPageBubblesEnabled", ""));
        actions.clear();
        expect("false", call(bridge, "getMessageBubblesEnabled", ""));
        expect("false", call(bridge, "canUseMessageBubbles", ""));
        expect("false", call(bridge, "notifyMessageBubble", "blocked"));
        expect(null, call(bridge, "setMessageBubblesEnabled", "yes"));
        expect("", call(bridge, "setMessageBubblesEnabled", "true"));
        expect("true", call(bridge, "canUseMessageBubbles", ""));
        expect("true", call(bridge, "notifyMessageBubble", "reply"));
        expect("true", call(bridge, "testMessageBubble", ""));
        expect("true", call(bridge, "floatAsBubble", ""));
        expect(List.of("reply", "test", "float"), actions);
        expect("false", call(bridge, "getPageBubblesEnabled", ""));
        expect("true", call(bridge, "isVoiceInputAvailable", ""));
        expect("true", call(bridge, "startVoiceInput", "en-US"));
        expect("true", call(bridge, "startVoiceInput", "invalid;tag"));
        voiceAvailable[0] = false;
        expect("false", call(bridge, "isVoiceInputAvailable", ""));
        expect("false", call(bridge, "startVoiceInput", ""));
        expect(List.of("en-US", "<default>", "<default>"), voiceLangs);
        expect("true", call(bridge, "isPipSupported", ""));
        expect("true", call(bridge, "getPipEnabled", ""));
        expect("", call(bridge, "setPipEnabled", "false"));
        expect("false", call(bridge, "getPipEnabled", ""));
        expect(null, call(bridge, "setPipEnabled", "1"));
        expect("", call(bridge, "setPipEnabled", "true"));
        expect("true", call(bridge, "getPipEnabled", ""));
        actions.clear();
        expect("true", call(bridge, "enterPip", ""));
        expect(List.of("enterPip"), actions);
        pipSupported[0] = false;
        expect("false", call(bridge, "isPipSupported", ""));
        expect("false", call(bridge, "getPipEnabled", ""));
        expect("false", call(bridge, "enterPip", ""));
        pipSupported[0] = true;
        expect(null, call(bridge, "unknown", ""));
        actions.clear();
        voiceLangs.clear();
        String update = PhoneSettingsBridge.PREFIX + "updateApk";
        for (String blocked : new String[]{null, "about:blank", "https://other.example/",
                "https://fleet.example/", SERVER + "/login", SERVER + "/?untrusted=1"}) {
            expect(null, bridge.invoke(SERVER, blocked, PAGE, true, PhoneSettingsBridge.PREFIX + "hapticTick", ""));
            expect(null, bridge.invoke(SERVER, blocked, PAGE, true, update, ""));
            expect(null, bridge.invoke(SERVER, PAGE, blocked, true, update, ""));
            expect(null, bridge.invoke(SERVER, blocked, PAGE, true,
                    PhoneSettingsBridge.PREFIX + "getAppVersion", ""));
            expect(null, bridge.invoke(SERVER, blocked, PAGE, true,
                    PhoneSettingsBridge.PREFIX + "setPageBubblesEnabled", "true"));
            expect(null, bridge.invoke(SERVER, blocked, PAGE, true,
                    PhoneSettingsBridge.PREFIX + "isVoiceInputAvailable", ""));
            expect(null, bridge.invoke(SERVER, blocked, PAGE, true,
                    PhoneSettingsBridge.PREFIX + "startVoiceInput", "en-US"));
        }
        for (String name : List.of("notifyMessageBubble", "canUseMessageBubbles", "testMessageBubble",
                "floatAsBubble", "getMessageBubblesEnabled", "setMessageBubblesEnabled",
                "isPipSupported", "getPipEnabled", "setPipEnabled", "enterPip")) {
            String method = PhoneSettingsBridge.PREFIX + name;
            String foreign = "https://other.example/";
            expect(null, bridge.invoke(SERVER, foreign, PAGE, true, method, "false"));
            expect(null, bridge.invoke(SERVER, PAGE, foreign, true, method, "false"));
            expect(null, bridge.invoke(SERVER, PAGE, PAGE, false, method, "false"));
        }
        expect("true", call(bridge, "getMessageBubblesEnabled", ""));
        expect("", call(bridge, "setMessageBubblesEnabled", "false"));
        expect("false", call(bridge, "canUseMessageBubbles", ""));
        expect(null, bridge.invoke(SERVER, PAGE, PAGE, false, update, ""));
        expect(null, bridge.invoke(SERVER, PAGE, PAGE, false,
                PhoneSettingsBridge.PREFIX + "startVoiceInput", "en-US"));
        expect(null, bridge.invoke("https://old.example", PAGE, PAGE, true, update, ""));
        expect("false", call(bridge, "getPageBubblesEnabled", ""));
        expect(List.of(), actions);
        expect(List.of(), voiceLangs);
    }

    private static void testScriptContract() {
        String script = PhoneSettingsBridge.script("\"" + PAGE + "\"");
        expect(true, script.contains(PhoneSettingsBridge.PREFIX));
        for (String method : List.of("hapticTick", "getAppVersion", "openPhoneSettings", "openServerUrl",
                "setServerUrl",
                "reloadPage", "updateApk", "getPageBubblesEnabled", "setPageBubblesEnabled",
                "setMessageBubblesEnabled", "getMessageBubblesEnabled", "testMessageBubble", "floatAsBubble",
                "isVoiceInputAvailable", "startVoiceInput",
                "isPipSupported", "getPipEnabled", "setPipEnabled", "enterPip")) {
            if (!script.contains(method + ":") || !script.contains("call('" + method + "'")) {
                throw new AssertionError("Missing bridge script method: " + method);
            }
        }
        expect(true, script.contains("dispatchEvent(new Event('fleetwatchphoneready'))"));
        String pipOn = PhoneSettingsBridge.pipModeScript("\"" + PAGE + "\"", true);
        expect(true, pipOn.contains("fw-pip-mode"));
        expect(true, pipOn.contains(PhoneSettingsBridge.PIP_MODE_EVENT));
        expect(true, pipOn.contains(", true);"));
        String pipOff = PhoneSettingsBridge.pipModeScript("\"" + PAGE + "\"", false);
        expect(true, pipOff.contains(", false);"));
    }

    private static String call(PhoneSettingsBridge bridge, String method, String value) {
        return bridge.invoke(SERVER, PAGE, PAGE, true, PhoneSettingsBridge.PREFIX + method, value);
    }

    private static void expect(Object expected, Object actual) {
        if (!java.util.Objects.equals(expected, actual)) {
            throw new AssertionError("Expected " + expected + ", got " + actual);
        }
    }
}
