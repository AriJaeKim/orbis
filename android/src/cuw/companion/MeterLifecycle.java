package cuw.companion;

/** Offline lifecycle coordinator. All methods and callbacks run on one serialized scheduler. */
final class MeterLifecycle {
    static final long POLL_MS = 20_000, TIMEOUT_MS = 5_000;
    interface Clock { long milliseconds(); }
    interface Scheduler {
        void at(long timeMs, Runnable task);
    }
    interface Callback { void completed(); }
    /** The host must serialize callbacks, enforce the deadline and eventually report completion.
     * clear() invalidates outstanding results; recheck() never renews evidence.
     * nextCheckMs() is the earliest snapshot or row expiry, or Long.MAX_VALUE if unknown.
     * A transport may not start another exchange until its completion callback has run. */
    interface Transport {
        void start(long deadlineMs, Callback callback);
        void clear();
        MeterClock.Display recheck();
        long nextCheckMs();
    }
    interface View { void clear(); void draw(MeterClock.Display display); }

    private final Scheduler scheduler;
    private final Clock clock;
    private final Transport transport;
    private final View view;
    private long epoch, request, lastTime = -1, nextPoll, deadline, renderVersion;
    private boolean foreground, busy;

    MeterLifecycle(Scheduler scheduler, Clock clock, Transport transport, View view) {
        if (scheduler == null || clock == null || transport == null || view == null) {
            throw new IllegalArgumentException("missing lifecycle adapter");
        }
        this.scheduler = scheduler; this.clock = clock; this.transport = transport; this.view = view;
    }

    /** Each foreground session starts cleared; an older exchange must finish before a new one. */
    void resume() {
        epoch++;
        foreground = true;
        view.clear();
        transport.clear();
        long now = now();
        if (now < 0) { fail(); return; }
        nextPoll = now;
        if (!busy) { poll(now); }
    }

    void pause() {
        epoch++;
        foreground = false;
        view.clear();
        transport.clear();
    }

    private long now() {
        try {
            long value = clock.milliseconds();
            if (value < 0 || value > MeterEnvelope.MAX_INTEGER - POLL_MS || value < lastTime) { return -1; }
            lastTime = value;
            return value;
        } catch (RuntimeException e) { return -1; }
    }

    private void fail() {
        epoch++;
        foreground = false;
        view.clear();
        transport.clear();
    }

    private void poll(long now) {
        if (!foreground || busy) { return; }
        final long run = epoch, id = ++request;
        deadline = now + TIMEOUT_MS;
        busy = true;
        nextPoll = now + POLL_MS;
        scheduler.at(deadline, () -> timeout(run, id));
        try { transport.start(deadline, () -> complete(run, id)); }
        catch (RuntimeException e) {
            busy = false;
            if (foreground && epoch == run) { transport.clear(); view.clear(); schedulePoll(run); }
        }
    }

    private void timeout(long run, long id) {
        if (!foreground || epoch != run || !busy || request != id) { return; }
        long now = now();
        if (now < 0) { fail(); return; }
        // Keep busy until the underlying exchange completes: even a timed-out call cannot overlap.
        epoch++;
        view.clear();
        transport.clear();
    }

    private void complete(long run, long id) {
        if (!busy || id != request) { return; }
        busy = false;
        long now = now();
        if (now < 0) { fail(); return; }
        if (!foreground) { transport.clear(); return; }
        if (epoch == run && now >= deadline) {
            epoch++;
            transport.clear();
            view.clear();
        }
        if (epoch != run) {
            transport.clear();
            if (now >= nextPoll) { poll(now); } else { schedulePoll(epoch); }
            return;
        }
        render(run, now);
        schedulePoll(run);
    }

    private void render(long run, long now) {
        if (!foreground || epoch != run) { return; }
        final long version = ++renderVersion;
        try {
            MeterClock.Display display = transport.recheck();
            if (display == null || display.invalidated) { view.clear(); return; }
            long expiry = transport.nextCheckMs();
            long beforeDraw = now();
            if (beforeDraw < 0) { fail(); return; }
            if (expiry <= beforeDraw) { transport.clear(); view.clear(); return; }
            view.draw(display);
            if (expiry != Long.MAX_VALUE) {
                scheduler.at(expiry, () -> {
                    if (!foreground || epoch != run || renderVersion != version) { return; }
                    long current = now();
                    if (current < 0) { fail(); } else { render(run, current); }
                });
            }
        } catch (RuntimeException e) { transport.clear(); view.clear(); }
    }

    private void schedulePoll(long run) {
        scheduler.at(nextPoll, () -> {
            if (!foreground || epoch != run || busy) { return; }
            long current = now();
            if (current < 0) { fail(); }
            else if (current >= nextPoll) { poll(current); }
            else { schedulePoll(run); }
        });
    }
}
