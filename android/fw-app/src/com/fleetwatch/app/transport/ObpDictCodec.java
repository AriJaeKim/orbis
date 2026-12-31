package com.fleetwatch.app.transport;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.Arrays;
import java.util.zip.DataFormatException;
import java.util.zip.Deflater;
import java.util.zip.Inflater;
import static com.fleetwatch.app.transport.ObpFrame.MAX_OBP_FRAME_BYTES;

/** Internal to ObpFrame, which checks the domain before entering either code path. */
final class ObpDictCodec {
    private static final byte[] OBP_DICT_V1 = dictionary();
    private static final byte[] GENERATION = generation();

    private ObpDictCodec() {}

    // Grow only when necessary. The extra byte detects output beyond the limit.
    private static byte[] ensureSpace(byte[] out, int size) {
        if (size > MAX_OBP_FRAME_BYTES) throw new IllegalArgumentException("FrameTooLarge");
        if (size < out.length) return out;
        return Arrays.copyOf(out, Math.min(2 * size, MAX_OBP_FRAME_BYTES + 1));
    }

    private static byte[] dictionary() {
        String vocabulary = "{\"epoch\":,\"cursor\":,\"domain\":\"\",\"kind\":\"\",\"entity_id\":\"\",\"revision\":,"
                + "\"updated_at_ms\":,\"status\":\"\",\"provider\":\"\",\"model\":\"\","
                + "\"thread_id\":\"\",\"tokens\":,\"quota_remaining\":,\"reset_at\":,"
                + "\"pacing\":,\"usage_percent\":,\"active\":,\"queued\":,\"delta\":{},\"removed\":[],\"entities\":[]}";
        byte[] seed = vocabulary.getBytes(StandardCharsets.US_ASCII);
        byte[] result = new byte[16 * 1024];
        for (int i = 0; i < result.length; i++) result[i] = seed[i % seed.length];
        return result;
    }

    private static byte[] generation() {
        try {
            return MessageDigest.getInstance("SHA-256").digest(OBP_DICT_V1);
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException(e);
        }
    }

    static byte[] deflate(byte[] input) {
        Deflater stream = new Deflater(6, true);
        try {
            stream.setDictionary(OBP_DICT_V1);
            stream.setInput(input);
            stream.finish();
            byte[] out = Arrays.copyOf(GENERATION, 4096);
            int size = GENERATION.length;
            while (!stream.finished()) {
                int count = stream.deflate(out, size, out.length - size);
                size += count;
                out = ensureSpace(out, size);
                if (count == 0 && !stream.finished()) throw new IllegalArgumentException("InvalidDeflate");
            }
            return Arrays.copyOf(out, size);
        } finally {
            stream.end();
        }
    }

    static byte[] inflate(byte[] body) {
        int start = GENERATION.length;
        if (body.length < start || !Arrays.equals(GENERATION, Arrays.copyOf(body, start))) {
            throw new IllegalArgumentException("DictionaryMismatch");
        }
        Inflater stream = new Inflater(true);
        try {
            stream.setDictionary(OBP_DICT_V1);
            stream.setInput(body, start, body.length - start);
            byte[] out = new byte[4096];
            int size = 0;
            while (!stream.finished()) {
                int count = stream.inflate(out, size, out.length - size);
                size += count;
                out = ensureSpace(out, size);
                if (count == 0 && !stream.finished()) throw new IllegalArgumentException("InvalidDeflate");
            }
            if (stream.getRemaining() != 0) throw new IllegalArgumentException("InvalidDeflate");
            return Arrays.copyOf(out, size);
        } catch (DataFormatException e) {
            throw new IllegalArgumentException("InvalidDeflate", e);
        } finally {
            stream.end();
        }
    }
}
