package com.fleetwatch.app.nativeui;

import android.content.Context;
import android.database.Cursor;
import android.database.sqlite.SQLiteDatabase;
import android.database.sqlite.SQLiteOpenHelper;
import android.os.Looper;

import com.fleetwatch.app.nativeui.StateBootSnapshot.Surface;

import java.io.Closeable;
import java.util.EnumMap;

/** Local projections only. No credentials, approval bodies, mutation queue or grants. */
public final class OrbisCacheDb implements Closeable {
    private static final int MAX_ROWS = 64;
    private static final String CREATE =
            "CREATE TABLE projections (scope TEXT NOT NULL, surface TEXT NOT NULL,"
            + " observed_ms INTEGER NOT NULL, pending INTEGER NOT NULL, summary TEXT NOT NULL,"
            + " stale INTEGER NOT NULL DEFAULT 1 CHECK(stale=1), PRIMARY KEY(scope,surface))";
    private static final String SAVE =
            "INSERT OR REPLACE INTO projections(scope,surface,observed_ms,pending,summary)"
            + " SELECT ?,?,?,?,? WHERE NOT EXISTS (SELECT 1 FROM projections"
            + " WHERE scope=? AND surface=? AND observed_ms>?)";
    private static final String TRIM =
            "DELETE FROM projections WHERE rowid IN (SELECT rowid FROM projections"
            + " ORDER BY observed_ms DESC,rowid DESC LIMIT -1 OFFSET ?)";
    private static final String READ =
            "SELECT surface,observed_ms,pending,summary FROM projections WHERE scope=? AND stale=1";
    private final Helper helper;

    private static final class Helper extends SQLiteOpenHelper {
        Helper(Context context) {
            super(context.getApplicationContext(), "orbis_cache.db", null, 1);
            setWriteAheadLoggingEnabled(true);
        }

        @Override public void onConfigure(SQLiteDatabase db) {
            db.execSQL("PRAGMA synchronous=NORMAL");
        }

        @Override public void onCreate(SQLiteDatabase db) {
            db.execSQL(CREATE);
        }

        @Override public void onUpgrade(SQLiteDatabase db, int oldVersion, int newVersion) {
            db.execSQL("DROP TABLE IF EXISTS projections");
            onCreate(db);
        }
    }

    public OrbisCacheDb(Context context) {
        helper = new Helper(context);
    }

    private static void requireWorker() {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            throw new IllegalStateException("Cache access on UI thread");
        }
    }

    /** Atomically replace changed surfaces for one origin and principal. */
    public void save(String scope, EnumMap<Surface, StateBootSnapshot> changes) {
        requireWorker();
        StateBootSnapshot.requireScope(scope);
        SQLiteDatabase db = helper.getWritableDatabase();
        db.beginTransactionNonExclusive();
        try {
            for (Surface surface : changes.keySet()) {
                StateBootSnapshot value = changes.get(surface);
                if (!scope.equals(value.scope)) throw new IllegalArgumentException("Mixed scopes");
                db.execSQL(SAVE, new Object[] {scope, surface.name(), value.observedAtMs,
                        value.pendingApprovals, value.summary, scope, surface.name(), value.observedAtMs});
            }
            db.execSQL(TRIM, new Object[] {MAX_ROWS});
            db.setTransactionSuccessful();
        } finally {
            db.endTransaction();
        }
    }

    public EnumMap<Surface, StateBootSnapshot> read(String scope) {
        requireWorker();
        EnumMap<Surface, StateBootSnapshot> result = new EnumMap<>(Surface.class);
        try (Cursor rows = helper.getReadableDatabase().rawQuery(READ,
                new String[] {StateBootSnapshot.requireScope(scope)})) {
            while (rows.moveToNext()) {
                try {
                    result.put(Surface.valueOf(rows.getString(0)), new StateBootSnapshot(
                            scope, rows.getLong(1), rows.getInt(2), rows.getString(3)));
                } catch (IllegalArgumentException invalidProjection) {
                    // Ignore malformed rows without losing other surfaces.
                }
            }
        }
        return result;
    }

    public void clear(String scope) {
        requireWorker();
        helper.getWritableDatabase().delete("projections", "scope=?",
                new String[] {StateBootSnapshot.requireScope(scope)});
    }

    @Override public void close() {
        requireWorker();
        helper.close();
    }
}
