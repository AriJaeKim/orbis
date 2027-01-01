package com.fleetwatch.app;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.Build;
import android.content.pm.PackageInstaller;
import android.widget.Toast;

public final class InstallResultReceiver extends BroadcastReceiver {
    private static final String SESSION = "pendingSession";

    private static SharedPreferences state(Context context) {
        return context.getSharedPreferences("apk_update", Context.MODE_PRIVATE);
    }

    // An explicit retry supersedes an unanswered confirmation or an interrupted commit.
    static void abandonPrevious(Context context, PackageInstaller installer) {
        int id = state(context).getInt(SESSION, -1);
        if (id < 0) return;
        if (installer.getSessionInfo(id) != null) {
            try { installer.abandonSession(id); }
            catch (RuntimeException ended) {
                if (installer.getSessionInfo(id) != null) throw ended;
            }
        }
        clear(context, id);
    }

    static boolean remember(Context context, int id) {
        return state(context).edit().putInt(SESSION, id).commit();
    }

    static void clear(Context context, int id) {
        if (state(context).getInt(SESSION, -1) == id) state(context).edit().remove(SESSION).apply();
    }

    // API 26-32 lack the typed Intent.getParcelableExtra(String, Class) overload (minSdk 26).
    @SuppressWarnings("deprecation")
    private static Intent extractConfirmIntent(Intent intent) {
        return Build.VERSION.SDK_INT >= 33
                ? intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class)
                : intent.getParcelableExtra(Intent.EXTRA_INTENT);
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        if (intent == null) {
            return;
        }
        int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, Integer.MIN_VALUE);
        int id = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1);
        if (!UpdateGuard.accepts(state(context).getInt(SESSION, -1), id, status)) return;
        if (status != PackageInstaller.STATUS_PENDING_USER_ACTION) clear(context, id);
        switch (status) {
            case PackageInstaller.STATUS_PENDING_USER_ACTION: {
                boolean launched = UpdateGuard.launch(() -> {
                    Intent confirm = extractConfirmIntent(intent);
                    if (confirm == null) throw new IllegalStateException("No install confirmation");
                    context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
                });
                if (!launched) {
                    try { context.getPackageManager().getPackageInstaller().abandonSession(id); }
                    catch (RuntimeException ignored) { /* Session may already have ended. */ }
                    clear(context, id);
                    Toast.makeText(context, "Cannot open installer. Retry the update in the app.",
                            Toast.LENGTH_LONG).show();
                }
                break;
            }
            case PackageInstaller.STATUS_SUCCESS:
                Toast.makeText(context, "Fleet Watch updated!", Toast.LENGTH_SHORT).show();
                break;
            case PackageInstaller.STATUS_FAILURE_ABORTED:
                Toast.makeText(context, "Update cancelled", Toast.LENGTH_SHORT).show();
                break;
            default: {
                String msg = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
                Toast.makeText(
                        context,
                        "Update failed" + (msg != null ? ": " + msg : ""),
                        Toast.LENGTH_LONG).show();
                break;
            }
        }
    }
}
