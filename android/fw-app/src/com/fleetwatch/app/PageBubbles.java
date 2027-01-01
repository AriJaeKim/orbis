package com.fleetwatch.app;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Person;
import android.content.Intent;
import android.content.LocusId;
import android.content.pm.ShortcutInfo;
import android.content.pm.ShortcutManager;
import android.graphics.drawable.Icon;
import android.os.Build;
import android.provider.Settings;
import java.util.Collections;

/** Called on the UI thread and only on Android 11 or later. */
final class PageBubbles {
    static final String PREF_ENABLED = "page_bubbles";
    static final String EXTRA_PAGE = "com.fleetwatch.app.PAGE";
    private static final String CHANNEL_ID = "fleet_watch_pages";
    private static final String SHORTCUT_PREFIX = "fleet_watch_page_";
    private static final int HEIGHT_DP = 600;
    private static final int NOTIFICATION_ID = 1;
    private static final int BUBBLE_REQUEST_CODE_SALT = 0x5A5A5A5A;

    private PageBubbles() {}

    // API 30 fallback before NotificationManager.getBubblePreference() was added in API 31.
    @SuppressWarnings("deprecation")
    private static boolean legacyBubblesAllowed(NotificationManager manager) {
        return manager.areBubblesAllowed();
    }

    /**
     * True when this channel may post notifications at all. This is the gate for conversation notifications:
     * it deliberately ignores the per-app bubble preference, because Android 12+ and One UI default to
     * "Selected conversations can bubble" and a conversation can only be selected after its first notification.
     */
    static boolean notificationsAllowed(Activity activity, String channelId, String shortcutId) {
        return resolveChannels(activity, channelId, shortcutId) != null;
    }

