package cuw.companion;

import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.regex.Pattern;

/** Unwired foreground meter client. All connections and monotonic times are supplied by the host. */
final class MeterTransport {
    static final String PATH = "/v1/meters";
    static final String REQUEST_ID = "X-Meter-Request-ID";
    private static final int MAX_HEADERS = 32;
    private static final int MAX_HEADER_BYTES = 8192;
    private static final Pattern BEARER = Pattern.compile("Bearer [0-9a-f]{32}\\.[0-9a-f]{64}");
    private static final Pattern FIELD_NAME = Pattern.compile("[!#$%&'*+.^_`|~0-9A-Za-z-]+");
    private static final Pattern FIELD_VALUE = Pattern.compile("[\\t -~]*");
    private static final Pattern LENGTH = Pattern.compile("[1-9][0-9]{0,3}");

    interface MonotonicClock {
        long milliseconds();
    }

    /**
     * Trusted adapter. The absolute deadline uses the injected monotonic clock and applies
     * through connect, verification, GET, body reads and close. Bound HTTP metadata while
     * receiving it, reject ambiguous framing, and do not log or persist any exchange data.
     */
    interface Transport {
        Connection connect(URI endpoint, long deadlineMs) throws IOException;
    }

    interface Connection extends AutoCloseable {
        /** True only for trusted TLS with hostname verification on this exact connection. */
        boolean verifiedFor(URI endpoint) throws IOException;
        /** Use this same connection, without redirect, cache, cookie, retry or fallback behavior. */
        Response get(Request request) throws IOException;
        @Override void close() throws IOException;
    }

    interface Response extends AutoCloseable {
        int status();
        List<Header> headers();
        InputStream body() throws IOException;
        /** Owns and closes the body stream. */
        @Override void close() throws IOException;
    }

    static final class Header {
        final String name;
        final String value;

        Header(String name, String value) {
            this.name = name;
            this.value = value;
        }
    }

    static final class Request {
        final URI endpoint;
        final long deadlineMs;
        final boolean followRedirects = false;
        final boolean useCaches = false;
        final Map<String, String> headers;

        private Request(URI endpoint, long deadlineMs, String requestId, String authorization) {
            this.endpoint = endpoint;
            this.deadlineMs = deadlineMs;
            Map<String, String> fields = new HashMap<>();
            fields.put(REQUEST_ID, requestId);
            fields.put("Authorization", authorization);
            fields.put("Accept", "application/json");
            fields.put("Accept-Encoding", "identity");
            fields.put("Cache-Control", "no-store");
            headers = Collections.unmodifiableMap(fields);
        }
    }

    private final URI endpoint;
    private final MeterClock meter;
    private final Transport transport;
    private final MonotonicClock clock;
    private boolean busy;
    private boolean cancelled;

    MeterTransport(URI origin, String session, Transport transport, MonotonicClock clock) {
        endpoint = endpointFor(origin);
        meter = new MeterClock(session);
        this.transport = transport;
        this.clock = clock;
    }

    private static URI endpointFor(URI origin) {
        if (origin == null || !"https".equalsIgnoreCase(origin.getScheme()) || origin.getHost() == null
                || origin.getRawUserInfo() != null || origin.getRawQuery() != null || origin.getRawFragment() != null
                || !(origin.getRawPath().isEmpty() || "/".equals(origin.getRawPath()))
                || origin.getPort() == 0 || origin.getPort() > 65535) {
            throw new IllegalArgumentException("invalid meter origin");
        }
        String authority = origin.getHost() + (origin.getPort() == -1 ? "" : ":" + origin.getPort());
        if (!authority.equals(origin.getRawAuthority())) {
            throw new IllegalArgumentException("invalid meter origin");
        }
        return origin.resolve(PATH);
    }

