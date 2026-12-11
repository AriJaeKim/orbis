package cuw.companion;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.function.IntFunction;

/** Synthetic offline transport scenarios. */
public final class MeterTransportCli {
    private static final URI ORIGIN = URI.create("https://meter.example.test:443");
    private static final String SESSION = "0123456789abcdef0123456789abcdef";
    private static final String TOKEN = "Bearer " + "a".repeat(32) + "." + "b".repeat(64);

    private static void check(boolean condition, String message) {
        if (!condition) { throw new AssertionError(message); }
    }

    private static void known(MeterClock.Display display) {
        check(!display.invalidated && Double.valueOf(0).equals(display.rows.get(0).usagePercent),
                "expected valid zero-usage row");
    }

    private static void unknown(MeterClock.Display display) {
        check(display.invalidated, "expected invalidated display");
        for (MeterEnvelope.Row row : display.rows) {
            check(row.usagePercent == null, "invalidated display retained usage");
        }
    }

    private static byte[] payload(String requestId, long revision) {
        String json = "{\"version\":1,\"request_id\":\"" + requestId + "\",\"source_revision\":" + revision
                + ",\"snapshot_remaining_s\":60,\"rows\":["
                + row("anthropic", "five_hour", 0) + "," + row("anthropic", "weekly", 12) + ","
                + row("openai", "five_hour", 34) + "," + row("openai", "weekly", 56) + "]}";
        return json.getBytes(StandardCharsets.US_ASCII);
    }

    private static String row(String provider, String window, int usage) {
        return "{\"provider\":\"" + provider + "\",\"window\":\"" + window + "\",\"usage_percent\":"
                + usage + ",\"current_remaining_s\":60}";
    }

    private static List<MeterTransport.Header> headers(int length) {
        return new ArrayList<>(Arrays.asList(new MeterTransport.Header("Content-Type", "application/json"),
                new MeterTransport.Header("Content-Length", String.valueOf(length)),
                new MeterTransport.Header("Cache-Control", "no-store")));
    }

    private static final class Fake implements MeterTransport.Transport, MeterTransport.Connection {
        final MeterTransport client;
        long time = 1000;
        long deadline;
        long revision = 1;
        boolean verified = true;
        boolean brokenClock;
        int status = 200;
        int connects, requests, connectionCloses, responseCloses, bodyOpens, bytesRead;
        int fragment = Integer.MAX_VALUE;
        String failAt = "";
        String hookAt = "";
        Runnable hook;
        String lastRequest;
        byte[] override;
        IntFunction<List<MeterTransport.Header>> responseHeaders = MeterTransportCli::headers;

        Fake() { this(SESSION); }

        Fake(String session) {
            client = new MeterTransport(ORIGIN, session, this, () -> {
                if (brokenClock) { throw new IllegalStateException("private clock error"); }
                return time;
            });
        }

        private void step(String phase) throws IOException {
            if (phase.equals(hookAt)) {
                hookAt = "";
                hook.run();
            }
            if (phase.equals(failAt)) { throw new IOException("private adapter error"); }
        }

        @Override public MeterTransport.Connection connect(URI endpoint, long deadlineMs) throws IOException {
            check(endpoint.equals(ORIGIN.resolve("/v1/meters")), "wrong endpoint");
            check(deadlineMs == time + 5000, "wrong deadline");
            deadline = deadlineMs;
            connects++;
            step("connect");
            return this;
        }

        @Override public boolean verifiedFor(URI endpoint) throws IOException {
            check(endpoint.equals(ORIGIN.resolve("/v1/meters")), "wrong verified endpoint");
            step("verify");
            return verified;
        }

