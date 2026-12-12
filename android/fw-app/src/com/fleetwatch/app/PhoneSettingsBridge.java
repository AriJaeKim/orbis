package com.fleetwatch.app;

final class PhoneSettingsBridge {
    static final String PREFIX = "FleetWatchPhone.";
    static final String METHOD_HAPTIC_TICK = "hapticTick";
    static final String METHOD_GET_APP_VERSION = "getAppVersion";
    static final String METHOD_OPEN_PHONE_SETTINGS = "openPhoneSettings";
    static final String METHOD_OPEN_SERVER_URL = "openServerUrl";
    static final String METHOD_RELOAD_PAGE = "reloadPage";
    static final String METHOD_UPDATE_APK = "updateApk";
    static final String METHOD_GET_PAGE_BUBBLES_ENABLED = "getPageBubblesEnabled";
    static final String METHOD_SET_PAGE_BUBBLES_ENABLED = "setPageBubblesEnabled";
    static final String METHOD_IS_VOICE_INPUT_AVAILABLE = "isVoiceInputAvailable";
    static final String METHOD_START_VOICE_INPUT = "startVoiceInput";
    static final String METHOD_IS_PIP_SUPPORTED = "isPipSupported";
    static final String METHOD_GET_PIP_ENABLED = "getPipEnabled";
    static final String METHOD_SET_PIP_ENABLED = "setPipEnabled";
    static final String METHOD_ENTER_PIP = "enterPip";
    static final String METHOD_FLOAT_AS_BUBBLE = "floatAsBubble";
    static final String PIP_MODE_EVENT = "fleetwatchpipchange";

    interface PipSettings {
        boolean supported();
        boolean enabled();
        void setEnabled(boolean enabled);
        boolean enter();
    }

    interface MessageSettings {
        boolean enabled();
        void setEnabled(boolean enabled);
        boolean available();
        boolean post(String json);
        boolean test();
        boolean floatBubble();
    }

    interface BubbleSetting {
        void set(boolean enabled);
    }

    interface VoiceStarter {
        boolean start(String languageTag);
    }

    private final MessageSettings messages;
    private final PipSettings pip;
    private final String version;
    private final Runnable hapticTick;
    private final Runnable settings;
    private final Runnable serverUrl;
    private final java.util.function.Consumer<String> persistServer;
    private final Runnable reload;
    private final Runnable update;
    private final java.util.function.BooleanSupplier bubbles;
    private final BubbleSetting setBubbles;
    private final java.util.function.BooleanSupplier voiceAvailable;
    private final VoiceStarter startVoice;

    PhoneSettingsBridge(String version, Runnable settings, Runnable serverUrl,
                        java.util.function.Consumer<String> persistServer, Runnable reload,
                        Runnable update, java.util.function.BooleanSupplier bubbles, BubbleSetting setBubbles,
                        java.util.function.BooleanSupplier voiceAvailable, VoiceStarter startVoice,
                        Runnable hapticTick, MessageSettings messages, PipSettings pip) {
        this.messages = messages;
        this.pip = pip;
        this.hapticTick = hapticTick;
        this.version = version;
        this.settings = settings;
        this.serverUrl = serverUrl;
        this.persistServer = persistServer;
        this.reload = reload;
        this.update = update;
        this.bubbles = bubbles;
        this.setBubbles = setBubbles;
        this.voiceAvailable = voiceAvailable;
        this.startVoice = startVoice;
    }

    static boolean isAllowed(String server, String caller, String current, boolean transportAllowed) {
        return transportAllowed && BubblePage.isDocument(server, caller) && BubblePage.isDocument(server, current);
    }

    String invoke(String server, String caller, String current, boolean transportAllowed, String method, String value) {
        if (method == null || !isAllowed(server, caller, current, transportAllowed)) return null;
        switch (method) {
            case PREFIX + METHOD_HAPTIC_TICK: hapticTick.run(); break;
            case PREFIX + METHOD_GET_APP_VERSION: return version;
            case PREFIX + METHOD_OPEN_PHONE_SETTINGS: settings.run(); break;
            case PREFIX + METHOD_OPEN_SERVER_URL: serverUrl.run(); break;
            case PREFIX + "setServerUrl":
                // The page navigates once after persistence. Keep the APK transport policy intact.
                if (!ApkUpdateVerifier.isValidServerUrl(value) || !value.startsWith("https://")
                        || !value.equals(value.trim())
                        || !java.net.URI.create(value).getRawPath().isEmpty()) return "false";
                persistServer.accept(value);
                return "true";
            case PREFIX + METHOD_RELOAD_PAGE: reload.run(); break;
            case PREFIX + METHOD_UPDATE_APK: update.run(); break;
            case PREFIX + METHOD_GET_PAGE_BUBBLES_ENABLED: return Boolean.toString(bubbles.getAsBoolean());
            case PREFIX + METHOD_SET_PAGE_BUBBLES_ENABLED:
                if (!"true".equals(value) && !"false".equals(value)) return null;
                setBubbles.set(Boolean.parseBoolean(value));
                break;
            case PREFIX + "getMessageBubblesEnabled": return Boolean.toString(messages.enabled());
            case PREFIX + "setMessageBubblesEnabled":
                if (!"true".equals(value) && !"false".equals(value)) return null;
                messages.setEnabled(Boolean.parseBoolean(value));
                break;
            case PREFIX + "canUseMessageBubbles":
                return Boolean.toString(messages.enabled() && messages.available());
            case PREFIX + "notifyMessageBubble":
                return Boolean.toString(messages.enabled() && messages.post(value));
            case PREFIX + "testMessageBubble": return Boolean.toString(messages.test());
            case PREFIX + METHOD_FLOAT_AS_BUBBLE: return Boolean.toString(messages.floatBubble());
            case PREFIX + METHOD_IS_VOICE_INPUT_AVAILABLE:
                return Boolean.toString(voiceAvailable != null && voiceAvailable.getAsBoolean());
            case PREFIX + METHOD_START_VOICE_INPUT:
                return Boolean.toString(startVoice != null && startVoice.start(MicBridge.sanitizeLanguageTag(value)));
            case PREFIX + METHOD_IS_PIP_SUPPORTED:
                return Boolean.toString(pip != null && pip.supported());
            case PREFIX + METHOD_GET_PIP_ENABLED:
                return Boolean.toString(pip != null && pip.supported() && pip.enabled());
            case PREFIX + METHOD_SET_PIP_ENABLED:
                if (!"true".equals(value) && !"false".equals(value)) return null;
                if (pip != null && pip.supported()) pip.setEnabled(Boolean.parseBoolean(value));
                break;
            case PREFIX + METHOD_ENTER_PIP:
                return Boolean.toString(pip != null && pip.supported() && pip.enter());
            default: return null;
        }
        return "";
    }

