package cuw.companion;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Locale;

/** E3a offline countdown. The host injects elapsedRealtime milliseconds, never wall time.
 * No host wiring, timer, nonce generation, persistence, permissions or transport. */
final class MeterClock {
    static final long MAX_RTT_MS = 5000;
    private final String session;
    private long sequence, revision, origin;
    private Long last, sent;
    private String pending;
    private double remaining;
    private Display display = new Display(MeterEnvelope.unknownRows(), true);

    static final class Display {
        final List<MeterEnvelope.Row> rows;
        final boolean invalidated;
        Display(List<MeterEnvelope.Row> rows, boolean invalidated) {
            this.rows = Collections.unmodifiableList(new ArrayList<>(rows));
            this.invalidated = invalidated;
        }
    }

    MeterClock(String session) {
        if (session == null || !session.matches("[0-9a-f]{32}")) {
            throw new IllegalArgumentException("invalid meter session");
        }
        this.session = session;
    }

    Display display() { return display; }

    private boolean tick(long now) {
        if (now < 0 || now > MeterEnvelope.MAX_INTEGER || last != null && now < last) { return false; }
        last = now;
        return true;
    }

    private Display clear() {
        List<MeterEnvelope.Row> rows = new ArrayList<>();
        for (MeterEnvelope.Row row : display.rows) { rows.add(row.unknown()); }
        display = new Display(rows, true);
        return display;
    }

    private Display abort() {
        pending = null;
        sent = null;
        return clear();
    }

    Display invalidate(long now) {
        tick(now);
        return abort();
    }

    /** Future host supplies a fresh unpredictable 128-bit session for every process.
     * Begin immediately before send, one request at a time; null means do not send. */
    String begin(long now) {
        if (pending != null || !tick(now) || sequence == MeterEnvelope.MAX_INTEGER) {
            abort();
            return null;
        }
        recheck(now, true);
        sequence++;
        pending = session + String.format(Locale.ROOT, "%016x", sequence);
        sent = now;
        return pending;
    }

    Display accept(byte[] raw, long now) {
        String expected = pending;
        Long started = sent;
        pending = null;
        sent = null;
        if (!tick(now) || expected == null || started == null) { return clear(); }
        long rtt = now - started;
        MeterEnvelope envelope;
        try { envelope = MeterEnvelope.decode(raw); }
        catch (IllegalArgumentException e) { return clear(); }
        if (rtt < 0 || rtt > MAX_RTT_MS || !expected.equals(envelope.requestId)
                || envelope.sourceRevision < revision) { return clear(); }
        if (envelope.sourceRevision == revision) {
            // Retain original rows/origin/budgets; polling never renews evidence.
            // recheck keeps invalidated snapshots invalidated.
            return recheck(now, true);
        }
        revision = envelope.sourceRevision;
        // Integer RTT + later elapsed, then one conversion: avoid .8 - .1 > .7.
        origin = started;
        remaining = envelope.snapshotRemaining;
        display = new Display(envelope.rows, false);
        return recheck(now, true);
    }

    Display recheck(long now, boolean connected) {
        if (!tick(now) || !connected) { return abort(); }
        if (display.invalidated) { return display; }
        double elapsed = (now - origin) / 1000.0;
        if (elapsed >= remaining) { return clear(); }
        List<MeterEnvelope.Row> rows = new ArrayList<>();
        for (MeterEnvelope.Row row : display.rows) {
            rows.add(row.currentRemaining == null || elapsed > row.currentRemaining ? row.unknown() : row);
        }
        display = new Display(rows, false);
        return display;
    }
}
