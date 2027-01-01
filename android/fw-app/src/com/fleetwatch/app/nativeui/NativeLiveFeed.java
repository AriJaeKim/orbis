package com.fleetwatch.app.nativeui;

import android.content.Context;
import android.database.sqlite.SQLiteException;

import com.fleetwatch.app.nativeui.NativeTransport.Reply;
import com.fleetwatch.app.nativeui.StateBootSnapshot.Surface;

import java.io.IOException;
import java.time.DateTimeException;
import java.time.Duration;
import java.time.Instant;
import java.time.OffsetDateTime;
import java.util.Arrays;
import java.util.EnumMap;
import java.util.List;
import java.util.concurrent.Executor;
import java.util.function.Consumer;

/**
 * Feeds the Now surface from the paired daemon after each foreground health check. Package methods
 * run on the UI thread. Network and storage run on the worker.
 */
final class NativeLiveFeed {
    private static final int MAX_TEXT_CHARS = 2000;
    private static final long OLD_READING_MINUTES = 15;

    private final Context context;
    private final Executor worker;
    private final Executor ui;
    private final OrbisCacheDb database;
    private final Consumer<String> notice;
    private String origin = "";
    private NativeShellView shell;
    private int epoch;
    private boolean keyNoticed;
    private boolean pushNoticed;
    private boolean closed;

    private static final class Reading {
        final StateBootSnapshot now;
        final boolean stopped;

        Reading(StateBootSnapshot now, boolean stopped) {
            this.now = now;
            this.stopped = stopped;
        }
    }

    NativeLiveFeed(Context context, Executor worker, Executor ui, OrbisCacheDb database,
                   Consumer<String> notice) {
        this.context = context;
        this.worker = worker;
        this.ui = ui;
        this.database = database;
        this.notice = notice;
    }

    void bind(String selected, NativeShellView view) {
        epoch++;
        origin = selected;
        shell = view;
    }

    /** The owner is going away and its worker is shutting down. Drop every later result. */
    void close() {
        closed = true;
        epoch++;
    }

    void offline() {
        epoch++;
        shell.disconnected();
    }

    void online() {
        shell.hostReachable();
        String source = origin;
        NativeShellView target = shell;
        int started = epoch;
        worker.execute(() -> {
            Reading reading = read(source);
            if (reading != null) store(reading.now);
            ui.execute(() -> {
                // A late reply must not undo an offline state or a host change.
                if (started != epoch) return;
                if (reading == null) {
                    target.unverified();
                } else {
                    target.validated(reading.now.scope, Surface.NOW, reading.now.observedAtMs,
                            reading.now.summary, reading.now.pendingApprovals, reading.stopped);
                }
            });
            reconcilePush();
        });
    }

    void syncPush() {
        pushNoticed = false;
        worker.execute(this::reconcilePush);
    }

    private void reconcilePush() {
        boolean endpointRefused = NativePushSync.sync(context) == NativePushSync.Result.REFUSED;
        boolean keyRefused = NativePairing.refused();
        if (!endpointRefused && !keyRefused) return;
        ui.execute(() -> {
            if (closed) return;
            if (keyRefused && !keyNoticed) {
                keyNoticed = true;
                notice.accept("The daemon no longer accepts this phone. Pair it again under System.");
            } else if (endpointRefused && !pushNoticed) {
                pushNoticed = true;
                notice.accept("The daemon refused this push endpoint. Push alerts are not active.");
            }
        });
    }

    /** Takes ownership of the pairing token and clears it. */
    void pair(byte[] pairingToken, Runnable rebind) {
        String source = origin;
        worker.execute(() -> {
            NativePairing.Result result;
            try {
                result = NativePairing.pair(context, source, pairingToken, database);
            } finally {
                Arrays.fill(pairingToken, (byte) 0);
            }
            ui.execute(() -> {
                if (closed) return;
                notice.accept(result.message);
                if (!result.paired()) return;
                keyNoticed = pushNoticed = false;
                if (source.equals(origin)) rebind.run();
            });
        });
    }

    private Reading read(String source) {
        if (source.isEmpty() || !source.equals(NativePairing.origin(context))) return null;
        try {
            long observed = System.currentTimeMillis();
            Reply estop = NativePairing.call(context, "/v1/estop", null);
            if (estop == null || !estop.ok()) return null;
            Object active = estop.body.get("active");
            Object corrupt = estop.body.get("corrupt");
            if (!(active instanceof Boolean) || !(corrupt instanceof Boolean)) return null;
            return new Reading(new StateBootSnapshot(NativePairing.scope(source), observed,
                    pending(optional("/v1/approvals")), text(optional("/v1/status"))),
                    (Boolean) active || (Boolean) corrupt);
        } catch (IOException | IllegalArgumentException unusable) {
            return null;
        }
    }

    // Keep a known ESTOP state on screen when another reading is missing.
    private Reply optional(String path) {
        try {
            Reply reply = NativePairing.call(context, path, null);
            return reply != null && reply.ok() ? reply : null;
        } catch (IOException unavailable) {
            return null;
        }
    }

    private static int pending(Reply reply) {
        if (reply == null || !Boolean.TRUE.equals(reply.body.get("ok"))
                || !(reply.body.get("pending") instanceof List)) return StateBootSnapshot.UNKNOWN;
        Object count = reply.body.get("count");
        if (!(count instanceof Long) || (Long) count < 0 || (Long) count > Integer.MAX_VALUE) {
            return StateBootSnapshot.UNKNOWN;
        }
        return ((Long) count).intValue();
    }

    private static String text(Reply reply) {
        // Demo values are synthetic.
        if (reply == null || Boolean.TRUE.equals(reply.body.get("demo_mode"))
                || !(reply.body.get("status") instanceof java.util.Map)) return "";
        java.util.Map<?, ?> status = (java.util.Map<?, ?>) reply.body.get("status");
        Object line = status.get("pace_line");
        if (!(line instanceof String) || ((String) line).trim().isEmpty()
                || ((String) line).length() > MAX_TEXT_CHARS) return "";
        return ((String) line).trim() + age(status.get("updated_at"));
    }

    // The connection can be live while the daemon's own usage collector has stopped.
    private static String age(Object updated) {
        if (!(updated instanceof String)) return "";
        try {
            long minutes = Duration.between(
                    OffsetDateTime.parse((String) updated).toInstant(), Instant.now()).toMinutes();
            return minutes < OLD_READING_MINUTES ? "" : "\nUsage last updated " + minutes + " minutes ago";
        } catch (DateTimeException | ArithmeticException unknown) {
            return "";
        }
    }

    private void store(StateBootSnapshot now) {
        try {
            now.write(context.getNoBackupFilesDir().toPath());
        } catch (IOException unavailable) {
            // The next reading replaces the boot file. Live data does not depend on it.
        }
        try {
            EnumMap<Surface, StateBootSnapshot> changes = new EnumMap<>(Surface.class);
            changes.put(Surface.NOW, now);
            database.save(now.scope, changes);
        } catch (SQLiteException unavailable) {
            // The projection cache is optional.
        }
    }
}
