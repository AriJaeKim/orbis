package com.fleetwatch.app;

import java.util.ArrayList;
import java.util.List;

/** Prior servers, newest first. The active server is never a switch target. */
final class ServerHistory {
    static final int MAX_RECENT_URLS = 5;
    final String current;
    final List<String> recent = new ArrayList<>();

    ServerHistory(String current, String previous, String stored) {
        this.current = current.trim();
        remember(previous);
        for (String url : stored.split("\n")) remember(url);
    }

    private void remember(String raw) {
        String url = raw.trim();
        if (recent.size() < MAX_RECENT_URLS && !current.equals(url)
                && ApkUpdateVerifier.isValidServerUrl(url) && !recent.contains(url)) {
            recent.add(url);
        }
    }

    String firstHealthy(java.util.function.Predicate<String> healthy) {
        List<String> checked = new ArrayList<>();
        checked.add(current);
        for (String candidate : recent) {
            if (checked.stream().anyMatch(url -> ApkUpdateVerifier.isSameOrigin(url, candidate))) continue;
            checked.add(candidate);
            if (healthy.test(candidate)) return candidate;
        }
        return "";
    }

    String previous() {
        return recent.isEmpty() ? "" : recent.get(0);
    }

    String encode() {
        // Literal newlines are invalid in validated server URIs.
        return String.join("\n", recent);
    }

    ServerHistory switchTo(String target) {
        if (!ApkUpdateVerifier.isValidServerUrl(target)) throw new IllegalArgumentException("Invalid server");
        return new ServerHistory(target, current, encode());
    }
}