    // A prompt carries the requesting frame's URL. addJavascriptInterface exposes native methods to every frame.
    static String script(String quotedEntryUrl) {
        return String.join("\n",
                "((entry) => {",
                "  if (window !== window.top || location.origin !== new URL(entry).origin) return;",
                "  if (window.FleetWatchPhone) return;",
                "  const prompt = window.prompt.bind(window);",
                "  const call = (method, value = '') => prompt('" + PREFIX + "' + method, value);",
                "  Object.defineProperty(window, 'FleetWatchPhone', { value: Object.freeze({",
                "    " + METHOD_HAPTIC_TICK + ": () => { call('" + METHOD_HAPTIC_TICK + "'); },",
                "    " + METHOD_GET_APP_VERSION + ": () => call('" + METHOD_GET_APP_VERSION + "') || '',",
                "    " + METHOD_OPEN_PHONE_SETTINGS + ": () => { call('" + METHOD_OPEN_PHONE_SETTINGS + "'); },",
                "    " + METHOD_OPEN_SERVER_URL + ": () => { call('" + METHOD_OPEN_SERVER_URL + "'); },",
                "    setServerUrl: origin => call('setServerUrl', origin) === 'true',",
                "    " + METHOD_RELOAD_PAGE + ": () => { call('" + METHOD_RELOAD_PAGE + "'); },",
                "    " + METHOD_UPDATE_APK + ": () => { call('" + METHOD_UPDATE_APK + "'); },",
                "    " + METHOD_GET_PAGE_BUBBLES_ENABLED + ": () => call('"
                        + METHOD_GET_PAGE_BUBBLES_ENABLED + "') === 'true',",
                "    " + METHOD_SET_PAGE_BUBBLES_ENABLED + ": (enabled) => {",
                "      if (typeof enabled === 'boolean') call('" + METHOD_SET_PAGE_BUBBLES_ENABLED
                        + "', String(enabled));",
                "    },",
                "    getMessageBubblesEnabled: () => call('getMessageBubblesEnabled') === 'true',",
                "    setMessageBubblesEnabled: enabled => {",
                "      if (typeof enabled === 'boolean') call('setMessageBubblesEnabled', String(enabled));",
                "    },",
                "    testMessageBubble: () => call('testMessageBubble') === 'true',",
                "    " + METHOD_FLOAT_AS_BUBBLE + ": () => call('" + METHOD_FLOAT_AS_BUBBLE + "') === 'true',",
                "    " + METHOD_IS_VOICE_INPUT_AVAILABLE + ": () => call('"
                        + METHOD_IS_VOICE_INPUT_AVAILABLE + "') === 'true',",
                "    " + METHOD_START_VOICE_INPUT + ": (lang) => call('"
                        + METHOD_START_VOICE_INPUT + "', typeof lang === 'string' ? lang : '') === 'true',",
                "    " + METHOD_IS_PIP_SUPPORTED + ": () => call('" + METHOD_IS_PIP_SUPPORTED + "') === 'true',",
                "    " + METHOD_GET_PIP_ENABLED + ": () => call('" + METHOD_GET_PIP_ENABLED + "') === 'true',",
                "    " + METHOD_SET_PIP_ENABLED + ": (enabled) => {",
                "      if (typeof enabled === 'boolean') call('" + METHOD_SET_PIP_ENABLED + "', String(enabled));",
                "    },",
                "    " + METHOD_ENTER_PIP + ": () => call('" + METHOD_ENTER_PIP + "') === 'true'",
                "  }) });",
                "  window.dispatchEvent(new Event('fleetwatchphoneready'));",
                "})(" + quotedEntryUrl + ");");
    }

    static String pipModeScript(String quotedEntryUrl, boolean inPictureInPicture) {
        String flag = Boolean.toString(inPictureInPicture);
        return String.join("\n",
                "((entry, active) => {",
                "  if (window !== window.top || location.origin !== new URL(entry).origin) return;",
                "  if (document.documentElement) document.documentElement.classList.toggle('fw-pip-mode', active);",
                "  window.dispatchEvent(new CustomEvent('" + PIP_MODE_EVENT
                        + "', { detail: { inPictureInPicture: active } }));",
                "})(" + quotedEntryUrl + ", " + flag + ");");
    }
}
