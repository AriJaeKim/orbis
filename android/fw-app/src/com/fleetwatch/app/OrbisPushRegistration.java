package com.fleetwatch.app;

import android.app.BroadcastOptions;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ResolveInfo;
import android.os.Build;

import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.LinkedHashSet;
import java.util.Set;
import java.util.UUID;

/** One user-selected distributor. Its connection token is independent of the Orbis session. */
public final class OrbisPushRegistration {
    private static final String DISTRIBUTOR = "org.unifiedpush.android.distributor.";
    private static final String REGISTER = DISTRIBUTOR + "REGISTER";
    private static final String PACKAGE = "distributor";
    private static final String TOKEN = "token";
    private static final String ENDPOINT = "endpoint";
    private static final int MAX_ENDPOINT_CHARS = 4096;
    private static final int MAX_ACK_BYTES = 100;

    private OrbisPushRegistration() {}

    private static SharedPreferences state(Context context) {
        return context.getSharedPreferences("orbis_push_registration", Context.MODE_PRIVATE);
    }

    public static Set<String> distributors(Context context) {
        Set<String> packages = new LinkedHashSet<>();
        for (ResolveInfo info : context.getPackageManager().queryBroadcastReceivers(new Intent(REGISTER), 0)) {
            if (info.activityInfo != null && info.activityInfo.exported) {
                packages.add(info.activityInfo.packageName);
            }
        }
        return packages;
    }

    public static synchronized boolean register(Context context, String distributor) {
        if (distributor == null || !distributors(context).contains(distributor)) return false;
        SharedPreferences prefs = state(context);
        String token = prefs.getString(TOKEN, null);
        if (token != null && !distributor.equals(prefs.getString(PACKAGE, null))) {
            if (!unregister(context)) return false;
            token = null;
        }
        if (token == null) {
            token = UUID.randomUUID().toString();
            if (!prefs.edit().clear().putString(PACKAGE, distributor).putString(TOKEN, token).commit()) {
                prefs.edit().clear().commit();
                return false;
            }
        }
        Intent request = new Intent(REGISTER).setPackage(distributor).putExtra(TOKEN, token);
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                context.sendBroadcast(request, null,
                        BroadcastOptions.makeBasic().setShareIdentityEnabled(true).toBundle());
            } else {
                PendingIntent identity = PendingIntent.getBroadcast(context, 0,
                        new Intent().setPackage("org.unifiedpush.dummy_app"), PendingIntent.FLAG_IMMUTABLE);
                context.sendBroadcast(request.putExtra("pi", identity));
            }
            return true;
        } catch (SecurityException denied) {
            prefs.edit().clear().commit();
            return false;
        }
    }

    public static synchronized boolean unregister(Context context) {
        SharedPreferences prefs = state(context);
        String token = prefs.getString(TOKEN, null);
        String distributor = prefs.getString(PACKAGE, null);
        // Revoke locally before sending. Never wait for an acknowledgement to stop accepting pushes.
        boolean cleared = prefs.edit().clear().commit();
        if (distributor != null && token != null) {
            try {
                context.sendBroadcast(new Intent(DISTRIBUTOR + "UNREGISTER")
                        .setPackage(distributor).putExtra(TOKEN, token));
            } catch (SecurityException denied) {
                return false;
            }
        }
        return cleared;
    }

    /** For authenticated foreground sync only. The daemon enforces the host allowlist. */
    public static synchronized String endpoint(Context context) {
        return state(context).getString(ENDPOINT, null);
    }

    // Called under the same monitor as register/unregister, including notification dispatch.
    static boolean accepts(Context context, String token) {
        return token != null && token.equals(state(context).getString(TOKEN, null));
    }

    static void revoked(Context context) {
        state(context).edit().clear().commit();
    }

    static boolean saveEndpoint(Context context, String value) {
        if (value == null || value.length() > MAX_ENDPOINT_CHARS) return false;
        try {
            URI uri = URI.create(value);
            if (!"https".equalsIgnoreCase(uri.getScheme()) || uri.getHost() == null
                    || uri.getRawUserInfo() != null || uri.getRawFragment() != null) return false;
        } catch (IllegalArgumentException malformed) {
            return false;
        }
        return state(context).edit().putString(ENDPOINT, value).commit();
    }

    static boolean validAckId(String id) {
        return id != null && !id.isEmpty() && id.length() <= MAX_ACK_BYTES
                && id.getBytes(StandardCharsets.UTF_8).length <= MAX_ACK_BYTES;
    }

    static void acknowledge(Context context, String token, String id) {
        String distributor = state(context).getString(PACKAGE, null);
        if (id != null && distributor != null) {
            context.sendBroadcast(new Intent(DISTRIBUTOR + "MESSAGE_ACK")
                    .setPackage(distributor).putExtra(TOKEN, token).putExtra("id", id));
        }
    }
}
