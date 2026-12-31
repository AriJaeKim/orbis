package com.fleetwatch.app;

import java.io.IOException;
import java.net.HttpURLConnection;
import java.net.URI;
import java.util.EnumSet;
import java.util.function.Predicate;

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
        final boolean retryTransport;
        final boolean blocksAutomaticProbe;

        Decision(Action action, boolean showTailscaleGuidance, int code) {
            this.action = action;
            this.showTailscaleGuidance = showTailscaleGuidance;
            this.retryTransport = action == Action.RETRY_CONNECTION && transportFailure(code);
            this.blocksAutomaticProbe = action == Action.CHECK_SERVER_CERTIFICATE || authorizationRejected(code);
        }
    }

    private long currentNavigationId;
    private long failedNavigationId = -1;

    static Decision decide(boolean hasServerUrl, int webErrorCode, boolean tlsFailure,
                           String configuredServerUrl) {
        if (!hasServerUrl) {
            return new Decision(Action.SET_SERVER_URL, false, webErrorCode);
        }
        if (tlsFailure || webErrorCode == ERROR_FAILED_SSL_HANDSHAKE) {
            return new Decision(Action.CHECK_SERVER_CERTIFICATE, false, webErrorCode);
        }
        return new Decision(Action.RETRY_CONNECTION, isTailscaleProfile(configuredServerUrl), webErrorCode);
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

    private static boolean authorizationRejected(int status) {
        return status == HttpURLConnection.HTTP_UNAUTHORIZED || status == HttpURLConnection.HTTP_FORBIDDEN;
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

    private boolean foreground;
    private boolean loadRequested;
    private Decision failure;
    private String pendingHttpDocument;
    // A green health endpoint can coexist with a broken page. Rearm on outage, route change or success.
    private String retriedServer;
    private volatile Probe activeProbe;

    void setForeground(boolean resumed) {
        foreground = resumed;
        if (!resumed) cancelProbe();
    }

    boolean probeInFlight() {
        return activeProbe != null;
    }

    // Native launcher health success or a completed dashboard navigation.
    void onOnline() {
        failedOrigins.clear();
        retriedServer = null;
    }

    void cancelProbe() {
        activeProbe = null;
    }

    boolean waitingForTransport() {
        return failure != null && failure.retryTransport;
    }

    // Invalidate work at the button press, before WebView delivers onPageStarted.
    void onLoadRequested() {
        cancelProbe();
        failure = null;
        pendingHttpDocument = null;
        loadRequested = true;
    }

    private static String documentUrl(String url) {
        if (url == null || url.isEmpty()) return null;
        int fragment = url.indexOf('#');
        return fragment < 0 ? url : url.substring(0, fragment);
    }

    long onNavigationStarted(String server, String url) {
        // stopLoading cannot retract callbacks already queued by the previous server.
        if (!MicBridge.isSameOriginIgnoringFragment(server, url)) return -1;
        // Chromium can report the HTTP error before committing its error document.
        // Only that document inherits the failure and any in-flight peer probe.
        boolean errorPage = pendingHttpDocument != null && pendingHttpDocument.equals(documentUrl(url));
        pendingHttpDocument = null;
        loadRequested = false;
        currentNavigationId++;
        if (errorPage) {
            failedNavigationId = currentNavigationId;
        } else {
            cancelProbe();
            failure = null;
        }
        return currentNavigationId;
    }

    boolean onMainFrameFailure(long navigationId, Decision decision) {
        if (navigationId != currentNavigationId) return false;
        // A secondary WebView error must not turn a certificate or HTTP error into a retry.
        if (failure != null) {
            if (failure.blocksAutomaticProbe && decision.action != Action.CHECK_SERVER_CERTIFICATE) return false;
            if (!failure.retryTransport && decision.retryTransport) return false;
        }
        cancelProbe();
        loadRequested = false;
        pendingHttpDocument = null;
        failedNavigationId = navigationId;
        failure = decision;
        return true;
    }

    Decision onMainFrameError(long navigationId, String server, String url, int code, boolean tlsFailure) {
        if (!MicBridge.isSameOriginIgnoringFragment(server, url)) return null;
        Decision error = decide(true, code, tlsFailure, server);
        return onMainFrameFailure(navigationId, error) ? error : null;
    }

    Decision onVpnLost(long navigationId, String server) {
        Decision lostVpn = decide(true, ERROR_CONNECT, false, server);
        if (!onMainFrameFailure(navigationId, lostVpn)) return null;
        retriedServer = null;
        return lostVpn;
    }

    // WebView copies intercepted responses. Tag the local denial so it survives a fast VPN return
    // without treating a server's own 403 reason phrase as a signal to retry.
    final String vpnBlockedReason = "VPN unavailable " + java.util.UUID.randomUUID();

    Decision onMainFrameHttpError(long navigationId, String server, String url, int status, String reason) {
        boolean blocked = status == HttpURLConnection.HTTP_FORBIDDEN && vpnBlockedReason.equals(reason)
                && MicBridge.isSameOriginIgnoringFragment(server, url);
        Decision error = blocked ? onVpnLost(navigationId, server)
                : onMainFrameError(navigationId, server, url, status, false);
        if (error != null) pendingHttpDocument = documentUrl(url);
        return error;
    }

    interface HealthCheck {
        int status(String server) throws IOException;
    }

    enum ProbeAction { IGNORE, RETRY_CURRENT, SWITCH, UNAVAILABLE }
    private enum Health { UNKNOWN, HEALTHY, OFFLINE }

    // Each probe is its own generation. Only the active one may act on its result.
    Probe beginProbe(ServerHistory history, String switchBack, boolean disconnected) {
        if (!foreground || history.current.isEmpty()) return null;
        if (switchBack != null) {
            if (switchBack.isEmpty()) return null;
        } else {
            if (loadRequested || (failure != null && failure.blocksAutomaticProbe)) return null;
            history.recent.removeIf(url -> !canFailOverTo(url));
            if (history.recent.isEmpty() && (disconnected || !waitingForTransport())) return null;
            if (!disconnected && activeProbe != null) return null;
        }
        activeProbe = new Probe(history, switchBack, disconnected);
        return activeProbe;
    }

    final class Probe {
        private final ServerHistory history;
        private final String switchBack;
        private final boolean disconnected;
        private Health current = Health.UNKNOWN;
        private String selected = "";

        private Probe(ServerHistory history, String switchBack, boolean disconnected) {
            this.history = history;
            this.switchBack = switchBack;
            this.disconnected = disconnected;
        }

        private boolean reachable(HealthCheck check, String url) {
            if (activeProbe != this) return false;
            try {
                return check.status(url) == HttpURLConnection.HTTP_OK;
            } catch (IOException | RuntimeException unavailable) {
                return false;
            }
        }

        // Health worker only. The UI receives the completed result via its handler.
        void check(HealthCheck check) {
            if (activeProbe != this) return;
            if (switchBack != null) {
                if (reachable(check, switchBack)) selected = switchBack;
                return;
            }
            if (!disconnected) {
                try {
                    int status = check.status(history.current);
                    if (authorizationRejected(status)) return;
                    current = status == HttpURLConnection.HTTP_OK ? Health.HEALTHY : Health.OFFLINE;
                } catch (javax.net.ssl.SSLException | RuntimeException unsafe) {
                    return;
                } catch (IOException offline) {
                    current = Health.OFFLINE;
                }
                if (current == Health.HEALTHY) return;
            }
            selected = history.firstHealthy(url -> reachable(check, url));
        }

        ProbeAction finish(String saved, Predicate<String> allowed) {
            if (activeProbe != this) return ProbeAction.IGNORE;
            cancelProbe();
            if (!foreground || !history.current.equals(saved)) return ProbeAction.IGNORE;
            if (current == Health.OFFLINE) retriedServer = null;
            if (current == Health.HEALTHY && waitingForTransport()
                    && !saved.equals(retriedServer) && allowed.test(saved)) {
                retriedServer = saved;
                onLoadRequested();
                return ProbeAction.RETRY_CURRENT;
            }
            if (selected.isEmpty() || !allowed.test(selected)) return ProbeAction.UNAVAILABLE;
            if (switchBack == null) recordFailover(saved);
            retriedServer = null;
            onLoadRequested();
            return ProbeAction.SWITCH;
        }

        String selected() {
            return selected;
        }
    }

    // Compare fresh snapshots, never the network named in a possibly delayed callback.
    enum Transport { WIFI, CELLULAR, VPN, TAILSCALE }
    private long network;
    private EnumSet<Transport> transports = EnumSet.noneOf(Transport.class);
    private boolean validated;

    boolean onNetworkChanged(long handle, EnumSet<Transport> active, boolean ready, boolean requiresVpn) {
        if (!foreground) return false;
        boolean changed = handle != network || !active.equals(transports) || (ready && !validated);
        network = handle;
        transports = active;
        validated = ready;
        if (!changed) return false;
        // A handoff can complete before WebView reports the reload's timeout.
        retriedServer = null;
        if (!waitingForTransport()) return false;
        if ((requiresVpn || handle == 0) && !active.contains(Transport.TAILSCALE)) return false;
        onLoadRequested();
        return true;
    }

    static final class PageFinish {
        final boolean injectPhoneSettings;
        final boolean attachBubbles;
        final boolean clearOverlay;
        final Decision transportFailure;

        PageFinish(boolean injectPhoneSettings, boolean attachBubbles, boolean clearOverlay,
                   Decision transportFailure) {
            this.injectPhoneSettings = injectPhoneSettings;
            this.attachBubbles = attachBubbles;
            this.clearOverlay = clearOverlay;
            this.transportFailure = transportFailure;
        }
    }

    PageFinish onPageFinished(long navigationId, String startedUrl, String server, String url,
                              String currentUrl, boolean transportAllowed) {
        // In the start -> HTTP error -> finish ordering there is no later commit to adopt.
        if (navigationId == currentNavigationId && pendingHttpDocument != null
                && pendingHttpDocument.equals(documentUrl(url))) pendingHttpDocument = null;
        // A successful same-origin redirect can finish at a different path than it started.
        boolean currentPage = !loadRequested && navigationId == currentNavigationId
                && navigationId > failedNavigationId && MicBridge.isSameOriginIgnoringFragment(server, startedUrl)
                && MicBridge.isSameOriginIgnoringFragment(server, url) && url.equals(currentUrl);
        if (currentPage && !transportAllowed) {
            // The VPN can disappear after the document arrives without a WebView error.
            return new PageFinish(false, false, false, onVpnLost(navigationId, server));
        }
        if (currentPage) onOnline();
        return new PageFinish(PhoneSettingsBridge.isAllowed(server, url, currentUrl, transportAllowed),
                transportAllowed && BubblePage.isDocument(server, url), currentPage, null);
    }
}
