package cuw.companion;

import java.util.ArrayList;
import java.util.List;

/** Deterministic synthetic lifecycle scenarios; no device, network or real clock. */
public final class MeterLifecycleCli {
    private static void check(boolean ok, String message) { if (!ok) { throw new AssertionError(message); } }
    private static final class Event {
        final long at; final Runnable run;
        Event(long at, Runnable run) { this.at = at; this.run = run; }
    }
    private static final class Fake implements MeterLifecycle.Clock, MeterLifecycle.Scheduler,
            MeterLifecycle.Transport, MeterLifecycle.View {
        long time, expiry = Long.MAX_VALUE;
        int starts, draws, clears, outstanding, maximum;
        boolean valid, advanceDuringRecheck;
        MeterLifecycle.Callback callback;
        final List<Event> events = new ArrayList<>();
        final MeterLifecycle lifecycle = new MeterLifecycle(this, this, this, this);
        public long milliseconds() { return time; }
        public void at(long when, Runnable task) { events.add(new Event(when, task)); }
        void advance(long target) {
            while (true) {
                Event next = null;
                for (Event e : events) { if (e.at <= target && (next == null || e.at < next.at)) { next = e; } }
                if (next == null) { break; }
                events.remove(next); time = Math.max(time, next.at); next.run.run();
            }
            time = target;
        }
        public void start(long deadline, MeterLifecycle.Callback done) {
            check(deadline == time + 5000, "deadline"); starts++; outstanding++;
            maximum = Math.max(maximum, outstanding); callback = done;
        }
        void reply(boolean value, long until) {
            check(callback != null, "missing callback");
            MeterLifecycle.Callback cb = callback; callback = null; outstanding--;
            valid = value; expiry = until; cb.completed();
        }
        public void clear() { valid = false; clears++; }
        public MeterClock.Display recheck() {
            if (time >= expiry) { valid = false; }
            if (advanceDuringRecheck) { time = expiry; }
            return new MeterClock.Display(MeterEnvelope.unknownRows(), !valid);
        }
        public long nextCheckMs() { return expiry; }
        public void draw(MeterClock.Display display) { check(valid && !display.invalidated, "stale draw"); draws++; }
    }
    public static void main(String[] args) {
        Fake f = new Fake();
        f.lifecycle.resume(); check(f.starts == 1 && f.clears >= 2, "resume");
        f.reply(true, 10000); check(f.draws == 1, "fresh draw");
        f.advance(10000); check(!f.valid && f.draws == 1, "expiry clears");
        f.advance(20000); check(f.starts == 2, "20 second polling");
        f.lifecycle.pause(); int draws = f.draws;
        f.advance(40000); f.reply(true, 50000); check(f.draws == draws && !f.valid, "late pause reply");
        f.lifecycle.resume(); check(f.starts == 3, "resume poll");
        f.advance(45000); check(!f.valid, "timeout");
        f.advance(80000); check(f.starts == 3, "overlap after timeout");
        f.reply(true, 90000); check(f.draws == draws && f.starts == 4, "late timeout reply");
        f.lifecycle.pause(); f.lifecycle.resume();
        f.reply(true, 100000); check(f.draws == draws && f.starts == 5, "restart reply");
        f.reply(true, 85000); check(f.draws == draws + 1, "new session draws");
        f.advance(85000); check(!f.valid && f.draws == draws + 1, "new expiry");
        check(f.maximum == 1, "more than one exchange in flight");
        f.lifecycle.pause(); int starts = f.starts; f.advance(200000); check(f.starts == starts, "background poll");
        Fake late = new Fake(); late.lifecycle.resume(); late.time = 5000;
        late.reply(true, 10000); check(late.draws == 0, "deadline before timer dispatch");
        Fake rollback = new Fake(); rollback.lifecycle.resume(); rollback.time = -1;
        rollback.reply(true, 10000); check(rollback.draws == 0 && !rollback.valid, "bad clock");
        Fake delayed = new Fake(); delayed.lifecycle.resume(); delayed.advanceDuringRecheck = true;
        delayed.reply(true, 10); check(delayed.draws == 0 && !delayed.valid, "expiry during recheck");
        System.out.println("OK");
    }
}