    MeterClock.Display poll(String authorization) {
        synchronized (this) {
            if (busy || authorization == null || authorization.length() != 104
                    || !BEARER.matcher(authorization).matches()) {
                return disconnect();
            }
            busy = true;
            cancelled = false;
        }
        try {
            Timing timing = new Timing(clock);
            byte[] bytes;
            try (Connection connection = transport.connect(endpoint, timing.deadline)) {
                if (connection == null || !connection.verifiedFor(endpoint)) { return disconnect(); }
                String requestId;
                synchronized (this) {
                    if (cancelled) { return meter.display(); }
                    requestId = meter.begin(timing.now());
                }
                if (requestId == null) { return disconnect(); }
                try (Response response = connection.get(new Request(endpoint, timing.deadline, requestId,
                        authorization))) {
                    bytes = receive(response, timing);
                }
            }
            synchronized (this) {
                if (cancelled) { return meter.display(); }
                return meter.accept(bytes, timing.now());
            }
        } catch (IOException | RuntimeException e) {
            return disconnect();
        } finally {
            synchronized (this) { busy = false; }
        }
    }

    /** Discard pending and displayed data even if the adapter has an exchange in progress. */
    synchronized MeterClock.Display disconnect() {
        cancelled = true;
        long now;
        try { now = clock.milliseconds(); }
        catch (RuntimeException e) { now = -1; }
        return meter.invalidate(now);
    }

    synchronized MeterClock.Display recheck() {
        try { return meter.recheck(clock.milliseconds(), true); }
        catch (RuntimeException e) { return disconnect(); }
    }

    private static byte[] receive(Response response, Timing timing) throws IOException {
        timing.now();
        if (response == null || response.status() != 200) { return null; }
        int length = bodyLength(response.headers());
        if (length < 1) { return null; }
        InputStream input = response.body();
        if (input == null) { return null; }
        byte[] bytes = new byte[length];
        int offset = 0;
        while (offset < length) {
            timing.now();
            int count = input.read(bytes, offset, length - offset);
            if (count <= 0 || count > length - offset) { return null; }
            offset += count;
        }
        timing.now();
        return input.read() == -1 ? bytes : null;
    }

    private static int bodyLength(List<Header> headers) {
        if (headers == null || headers.size() > MAX_HEADERS) { return -1; }
        Map<String, String> fields = new HashMap<>();
        int remaining = MAX_HEADER_BYTES;
        for (Header header : headers) {
            if (header == null || header.name == null || header.value == null
                    || header.name.length() > remaining - 4
                    || header.value.length() > remaining - 4 - header.name.length()
                    || !FIELD_NAME.matcher(header.name).matches() || !FIELD_VALUE.matcher(header.value).matches()) {
                return -1;
            }
            remaining -= header.name.length() + header.value.length() + 4;
            if (fields.put(header.name.toLowerCase(Locale.ROOT), header.value) != null) { return -1; }
        }
        String length = fields.get("content-length");
        if (fields.containsKey("location") || fields.containsKey("content-encoding")
                || fields.containsKey("transfer-encoding") || !"no-store".equals(fields.get("cache-control"))
                || !"application/json".equals(fields.get("content-type")) || length == null
                || !LENGTH.matcher(length).matches()) {
            return -1;
        }
        int size = Integer.parseInt(length);
        return size <= MeterEnvelope.MAX_BYTES ? size : -1;
    }

    private static final class Timing {
        final long deadline;
        private final MonotonicClock clock;
        private long last;

        Timing(MonotonicClock clock) throws IOException {
            this.clock = clock;
            last = clock.milliseconds();
            if (last < 0 || last > MeterEnvelope.MAX_INTEGER) { throw new IOException(); }
            deadline = last + MeterClock.MAX_RTT_MS;
        }

        long now() throws IOException {
            long now = clock.milliseconds();
            if (now < last || now > deadline || now > MeterEnvelope.MAX_INTEGER) { throw new IOException(); }
            last = now;
            return now;
        }
    }
}
