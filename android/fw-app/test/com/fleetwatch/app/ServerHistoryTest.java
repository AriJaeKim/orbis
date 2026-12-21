package com.fleetwatch.app;

import java.util.Arrays;

public final class ServerHistoryTest {
    private static final String A = "https://fleet.example.com:8444";
    private static final String B = "https://fleet.example.com:8447";

    public static void main(String[] args) {
        ServerHistory first = new ServerHistory("", "", "").switchTo(A);
        equal("", first.previous());
        ServerHistory changed = first.switchTo(B);
        equal(A, changed.previous());
        ServerHistory restored = new ServerHistory(changed.current, changed.previous(), changed.encode());
        equal(B, restored.current);
        equal(Arrays.asList(A), restored.recent);
        equal(A, restored.switchTo(" " + B + " ").previous());

        ServerHistory reverted = restored.switchTo(restored.previous());
        equal(A, reverted.current);
        equal(B, reverted.previous());
        equal(Arrays.asList(B), reverted.recent);
        ServerHistory repeated = reverted.switchTo(B).switchTo(A);
        equal(Arrays.asList(B), repeated.recent);
        ServerHistory dirty = new ServerHistory(A, "invalid", A + "\n" + B + "\n" + B + "\nfile:///bad");
        equal(Arrays.asList(B), dirty.recent);

        ServerHistory failover = new ServerHistory(A, A + "/dashboard",
                B + "/one\n" + B + "/two\nhttps://other.example.com\nhttps://last.example.com");
        java.util.List<String> attempts = new java.util.ArrayList<>();
        equal("https://other.example.com", failover.firstHealthy(url -> {
            attempts.add(url);
            return !url.startsWith(B);
        }));
        equal(Arrays.asList(B + "/one", "https://other.example.com"), attempts);
        equal("", failover.firstHealthy(url -> false));

        ServerHistory history = first;
        for (int i = 0; i < 8; i++) history = history.switchTo(A + "/" + i);
        equal(ServerHistory.MAX_RECENT_URLS, history.recent.size());
        equal(Arrays.asList(A + "/6", A + "/5", A + "/4", A + "/3", A + "/2"), history.recent);
        ServerHistory saved = new ServerHistory(history.current, history.previous(), history.encode());
        equal(history.recent, saved.recent);
        equal(Arrays.asList(A + "/7", A + "/6", A + "/5", A + "/3", A + "/2"),
                saved.switchTo(A + "/4").recent);
        try {
            saved.switchTo("file:///bad");
            throw new AssertionError("invalid server accepted");
        } catch (IllegalArgumentException expected) {
            // Rejected before persistence.
        }
    }

    private static void equal(Object expected, Object actual) {
        if (!expected.equals(actual)) throw new AssertionError(expected + " != " + actual);
    }
}
