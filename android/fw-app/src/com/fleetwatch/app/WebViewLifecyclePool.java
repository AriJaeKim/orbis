package com.fleetwatch.app;

import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.Set;

/** One pool per WebView process. All calls and delayed callbacks run on the UI thread. */
final class WebViewLifecyclePool {
    static final long IDLE_DESTROY_MS = 60_000L;

    interface Host {
        void resume();
        void resumeTimers();
        void recoverCursor();
        void pause();
        void pauseTimers();
        void destroy();
    }

    interface Scheduler {
        void postDelayed(Runnable callback, long delayMs);
        void cancel(Runnable callback);
    }

    private final Set<Host> visible = Collections.newSetFromMap(new IdentityHashMap<>());
    private final IdentityHashMap<Host, Runnable> pending = new IdentityHashMap<>();
    private final Scheduler scheduler;

    WebViewLifecyclePool(Scheduler scheduler) {
        this.scheduler = scheduler;
    }

    void onHostVisible(Host host) {
        if (!visible.add(host)) return;
        boolean returning = cancelTeardown(host);
        host.resume();
        if (visible.size() == 1) host.resumeTimers();
        if (returning) host.recoverCursor();
    }

    void onHostHidden(Host host) {
        if (!visible.remove(host)) return;
        host.pause();
        if (visible.isEmpty()) host.pauseTimers();
        Runnable teardown = new Runnable() {
            @Override public void run() {
                if (pending.get(host) != this) return;
                pending.remove(host);
                host.destroy();
            }
        };
        pending.put(host, teardown);
        scheduler.postDelayed(teardown, IDLE_DESTROY_MS);
    }

    /** A dead renderer cannot receive any WebView calls, including pauseTimers. */
    void onRendererGone(Host host) {
        visible.remove(host);
        cancelTeardown(host);
    }

    void release(Host host) {
        onHostHidden(host);
        if (cancelTeardown(host)) host.destroy();
    }

    private boolean cancelTeardown(Host host) {
        Runnable task = pending.remove(host);
        if (task == null) return false;
        scheduler.cancel(task);
        return true;
    }
}
