package com.fleetwatch.app;

/** One lifetime per Activity. Destruction and the final install handoff are serialized. */
final class UpdateGuard {
    private boolean cancelled;

    synchronized void cancel() { cancelled = true; }
    synchronized boolean active() { return !cancelled; }

    synchronized boolean runIfActive(Runnable action) {
        if (cancelled) return false;
        action.run();
        return true;
    }

    static boolean launch(Runnable action) {
        if (action == null) return false;
        try {
            action.run();
            return true;
        } catch (RuntimeException unavailable) {
            return false;
        }
    }

    static boolean accepts(int pending, int received, int status, int lastFailure) {
        // PackageInstaller defines pending user action as -1, success as 0.
        return pending >= 0 && received == pending && status >= -1 && status <= lastFailure;
    }
}