        @Override public MeterTransport.Response get(MeterTransport.Request request) throws IOException {
            check(verified, "credentials reached an unverified connection");
            check(request.endpoint.equals(ORIGIN.resolve("/v1/meters")), "GET changed endpoint");
            check(request.deadlineMs == deadline, "GET reset deadline");
            check(!request.followRedirects && !request.useCaches, "redirect or cache enabled");
            check(request.headers.size() == 5, "unexpected request headers");
            check(TOKEN.equals(request.headers.get("Authorization")), "missing bearer credential");
            check("application/json".equals(request.headers.get("Accept")), "missing JSON accept");
            check("identity".equals(request.headers.get("Accept-Encoding")), "compressed body allowed");
            check("no-store".equals(request.headers.get("Cache-Control")), "missing cache directive");
            lastRequest = request.headers.get("X-Meter-Request-ID");
            check(lastRequest.matches("[0-9a-f]{48}"), "invalid request correlation");
            requests++;
            step("get");
            byte[] raw = override == null ? payload(lastRequest, revision) : override;
            return new MeterTransport.Response() {
                @Override public int status() { return status; }
                @Override public List<MeterTransport.Header> headers() { return responseHeaders.apply(raw.length); }
                @Override public InputStream body() throws IOException {
                    bodyOpens++;
                    step("body");
                    ByteArrayInputStream data = new ByteArrayInputStream(raw);
                    return new InputStream() {
                        @Override public int read(byte[] bytes, int offset, int length) throws IOException {
                            step("read");
                            int count = data.read(bytes, offset, Math.min(length, fragment));
                            if (count > 0) { bytesRead += count; }
                            return count;
                        }
                        @Override public int read() throws IOException {
                            step("read");
                            int value = data.read();
                            if (value != -1) { bytesRead++; }
                            return value;
                        }
                    };
                }
                @Override public void close() throws IOException {
                    responseCloses++;
                    step("response-close");
                }
            };
        }

        @Override public void close() throws IOException {
            connectionCloses++;
            step("connection-close");
        }

        MeterClock.Display poll() { return client.poll(TOKEN); }
    }

    private static void valid() {
        Fake fake = new Fake();
        fake.fragment = 5;
        known(fake.poll());
        check(fake.lastRequest.equals(SESSION + "0000000000000001"), "initial request ID");
        fake.time = 21000;
        known(fake.poll());
        check(fake.lastRequest.equals(SESSION + "0000000000000002"), "request ID did not advance");
        fake.time = 60999;
        known(fake.client.recheck());
        fake.time = 61000;
        unknown(fake.client.recheck());
        check(fake.connectionCloses == 2 && fake.responseCloses == 2, "exchange not closed");
    }

    private static void tls() {
        for (String origin : Arrays.asList("http://meter.example.test", "https://user@meter.example.test",
                "https://meter.example.test/other", "https://meter.example.test?x", "https://meter.example.test#x",
                "https://meter.example.test:0", "https://meter.example.test:65536", "https:opaque")) {
            try {
                new MeterTransport(URI.create(origin), SESSION, null, null);
                throw new AssertionError("invalid origin accepted");
            } catch (IllegalArgumentException expected) { /* rejected */ }
        }
        Fake fake = new Fake();
        for (String malformed : Arrays.asList(null, "Bearer x", TOKEN + "\r\n",
                TOKEN.toUpperCase(java.util.Locale.ROOT))) {
            unknown(fake.client.poll(malformed));
        }
        check(fake.connects == 0, "malformed authorization attempted a connection");
        fake.verified = false;
        unknown(fake.poll());
        check(fake.requests == 0 && fake.connectionCloses == 1, "unverified connection sent or leaked");
        for (String phase : Arrays.asList("connect", "verify")) {
            fake.verified = true;
            fake.failAt = phase;
            unknown(fake.poll());
            check(fake.requests == 0, "TLS failure sent a request");
        }
        MeterTransport missing = new MeterTransport(ORIGIN, SESSION, (endpoint, deadline) -> null, () -> 1);
        unknown(missing.poll(TOKEN));
    }

    private static void denial() {
        Fake fake = new Fake();
        known(fake.poll());
        for (int status : new int[] {301, 302, 307, 308, 401, 403, 429, 500}) {
            fake.status = status;
            int before = fake.requests;
            unknown(fake.poll());
            check(fake.bodyOpens == 1, "read a denied or redirect body");
            check(fake.requests == before + 1, "denial retried");
        }
        fake.status = 200;
        unknown(fake.poll());
        fake.revision++;
        known(fake.poll());
    }

