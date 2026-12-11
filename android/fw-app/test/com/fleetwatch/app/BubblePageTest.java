package com.fleetwatch.app;

public final class BubblePageTest {
    public static void main(String[] args) {
        String server = "https://fleet.example:8444";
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
                server + "/download/fleet-watch.apk", server + "/v1/health", server + "/%2e%2e/",
                server + "//other.example/", server + "/?next=/files", server + "/#untrusted",
                server + "/index.html/../", server + "/ "}) {
            check(!BubblePage.isDocument(server, url), url);
        }
    }

    private static void check(boolean valid, String input) {
        if (!valid) throw new AssertionError(input);
    }
}
