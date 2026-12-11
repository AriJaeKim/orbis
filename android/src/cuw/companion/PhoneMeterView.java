package cuw.companion;

import java.time.OffsetDateTime;
import java.time.format.DateTimeParseException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/** E2 synthetic-only E1 presentation rules. No collection, clock reads, storage or transport. */
final class PhoneMeterView {
    static final int VERSION = 1;
    private static final String[] WINDOWS = {"five_hour", "weekly"};
    private static final int[] MINUTES = {300, 10080};
    private static final String[] WINDOW_LABELS = {"5-hour", "Weekly"};

    static final class Row {
        final String provider, window, label;
        final Double usagePercent, observedAt, writtenAt, sourceAsOf, fetchedAt, checkedAt, containerAt, resetAt;
        final Double currentUntil;

        Row(String provider, String window, String label, Double usagePercent, Double observedAt,
                Double writtenAt, Double sourceAsOf, Double fetchedAt, Double checkedAt,
                Double containerAt, Double resetAt, Double currentUntil) {
            this.provider = provider;
            this.window = window;
            this.label = label;
            this.usagePercent = usagePercent;
            this.observedAt = observedAt;
            this.writtenAt = writtenAt;
            this.sourceAsOf = sourceAsOf;
            this.fetchedAt = fetchedAt;
            this.checkedAt = checkedAt;
            this.containerAt = containerAt;
            this.resetAt = resetAt;
            this.currentUntil = currentUntil;
        }

        Row unknown() {
            return new Row(provider, window, label, null, null, null, null, null, null, null, null, null);
        }

        String valueLabel() {
            if (usagePercent == null) {
                return "Unknown";
            }
            String text = String.format(Locale.ROOT, "%.6g", usagePercent);
            int exponent = text.indexOf('e');
            String suffix = exponent < 0 ? "" : text.substring(exponent);
            String mantissa = exponent < 0 ? text : text.substring(0, exponent);
            if (mantissa.indexOf('.') >= 0) {
                while (mantissa.endsWith("0")) {
                    mantissa = mantissa.substring(0, mantissa.length() - 1);
                }
                if (mantissa.endsWith(".")) {
                    mantissa = mantissa.substring(0, mantissa.length() - 1);
                }
            }
            return mantissa + suffix + "% used";
        }
    }

    static final class Snapshot {
        final double preparedAt, lastCheckedAt, validUntil;
        final boolean invalidated;
        final List<Row> rows;

        Snapshot(double preparedAt, double lastCheckedAt, double validUntil, List<Row> rows, boolean invalidated) {
            this.preparedAt = preparedAt;
            this.lastCheckedAt = lastCheckedAt;
            this.validUntil = validUntil;
            this.rows = Collections.unmodifiableList(new ArrayList<>(rows));
            this.invalidated = invalidated;
        }
    }

    private static Double number(Object value) {
        if (!(value instanceof Number)) {
            return null;
        }
        double n = ((Number) value).doubleValue();
        return Double.isFinite(n) ? n : null;
    }

    private static Double time(Object value) {
        Double n = number(value);
        if (n == null && value instanceof String) {
            String text = ((String) value).trim();
            try {
                // Reject Java-only hex/suffix numeric spellings. Naive ISO is never assigned a time zone.
                if (text.matches("[+-]?(?:[0-9]+(?:\\.[0-9]*)?|\\.[0-9]+)(?:[eE][+-]?[0-9]+)?")) {
                    n = number(Double.valueOf(text));
                } else {
                    if (text.length() > 10 && text.charAt(10) == ' ') {
                        text = text.substring(0, 10) + "T" + text.substring(11);
                    }
                    java.time.Instant instant = OffsetDateTime.parse(text).toInstant();
                    n = number(instant.getEpochSecond() + instant.getNano() / 1_000_000_000.0);
                }
            } catch (NumberFormatException | DateTimeParseException | ArithmeticException e) {
                return null;
            }
        }
        if (n == null) {
            return null;
        }
        return n > 1e11 ? n / 1000 : n;
    }

    private static Map<?, ?> dict(Object value) {
        return value instanceof Map<?, ?> ? (Map<?, ?>) value : Collections.emptyMap();
    }

    private static boolean fresh(Double stamp, double now, double limit) {
        return stamp != null && now - stamp >= 0 && now - stamp <= limit;
    }

    private static boolean truthy(Object value) {
        if (value == null || Boolean.FALSE.equals(value)) {
            return false;
        }
        if (value instanceof Number) {
            return ((Number) value).doubleValue() != 0;
        }
        if (value instanceof String) {
            return !((String) value).isEmpty();
        }
        if (value instanceof Map<?, ?>) {
            return !((Map<?, ?>) value).isEmpty();
        }
        if (value instanceof List<?>) {
            return !((List<?>) value).isEmpty();
        }
        return true;
    }

