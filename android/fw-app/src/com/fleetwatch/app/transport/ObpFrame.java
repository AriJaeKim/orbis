package com.fleetwatch.app.transport;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.util.Arrays;

/** One OBP/1 frame, with the dictionary ID and compression removed on decode. */
public final class ObpFrame {
    public static final int MAX_OBP_FRAME_BYTES = 262_144;
    public static final int VERSION = 1;
    public static final int HELLO = 0, PING = 1, SCALAR_TICK = 2, ENTITY_DELTA = 3,
            SNAPSHOT = 4, COMMAND = 5, RECEIPT = 6, ERROR = 7;
    public static final int CODEC_RAW = 0, CODEC_SCALAR_BITMASK = 1, CODEC_DEFLATE_DICT = 2;
    public static final int CONTROL = 0, TELEMETRY = 1, ENTITIES = 2, PACING = 3,
            QUOTA = 4, APPROVALS = 5, SECRETS = 6, ESTOP = 7;

    public final int kind, codec, domain;
    public final byte[] payload;

    private ObpFrame(int kind, int codec, int domain, byte[] payload) {
        this.kind = kind;
        this.codec = codec;
        this.domain = domain;
        this.payload = payload;
    }

    static void putVarint(ByteArrayOutputStream out, long value) {
        while ((value & ~127L) != 0) {
            out.write((int) value | 128);
            value >>>= 7;
        }
        out.write((int) value);
    }

    // Unsigned u64 bit pattern. Lengths and field deltas must also fit their specific range.
    static long varint(ByteBuffer in) {
        long n = 0;
        for (int shift = 0; shift < 64 && in.hasRemaining(); shift += 7) {
            int b = in.get() & 255;
            if ((shift == 63 && b > 1) || (shift > 0 && b == 0)) {
                throw new IllegalArgumentException("InvalidVarint");
            }
            n |= (long) (b & 127) << shift;
            if (b < 128) return n;
        }
        throw new IllegalArgumentException("InvalidVarint");
    }

    private static void validate(int kind, int codec, int domain) {
        if ((domain == APPROVALS || domain == SECRETS || domain == ESTOP) && codec != CODEC_RAW) {
            throw new IllegalArgumentException("CompressionForbiddenForSensitiveDomain");
        }
        if (kind < 0 || kind > ERROR || domain < 0 || domain > ESTOP || codec < 0
                || codec > CODEC_DEFLATE_DICT
                || (kind == SCALAR_TICK) != (codec == CODEC_SCALAR_BITMASK)
                || ((kind == HELLO || kind == PING) && (domain != CONTROL || codec != CODEC_RAW))) {
            throw new IllegalArgumentException("InvalidHeader");
        }
    }

    private static void checkLength(int kind, long size) {
        if (size < 0 || size > MAX_OBP_FRAME_BYTES) {
            throw new IllegalArgumentException("FrameTooLarge");
        }
        if (kind == PING && size > 2) throw new IllegalArgumentException("InvalidLength");
    }

    public static byte[] encode(int kind, int codec, int domain, byte[] payload) {
        validate(kind, codec, domain);
        checkLength(kind, payload.length);
        byte[] body = codec == CODEC_DEFLATE_DICT ? ObpDictCodec.deflate(payload) : payload;
        checkLength(kind, body.length);
        ByteArrayOutputStream out = new ByteArrayOutputStream(body.length + 4);
        out.write(kind << 5 | codec << 3 | domain);
        putVarint(out, body.length);
        out.write(body, 0, body.length);
        return out.toByteArray();
    }

    public static ObpFrame decode(byte[] wire) {
        if (wire.length == 0) throw new IllegalArgumentException("InvalidHeader");
        ByteBuffer in = ByteBuffer.wrap(wire);
        int header = in.get() & 255;
        int kind = header >>> 5, codec = (header >>> 3) & 3, domain = header & 7;
        validate(kind, codec, domain);
        long size = varint(in);
        checkLength(kind, size);
        if (in.remaining() != size) throw new IllegalArgumentException("InvalidLength");
        byte[] body = Arrays.copyOfRange(wire, in.position(), wire.length);
        if (codec == CODEC_DEFLATE_DICT) body = ObpDictCodec.inflate(body);
        return new ObpFrame(kind, codec, domain, body);
    }

    /** Hashes are opaque 32-byte digests. Longs carry unsigned bit patterns. */
    public static final class Hello {
        public final int version;
        public final long epoch, cursor, capabilitiesMask;
        public final byte[] schemaHash, bundleHash;

        public Hello(int version, long epoch, long cursor, byte[] schemaHash,
                     byte[] bundleHash, long capabilitiesMask) {
            if (version != VERSION || schemaHash.length != 32 || bundleHash.length != 32) {
                throw new IllegalArgumentException("InvalidHello");
            }
            this.version = version;
            this.epoch = epoch;
            this.cursor = cursor;
            this.schemaHash = schemaHash.clone();
            this.bundleHash = bundleHash.clone();
            this.capabilitiesMask = capabilitiesMask;
        }

        public byte[] encode() {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            out.write(version);
            putVarint(out, epoch);
            putVarint(out, cursor);
            out.write(schemaHash, 0, 32);
            out.write(bundleHash, 0, 32);
            putVarint(out, capabilitiesMask);
            return ObpFrame.encode(HELLO, CODEC_RAW, CONTROL, out.toByteArray());
        }

        public static Hello decode(byte[] wire) {
            ObpFrame frame = ObpFrame.decode(wire);
            ByteBuffer in = ByteBuffer.wrap(frame.payload);
            if (frame.kind != HELLO || !in.hasRemaining() || in.get() != VERSION) {
                throw new IllegalArgumentException("InvalidHello");
            }
            long epoch = varint(in), cursor = varint(in);
            if (in.remaining() < 65) throw new IllegalArgumentException("InvalidHello");
            byte[] schema = new byte[32], bundle = new byte[32];
            in.get(schema).get(bundle);
            long mask = varint(in);
            if (in.hasRemaining()) throw new IllegalArgumentException("InvalidHello");
            return new Hello(VERSION, epoch, cursor, schema, bundle, mask);
        }
    }
}
