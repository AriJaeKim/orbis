package com.fleetwatch.app;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Person;
import android.content.Intent;
import android.content.LocusId;
import android.content.pm.ShortcutInfo;
import android.content.pm.ShortcutManager;
import android.graphics.drawable.Icon;
import android.service.notification.StatusBarNotification;
import java.util.Collections;

/** UI thread only, Android 11+. Keep notification text in memory only. */
final class MessageBubbles {
    static final String CHANNEL_ID = "orbis_messages";
    static final String PREF_ENABLED = "message_bubbles";
    static final String EXTRA_THREAD_ID = "com.fleetwatch.app.THREAD_ID";
    private static final int HEIGHT_DP = 600;
    private static final int NOTIFICATION_ID = 2;
    private static final int BUBBLE_REQUEST_CODE_SALT = 0x5A5A5A5A;
    private static final BubbleMessage.History history = new BubbleMessage.History();

    private MessageBubbles() {}

    static boolean available(Activity activity) {
        try {
            return PageBubbles.notificationsAllowed(activity, CHANNEL_ID, null);
        } catch (RuntimeException unavailable) {
            return false;
        }
    }

    static BubbleMessage[] recent(String entry, String threadId) {
        return history.recent(BubbleMessage.shortcutId(entry, threadId));
    }

    static void clear(Activity activity) {
        history.clear();
        NotificationManager manager = activity.getSystemService(NotificationManager.class);
        try {
            for (StatusBarNotification item : manager.getActiveNotifications()) {
                if (CHANNEL_ID.equals(item.getNotification().getChannelId())) {
                    manager.cancel(item.getTag(), item.getId());
                }
            }
            ShortcutManager shortcuts = activity.getSystemService(ShortcutManager.class);
            for (ShortcutInfo shortcut : shortcuts.getShortcuts(
                    ShortcutManager.FLAG_MATCH_DYNAMIC | ShortcutManager.FLAG_MATCH_CACHED)) {
                if (shortcut.getId().startsWith(BubbleMessage.PREFIX)) {
                    shortcuts.removeLongLivedShortcuts(Collections.singletonList(shortcut.getId()));
                }
            }
        } catch (RuntimeException unavailable) {
            // A locked profile can prevent cleanup. Launch checks the preference and server again.
        }
    }

    private static Person senderPerson(String name) {
        return new Person.Builder().setName(name).setKey(name).setImportant(true).build();
    }

    static boolean post(Activity activity, String entry, BubbleMessage message) {
        if (message == null || entry == null) return false;
        try {
            String id = BubbleMessage.shortcutId(entry, message.threadId);
            // Post whenever notifications are allowed. Under "Selected conversations can bubble" (the Android 12+
            // and One UI default) the notification is what lets the user pick Main Console to bubble.
            if (!PageBubbles.notificationsAllowed(activity, CHANNEL_ID, id)) return false;
            Intent target = new Intent(activity, PageBubbleActivity.class)
                    .setAction(Intent.ACTION_VIEW).setIdentifier(id)
                    .putExtra(PageBubbles.EXTRA_PAGE, BubblePage.CHATS.id)
                    .putExtra(EXTRA_THREAD_ID, message.threadId);
            Icon icon = Icon.createWithResource(activity, R.mipmap.ic_launcher);
            LocusId locusId = new LocusId(id);
            ShortcutManager shortcuts = activity.getSystemService(ShortcutManager.class);
            if (!shortcuts.isRateLimitingActive()) {
                shortcuts.pushDynamicShortcut(new ShortcutInfo.Builder(activity, id)
                        .setShortLabel(message.title)
                        .setIcon(icon)
                        .setIntent(target)
                        .setPerson(senderPerson(message.sender))
                        .setLocusId(locusId)
                        .setCategories(Collections.singleton(ShortcutInfo.SHORTCUT_CATEGORY_CONVERSATION))
                        .setLongLived(true)
                        .build());
            } else if (shortcuts.getDynamicShortcuts().stream().noneMatch(s -> id.equals(s.getId()))) {
                return false;
            }
            int requestCode = id.hashCode();
            int bubbleRequestCode = requestCode ^ BUBBLE_REQUEST_CODE_SALT;
            PendingIntent content = PendingIntent.getActivity(activity, requestCode, target,
                    PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            PendingIntent bubbleIntent = PendingIntent.getActivity(activity, bubbleRequestCode, target,
                    PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            Notification.MessagingStyle style = new Notification.MessagingStyle(new Person.Builder()
                    .setName("You").build()).setConversationTitle(message.title).setGroupConversation(false);
            history.add(id, message);
            for (BubbleMessage recent : history.recent(id)) {
                style.addMessage(recent.text, recent.timestampMs, senderPerson(recent.sender));
            }
            Notification.BubbleMetadata bubble = new Notification.BubbleMetadata.Builder(bubbleIntent, icon)
                    .setDesiredHeight(HEIGHT_DP)
                    .setAutoExpandBubble(message.autoExpand)
                    .setSuppressNotification(message.autoExpand
                            && PageBubbles.bubblesAllAllowed(activity, CHANNEL_ID, id))
                    .build();
            Notification notification = new Notification.Builder(activity, CHANNEL_ID)
                    .setStyle(style)
                    .setSmallIcon(R.drawable.ic_page_notification)
                    .setCategory(Notification.CATEGORY_MESSAGE)
                    .setVisibility(Notification.VISIBILITY_PRIVATE)
                    .setShortcutId(id)
                    .setLocusId(locusId)
                    .setContentIntent(content)
                    .setOnlyAlertOnce(message.manual)
                    .setBubbleMetadata(bubble)
                    .build();
            activity.getSystemService(NotificationManager.class).notify(id, NOTIFICATION_ID, notification);
            return true;
        } catch (RuntimeException unavailable) {
            // Shortcut policy and notification permissions may change between the probe and the post.
            return false;
        }
    }
}
