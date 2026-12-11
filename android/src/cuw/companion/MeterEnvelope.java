package cuw.companion;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/** E3a strict, bounded offline wire decoder. No Android, I/O, clocks or auth. */
final class MeterEnvelope {
    static final int MAX_BYTES = 4096;
    static final long MAX_INTEGER = 9007199254740991L;
    private static final String[] PROVIDERS = {"anthropic", "anthropic", "openai", "openai"};
    private static final String[] WINDOWS = {"five_hour", "weekly", "five_hour", "weekly"};
    final String requestId;
    final long sourceRevision;
    final double snapshotRemaining;
    final List<Row> rows;

    static final class Row {
        final String provider, window;
        final Double usagePercent, currentRemaining;

        Row(String provider, String window, Double usagePercent, Double currentRemaining) {
            this.provider = provider;
            this.window = window;
            this.usagePercent = usagePercent;
            this.currentRemaining = currentRemaining;
        }

        Row unknown() { return new Row(provider, window, null, null); }
    }

    private MeterEnvelope(String requestId, long sourceRevision, double remaining, List<Row> rows) {
        this.requestId = requestId;
        this.sourceRevision = sourceRevision;
        this.snapshotRemaining = remaining;
        this.rows = Collections.unmodifiableList(new ArrayList<>(rows));
    }

    static List<Row> unknownRows() {
        List<Row> rows = new ArrayList<>();
        for (int i = 0; i < 4; i++) {
            rows.add(new Row(PROVIDERS[i], WINDOWS[i], null, null));
        }
        return rows;
    }

    private static IllegalArgumentException invalid() {
        // Never include raw payloads or caller strings in errors.
        return new IllegalArgumentException("invalid meter envelope");
    }

    private static Map<?, ?> keys(Object value, String... names) {
        Set<String> expected = new HashSet<>(Arrays.asList(names));
        if (!(value instanceof Map<?, ?>) || !((Map<?, ?>) value).keySet().equals(expected)) {
            throw invalid();
        }
        return (Map<?, ?>) value;
    }

    private static double number(Object value, double low, double high) {
        if (!(value instanceof Number)) { throw invalid(); }
        double n = ((Number) value).doubleValue();
        if (!Double.isFinite(n) || n < low || n > high) { throw invalid(); }
        return n;
    }

    static MeterEnvelope decode(byte[] raw) {
        if (raw == null || raw.length == 0 || raw.length > MAX_BYTES) { throw invalid(); }
        for (byte b : raw) {
            if (b != 9 && b != 10 && b != 13 && (b < 32 || b > 126)) { throw invalid(); }
        }
        Map<?, ?> root = keys(new Parser(new String(raw, StandardCharsets.US_ASCII)).parse(),
                "version", "request_id", "source_revision", "snapshot_remaining_s", "rows");
        if (!Long.valueOf(1).equals(root.get("version"))) { throw invalid(); }
        Object id = root.get("request_id"), revision = root.get("source_revision");
        if (!(id instanceof String) || !((String) id).matches("[0-9a-f]{48}")
                || !(revision instanceof Long) || (Long) revision < 1 || (Long) revision > MAX_INTEGER) {
            throw invalid();
        }
        double remaining = number(root.get("snapshot_remaining_s"), 0, 60);
        Object items = root.get("rows");
        if (!(items instanceof List<?>) || ((List<?>) items).size() != 4) { throw invalid(); }
        List<Row> rows = new ArrayList<>();
        for (int i = 0; i < 4; i++) {
            Map<?, ?> item = keys(((List<?>) items).get(i),
                    "provider", "window", "usage_percent", "current_remaining_s");
            if (!PROVIDERS[i].equals(item.get("provider")) || !WINDOWS[i].equals(item.get("window"))) {
                throw invalid();
            }
            Object pct = item.get("usage_percent"), current = item.get("current_remaining_s");
            if (pct == null) {
                if (current != null) { throw invalid(); }
                rows.add(new Row(PROVIDERS[i], WINDOWS[i], null, null));
            } else {
                if (remaining == 0) { throw invalid(); }
                rows.add(new Row(PROVIDERS[i], WINDOWS[i], number(pct, 0, 100), number(current, 0, 60)));
            }
        }
        return new MeterEnvelope((String) id, (Long) revision, remaining, rows);
    }

