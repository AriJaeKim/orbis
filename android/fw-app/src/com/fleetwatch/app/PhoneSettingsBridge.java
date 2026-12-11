package com.fleetwatch.app;

final class PhoneSettingsBridge {
    static final String PREFIX = "FleetWatchPhone.";

    interface BubbleSetting {
        void set(boolean enabled);
    }

    private final String version;
    private final Runnable settings;
    private final Runnable serverUrl;
    private final Runnable reload;
    private final Runnable update;
    private final java.util.function.BooleanSupplier bubbles;
    private final BubbleSetting setBubbles;

    PhoneSettingsBridge(String version, Runnable settings, Runnable serverUrl, Runnable reload,
                        Runnable update, java.util.function.BooleanSupplier bubbles, BubbleSetting setBubbles) {
        this.version = version;
        this.settings = settings;
        this.serverUrl = serverUrl;
        this.reload = reload;
        this.update = update;
        this.bubbles = bubbles;
        this.setBubbles = setBubbles;
    }

    static boolean isAllowed(String server, String caller, String current, boolean transportAllowed) {
        return transportAllowed && BubblePage.isDocument(server, caller) && BubblePage.isDocument(server, current);
    }

    String invoke(String server, String caller, String current, boolean transportAllowed, String method, String value) {
        if (!isAllowed(server, caller, current, transportAllowed)) return null;
        switch (method) {
            case PREFIX + "getAppVersion": return version;
            case PREFIX + "openPhoneSettings": settings.run(); break;
            case PREFIX + "openServerUrl": serverUrl.run(); break;
            case PREFIX + "reloadPage": reload.run(); break;
            case PREFIX + "updateApk": update.run(); break;
            case PREFIX + "getPageBubblesEnabled": return Boolean.toString(bubbles.getAsBoolean());
            case PREFIX + "setPageBubblesEnabled":
                if (!"true".equals(value) && !"false".equals(value)) return null;
                setBubbles.set(Boolean.parseBoolean(value));
                break;
            default: return null;
        }
        return "";
    }

    // A prompt carries the requesting frame's URL. addJavascriptInterface exposes native methods to every frame.
    static String script(String quotedEntryUrl) {
        return String.join("\n",
                "((entry) => {",
                "  if (location.origin !== new URL(entry).origin || window.FleetWatchPhone) return;",
                "  const prompt = window.prompt.bind(window);",
                "  const call = (method, value = '') => prompt('" + PREFIX + "' + method, value);",
                "  Object.defineProperty(window, 'FleetWatchPhone', { value: Object.freeze({",
                "    getAppVersion: () => call('getAppVersion') || '',",
                "    openPhoneSettings: () => { call('openPhoneSettings'); },",
                "    openServerUrl: () => { call('openServerUrl'); },",
                "    reloadPage: () => { call('reloadPage'); },",
                "    updateApk: () => { call('updateApk'); },",
                "    getPageBubblesEnabled: () => call('getPageBubblesEnabled') === 'true',",
                "    setPageBubblesEnabled: (enabled) => {",
                "      if (typeof enabled === 'boolean') call('setPageBubblesEnabled', String(enabled));",
                "    }",
                "  }) });",
                "  window.dispatchEvent(new Event('fleetwatchphoneready'));",
                "})(" + quotedEntryUrl + ");");
    }
}
