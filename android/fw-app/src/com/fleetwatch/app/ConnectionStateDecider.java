package com.fleetwatch.app;

import java.net.URI;

/** Pure connection guidance and WebView navigation state for JVM-side tests. */
final class ConnectionStateDecider {
    private static final long BACK_EXIT_WINDOW_MS = 2_000;

    static boolean shouldExit(long lastBackMs, long nowMs) {
        return lastBackMs >= 0 && nowMs >= lastBackMs && nowMs - lastBackMs < BACK_EXIT_WINDOW_MS;
    }

    static final int ERROR_HOST_LOOKUP = -2;
    static final int ERROR_CONNECT = -6;
    static final int ERROR_IO = -7;
    static final int ERROR_TIMEOUT = -8;
    static final int ERROR_FAILED_SSL_HANDSHAKE = -11;

    enum Action {
        SET_SERVER_URL,
        RETRY_CONNECTION,
        CHECK_SERVER_CERTIFICATE
    }

    static final class Decision {
        final Action action;
        final boolean showTailscaleGuidance;

        Decision(Action action, boolean showTailscaleGuidance) {
            this.action = action;
            this.showTailscaleGuidance = showTailscaleGuidance;
        }
    }

    private long currentNavigationId;
    private long failedNavigationId = -1;

    static Decision decide(boolean hasServerUrl, int webErrorCode, boolean tlsFailure,
                           String configuredServerUrl) {
        boolean tailscale = isTailscaleProfile(configuredServerUrl);
        if (!hasServerUrl) {
            return new Decision(Action.SET_SERVER_URL, false);
        }
        if (tlsFailure || webErrorCode == ERROR_FAILED_SSL_HANDSHAKE) {
            return new Decision(Action.CHECK_SERVER_CERTIFICATE, false);
        }
        switch (webErrorCode) {
            case ERROR_HOST_LOOKUP:
            case ERROR_TIMEOUT:
            case ERROR_CONNECT:
            case ERROR_IO:
                return new Decision(Action.RETRY_CONNECTION, tailscale);
            default:
                return new Decision(Action.RETRY_CONNECTION, tailscale);
        }
    }

    static boolean isTailscaleProfile(String configuredServerUrl) {
        if (configuredServerUrl == null || configuredServerUrl.trim().isEmpty()) {
            return false;
        }
        try {
            String host = URI.create(configuredServerUrl.trim()).getHost();
            if (host == null) {
                return false;
            }
            return host.toLowerCase(java.util.Locale.ROOT).endsWith(".ts.net")
                    || ApkUpdateVerifier.isTailscaleCgnatIpv4(host);
        } catch (IllegalArgumentException ignored) {
            return false;
        }
    }

    static boolean transportFailure(int code) {
        return code == ERROR_HOST_LOOKUP || code == ERROR_CONNECT || code == ERROR_IO
                || code == ERROR_TIMEOUT;
    }

    private volatile long probeGeneration;

    boolean isCurrentProbe(long generation) {
        return generation == probeGeneration;
    }

    // UI thread only. A health response does not prove the page can load.
    private final java.util.List<String> failedOrigins = new java.util.ArrayList<>();

    boolean canFailOverTo(String candidate) {
        return failedOrigins.size() < ServerHistory.MAX_RECENT_URLS
                && failedOrigins.stream().noneMatch(url -> ApkUpdateVerifier.isSameOrigin(url, candidate));
    }

    void recordFailover(String departed) {
        if (canFailOverTo(departed)) failedOrigins.add(departed);
    }

    private boolean probing;

    long beginProbe() {
        if (probing) return -1;
        probing = true;
        return ++probeGeneration;
    }

    void cancelProbe() {
        probeGeneration++;
        probing = false;
    }

    boolean finishProbe(long generation) {
        if (!probing || !isCurrentProbe(generation)) return false;
        probing = false;
        return true;
    }

    private boolean waitingForNetwork;

    boolean takeNetworkRetry(boolean transportAllowed) {
        if (!waitingForNetwork || !transportAllowed) return false;
        waitingForNetwork = false;
        return true;
    }

    long onNavigationStarted() {
        cancelProbe();
        waitingForNetwork = false;
        return ++currentNavigationId;
    }

    void onMainFrameFailure(long navigationId, Action action) {
        if (navigationId == currentNavigationId) {
            failedNavigationId = navigationId;
            waitingForNetwork = action == Action.RETRY_CONNECTION;
        }
    }

    static final class PageFinish {
        final boolean injectPhoneSettings;
        final boolean attachBubbles;
        final boolean clearOverlay;

        PageFinish(boolean injectPhoneSettings, boolean attachBubbles, boolean clearOverlay) {
            this.injectPhoneSettings = injectPhoneSettings;
            this.attachBubbles = attachBubbles;
            this.clearOverlay = clearOverlay;
        }
    }

    PageFinish onPageFinished(long navigationId, String startedUrl, String server, String url,
                              String currentUrl, boolean transportAllowed) {
        // A successful same-origin redirect can finish at a different path than it started.
        boolean clearOverlay = navigationId == currentNavigationId && navigationId > failedNavigationId
                && transportAllowed && ApkUpdateVerifier.isSameOrigin(server, startedUrl)
                && ApkUpdateVerifier.isSameOrigin(server, url) && url.equals(currentUrl);
        if (clearOverlay) failedOrigins.clear();
        return new PageFinish(PhoneSettingsBridge.isAllowed(server, url, currentUrl, transportAllowed),
                BubblePage.isDocument(server, url), clearOverlay);
    }
}
