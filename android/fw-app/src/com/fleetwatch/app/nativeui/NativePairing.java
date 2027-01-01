package com.fleetwatch.app.nativeui;

import android.content.Context;
import android.content.SharedPreferences;
import android.database.sqlite.SQLiteException;

import com.fleetwatch.app.ApkUpdateVerifier;
import com.fleetwatch.app.nativeui.NativeTransport.Reply;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.util.Arrays;
import java.util.Map;
import java.util.UUID;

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

    // Stop sending a key the daemon refused. A new process checks it once more.
    private static volatile boolean refused;

    private NativePairing() {}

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

    private static byte[] key(Context context, String origin) {
        return refused || origin.isEmpty() ? null : new NativeSessionStore(context).load(scope(origin));
    }

    static boolean ready(Context context) {
        byte[] key = key(context, origin(context));
        if (key == null) return false;
        Arrays.fill(key, (byte) 0);
        return true;
    }

    /** Null means this phone has no key the daemon accepts. Nothing is sent without one. */
    static Reply call(Context context, String path, String body) throws IOException {
        String origin = origin(context);
        byte[] key = key(context, origin);
        if (key == null) return null;
        try {
            Reply reply = NativeTransport.request(context, origin, path, key, body);
            if (reply.status != 401) return reply;
            refused = true;
            return null;
        } finally {
            Arrays.fill(key, (byte) 0);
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
            // The next sync registers again if this exchange fails.
            boolean withdrawn = NativePushSync.withdraw(context) || origin.equals(origin(context));
            try {
                SharedPreferences prefs = state(context);
                String client = prefs.getString(CLIENT, null);
                if (client == null) {
                    client = UUID.randomUUID().toString();
                    if (!prefs.edit().putString(CLIENT, client).commit()) return Result.NOT_STORED;
                }
                Reply reply = NativeTransport.request(context, origin, "/v1/pairing/device", pairingToken,
                        "{\"client_id\":\"" + client + "\",\"name\":\"Orbis Android app\"}");
                if (!reply.ok()) {
                    return reply.status >= 500 || reply.status == 429 ? Result.UNREACHABLE : Result.REJECTED;
                }
                Object token = reply.body.get("token");
                Object device = reply.body.get("device");
                Object expires = device instanceof Map ? ((Map<?, ?>) device).get("expires_at") : null;
                if (!(token instanceof String) || !((String) token).matches(DEVICE_KEY)
                        || !(expires instanceof Long)) return Result.UNREACHABLE;
                boolean stored = store(context, origin, (String) token, (Long) expires, database);
                if (!stored) return Result.NOT_STORED;
                return withdrawn ? Result.PAIRED : Result.PAIRED_OLD_HOST_ACTIVE;
            } catch (IOException unreachable) {
                return Result.UNREACHABLE;
            }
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
            if (state(context).edit().putString(ORIGIN, origin).commit()) {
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
