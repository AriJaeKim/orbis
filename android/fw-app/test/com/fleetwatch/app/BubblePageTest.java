package com.fleetwatch.app;

public final class BubblePageTest {
    public static void main(String[] args) {
        String server = "https://fleet.example:8444";
        String replacement = "https://fleet.example:8447";
        check(BubblePage.isCurrent(server, server, null, true, false), "page on unchanged server");
        check(BubblePage.isCurrent(server, server, "thread", false, true), "message independent of pages");
        check(!BubblePage.isCurrent(server, replacement, null, true, true), "page after server switch");
        check(!BubblePage.isCurrent(server, replacement, "thread", true, true), "message after server switch");
        check(!BubblePage.isCurrent(server, server, null, false, true), "page disabled");
        check(!BubblePage.isCurrent(server, server, "thread", true, false), "message disabled");
        for (BubblePage page : BubblePage.values()) {
            check(BubblePage.find(page.id) == page && BubblePage.find(page.title) == page, page.id);
        }
        check(BubblePage.find("Chats") == BubblePage.CHATS, "Hosted tab");
        check(BubblePage.find("updates") == BubblePage.FLEET, "Bundled Fleet tab");
        for (String bad : new String[]{null, "", "/chats", "../project", "https://other.example/", "chats?x"}) {
            check(BubblePage.find(bad) == null, bad);
        }
        check((server + "/").equals(BubblePage.entryUrl(server + "/index.html")), "canonical entry");
        check(BubblePage.entryUrl("file:///fleet") == null, "invalid server");
        for (String path : new String[]{"", "/", "/index.html", "/#/orchestrator"}) {
            check(BubblePage.isDocument(server, server + path), path);
        }
        for (String url : new String[]{null, "about:blank", "data:text/html,fleet", "javascript:void(0)",
                "file:///index.html", "content://fleet/index.html", "https://other.example:8444/",
                "https://fleet.example:8443/", "https://fleet.example:8444@other.example/",
                "https://other.example@fleet.example:8444/", "http://fleet.example:8444/",
                "blob:https://fleet.example:8444/550e8400-e29b-41d4-a716-446655440000",
                server + "/download/fleet-watch.apk", server + "/v1/health", server + "/%2e%2e/",
                server + "//other.example/", server + "/?next=/files", server + "/#untrusted",
                server + "/index.html/../", server + "/ "}) {
            check(!BubblePage.isDocument(server, url), url);
        }
        // Subresources allow same-origin, inline data:, and same-origin blob: URLs.
        for (String ok : new String[]{
                server + "/v1/media/local?path=out.png",
                "data:image/png;base64,iVBORw0KGgo=",
                "DATA:image/webp;base64,UklGRg==",
                "blob:https://fleet.example:8444/550e8400-e29b-41d4-a716-446655440000",
                "BLOB:https://fleet.example:8444/abc-123"}) {
            check(BubblePage.isAllowedSubresource(server, ok), "allow subresource: " + ok);
        }
        String tailnet = "http" + "://" + "100.64.0.1:8444";
        check(BubblePage.isAllowedSubresource(tailnet, "blob:" + tailnet + "/uuid-1"), "tailnet blob");
        for (String bad : new String[]{
                null, "", " data:image/png;base64,AA==", "data:image/png;base64,AA==\n",
                "blob:https://other.example:8444/uuid", "blob:https://fleet.example:8443/uuid",
                "blob:http://fleet.example:8444/uuid", "blob:null/uuid", "blob:javascript:alert(1)",
                "https://other.example:8444/img.png", "file:///sdcard/a.png", "content://media/1"}) {
            check(!BubblePage.isAllowedSubresource(server, bad), "reject subresource: " + bad);
        }
    }

    private static void check(boolean valid, String input) {
        if (!valid) throw new AssertionError(input);
    }
}
