package com.fleetwatch.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.BadParcelableException;

import java.util.Arrays;
import java.util.LinkedHashSet;

/** Receives only distributor broadcasts. No session, network or running activity is required. */
public final class OrbisPushReceiver extends BroadcastReceiver {
    static final String OPEN_ALERT = "com.fleetwatch.app.OPEN_ALERT.";
    private static final String CONNECTOR = "org.unifiedpush.android.connector.";
    private static final String CHANNEL = "orbis_push_alerts";
    private static final int RECENT_LIMIT = 256;
    private static final String RECENT = "recent";

    @Override
    public void onReceive(Context context, Intent intent) {
        if (intent == null || intent.getAction() == null) return;
        synchronized (OrbisPushRegistration.class) {
            try {
                receive(context, intent);
            } catch (BadParcelableException | ClassCastException | SecurityException ignored) {
                // Malformed extras or revoked OS permission. Never log the intent or its extras.
            }
        }
    }

    private static void receive(Context context, Intent intent) {
        String token = intent.getStringExtra("token");
        if (!OrbisPushRegistration.accepts(context, token)) return;
        String action = intent.getAction();
        if ((CONNECTOR + "REGISTRATION_FAILED").equals(action)
                || (CONNECTOR + "UNREGISTERED").equals(action)) {
            OrbisPushRegistration.revoked(context);
            return;
        }
        String id = intent.getStringExtra("id");
        if (intent.hasExtra("id") && !OrbisPushRegistration.validAckId(id)) return;
        switch (action) {
            case CONNECTOR + "NEW_ENDPOINT":
                if (!OrbisPushRegistration.saveEndpoint(context, intent.getStringExtra("endpoint"))) return;
                break;
            case CONNECTOR + "MESSAGE":
                if (OrbisPushRegistration.endpoint(context) == null) return;
                OrbisPushPayload payload = OrbisPushPayload.parse(intent.getByteArrayExtra("bytesMessage"));
                // A malformed payload is terminal. Acknowledge it so it cannot start a retry loop.
                if (payload != null && !deliver(context, payload)) return;
                break;
            default:
                return;
        }
        OrbisPushRegistration.acknowledge(context, token, id);
    }

    private static boolean deliver(Context context, OrbisPushPayload payload) {
        SharedPreferences prefs = context.getSharedPreferences("orbis_push_delivery", Context.MODE_PRIVATE);
        String saved = prefs.getString(RECENT, "");
        LinkedHashSet<String> recent = new LinkedHashSet<>();
        // The wire alphabet excludes newlines. Keep this history across process and token changes.
        if (!saved.isEmpty()) recent.addAll(Arrays.asList(saved.split("\n")));
        if (!recent.add(payload.eventId)) return true;

        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null) return false;
        // Respect the user's notification settings even if a duplicate arrives after re-enabling.
        if (!manager.areNotificationsEnabled()) return remember(prefs, recent);
        NotificationChannel channel = manager.getNotificationChannel(CHANNEL);
        if (channel == null) {
            manager.createNotificationChannel(new NotificationChannel(
                    CHANNEL, "Orbis alerts", NotificationManager.IMPORTANCE_HIGH));
            channel = manager.getNotificationChannel(CHANNEL);
        }
        if (channel == null) return false;
        if (channel.getImportance() == NotificationManager.IMPORTANCE_NONE) return remember(prefs, recent);

        Intent open = new Intent(context, MainActivity.class)
                .setAction(OPEN_ALERT + payload.eventId)
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_SINGLE_TOP)
                .putExtra("event_id", payload.eventId);
        PendingIntent tap = PendingIntent.getActivity(context, 0, open, PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(context, CHANNEL)
                .setSmallIcon(R.drawable.ic_page_notification)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setContentTitle("Orbis")
                .setContentText(alertText(payload.severity))
                .setAutoCancel(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(tap)
                .build();
        // A crash between notify and commit replaces the same notification on retry.
        manager.notify(payload.eventId, 0, notification);
        return remember(prefs, recent);
    }

    private static boolean remember(SharedPreferences prefs, LinkedHashSet<String> recent) {
        if (recent.size() > RECENT_LIMIT) recent.remove(recent.iterator().next());
        return prefs.edit().putString(RECENT, String.join("\n", recent)).commit();
    }

    private static String alertText(String severity) {
        switch (severity) {
            case "estop": return "Emergency stop";
            case "approval": return "Approval requested";
            default: return "Critical host alert";
        }
    }
}
