package com.fleetwatch.app;

import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.os.Build;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/** Own the verified APK session until Android accepts the handoff. */
final class ApkInstaller {
    private static final int INSTALL_BUFFER_BYTES = 16384;

    static void install(Context app, PackageInstaller installer, UpdateGuard guard, File apk) throws IOException {
        PackageInstaller.SessionParams params =
                new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(app.getPackageName());
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
        }
        if (!guard.active()) return;
        InstallResultReceiver.abandonPrevious(app, installer);
        int id = installer.createSession(params);
        boolean committed = false;
        try (PackageInstaller.Session session = installer.openSession(id)) {
            if (!InstallResultReceiver.remember(app, id)) {
                throw new IllegalStateException("Could not save install session");
            }
            try (InputStream in = new FileInputStream(apk);
                 OutputStream out = session.openWrite("fleet-watch-update.apk", 0, apk.length())) {
                byte[] buffer = new byte[INSTALL_BUFFER_BYTES];
                int n;
                while ((n = in.read(buffer)) > 0) {
                    if (!guard.active()) return;
                    out.write(buffer, 0, n);
                }
                session.fsync(out);
            }
            Intent callback = new Intent(app, InstallResultReceiver.class);
            int flags = PendingIntent.FLAG_UPDATE_CURRENT;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) flags |= PendingIntent.FLAG_MUTABLE;
            PendingIntent result = PendingIntent.getBroadcast(app, id, callback, flags);
            committed = guard.runIfActive(() -> {
                session.commit(result.getIntentSender());
            });
        } finally {
            if (!committed) {
                InstallResultReceiver.clear(app, id);
                try { installer.abandonSession(id); }
                catch (RuntimeException ignored) { /* Session may already have ended. */ }
            }
        }
    }
}
