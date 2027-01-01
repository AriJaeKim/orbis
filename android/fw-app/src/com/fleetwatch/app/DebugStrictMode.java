package com.fleetwatch.app;

import android.app.Activity;
import android.content.pm.ApplicationInfo;
import android.os.Build;
import android.os.StrictMode;

/** Debug-only StrictMode policy and API-guarded edge-to-edge window helper for MainActivity. */
final class DebugStrictMode {
    private DebugStrictMode() {}

    static void enableIfDebuggable(Activity activity) {
        if ((activity.getApplicationInfo().flags & ApplicationInfo.FLAG_DEBUGGABLE) == 0) return;
        StrictMode.setThreadPolicy(new StrictMode.ThreadPolicy.Builder()
                .detectDiskWrites()
                .detectNetwork()
                .penaltyLog()
                .build());
        StrictMode.setVmPolicy(new StrictMode.VmPolicy.Builder()
                .detectLeakedClosableObjects()
                .detectLeakedSqlLiteObjects()
                .penaltyLog()
                .build());
    }

    // API 30-34 edge-to-edge; deprecated in API 35 where edge-to-edge is default (minSdk 26).
    @SuppressWarnings("deprecation")
    static void configureEdgeToEdgeWindow(Activity activity) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            activity.getWindow().setDecorFitsSystemWindows(false);
            activity.getWindow().setNavigationBarContrastEnforced(false);
        }
    }
}
