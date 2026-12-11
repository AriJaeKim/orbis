package cuw.companion;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Base64;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** Test-only stdin fixture runner. Compiles without android.jar; never starts the Android app. */
public final class PhoneMeterCli {
    private static Object value(String text) {
        char type = text.charAt(0);
        String data = text.substring(1);
        switch (type) {
            case 'n': return null;
            case 't': return Boolean.TRUE;
            case 'f': return Boolean.FALSE;
            case 'm': return new LinkedHashMap<String, Object>();
            case 'l': return new ArrayList<Object>();
            case 'L': return java.util.Arrays.asList(1);
            case 'g': return new BigDecimal(data);
            case 'd': return Double.valueOf(data);
            case 's': return new String(Base64.getDecoder().decode(data), StandardCharsets.UTF_8);
            default: throw new IllegalArgumentException("bad test fixture type");
        }
    }

    @SuppressWarnings("unchecked")
    private static void set(Map<String, Object> root, String path, Object value) {
        String[] parts = path.split("\\.");
        Map<String, Object> target = root;
        for (int i = 0; i < parts.length - 1; i++) {
            Object nested = target.get(parts[i]);
            if (!(nested instanceof Map<?, ?>)) {
                nested = new LinkedHashMap<String, Object>();
                target.put(parts[i], nested);
            }
            target = (Map<String, Object>) nested;
        }
        target.put(parts[parts.length - 1], value);
    }

    private static void emit(PhoneMeterView.Snapshot snapshot) {
        StringBuilder json = new StringBuilder("{\"prepared_at\":").append(snapshot.preparedAt)
                .append(",\"last_checked_at\":").append(snapshot.lastCheckedAt)
                .append(",\"valid_until\":").append(snapshot.validUntil)
                .append(",\"invalidated\":").append(snapshot.invalidated).append(",\"rows\":[");
        for (int i = 0; i < snapshot.rows.size(); i++) {
            PhoneMeterView.Row row = snapshot.rows.get(i);
            if (i > 0) {
                json.append(',');
            }
            json.append("{\"provider\":\"").append(row.provider)
                    .append("\",\"window\":\"").append(row.window)
                    .append("\",\"label\":\"").append(row.label)
                    .append("\",\"value_label\":\"").append(row.valueLabel())
                    .append("\",\"state\":\"").append(row.usagePercent == null ? "unknown" : "current")
                    .append("\",\"show_bar\":").append(row.usagePercent != null)
                    .append(",\"usage_percent\":").append(row.usagePercent)
                    .append(",\"observed_at\":").append(row.observedAt)
                    .append(",\"written_at\":").append(row.writtenAt)
                    .append(",\"source_as_of\":").append(row.sourceAsOf)
                    .append(",\"fetched_at\":").append(row.fetchedAt)
                    .append(",\"checked_at\":").append(row.checkedAt)
                    .append(",\"container_at\":").append(row.containerAt)
                    .append(",\"reset_at\":").append(row.resetAt)
                    .append(",\"current_until\":").append(row.currentUntil).append('}');
        }
        System.out.println(json.append("]}"));
    }

    private static void selfCheck() {
        PhoneMeterView.Snapshot sample = DashboardSample.snapshot();
        if (sample.rows.size() != 4 || sample.rows.get(0).usagePercent != 0
                || sample.rows.get(2).usagePercent != 22.5 || sample.rows.get(3).usagePercent != 100) {
            throw new AssertionError("sample order/values");
        }
        try {
            sample.rows.clear();
            throw new AssertionError("rows mutable");
        } catch (UnsupportedOperationException expected) {
            // Snapshot owns an immutable list.
        }
        List<PhoneMeterView.Row> copy = new ArrayList<>(sample.rows);
        PhoneMeterView.Snapshot owned = new PhoneMeterView.Snapshot(1, 1, 2, copy, false);
        copy.clear();
        if (owned.rows.size() != 4 || !"0% used".equals(sample.rows.get(0).valueLabel())) {
            throw new AssertionError("list ownership/zero");
        }
        PhoneMeterView.Snapshot expired = PhoneMeterView.recheck(sample, sample.validUntil, true);
        PhoneMeterView.Snapshot later = PhoneMeterView.recheck(expired, sample.validUntil + 1, true);
        if (!later.invalidated || later.rows.get(0).usagePercent != null) {
            throw new AssertionError("sticky sample expiry");
        }
        for (PhoneMeterView.Row row : DashboardSample.unknown().rows) {
            if (row.usagePercent != null || !"Unknown".equals(row.valueLabel())) {
                throw new AssertionError("missing sample");
            }
        }
        System.out.println("SELF_OK");
    }

    public static void main(String[] args) throws Exception {
        BufferedReader input = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
        String line;
        while ((line = input.readLine()) != null) {
            if (line.equals("SELF")) {
                selfCheck();
                continue;
            }
            Map<String, Object> root = new LinkedHashMap<>();
            List<String> steps = new ArrayList<>();
            Object prepared = null;
            for (String part : line.split("\t")) {
                int split = part.indexOf('=');
                String key = part.substring(0, split), text = part.substring(split + 1);
                if (key.equals("P")) {
                    prepared = value(text);
                } else if (key.equals("R")) {
                    steps.add(text);
                } else {
                    set(root, key, value(text));
                }
            }
            try {
                PhoneMeterView.Snapshot snapshot = PhoneMeterView.prepare(root.get("c"), root.get("s"), prepared);
                for (String step : steps) {
                    int split = step.lastIndexOf(',');
                    snapshot = PhoneMeterView.recheck(snapshot, value(step.substring(0, split)),
                            step.substring(split + 1).equals("true"));
                }
                emit(snapshot);
            } catch (IllegalArgumentException e) {
                System.out.println("{\"error\":true}");
            }
        }
    }

    private PhoneMeterCli() { }
}