    private static void headersAndBody() {
        for (MeterTransport.Header bad : Arrays.asList(
                new MeterTransport.Header("cOnTeNt-LeNgTh", "5"), new MeterTransport.Header("Location", "elsewhere"),
                new MeterTransport.Header("Content-Encoding", "gzip"),
                new MeterTransport.Header("Transfer-Encoding", "chunked"),
                new MeterTransport.Header("X-Pad", "x".repeat(8192)),
                new MeterTransport.Header("X-Unsafe", "bad\r\n"))) {
            Fake fake = new Fake();
            fake.responseHeaders = size -> {
                List<MeterTransport.Header> fields = headers(size);
                fields.add(bad);
                return fields;
            };
            unknown(fake.poll());
            check(fake.bodyOpens == 0, "read body after invalid headers");
        }
        for (String length : Arrays.asList("0", "4097", "-1", "99999999999", "0005", " 5")) {
            Fake fake = new Fake();
            fake.responseHeaders = size -> {
                List<MeterTransport.Header> fields = headers(size);
                fields.set(1, new MeterTransport.Header("Content-Length", length));
                return fields;
            };
            unknown(fake.poll());
            check(fake.bodyOpens == 0, "read body with invalid declared length");
        }
        Fake cacheable = new Fake();
        cacheable.responseHeaders = size -> headers(size).subList(0, 2);
        unknown(cacheable.poll());
        check(cacheable.bodyOpens == 0, "read cacheable response");
        Fake many = new Fake();
        many.responseHeaders = size -> {
            List<MeterTransport.Header> fields = headers(size);
            for (int i = 0; i < 30; i++) { fields.add(new MeterTransport.Header("X-Test-" + i, "x")); }
            return fields;
        };
        unknown(many.poll());
        check(many.bodyOpens == 0, "read body with too many response headers");
        Fake shortBody = new Fake();
        shortBody.responseHeaders = size -> headers(size + 1);
        unknown(shortBody.poll());
        Fake longBody = new Fake();
        longBody.override = new byte[10000];
        longBody.responseHeaders = size -> headers(4096);
        unknown(longBody.poll());
        check(longBody.bytesRead == 4097, "response read exceeded body and overflow probe");
        Fake limit = new Fake();
        byte[] valid = payload(SESSION + "0000000000000001", 1);
        limit.override = Arrays.copyOf(valid, 4096);
        Arrays.fill(limit.override, valid.length, limit.override.length, (byte) ' ');
        known(limit.poll());
        check(limit.bytesRead == 4096, "exact-limit response not read");
    }

    private static void failureAndTiming() {
        for (String phase : Arrays.asList("get", "body", "read", "response-close", "connection-close")) {
            Fake fake = new Fake();
            known(fake.poll());
            fake.failAt = phase;
            fake.revision++;
            unknown(fake.poll());
            fake.failAt = "";
            fake.revision--;
            unknown(fake.poll());
            fake.revision++;
            known(fake.poll());
        }
        for (String phase : Arrays.asList("connect", "verify", "get", "body", "read", "response-close",
                "connection-close")) {
            Fake fake = new Fake();
            fake.hookAt = phase;
            fake.hook = () -> fake.time = fake.deadline + 1;
            unknown(fake.poll());
            if ("connect".equals(phase) || "verify".equals(phase)) {
                check(fake.requests == 0, "expired TLS setup sent credentials");
            }
        }
        Fake boundary = new Fake();
        boundary.hookAt = "read";
        boundary.hook = () -> boundary.time = boundary.deadline;
        known(boundary.poll());
        Fake rollback = new Fake();
        rollback.hookAt = "get";
        rollback.hook = () -> rollback.time--;
        unknown(rollback.poll());
        Fake broken = new Fake();
        known(broken.poll());
        broken.brokenClock = true;
        unknown(broken.poll());
        unknown(broken.client.recheck());
    }

    private static void disconnectAndReplay() {
        for (boolean overlappingPoll : new boolean[] {false, true}) {
            Fake fake = new Fake();
            known(fake.poll());
            fake.hookAt = "read";
            fake.hook = () -> unknown(overlappingPoll ? fake.poll() : fake.client.disconnect());
            unknown(fake.poll());
            check(fake.requests == 2, "overlapping poll sent a second GET");
            unknown(fake.poll());
            fake.revision++;
            known(fake.poll());
        }
        Fake replay = new Fake();
        known(replay.poll());
        byte[] first = payload(replay.lastRequest, 1);
        replay.override = first;
        unknown(replay.poll());
        replay.override = null;
        unknown(replay.poll());
        replay.revision++;
        known(replay.poll());
        replay.revision--;
        unknown(replay.poll());
        Fake restarted = new Fake("fedcba9876543210fedcba9876543210");
        restarted.override = first;
        unknown(restarted.poll());
        restarted.override = new byte[] {'{'};
        unknown(restarted.poll());
        restarted.override = null;
        known(restarted.poll());
    }

    public static void main(String[] args) {
        switch (args[0]) {
            case "valid": valid(); break;
            case "tls": tls(); break;
            case "denial": denial(); break;
            case "headers": headersAndBody(); break;
            case "failure": failureAndTiming(); break;
            case "replay": disconnectAndReplay(); break;
            default: throw new AssertionError("unknown fixture");
        }
        System.out.println("OK");
    }

    private MeterTransportCli() { }
}