    /** Receives synthetic normalized records, never paths, JSON text or live/raw provider responses. */
    static Snapshot prepare(Object claudeValue, Object statusValue, Object preparedValue) {
        Double prepared = number(preparedValue);
        if (prepared == null || !Double.isFinite(prepared + 60)) {
            throw new IllegalArgumentException("prepared_at must be a finite epoch-seconds number");
        }
        Map<?, ?> claude = dict(claudeValue), status = dict(statusValue);
        Double rawInterval = number(status.get("interval_s"));
        double interval = rawInterval != null && rawInterval > 0 ? rawInterval : 120;
        boolean validInterval = Double.isFinite(interval * 3);
        if (!validInterval) {
            interval = 0;
        }
        double containerLimit = Math.max(600, 3 * interval);
        Double container = time(status.get("updated_at"));
        List<Row> rows = new ArrayList<>();
        double expiry = prepared + 60;
        for (int providerIndex = 0; providerIndex < 2; providerIndex++) {
            boolean isClaude = providerIndex == 0;
            String provider = isClaude ? "anthropic" : "openai";
            String key = isClaude ? "claude" : "codex";
            double limit = isClaude ? 1800 : 3 * Math.max(interval, 60);
            Map<?, ?> entry = dict(dict(status.get("meters")).get(key));
            Double source = time(entry.get("as_of")), checked = time(entry.get("checked_at"));
            boolean current = validInterval && Boolean.TRUE.equals(entry.get("ok"))
                    && Boolean.FALSE.equals(entry.get("stale")) && fresh(source, prepared, limit)
                    && fresh(checked, prepared, containerLimit) && fresh(container, prepared, containerLimit)
                    && source <= checked && checked <= container;
            Double observed = time(claude.get("observed_at")), written = time(claude.get("written_at"));
            if (isClaude) {
                current = current && fresh(observed, prepared, limit) && written != null
                        && observed <= written && written <= prepared;
            }
            for (int i = 0; i < WINDOWS.length; i++) {
                Map<?, ?> raw;
                Object resetValue;
                Double pct;
                if (isClaude) {
                    raw = dict(dict(claude.get("rate_limits")).get(i == 0 ? "five_hour" : "seven_day"));
                    pct = number(raw.get("used_percentage"));
                    resetValue = raw.get("resets_at");
                } else {
                    Map<?, ?> match = Collections.emptyMap();
                    int matches = 0;
                    for (String slot : new String[] {"primary", "secondary"}) {
                        Map<?, ?> candidate = dict(entry.get(slot));
                        Double duration = number(candidate.get("window_min"));
                        if (duration != null && duration == MINUTES[i]) {
                            match = candidate;
                            matches++;
                        }
                    }
                    raw = matches == 1 ? match : Collections.emptyMap();
                    pct = number(raw.get("pct"));
                    resetValue = raw.get("resets_at_epoch");
                    if (resetValue == null) {
                        resetValue = raw.get("resets_at");
                    }
                }
                Double reset = time(resetValue);
                boolean valid = current && pct != null && pct >= 0 && pct <= 100
                        && !truthy(raw.get("reset_passed"))
                        && (resetValue == null || reset != null && reset > prepared);
                String label = (isClaude ? "Claude " : "Codex ") + WINDOW_LABELS[i] + " usage";
                Row row = new Row(provider, WINDOWS[i], label, null, null, null, null, null, null, null, null, null);
                if (valid) {
                    double deadline = Math.min(source + limit,
                            Math.min(checked + containerLimit, container + containerLimit));
                    if (isClaude) {
                        deadline = Math.min(deadline, observed + limit);
                    }
                    row = new Row(provider, WINDOWS[i], label, pct, isClaude ? observed : null,
                            isClaude ? written : null, source, isClaude ? null : source, checked, container,
                            reset, deadline);
                    if (reset != null) {
                        expiry = Math.min(expiry, reset);
                    }
                }
                rows.add(row);
            }
        }
        return new Snapshot(prepared, prepared, expiry, rows, false);
    }

    /** Retain the result: expiry, disconnect and clock rollback are sticky. No clock is read here. */
    static Snapshot recheck(Snapshot snapshot, Object nowValue, boolean connected) {
        Double now = number(nowValue);
        boolean invalid = snapshot.invalidated || !connected || now == null
                || now < snapshot.lastCheckedAt || now < snapshot.preparedAt || now >= snapshot.validUntil;
        List<Row> rows = new ArrayList<>();
        for (Row row : snapshot.rows) {
            rows.add(invalid || row.currentUntil == null || now > row.currentUntil ? row.unknown() : row);
        }
        return new Snapshot(snapshot.preparedAt, now == null ? snapshot.lastCheckedAt : now,
                snapshot.validUntil, rows, invalid);
    }

    private PhoneMeterView() { }
}
