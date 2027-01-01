package com.fleetwatch.app.nativeui;

import android.content.Context;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;

import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.ProviderException;
import java.util.Arrays;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** One active session in the native process. Run on the session worker, outside first paint. */
public final class NativeSessionStore {
    private static final String PROVIDER = "AndroidKeyStore";
    private static final String ALIAS = "orbis.native.session.v1";
    private static final String TRANSFORM = "AES/GCM/NoPadding";
    private static final int IV_BYTES = 12;
    private static final int TAG_BITS = 128;
    private static final int MAX_TOKEN_BYTES = 8192;
    private static final int OVERHEAD = IV_BYTES + Long.BYTES + TAG_BITS / 8;
    private static final Object LOCK = new Object();
    private final Path file;

    /** An opened record. The token is null once the session has expired. */
    static final class Session {
        final byte[] token;
        final long expiresAtMs;

        Session(byte[] token, long expiresAtMs) {
            this.token = token;
            this.expiresAtMs = expiresAtMs;
        }
    }

    public NativeSessionStore(Context context) {
        file = context.getNoBackupFilesDir().toPath().resolve("native_session.bin");
    }

    private static KeyStore store() throws GeneralSecurityException, IOException {
        KeyStore store = KeyStore.getInstance(PROVIDER);
        store.load(null);
        return store;
    }

    private static SecretKey key(boolean create) throws GeneralSecurityException, IOException {
        SecretKey existing = (SecretKey) store().getKey(ALIAS, null);
        if (existing != null || !create) return existing;
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER);
        generator.init(new KeyGenParameterSpec.Builder(ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true).build());
        return generator.generateKey();
    }

    public void save(String scope, byte[] token, long expiresAtMs)
            throws GeneralSecurityException, IOException {
        StateBootSnapshot.requireScope(scope);
        if (token == null || token.length == 0 || token.length > MAX_TOKEN_BYTES
                || expiresAtMs <= System.currentTimeMillis()) {
            throw new IllegalArgumentException("Invalid session");
        }
        synchronized (LOCK) {
            StateBootSnapshot.replace(file, seal(key(true), scope, token, expiresAtMs));
        }
    }

    static byte[] seal(SecretKey key, String scope, byte[] token, long expiresAtMs)
            throws GeneralSecurityException {
        Cipher cipher = Cipher.getInstance(TRANSFORM);
        cipher.init(Cipher.ENCRYPT_MODE, key);
        cipher.updateAAD(scope.getBytes(StandardCharsets.US_ASCII));
        byte[] iv = cipher.getIV();
        if (iv.length != IV_BYTES) throw new GeneralSecurityException("Unexpected IV size");
        byte[] plain = ByteBuffer.allocate(Long.BYTES + token.length)
                .putLong(expiresAtMs).put(token).array();
        try {
            return ByteBuffer.allocate(OVERHEAD + token.length)
                    .put(iv).put(cipher.doFinal(plain)).array();
        } finally {
            Arrays.fill(plain, (byte) 0);
        }
    }

    static Session open(SecretKey key, String scope, byte[] record) throws GeneralSecurityException {
        if (record.length <= OVERHEAD || record.length > OVERHEAD + MAX_TOKEN_BYTES) return null;
        Cipher cipher = Cipher.getInstance(TRANSFORM);
        cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(TAG_BITS, record, 0, IV_BYTES));
        cipher.updateAAD(scope.getBytes(StandardCharsets.US_ASCII));
        byte[] plain = cipher.doFinal(record, IV_BYTES, record.length - IV_BYTES);
        try {
            long expiresAtMs = ByteBuffer.wrap(plain).getLong();
            return new Session(expiresAtMs <= System.currentTimeMillis() ? null
                    : Arrays.copyOfRange(plain, Long.BYTES, plain.length), expiresAtMs);
        } finally {
            Arrays.fill(plain, (byte) 0);
        }
    }

    /** Null means no readable session. The caller owns and must clear the returned token. */
    Session load(String scope) {
        StateBootSnapshot.requireScope(scope);
        synchronized (LOCK) {
            try {
                byte[] record = StateBootSnapshot.readBounded(file, OVERHEAD + MAX_TOKEN_BYTES);
                SecretKey key = key(false);
                return key == null ? null : open(key, scope, record);
            } catch (GeneralSecurityException | IOException | ProviderException unavailable) {
                return null;
            }
        }
    }

    /** Moves the expiry of the session that holds this token. A replaced session is left alone. */
    void extend(String scope, byte[] token, long expiresAtMs) throws GeneralSecurityException, IOException {
        synchronized (LOCK) {
            Session current = load(scope);
            if (current == null || current.token == null) return;
            try {
                if (MessageDigest.isEqual(current.token, token)) save(scope, token, expiresAtMs);
            } finally {
                Arrays.fill(current.token, (byte) 0);
            }
        }
    }

    public void clear() throws GeneralSecurityException, IOException {
        synchronized (LOCK) {
            try {
                store().deleteEntry(ALIAS);
            } finally {
                Files.deleteIfExists(file);
            }
        }
    }
}
