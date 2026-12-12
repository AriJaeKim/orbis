package com.fleetwatch.app;

import android.webkit.WebView;
import org.json.JSONObject;
import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;

final class BubbleWebView {
    private BubbleWebView() {}

    static void attach(WebView view, String server, BubblePage page, String threadId) {
        String entry = BubblePage.entryUrl(server);
        if (entry == null || !BubblePage.isDocument(server, view.getUrl())) return;
        StringBuilder script = new StringBuilder();
        try (BufferedReader reader = new BufferedReader(new InputStreamReader(
                view.getResources().openRawResource(R.raw.page_bubbles), StandardCharsets.UTF_8))) {
            String line;
            while ((line = reader.readLine()) != null) script.append(line).append('\n');
        } catch (IOException unavailable) {
            return;
        }
        org.json.JSONArray replies = new org.json.JSONArray();
        if (threadId != null) {
            for (BubbleMessage m : MessageBubbles.recent(entry, threadId)) {
                replies.put(new org.json.JSONArray().put(m.sender).put(m.text));
            }
        }
        script.append('(').append(JSONObject.quote(entry)).append(',')
                .append(JSONObject.quote(page == null ? "" : page.id)).append(',')
                .append(JSONObject.quote(page == null ? "" : page.title)).append(',')
                .append(JSONObject.quote(threadId == null ? "" : threadId)).append(',')
                .append(replies).append(')');
        view.evaluateJavascript(script.toString(), null);
    }
}
