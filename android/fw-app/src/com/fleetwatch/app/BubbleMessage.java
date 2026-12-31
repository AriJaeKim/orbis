package com.fleetwatch.app;

import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.LinkedHashMap;
import java.util.Map;

/** Pure Java boundary for the WebView payload and shortcut extras. */
final class BubbleMessage {
    static final String PREFIX = "orbis_msg_";
    static final int MAX_MESSAGES = 6;
    static final int MAX_THREADS = 32;
    static final int MAX_PAYLOAD_CHARS = 16384;
    static final int MAX_TEXT_CHARS = 1024;
    static final int MAX_LABEL_CHARS = 80;
    private static final int MAX_THREAD_CHARS = 96;
    private static final int SHORTCUT_STEM_CHARS = 40;
    private static final int DIGEST_CHARS = 24;

    final String threadId, title, sender, text;
    final boolean autoExpand, manual;
    final long timestampMs;

    BubbleMessage(String threadId, String title, String sender, String text, boolean autoExpand, boolean manual) {
        this.threadId = threadId;
        this.title = title;
        this.sender = sender;
        this.text = text;
        this.autoExpand = autoExpand;
        this.manual = manual;
        this.timestampMs = System.currentTimeMillis();
    }

    static boolean validThread(String id) {
        // Match the web UI's isValidThreadLinkId. Never truncate a routing key.
        return id != null && id.length() <= MAX_THREAD_CHARS && id.matches("[A-Za-z0-9][A-Za-z0-9._:-]*");
    }

    static String shortcutId(String entry, String id) {
        String stem = id.substring(0, Math.min(id.length(), SHORTCUT_STEM_CHARS)).replaceAll("[^A-Za-z0-9_-]", "_");
        String digest = ApkUpdateVerifier.sha256Hex((entry + "\n" + id).getBytes(StandardCharsets.UTF_8));
        return PREFIX + stem + "_" + digest.substring(0, DIGEST_CHARS);
    }

    static boolean validTarget(BubblePage page, String entry, String id, String identifier) {
        if (id == null) return page != null && entry != null && page.intentIdentifier(entry).equals(identifier);
        return page == BubblePage.CHATS && entry != null && validThread(id)
                && shortcutId(entry, id).equals(identifier);
    }

    private static String clean(Object value, int maxChars) {
        if (!(value instanceof String)) return "";
        String s = ((String) value).replaceAll("[\\p{Cc}\\p{Cf}]", " ").trim();
        if (s.length() <= maxChars) return s;
        int end = Character.isHighSurrogate(s.charAt(maxChars - 1)) ? maxChars - 1 : maxChars;
        return s.substring(0, end).trim();
    }

    static BubbleMessage parse(String json) {
        if (json == null || json.length() > MAX_PAYLOAD_CHARS) return null;
        try {
            Map<String, Object> fields = new ApkUpdateVerifier.JsonParser(json).parseFlatObject();
            Object id = fields.get("threadId");
            Object expand = fields.getOrDefault("autoExpand", Boolean.FALSE);
            Object manual = fields.getOrDefault("manual", Boolean.FALSE);
            String title = clean(fields.get("title"), MAX_LABEL_CHARS);
            String sender = clean(fields.get("sender"), MAX_LABEL_CHARS);
            String text = clean(fields.get("text"), MAX_TEXT_CHARS);
            if (!(id instanceof String) || !validThread((String) id) || !(expand instanceof Boolean)
                    || !(manual instanceof Boolean)
                    || title.isEmpty() || sender.isEmpty() || text.isEmpty()) return null;
            return new BubbleMessage((String) id, title, sender, text, (Boolean) expand, (Boolean) manual);
        } catch (SecurityException | IllegalArgumentException invalid) {
            return null;
        }
    }

    static final class History {
        private final Map<String, ArrayDeque<BubbleMessage>> threads = new LinkedHashMap<>();

        void add(String key, BubbleMessage message) {
            ArrayDeque<BubbleMessage> messages = threads.remove(key);
            if (messages == null) messages = new ArrayDeque<>();
            // Reopening an existing conversation should not replay its last reply into history.
            if (!message.manual || messages.isEmpty()) {
                if (messages.size() == MAX_MESSAGES) messages.removeFirst();
                messages.addLast(message);
            }
            threads.put(key, messages);
            if (threads.size() > MAX_THREADS) threads.remove(threads.keySet().iterator().next());
        }

        BubbleMessage[] recent(String key) {
            ArrayDeque<BubbleMessage> messages = threads.get(key);
            return messages == null ? new BubbleMessage[0] : messages.toArray(new BubbleMessage[0]);
        }

        void clear() {
            threads.clear();
        }
    }
}
