package com.fleetwatch.app.nativeui;

import android.content.Context;
import android.content.SharedPreferences;
import android.database.sqlite.SQLiteException;

import com.fleetwatch.app.ApkUpdateVerifier;
import com.fleetwatch.app.nativeui.NativeSessionStore.Session;
import com.fleetwatch.app.nativeui.NativeTransport.Reply;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.util.Arrays;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;

/**
 * This phone's own device key for the one daemon it is paired with. The key is sent only to the
 * origin that issued it. Run on a worker, outside first paint.
 */
final class NativePairing {
    enum Result {
        PAIRED("Phone paired."),
        PAIRED_OLD_HOST_ACTIVE("Phone paired. The previous host could not be reached and may still send "
                + "push alerts. Revoke this phone there."),
        REJECTED("The daemon did not accept that pairing token."),
        NOT_ACCEPTING("This daemon cannot pair another phone now. Revoke a device you no longer use there, "
                + "or start the daemon with a bearer token."),
        UNREACHABLE("Could not reach the daemon to pair this phone."),
        NOT_STORED("Could not store this phone's key. Pair it again.");

        final String message;

        Result(String message) {
            this.message = message;
        }

        boolean paired() {
            return this == PAIRED || this == PAIRED_OLD_HOST_ACTIVE;
        }
    }

    private static final String ORIGIN = "origin";
    private static final String CLIENT = "client_id";
    private static final String DEVICE_KEY = "orb_d1_[a-f0-9]{64}";

    // The daemon ends a device key after this long without use, and records use at most once a day.
    private static final long IDLE_MS = TimeUnit.DAYS.toMillis(90);
    private static final long TOUCH_MS = TimeUnit.DAYS.toMillis(1);

    // Stop sending a key that expired or that the daemon refused. A new process checks it once more.
    private static volatile boolean refused;

    // Dedicated single-thread background executor keeps durable SharedPreferences.Editor.commit()
    // off the main thread while completing durability before pairing callbacks run.
    private static final ExecutorService COMMIT_EXECUTOR = Executors.newSingleThreadExecutor(task -> {
        Thread worker = new Thread(task, "orbis-pairing-prefs");
        worker.setDaemon(true);
        return worker;
    });

    private NativePairing() {}

    private static boolean commitOffMainThread(SharedPreferences.Editor editor) {
        try {
            return COMMIT_EXECUTOR.submit(editor::commit).get();
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            return false;
        } catch (ExecutionException failed) {
            return false;
        }
    }

    private static SharedPreferences state(Context context) {
        return context.getSharedPreferences("orbis_native_pairing", Context.MODE_PRIVATE);
    }

    /** No identity is implied by a server URL. Each origin has its own projections and session. */
    static String scope(String origin) {
        return "guest_" + ApkUpdateVerifier.sha256Hex(origin.getBytes(StandardCharsets.UTF_8));
    }

    static String origin(Context context) {
        return state(context).getString(ORIGIN, "");
    }

    static boolean refused() {
        return refused;
    }

    private static Session session(Context context, String origin) {
        if (refused || origin.isEmpty()) return null;
        Session session = new NativeSessionStore(context).load(scope(origin));
        if (session == null || session.token != null) return session;
        refused = true;
        return null;
    }

    /** The daemon counts the idle period from the last accepted call, so the phone does too. */
    private static void touch(Context context, String origin, Session session) {
        long expires = System.currentTimeMillis() + IDLE_MS;
        if (expires - session.expiresAtMs < TOUCH_MS) return;
        try {
            new NativeSessionStore(context).extend(scope(origin), session.token, expires);
        } catch (GeneralSecurityException | IOException | IllegalArgumentException
                | java.security.ProviderException unavailable) {
            // The next accepted call tries again.
        }
    }

    static boolean ready(Context context) {
        Session session = session(context, origin(context));
        if (session == null) return false;
        Arrays.fill(session.token, (byte) 0);
        return true;
    }