    /** True when Android will float this conversation as a bubble without the user selecting it first. */
    static boolean canAutoBubble(Activity activity, String channelId, String shortcutId) {
        NotificationChannel[] resolved = resolveChannels(activity, channelId, shortcutId);
        if (resolved == null) return false;
        NotificationManager manager = activity.getSystemService(NotificationManager.class);
        NotificationChannel parent = resolved[0];
        NotificationChannel channel = resolved[1];
        // A channel customized for this conversation can opt out even when the app allows all pages.
        if (channel.getConversationId() != null && !channel.canBubble()) return false;
        boolean all;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            if (!manager.areBubblesEnabled()) return false;
            int pref = manager.getBubblePreference();
            if (pref == NotificationManager.BUBBLE_PREFERENCE_NONE) return false;
            all = pref == NotificationManager.BUBBLE_PREFERENCE_ALL;
        } else {
            // Android 11 exposes the global switch through Settings.Global.
            if (Settings.Global.getInt(activity.getContentResolver(), "notification_bubbles", 1) == 0) return false;
            all = legacyBubblesAllowed(manager);
        }
        if (all) return parent.canBubble();
        if (shortcutId != null) {
            return channel.getConversationId() != null && channel.canBubble();
        }
        for (NotificationChannel selected : manager.getNotificationChannels()) {
            if (channelId.equals(selected.getParentChannelId()) && selected.canBubble()
                    && selected.getImportance() != NotificationManager.IMPORTANCE_NONE) return true;
        }
        return false;
    }

    /** Page bubbles only post when Android will float them right away. */
    static boolean allowed(Activity activity, String channelId, String shortcutId) {
        return canAutoBubble(activity, channelId, shortcutId);
    }

    /** True only when the app-wide preference is "all conversations can bubble" for this conversation. */
    static boolean bubblesAllAllowed(Activity activity, String channelId, String shortcutId) {
        try {
            NotificationChannel[] resolved = resolveChannels(activity, channelId, shortcutId);
            if (resolved == null) return false;
            NotificationManager manager = activity.getSystemService(NotificationManager.class);
            if (resolved[1].getConversationId() != null && !resolved[1].canBubble()) return false;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                if (!manager.areBubblesEnabled()
                        || manager.getBubblePreference() != NotificationManager.BUBBLE_PREFERENCE_ALL) return false;
            } else if (Settings.Global.getInt(activity.getContentResolver(), "notification_bubbles", 1) == 0
                    || !legacyBubblesAllowed(manager)) {
                return false;
            }
            return resolved[0].canBubble();
        } catch (RuntimeException unavailable) {
            return false;
        }
    }

    static boolean bubblesAllAllowed(Activity activity, String channelId) {
        return bubblesAllAllowed(activity, channelId, null);
    }

    /** Human-readable Android Bubbles mode for Phone Settings (matches system Bubbles screen). */
    static String bubblePreferenceLabel(Activity activity) {
        try {
            NotificationManager manager = activity.getSystemService(NotificationManager.class);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                if (!manager.areBubblesEnabled()) return "Off globally";
                int pref = manager.getBubblePreference();
                if (pref == NotificationManager.BUBBLE_PREFERENCE_ALL) return "All";
                if (pref == NotificationManager.BUBBLE_PREFERENCE_SELECTED) return "Selected only";
                return "None";
            }
            if (Settings.Global.getInt(activity.getContentResolver(), "notification_bubbles", 1) == 0) {
                return "Off globally";
            }
            return legacyBubblesAllowed(manager) ? "All" : "Selected or None";
        } catch (RuntimeException unavailable) {
            return "Unavailable";
        }
    }

    /** True when the user turned Android bubbles off for this app or for the whole device. */
    static boolean bubblesDisabled(Activity activity) {
        NotificationManager manager = activity.getSystemService(NotificationManager.class);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            return !manager.areBubblesEnabled()
                    || manager.getBubblePreference() == NotificationManager.BUBBLE_PREFERENCE_NONE;
        }
        return Settings.Global.getInt(activity.getContentResolver(), "notification_bubbles", 1) == 0
                || !legacyBubblesAllowed(manager);
    }

    /** Eagerly renames the legacy "Fleet Watch pages" channel if already created on existing installs. */
    static void migrateLegacyPageChannelName(Activity activity) {
        try {
            NotificationManager manager = activity.getSystemService(NotificationManager.class);
            if (manager == null) return;
            NotificationChannel existing = manager.getNotificationChannel(CHANNEL_ID);
            if (existing != null && "Fleet Watch pages".contentEquals(existing.getName())) {
                NotificationChannel renamed = new NotificationChannel(
                        CHANNEL_ID, "Orbis Pages", existing.getImportance());
                renamed.setAllowBubbles(existing.canBubble());
                manager.createNotificationChannel(renamed);
            }
        } catch (RuntimeException ignored) {
            // Notification policy can be unavailable on locked profiles; resolveChannels retries later.
        }
    }

    /** Creates the parent channel when needed so Android can later derive per-conversation channels from it. */
    static void ensureChannel(Activity activity, String channelId) {
        resolveChannels(activity, channelId, null);
    }

    /** Returns {parent, conversation-or-parent} or null when notifications cannot be posted. */
    private static NotificationChannel[] resolveChannels(Activity activity, String channelId, String shortcutId) {
        boolean messages = MessageBubbles.CHANNEL_ID.equals(channelId);
        if (activity.getSystemService(ActivityManager.class).isLowRamDevice()) return null;
        NotificationManager manager = activity.getSystemService(NotificationManager.class);
        if (!manager.areNotificationsEnabled() || manager.areNotificationsPaused()) return null;
        NotificationChannel parent = manager.getNotificationChannel(channelId);
        if (parent == null) {
            parent = messages
                    ? new NotificationChannel(channelId, "Orbis Messages", NotificationManager.IMPORTANCE_HIGH)
                    : new NotificationChannel(channelId, "Orbis Pages", NotificationManager.IMPORTANCE_DEFAULT);
            parent.setAllowBubbles(true);
            manager.createNotificationChannel(parent);
        } else if (!messages && parent.getName() != null && "Fleet Watch pages".contentEquals(parent.getName())) {
            NotificationChannel renamed = new NotificationChannel(channelId, "Orbis Pages", parent.getImportance());
            renamed.setAllowBubbles(parent.canBubble());
            manager.createNotificationChannel(renamed);
            parent = manager.getNotificationChannel(channelId);
        }
        if (parent == null || parent.getImportance() == NotificationManager.IMPORTANCE_NONE) return null;
        NotificationChannel channel = shortcutId == null ? parent
                : manager.getNotificationChannel(channelId, shortcutId);
        if (channel == null) channel = parent;
        if (channel.getImportance() == NotificationManager.IMPORTANCE_NONE) return null;
        return new NotificationChannel[]{parent, channel};
    }

    static boolean handle(Activity activity, boolean probe, String key) {
        BubblePage page = BubblePage.find(key);
        if (!probe && page == null) return false;
        try {
            if (!allowed(activity, CHANNEL_ID, page == null ? null : SHORTCUT_PREFIX + page.id)) return false;
            if (probe) return true;
            String entry = BubblePage.entryUrl(MainActivity.savedUrl(activity));
            if (entry == null) return false;
            String id = SHORTCUT_PREFIX + page.id;
            Intent target = new Intent(activity, PageBubbleActivity.class)
                    .setAction(Intent.ACTION_VIEW).setIdentifier(page.intentIdentifier(entry))
                    .putExtra(EXTRA_PAGE, page.id);
            Icon icon = Icon.createWithResource(activity, R.mipmap.ic_launcher);
            LocusId locusId = new LocusId(id);
            Person assistant = new Person.Builder().setName("Orbis").setKey("orbis").setImportant(true).build();
            ShortcutInfo shortcut = new ShortcutInfo.Builder(activity, id)
                    .setShortLabel(page.title)
                    .setIcon(icon)
                    .setIntent(target)
                    .setPerson(assistant)
                    .setLocusId(locusId)
                    .setCategories(Collections.singleton(ShortcutInfo.SHORTCUT_CATEGORY_CONVERSATION))
                    .setLongLived(true)
                    .build();
            ShortcutManager shortcuts = activity.getSystemService(ShortcutManager.class);
            if (shortcuts.isRateLimitingActive()) return false;
            shortcuts.pushDynamicShortcut(shortcut);

            int requestCode = id.hashCode();
            int bubbleRequestCode = requestCode ^ BUBBLE_REQUEST_CODE_SALT;
            PendingIntent content = PendingIntent.getActivity(activity, requestCode, target,
                    PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            PendingIntent bubbleIntent = PendingIntent.getActivity(activity, bubbleRequestCode, target,
                    PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            Notification.BubbleMetadata bubble = new Notification.BubbleMetadata.Builder(bubbleIntent, icon)
                    .setDesiredHeight(HEIGHT_DP)
                    .setAutoExpandBubble(true)
                    .build();
            Notification.MessagingStyle style = new Notification.MessagingStyle(new Person.Builder()
                    .setName("You").build())
                    .addMessage(page.title, System.currentTimeMillis(), assistant);
            Notification notification = new Notification.Builder(activity, CHANNEL_ID)
                    .setStyle(style)
                    .setSmallIcon(R.drawable.ic_page_notification)
                    .setCategory(Notification.CATEGORY_MESSAGE)
                    .setShortcutId(id)
                    .setLocusId(locusId)
                    .setContentIntent(content)
                    .setOnlyAlertOnce(true)
                    .setBubbleMetadata(bubble)
                    .build();
            activity.getSystemService(NotificationManager.class).notify(id, NOTIFICATION_ID, notification);
            return true;
        } catch (RuntimeException unavailable) {
            // The profile can be locked or notification/shortcut policy can change during a tap.
            return false;
        }
    }
}
