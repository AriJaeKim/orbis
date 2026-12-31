package com.fleetwatch.app;

import java.nio.charset.StandardCharsets;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** The complete wire grammar. No JSON coercion, escapes, duplicate names or trailing data. */
final class OrbisPushPayload {
    private static final int MAX_BYTES = 256;
    private static final String WS = "[ \\t\\r\\n]*";
    private static final String COLON = WS + ":" + WS;
    private static final String COMMA = WS + "," + WS;
    private static final String EVENT = "\"event_id\"" + COLON + "\"([A-Za-z0-9_-]+)\"";
    private static final String LEVEL = "\"severity\"" + COLON + "\"(estop|approval|critical)\"";
    private static final Pattern OBJECT = Pattern.compile(WS + "\\{" + WS
            + "(?:" + EVENT + COMMA + LEVEL + "|" + LEVEL + COMMA + EVENT + ")"
            + WS + "\\}" + WS);

    final String eventId;
    final String severity;

    private OrbisPushPayload(String eventId, String severity) {
        this.eventId = eventId;
        this.severity = severity;
    }

    static OrbisPushPayload parse(byte[] bytes) {
        if (bytes == null || bytes.length == 0 || bytes.length > MAX_BYTES) return null;
        // Non-ASCII bytes decode to replacement characters outside the grammar.
        Matcher match = OBJECT.matcher(new String(bytes, StandardCharsets.US_ASCII));
        if (!match.matches()) return null;
        return match.group(1) != null
                ? new OrbisPushPayload(match.group(1), match.group(2))
                : new OrbisPushPayload(match.group(4), match.group(3));
    }
}
