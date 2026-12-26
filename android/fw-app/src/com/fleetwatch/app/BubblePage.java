package com.fleetwatch.app;

import java.net.URI;
import java.nio.charset.StandardCharsets;

/** The hosted navigation orb uses tab IDs. The bundled web UI labels its mobile buttons. */
enum BubblePage {
    CHATS("chats", "Chats"),
    PROJECT("project", "Project"),
    ORBIS("constellation", "Orbis"),
    MONITOR("monitor", "Monitor"),
    FLEET("fleet", "Fleet"),
    OVERVIEW("overview", "Overview"),
    TIMELINE("providers", "Timeline"),
    ORBIT("graph", "Orbit"),
    FLOWCHART("flowchart", "Flowchart"),
    SAFETY("diagnostics", "Safety"),
    SCHEDULES("schedules", "Schedules");

    final String id;
    final String title;

    BubblePage(String id, String title) {
        this.id = id;
        this.title = title;
    }

    static BubblePage find(String key) {
        if ("updates".equals(key)) return FLEET;
        for (BubblePage page : values()) {
            if (page.id.equals(key) || page.title.equals(key)) return page;
        }
        return null;
    }

    static String entryUrl(String server) {
        if (!ApkUpdateVerifier.isValidServerUrl(server)) return null;
        return URI.create(server.trim()).resolve("/").toString();
    }

    /** Keep shortcut IDs stable, but bind the launch intent to the server that issued it. */
    String intentIdentifier(String entry) {
        return id + "_" + ApkUpdateVerifier.sha256Hex(entry.getBytes(StandardCharsets.UTF_8));
    }

    static boolean isCurrent(String server, String saved, String threadId, boolean pages, boolean messages) {
        return server.equals(saved) && (threadId == null ? pages : messages);
    }

    static boolean isDocument(String server, String candidate) {
        if (candidate == null || !candidate.equals(candidate.trim())) return false;
        int hash = candidate.indexOf('#');
        String document = hash < 0 ? candidate : candidate.substring(0, hash);
        if (hash >= 0 && !candidate.substring(hash).equals("#/orchestrator")) return false;
        if (!ApkUpdateVerifier.isSameOrigin(server, document)) return false;
        URI uri = URI.create(document);
        String path = uri.getRawPath();
        return uri.getRawQuery() == null && (path.isEmpty() || "/".equals(path) || "/index.html".equals(path));
    }

    static boolean isAllowedSubresource(String server, String candidate) {
        if (candidate == null || !candidate.equals(candidate.trim())) return false;
        if (ApkUpdateVerifier.isSameOrigin(server, candidate)) return true;
        String lower = candidate.toLowerCase(java.util.Locale.ROOT);
        if (lower.startsWith("data:")) {
            for (int i = 0; i < candidate.length(); i++) {
                char c = candidate.charAt(i);
                if (c < 0x20 || c == 0x7f) return false;
            }
            return true;
        }
        if (lower.startsWith("blob:")) {
            return ApkUpdateVerifier.isSameOrigin(server, candidate.substring(5));
        }
        return false;
    }
}
