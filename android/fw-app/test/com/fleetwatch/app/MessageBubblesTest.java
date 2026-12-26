package com.fleetwatch.app;

public final class MessageBubblesTest {
    private static final String ENTRY = "https://orbis.example/";
    private static final String THREAD = "thread:a.b-1";
    private static final String PAYLOAD = "{\"threadId\":\"thread:a.b-1\",\"title\":\"Chat\","
            + "\"sender\":\"Bot\",\"text\":\"Hi\",\"autoExpand\":true}";

    public static void main(String[] args) {
        String key = BubbleMessage.shortcutId(ENTRY, THREAD);
        expect(key.startsWith("orbis_msg_thread_a_b-1_"));
        expect(key.matches("[A-Za-z0-9_-]+"));
        expect(!key.equals(BubbleMessage.shortcutId(ENTRY, "thread_a_b-1")));
        String longId = "t".repeat(95);
        String first = BubbleMessage.shortcutId(ENTRY, longId + "1");
        expect(first.length() <= 80 && !first.equals(BubbleMessage.shortcutId(ENTRY, longId + "2")));
        expect(BubbleMessage.validTarget(BubblePage.CHATS, ENTRY, THREAD, key));
        expect(!BubbleMessage.validTarget(BubblePage.PROJECT, ENTRY, THREAD, key));
        expect(!BubbleMessage.validTarget(BubblePage.CHATS, ENTRY, THREAD, null));
        expect(!BubbleMessage.validTarget(BubblePage.CHATS, ENTRY, null, key));
        expect(!BubbleMessage.validTarget(BubblePage.CHATS, "https://other.example/", THREAD, key));
        String page = BubblePage.PROJECT.intentIdentifier(ENTRY);
        expect(BubbleMessage.validTarget(BubblePage.PROJECT, ENTRY, null, page));
        expect(!BubbleMessage.validTarget(BubblePage.PROJECT, "https://other.example/", null, page));
        expect(!BubbleMessage.validTarget(BubblePage.CHATS, ENTRY, null, page));
        expect(!BubbleMessage.validTarget(BubblePage.PROJECT, ENTRY, null, null));
        expect(!BubbleMessage.validTarget(BubblePage.PROJECT, ENTRY, null, "fleet_watch_page_project"));
        expect(!BubbleMessage.validTarget(BubblePage.CHATS, ENTRY, "other", key));
        for (String id : new String[]{"", "../other", "a b", "t\\n", "x');alert(1)", longId + "xx"}) {
            expect(BubbleMessage.parse(PAYLOAD.replace(THREAD, id)) == null);
        }
        BubbleMessage m = BubbleMessage.parse(PAYLOAD);
        expect(m != null && m.autoExpand && THREAD.equals(m.threadId) && "Hi".equals(m.text));
        expect("a b c".equals(BubbleMessage.parse(PAYLOAD.replace("Hi", "a\\nb\\u202ec")).text));
        for (String invalid : new String[]{null, "{", "[]", PAYLOAD + "x", PAYLOAD.replace("Hi", "  "),
                PAYLOAD.replace("Bot", "\\t"), PAYLOAD.replace("true", "\"true\""),
                PAYLOAD.replace("\"Chat\"", "123"), PAYLOAD.replace("\"Hi\"", "null"),
                PAYLOAD.replace("\"Hi\"", "[".repeat(5000)), PAYLOAD.replace("title", "sender"),
                PAYLOAD.replace("Hi", "x".repeat(BubbleMessage.MAX_PAYLOAD_CHARS))}) {
            expect(BubbleMessage.parse(invalid) == null);
        }
        String limit = "x".repeat(BubbleMessage.MAX_TEXT_CHARS - 1);
        BubbleMessage clipped = BubbleMessage.parse(PAYLOAD.replace("Hi", limit + "\uD83D\uDE80!")
                .replace("Chat", limit).replace("Bot", limit));
        expect(limit.equals(clipped.text) && clipped.sender.length() == BubbleMessage.MAX_LABEL_CHARS
                && clipped.title.length() == BubbleMessage.MAX_LABEL_CHARS);

        BubbleMessage.History history = new BubbleMessage.History();
        history.add("other", m);
        for (int i = 0; i <= BubbleMessage.MAX_MESSAGES; i++) {
            history.add(key, BubbleMessage.parse(PAYLOAD.replace("Hi", "Reply " + i)));
        }
        history.add(key, BubbleMessage.parse(PAYLOAD.replace("true}", "true,\"manual\":true}")));
        BubbleMessage[] recent = history.recent(key);
        expect(recent.length == BubbleMessage.MAX_MESSAGES && "Reply 1".equals(recent[0].text));
        expect(("Reply " + BubbleMessage.MAX_MESSAGES).equals(recent[recent.length - 1].text));
        expect(history.recent("other")[0] == m);
        for (int i = 1; i < BubbleMessage.MAX_THREADS; i++) history.add("thread" + i, m);
        expect(history.recent("other").length == 0 && history.recent(key).length == BubbleMessage.MAX_MESSAGES);
        history.clear();
        expect(history.recent(key).length == 0);
    }

    private static void expect(boolean ok) {
        if (!ok) throw new AssertionError();
    }
}
