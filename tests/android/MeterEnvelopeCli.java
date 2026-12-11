package cuw.companion;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.Base64;

/** Test-only offline fixture runner. No Android app or device is constructed. */
public final class MeterEnvelopeCli {
    private static final String SESSION = "0123456789abcdef0123456789abcdef";

    private static void emit(MeterClock.Display display) {
        StringBuilder out = new StringBuilder("{\"invalidated\":").append(display.invalidated)
                .append(",\"values\":[");
        for (int i = 0; i < display.rows.size(); i++) {
            if (i > 0) { out.append(','); }
            out.append(display.rows.get(i).usagePercent);
        }
        System.out.println(out.append("]}"));
    }

    public static void main(String[] args) throws Exception {
        BufferedReader input = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
        String line;
        while ((line = input.readLine()) != null) {
            String[] tokens = line.split("\t", -1);
            if (tokens[0].equals("DECODE")) {
                try {
                    MeterEnvelope envelope = MeterEnvelope.decode(Base64.getDecoder().decode(tokens[1]));
                    try {
                        envelope.rows.clear();
                        throw new AssertionError("mutable wire rows");
                    } catch (UnsupportedOperationException expected) { /* immutable */ }
                    System.out.println("true");
                } catch (IllegalArgumentException e) { System.out.println("false"); }
                continue;
            }
            MeterClock clock = new MeterClock(SESSION);
            for (String token : tokens) {
                String[] step = token.split(":", -1);
                switch (step[0]) {
                    case "B": clock.begin(Long.parseLong(step[1])); break;
                    case "A": clock.accept(Base64.getDecoder().decode(step[2]), Long.parseLong(step[1])); break;
                    case "R": clock.recheck(Long.parseLong(step[1]), Boolean.parseBoolean(step[2])); break;
                    case "I": clock.invalidate(Long.parseLong(step[1])); break;
                    case "N": clock = new MeterClock(step[1]); break;
                    default: throw new IllegalArgumentException("bad fixture operation");
                }
            }
            try {
                clock.display().rows.clear();
                throw new AssertionError("mutable display rows");
            } catch (UnsupportedOperationException expected) { /* immutable */ }
            emit(clock.display());
        }
    }

    private MeterEnvelopeCli() { }
}
