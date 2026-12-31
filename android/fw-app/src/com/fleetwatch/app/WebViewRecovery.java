package com.fleetwatch.app;

import java.util.function.Function;

final class WebViewRecovery {
    private WebViewRecovery() {}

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
