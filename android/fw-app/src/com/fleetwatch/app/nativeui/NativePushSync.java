package com.fleetwatch.app.nativeui;

import android.content.Context;
import android.content.SharedPreferences;

import com.fleetwatch.app.OrbisPushRegistration;
import com.fleetwatch.app.nativeui.NativeTransport.Reply;

import java.io.IOException;
import java.util.UUID;

/**
 * Brings the paired daemon in line with the local UnifiedPush registration, which stays the source
 * of truth. An offline or unpaired phone keeps it and tries again on the next foreground check.
 */
public final class NativePushSync {
    public enum Result { OFF, SYNCED, WAITING, REFUSED }

    private static final String REGISTERED = "registered";
    private static final String UNREGISTER = "/v1/push/unregister";
    private static final String SELF = "{\"device_id\":\"self\"}";

    // Guarded by the class monitor. Each process registers once, in case the daemon lost its copy.
    private static String confirmed;
    private static String refused;

    private NativePushSync() {}

    private static SharedPreferences state(Context context) {
        return context.getSharedPreferences("orbis_push_sync", Context.MODE_PRIVATE);
    }

    /** Blocks on the network. Never call it on the UI thread. */
    public static synchronized Result sync(Context context) {
        String endpoint = OrbisPushRegistration.endpoint(context);
        if (endpoint == null) return withdraw(context) ? Result.OFF : Result.WAITING;
        if (endpoint.equals(confirmed)) return Result.SYNCED;
        if (endpoint.equals(refused)) return Result.REFUSED;
        // Record the attempt first. A lost reply must still lead to an unregister later.
        if (!NativePairing.ready(context)
                || !state(context).edit().putBoolean(REGISTERED, true).commit()) return Result.WAITING;
        try {
            // A parsed URI has no quotes or backslashes. The daemon keeps only a digest of this
            // one-time token. The distributor's connection token stays on the phone.
            Reply reply = NativePairing.call(context, "/v1/push/register",
                    "{\"device_id\":\"self\",\"endpoint_url\":\"" + endpoint
                            + "\",\"token\":\"" + UUID.randomUUID() + "\"}");
            if (reply == null || reply.status == 429 || reply.status >= 500) return Result.WAITING;
            if (reply.ok()) {
                confirmed = endpoint;
                return Result.SYNCED;
            }
            refused = endpoint;
            return Result.REFUSED;
        } catch (IOException offline) {
            return Result.WAITING;
        }
    }

    /** The phone has a key for another pairing. Its daemon has no registration from this phone yet. */
    static synchronized void repaired(Context context) {
        confirmed = refused = null;
        state(context).edit().putBoolean(REGISTERED, false).commit();
    }

    /** True when the previous daemon holds no registration. Uses the key it issued, never the new one. */
    static synchronized boolean withdrawPrevious(Context context, String origin, byte[] key) {
        if (!state(context).getBoolean(REGISTERED, false)) return true;
        if (key == null) return false;
        try {
            return NativeTransport.request(context, origin, UNREGISTER, key, SELF).ok();
        } catch (IOException offline) {
            return false;
        }
    }

    /** True when the paired daemon holds no registration from this phone. */
    private static synchronized boolean withdraw(Context context) {
        confirmed = refused = null;
        if (!state(context).getBoolean(REGISTERED, false)) return true;
        try {
            Reply reply = NativePairing.call(context, UNREGISTER, SELF);
            return reply != null && reply.ok()
                    && state(context).edit().putBoolean(REGISTERED, false).commit();
        } catch (IOException offline) {
            return false;
        }
    }
}
