package cuw.companion;

import java.util.LinkedHashMap;
import java.util.Map;

/** Fixed synthetic records only. No account readings, transport or clock access. */
final class DashboardSample {
    static final double NOW = 1700000000;

    static PhoneMeterView.Snapshot snapshot() {
        Map<String, Object> claude = values("observed_at", NOW - 10, "written_at", NOW - 5,
                "rate_limits", values("five_hour", values("used_percentage", 0.0, "resets_at", NOW + 30),
                        "seven_day", values("used_percentage", 64.0, "resets_at", NOW + 86400)));
        Map<String, Object> status = values("updated_at", NOW, "interval_s", 120,
                "meters", values("claude", values("as_of", NOW - 5, "checked_at", NOW,
                        "ok", true, "stale", false),
                        "codex", values("as_of", NOW - 10, "checked_at", NOW, "ok", true, "stale", false,
                                "primary", values("window_min", 10080, "pct", 100.0),
                                "secondary", values("window_min", 300, "pct", 22.5))));
        return PhoneMeterView.recheck(PhoneMeterView.prepare(claude, status, NOW), NOW, true);
    }

    static PhoneMeterView.Snapshot unknown() {
        return PhoneMeterView.prepare(null, null, NOW);
    }

    private static Map<String, Object> values(Object... pairs) {
        Map<String, Object> result = new LinkedHashMap<>();
        for (int i = 0; i < pairs.length; i += 2) {
            result.put((String) pairs[i], pairs[i + 1]);
        }
        return result;
    }

    private DashboardSample() { }
}
