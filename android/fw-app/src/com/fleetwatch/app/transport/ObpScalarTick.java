package com.fleetwatch.app.transport;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.util.Arrays;
import static com.fleetwatch.app.transport.ObpFrame.*;

/** Bits 0..5 follow constructor order. Differences are computed in signed 64-bit arithmetic. */
public final class ObpScalarTick {
    public final int tokens, quotaRemaining, resetSeconds, pacePerMinute, queued, active;

    public ObpScalarTick(int tokens, int quotaRemaining, int resetSeconds,
                         int pacePerMinute, int queued, int active) {
        if (active < 0 || active > 65535) throw new IllegalArgumentException("InvalidTick");
        this.tokens = tokens;
        this.quotaRemaining = quotaRemaining;
        this.resetSeconds = resetSeconds;
        this.pacePerMinute = pacePerMinute;
        this.queued = queued;
        this.active = active;
    }

    private int[] values() {
        return new int[]{tokens, quotaRemaining, resetSeconds, pacePerMinute, queued, active};
    }

    /** A zero-length result suppresses transmission entirely. */
    public static byte[] encodeDelta(ObpScalarTick prev, ObpScalarTick next) {
        int[] a = prev.values(), b = next.values();
        if (Arrays.equals(a, b)) return new byte[0];
        ByteArrayOutputStream body = new ByteArrayOutputStream(29);
        body.write(0);
        int mask = 0;
        for (int bit = 0; bit < a.length; bit++) {
            long delta = (long) b[bit] - a[bit];
            if (delta != 0) {
                mask |= 1 << bit;
                putVarint(body, (delta << 1) ^ (delta >> 63));
            }
        }
        byte[] payload = body.toByteArray();
        payload[0] = (byte) mask;
        return ObpFrame.encode(SCALAR_TICK, CODEC_SCALAR_BITMASK, TELEMETRY, payload);
    }

    public static ObpScalarTick decodeDelta(ObpScalarTick prev, byte[] wire) {
        ObpFrame frame = ObpFrame.decode(wire);
        ByteBuffer in = ByteBuffer.wrap(frame.payload);
        if (frame.kind != SCALAR_TICK || frame.domain != TELEMETRY || !in.hasRemaining()) {
            throw new IllegalArgumentException("InvalidTick");
        }
        int mask = in.get() & 255;
        if (mask == 0 || mask > 63) throw new IllegalArgumentException("InvalidTick");
        int[] values = prev.values();
        for (int bit = 0; bit < values.length; bit++) {
            if ((mask & (1 << bit)) == 0) continue;
            long n = varint(in);
            if (n <= 0 || n > 2L * 0xffffffffL) throw new IllegalArgumentException("InvalidTick");
            long value = values[bit] + ((n >>> 1) ^ -(n & 1));
            if ((int) value != value) throw new IllegalArgumentException("InvalidTick");
            values[bit] = (int) value;
        }
        if (in.hasRemaining()) throw new IllegalArgumentException("InvalidTick");
        return new ObpScalarTick(values[0], values[1], values[2], values[3], values[4], values[5]);
    }
}