    /** Null means this phone has no key the daemon accepts. Nothing is sent without one. */
    static Reply call(Context context, String path, String body) throws IOException {
        String origin = origin(context);
        Session session = session(context, origin);
        if (session == null) return null;
        try {
            Reply reply = NativeTransport.request(context, origin, path, session.token, body);
            if (reply.ok()) touch(context, origin, session);
            if (reply.status != 401) return reply;
            refused = true;
            return null;
        } finally {
            Arrays.fill(session.token, (byte) 0);
        }
    }

    static boolean validToken(byte[] token) {
        return token.length >= 32 && token.length <= 256
                && new String(token, StandardCharsets.ISO_8859_1).matches("[a-zA-Z0-9._~+/-]+=*");
    }

    /** Exchange the daemon's pairing token for a device key. The pairing token is never stored. */
    static Result pair(Context context, String origin, byte[] pairingToken, OrbisCacheDb database) {
        if (!validToken(pairingToken)) return Result.REJECTED;
        synchronized (NativePushSync.class) {
            try {
                SharedPreferences prefs = state(context);
                String client = prefs.getString(CLIENT, null);
                if (client == null) {
                    client = UUID.randomUUID().toString();
                    if (!commitOffMainThread(prefs.edit().putString(CLIENT, client))) return Result.NOT_STORED;
                }
                Reply reply = NativeTransport.request(context, origin, "/v1/pairing/device", pairingToken,
                        "{\"client_id\":\"" + client + "\",\"name\":\"Orbis Android app\"}");
                if (reply.status == 409) return Result.NOT_ACCEPTING;
                if (!reply.ok()) {
                    return reply.status >= 500 || reply.status == 429 ? Result.UNREACHABLE : Result.REJECTED;
                }
                Object token = reply.body.get("token");
                Object device = reply.body.get("device");
                Object expires = device instanceof Map ? ((Map<?, ?>) device).get("expires_at") : null;
                if (!(token instanceof String) || !((String) token).matches(DEVICE_KEY)
                        || !(expires instanceof Long)) return Result.UNREACHABLE;
                return replace(context, origin, (String) token, (Long) expires, database);
            } catch (IOException unreachable) {
                return Result.UNREACHABLE;
            }
        }
    }

    /** Push alerts from the previous host stop only after the new key is in place. */
    private static Result replace(Context context, String origin, String token, long expires,
                                  OrbisCacheDb database) {
        String previous = origin(context);
        // A daemon stops alerts for a key it has replaced, so the same host needs no unregister.
        boolean moved = !previous.isEmpty() && !previous.equals(origin);
        Session old = moved ? session(context, previous) : null;
        try {
            if (!store(context, origin, token, expires, database)) {
                // The earlier host may still hold a registration. Remember it for the next attempt.
                commitOffMainThread(state(context).edit().putString(ORIGIN, previous));
                return Result.NOT_STORED;
            }
            boolean withdrawn = !moved || NativePushSync.withdrawPrevious(context, previous,
                    old == null ? null : old.token);
            NativePushSync.repaired(context);
            return withdrawn ? Result.PAIRED : Result.PAIRED_OLD_HOST_ACTIVE;
        } finally {
            if (old != null) Arrays.fill(old.token, (byte) 0);
        }
    }

    private static boolean store(Context context, String origin, String token, long expires,
                                 OrbisCacheDb database) {
        NativeSessionStore sessions = new NativeSessionStore(context);
        byte[] key = token.getBytes(StandardCharsets.US_ASCII);
        try {
            // Readings saved under an earlier key may belong to someone else.
            StateBootSnapshot.clear(context.getNoBackupFilesDir().toPath());
            database.clear(scope(origin));
            sessions.save(scope(origin), key, Math.multiplyExact(expires, 1000L));
            if (commitOffMainThread(state(context).edit().putString(ORIGIN, origin))) {
                refused = false;
                return true;
            }
        } catch (GeneralSecurityException | IOException | SQLiteException | IllegalArgumentException
                | ArithmeticException | java.security.ProviderException failed) {
            // Fall through. A partial pairing must not leave a usable key.
        } finally {
            Arrays.fill(key, (byte) 0);
        }
        try {
            sessions.clear();
        } catch (GeneralSecurityException | IOException | java.security.ProviderException unavailable) {
            refused = true;
        }
        return false;
    }
}
