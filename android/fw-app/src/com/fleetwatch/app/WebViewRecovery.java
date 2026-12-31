package com.fleetwatch.app;

import java.util.function.Function;

final class WebViewRecovery {
    private WebViewRecovery() {}

    /** UI thread only. Keep at most two automatic retries in any rolling 30 seconds. */
    static final class RetryWindow {
        private static final long WINDOW_MS = 30_000L;
        private long older = -WINDOW_MS;
        private long newer = -WINDOW_MS;

        boolean allow(long nowMs) {
            if (nowMs - older < WINDOW_MS) return false;
            older = newer;
            newer = nowMs;
            return true;
        }
    }

    static <T> String requestUrl(T request, Function<T, ?> getUrl) {
        Object uri = request == null ? null : getUrl.apply(request);
        return uri == null ? null : uri.toString();
    }

    static boolean rendererGone(Object current, Object dead, Runnable detach, Runnable recover) {
        if (dead != null && current == dead) {
            detach.run();
            recover.run();
        }
        return true;
    }
}