    /** Small JSON grammar because generic Android JSON parsing loses duplicate keys.
     * The schema above still rejects every extra field, nesting and type. */
    private static final class Parser {
        private final String text;
        private int pos;
        Parser(String text) { this.text = text; }

        Object parse() {
            Object value = value(0);
            space();
            if (pos != text.length()) { throw invalid(); }
            return value;
        }

        void space() {
            while (pos < text.length() && " \t\r\n".indexOf(text.charAt(pos)) >= 0) { pos++; }
        }

        boolean take(char c) {
            space();
            if (pos < text.length() && text.charAt(pos) == c) { pos++; return true; }
            return false;
        }

        Object value(int depth) {
            space();
            if (depth > 4 || pos >= text.length()) { throw invalid(); }
            char c = text.charAt(pos);
            if (c == '{') {
                pos++;
                Map<String, Object> map = new LinkedHashMap<>();
                if (take('}')) { return map; }
                do {
                    space();
                    String key = string();
                    if (map.containsKey(key) || !take(':')) { throw invalid(); }
                    map.put(key, value(depth + 1));
                    if (take('}')) { return map; }
                } while (take(','));
                throw invalid();
            }
            if (c == '[') {
                pos++;
                List<Object> list = new ArrayList<>();
                if (take(']')) { return list; }
                do {
                    list.add(value(depth + 1));
                    if (take(']')) { return list; }
                } while (take(','));
                throw invalid();
            }
            if (c == '"') { return string(); }
            for (String word : new String[] {"null", "true", "false"}) {
                if (text.startsWith(word, pos)) {
                    pos += word.length();
                    return word.equals("null") ? null : Boolean.valueOf(word);
                }
            }
            int start = pos;
            while (pos < text.length() && "-+0123456789.eE".indexOf(text.charAt(pos)) >= 0) { pos++; }
            String token = text.substring(start, pos);
            if (!token.matches("-?(?:0|[1-9][0-9]*)(?:\\.[0-9]+)?(?:[eE][+-]?[0-9]+)?")) { throw invalid(); }
            try {
                if (token.indexOf('.') < 0 && token.indexOf('e') < 0 && token.indexOf('E') < 0) {
                    // Keep integer type exact for version and revision. Huge ints are invalid.
                    return Long.valueOf(token);
                }
                double n = Double.parseDouble(token);
                if (!Double.isFinite(n)) { throw invalid(); }
                return n;
            } catch (NumberFormatException e) { throw invalid(); }
        }

        String string() {
            if (pos >= text.length() || text.charAt(pos++) != '"') { throw invalid(); }
            StringBuilder result = new StringBuilder();
            while (pos < text.length()) {
                char c = text.charAt(pos++);
                if (c == '"') { return result.toString(); }
                if (c < 32) { throw invalid(); }
                if (c == '\\') {
                    if (pos >= text.length()) { throw invalid(); }
                    char escape = text.charAt(pos++);
                    String escapes = "\"\\/bfnrt";
                    int index = escapes.indexOf(escape);
                    if (index >= 0) { c = "\"\\/\b\f\n\r\t".charAt(index); }
                    else if (escape == 'u' && pos + 4 <= text.length()) {
                        String hex = text.substring(pos, pos + 4);
                        if (!hex.matches("[0-9a-fA-F]{4}")) { throw invalid(); }
                        c = (char) Integer.parseInt(hex, 16);
                        pos += 4;
                    } else { throw invalid(); }
                }
                result.append(c);
            }
            throw invalid();
        }
    }
}
