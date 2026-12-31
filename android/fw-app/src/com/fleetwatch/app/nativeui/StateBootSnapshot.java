package com.fleetwatch.app.nativeui;

import java.io.DataInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.Arrays;

/** Display-only data. Scope is an opaque, non-secret origin + account identifier. */
public final class StateBootSnapshot {
    public enum Surface { NOW, CHAT, WORK, SYSTEM }

    private static final String FILE = "state_boot.bin";
    private static final int MAGIC = 0x4f524253; // ORBS
    private static final int VERSION = 1;
    private static final int HASH_BYTES = 32;
    private static final int HEADER_BYTES = 4 * Integer.BYTES + Long.BYTES;
    static final int MAX_BYTES = 16_384;
    public static final int UNKNOWN = -1;

    public final String scope;
    public final long observedAtMs;
    public final int pendingApprovals;
    public final String summary;
    public final boolean stale = true;

    public StateBootSnapshot(String scope, long observedAtMs, int pendingApprovals, String summary) {
        this.scope = requireScope(scope);
        if (observedAtMs <= 0 || pendingApprovals < UNKNOWN || summary == null
                || summary.length() > MAX_BYTES || !StandardCharsets.UTF_8.newEncoder().canEncode(summary)
                || HEADER_BYTES + scope.length() + summary.getBytes(StandardCharsets.UTF_8).length
                        + HASH_BYTES > MAX_BYTES) {
            throw new IllegalArgumentException("Invalid display snapshot");
        }
        this.observedAtMs = observedAtMs;
        this.pendingApprovals = pendingApprovals;
        this.summary = summary;
    }

    static String requireScope(String scope) {
        if (scope == null || !scope.matches("[A-Za-z0-9_-]{1,128}")) {
            throw new IllegalArgumentException("Expected opaque scope");
        }
        return scope;
    }

    private static byte[] digest(byte[] bytes, int length) {
        try {
            MessageDigest sha = MessageDigest.getInstance("SHA-256");
            sha.update(bytes, 0, length);
            return sha.digest();
        } catch (NoSuchAlgorithmException impossible) {
            throw new AssertionError(impossible);
        }
    }

    /** Publish the Now projection in the app's private no-backup directory. */
    public void write(Path directory) throws IOException {
        byte[] text = summary.getBytes(StandardCharsets.UTF_8);
        ByteBuffer data = ByteBuffer.allocate(HEADER_BYTES + scope.length() + text.length + HASH_BYTES);
        data.putInt(MAGIC).putInt(VERSION).putLong(observedAtMs).putInt(pendingApprovals)
                .putInt(scope.length()).put(scope.getBytes(StandardCharsets.US_ASCII)).put(text);
        data.put(digest(data.array(), data.position()));
        replace(directory.resolve(FILE), data.array());
    }

    public static StateBootSnapshot read(Path directory, String expectedScope) {
        requireScope(expectedScope);
        try {
            byte[] bytes = readBounded(directory.resolve(FILE), MAX_BYTES);
            int end = bytes.length - HASH_BYTES;
            if (end < HEADER_BYTES || !MessageDigest.isEqual(digest(bytes, end),
                    Arrays.copyOfRange(bytes, end, bytes.length))) return null;
            ByteBuffer data = ByteBuffer.wrap(bytes, 0, end);
            if (data.getInt() != MAGIC || data.getInt() != VERSION) return null;
            long time = data.getLong();
            int count = data.getInt();
            int length = data.getInt();
            if (length != expectedScope.length() || length > data.remaining()) return null;
            byte[] scope = new byte[length];
            data.get(scope);
            if (!Arrays.equals(scope, expectedScope.getBytes(StandardCharsets.US_ASCII))) return null;
            String text = StandardCharsets.UTF_8.newDecoder().decode(data).toString();
            return new StateBootSnapshot(expectedScope, time, count, text);
        } catch (IOException | IllegalArgumentException unavailable) {
            return null;
        }
    }

    static byte[] readBounded(Path file, int limit) throws IOException {
        long size = Files.size(file);
        if (size > limit) throw new IOException("Oversize record");
        byte[] data = new byte[(int) size];
        try (DataInputStream in = new DataInputStream(Files.newInputStream(file))) {
            in.readFully(data);
            if (in.read() != -1) throw new IOException("Record changed");
        }
        return data;
    }

    static void replace(Path target, byte[] bytes) throws IOException {
        Path temp = Files.createTempFile(target.getParent(), "native-", ".tmp");
        try {
            try (OutputStream out = Files.newOutputStream(temp)) {
                out.write(bytes);
            }
            Files.move(temp, target, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
        } finally {
            Files.deleteIfExists(temp);
        }
    }

    public static void clear(Path directory) throws IOException {
        Files.deleteIfExists(directory.resolve(FILE));
    }
}
