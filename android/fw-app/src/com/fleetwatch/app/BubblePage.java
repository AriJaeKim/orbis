package com.fleetwatch.app;

import java.net.URI;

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
}
